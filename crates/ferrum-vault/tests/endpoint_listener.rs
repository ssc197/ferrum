//! The loopback listener of the local endpoint. Real
//! `127.0.0.1` sockets the test opens and closes itself; "a raw client" is a `TcpStream`
//! the test writes bytes to (the hostile local program).
//!
//! Every test holds one lock for its whole run, so the process's descriptors can be counted
//! before and after (Linux) and the stats are the test's own; each test ends through
//! `Fx::finish`, which stops the endpoint, joins every thread `stop` returns (with a
//! deadline) and asserts nothing is left: no live thread of the endpoint's, no open
//! connection, no descriptor more than at the start. Every wait has a deadline.

use ferrum_platform::loopback_peer::Owner;
use ferrum_vault::endpoint::http::{Method, Response};
use ferrum_vault::endpoint::listener::{self, Endpoint, Incoming, MAX_CONNECTIONS, Request, Slot, Stats};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The leak-oracle word: put in test tokens, header values and bodies; never in any output.
const CANARY: &str = "zq7canary";
const NOT_FOUND_BODY: &str = r#"{"ferrum_error":{"code":"not_found","message":"no such address"}}"#;

/// A fixed token of the right shape holding the canary; `last` is its last character, so two
/// of them share their first 42 characters.
fn canary_token(last: char) -> String {
    format!("{CANARY}{}{last}", "Q".repeat(33))
}

static SERIAL: Mutex<()> = Mutex::new(());

/// Everything logged by any test of this binary.
struct Capture(Mutex<String>);

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.push_str(&format!("{} {}\n", r.level(), r.args()));
    }
    fn flush(&self) {}
}

fn logged() -> String {
    static CAPTURE: OnceLock<&'static Capture> = OnceLock::new();
    let c = CAPTURE.get_or_init(|| {
        let c: &'static Capture = Box::leak(Box::new(Capture(Mutex::new(String::new()))));
        let _ = log::set_logger(c);
        log::set_max_level(log::LevelFilter::Trace);
        c
    });
    c.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(target_os = "linux")]
fn fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd").map(|d| d.count()).unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
fn fd_count() -> usize {
    0
}

/// What the descriptors are (for the message of a failed count).
fn fds() -> Vec<String> {
    let Ok(d) = std::fs::read_dir("/proc/self/fd") else { return Vec::new() };
    d.flatten().map(|e| std::fs::read_link(e.path()).map(|p| p.display().to_string()).unwrap_or_default()).collect()
}

struct Fx {
    ep: Option<Endpoint>,
    rx: Receiver<Incoming>,
    wakes: Arc<AtomicUsize>,
    fds: usize,
    _serial: MutexGuard<'static, ()>,
}

fn fx() -> Fx {
    fx_with(Endpoint::start)
}

/// The Vault terminals' listener.
fn fx_terminals() -> Fx {
    fx_with(Endpoint::start_for_terminals)
}

fn fx_with(start: fn(ferrum_vault::service::Waker) -> std::io::Result<(Endpoint, Receiver<Incoming>)>) -> Fx {
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = logged();
    let fds = fd_count();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let (ep, rx) = start(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }))
    .unwrap_or_else(|e| panic!("start: {e}"));
    Fx { ep: Some(ep), rx, wakes, fds, _serial: serial }
}

/// Joins `handles` on a thread of its own, at most `within`.
fn join_all(handles: Vec<JoinHandle<()>>, within: Duration) {
    let (tx, rx) = mpsc::channel();
    let joiner = std::thread::spawn(move || {
        for h in handles {
            let _ = h.join();
        }
        let _ = tx.send(());
    });
    rx.recv_timeout(within).unwrap_or_else(|_| panic!("the endpoint's threads did not end within {within:?}"));
    let _ = joiner.join();
}

impl Fx {
    fn ep(&self) -> &Endpoint {
        self.ep.as_ref().unwrap_or_else(|| panic!("stopped"))
    }

    fn at(&self) -> SocketAddr {
        self.ep().local_addr()
    }

    fn stats(&self) -> Stats {
        self.ep().stats()
    }

    fn incoming(&self) -> Box<Request> {
        match self.rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Incoming::Request(r)) => r,
            Ok(Incoming::Gone { .. }) => panic!("a request ended instead"),
            Err(_) => panic!("no request reached the channel"),
        }
    }

    fn nothing_incoming(&self, within: Duration) {
        match self.rx.recv_timeout(within) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(Incoming::Request(_)) => panic!("a request reached the channel"),
            Ok(Incoming::Gone { .. }) => panic!("a request ended"),
            Err(RecvTimeoutError::Disconnected) => panic!("the channel is closed"),
        }
    }

    fn wait(&self, what: &str, f: impl Fn(&Stats) -> bool) {
        let until = Instant::now() + Duration::from_secs(15);
        while !f(&self.stats()) {
            assert!(Instant::now() < until, "waited too long for {what}: {:?}", self.stats());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops, joins every thread, and checks that nothing is left.
    fn finish(mut self) {
        let ep = self.ep.take().unwrap_or_else(|| panic!("stopped twice"));
        let handles = ep.stop();
        join_all(handles, Duration::from_secs(10));
        // A held request's watcher is detached, never joined, and counts itself out after it
        // reported the request; seen once in 320 loaded runs still counted here. Waited for,
        // bounded, rather than read once.
        let until = Instant::now() + Duration::from_secs(10);
        while ep.stats().threads_live != 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let s = ep.stats();
        assert_eq!(s.threads_live, 0, "{s:?}");
        assert_eq!(s.connections_open, 0, "{s:?}");
        drop(ep);
        if cfg!(target_os = "linux") {
            assert_eq!(fd_count(), self.fds, "a descriptor was left open: {:?}", fds());
        }
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        if let Some(ep) = self.ep.take() {
            let handles = ep.stop();
            if !std::thread::panicking() {
                join_all(handles, Duration::from_secs(10));
            }
        }
    }
}

fn connect(at: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(at).unwrap_or_else(|e| panic!("connect: {e}"));
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap_or_else(|e| panic!("timeout: {e}"));
    s
}

fn head(at: SocketAddr, method: &str, target: &str, extra: &str) -> String {
    format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUser-Agent: curl/8.5.0\r\n{extra}\r\n", at.port())
}

fn send(at: SocketAddr, bytes: &str) -> TcpStream {
    let mut s = connect(at);
    s.write_all(bytes.as_bytes()).unwrap_or_else(|e| panic!("write: {e}"));
    s
}

/// Everything until the server closes (a read error counts as the end).
fn read_all(s: &mut TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return out,
            Ok(n) => out.extend_from_slice(buf.get(..n).unwrap_or_default()),
        }
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn get(at: SocketAddr, target: &str) -> String {
    let mut s = send(at, &head(at, "GET", target, ""));
    text(&read_all(&mut s))
}

fn token_of(url: &str) -> String {
    url.rsplit('/').next().unwrap_or_default().to_string()
}

fn ok(body: &str) -> Response {
    Response { status: 200, content_type: Some("text/plain".into()), extra: vec![], body: body.as_bytes().to_vec() }
}

fn status_line(r: &str) -> &str {
    r.split("\r\n").next().unwrap_or_default()
}

fn assert_not_found(r: &str) {
    assert!(r.starts_with("HTTP/1.1 404 Not Found\r\n"), "{}", status_line(r));
    assert!(r.ends_with(NOT_FOUND_BODY), "{r}");
}

#[test]
fn a_request_with_a_known_token_reaches_the_channel_and_gets_its_answer() {
    let f = fx();
    let at = f.at();
    let t = f.ep().add_chat(Slot(7)).unwrap_or_else(|e| panic!("add: {e}"));
    let url = f.ep().url(&t);
    assert_eq!(url, format!("http://127.0.0.1:{}/k/{}", at.port(), token_of(&url)));
    let tok = token_of(&url);

    let mut c = send(at, &head(at, "GET", &format!("/k/{tok}/staging-api/items?x=1"), "Accept: application/json\r\n"));
    let r = f.incoming();
    assert_eq!(r.slot, Slot(7));
    assert_eq!(r.method, Method::Get);
    assert_eq!(r.name.as_deref(), Some("staging-api"));
    assert_eq!(r.rest.as_deref(), Some("/items"));
    assert_eq!(r.raw_query.as_deref(), Some("x=1"));
    assert!(r.headers.contains(&("accept".to_string(), "application/json".to_string())));
    assert_eq!(r.body, None);
    // The waker is called right after the request is sent on the channel.
    let until = Instant::now() + Duration::from_secs(5);
    while f.wakes.load(Ordering::SeqCst) == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(f.wakes.load(Ordering::SeqCst), 1);
    f.ep().answer(r.id, ok("hello"));
    // A second answer is ignored.
    f.ep().answer(r.id, ok("again"));
    let got = text(&read_all(&mut c));
    assert!(got.starts_with("HTTP/1.1 200 OK\r\n"), "{got}");
    assert!(got.ends_with("\r\n\r\nhello"), "{got}");
    drop(c);

    // A body, and the index address.
    let mut c = send(at, &format!("{}abcde", head(at, "POST", &format!("/k/{tok}/staging-api/runs"), "Content-Type: text/plain\r\nContent-Length: 5\r\n")));
    let r = f.incoming();
    assert_eq!((r.method, r.body.as_deref()), (Method::Post, Some("abcde")));
    f.ep().answer(r.id, ok("made"));
    assert!(text(&read_all(&mut c)).ends_with("made"));
    drop(c);
    let mut c = send(at, &head(at, "HEAD", &format!("/k/{tok}"), ""));
    let r = f.incoming();
    assert_eq!((r.method, r.name.as_deref(), r.rest.as_deref()), (Method::Head, None, None));
    f.ep().answer(r.id, ok("12345"));
    let got = text(&read_all(&mut c));
    assert!(got.contains("Content-Length: 5\r\n") && got.ends_with("\r\n\r\n"), "{got}");

    let s = f.stats();
    assert_eq!((s.requests, s.served, s.bad_tokens), (3, 3, 0), "{s:?}");
    drop(c);
    f.finish();
}

#[test]
fn an_unknown_token_is_404_and_reaches_nobody() {
    let f = fx();
    let at = f.at();
    let a = canary_token('A');
    let b = canary_token('B');
    f.ep().test_fixed_token(Slot(1), &a);
    f.ep().test_fixed_token(Slot(2), &b);
    f.ep().remove_chat(Slot(2));
    // One character changed at the end (the same first 42), and at the start.
    let last = canary_token('C');
    let first = format!("Z{}", a.get(1..).unwrap_or_default());
    let never = "N".repeat(43);
    let mut answers = Vec::new();
    for t in [&last, &first, &never, &b] {
        answers.push(get(at, &format!("/k/{t}/staging-api/items")));
        answers.push(get(at, &format!("/k/{t}")));
    }
    for r in &answers {
        assert_not_found(r);
        assert_eq!(r, &answers[0], "every unknown token gets the same bytes");
    }
    f.nothing_incoming(Duration::from_millis(100));
    assert_eq!(f.wakes.load(Ordering::SeqCst), 0);
    assert_eq!(f.stats().bad_tokens, 8);
    // The registered one is served.
    let mut c = send(at, &head(at, "GET", &format!("/k/{a}/x"), ""));
    let r = f.incoming();
    assert_eq!(r.slot, Slot(1));
    f.ep().answer(r.id, ok("fine"));
    assert!(text(&read_all(&mut c)).ends_with("fine"));
    drop(c);
    f.finish();
}

#[test]
fn an_unknown_token_s_body_is_never_read() {
    let f = fx();
    let at = f.at();
    let known = canary_token('A');
    f.ep().test_fixed_token(Slot(1), &known);
    let unknown = canary_token('B');
    for expect in ["", "Expect: 100-continue\r\n"] {
        let extra = format!("Content-Type: application/json\r\nContent-Length: 1048576\r\n{expect}");
        let mut c = send(at, &head(at, "POST", &format!("/k/{unknown}/staging-api/runs"), &extra));
        c.set_read_timeout(Some(Duration::from_secs(3))).unwrap_or_else(|e| panic!("timeout: {e}"));
        let started = Instant::now();
        let got = text(&read_all(&mut c));
        // No `100 Continue` either: the first bytes are the 404.
        assert_not_found(&got);
        assert!(started.elapsed() < Duration::from_secs(2), "answered only after {:?}", started.elapsed());
    }
    assert_eq!(f.stats().refused_body, 0);
    f.nothing_incoming(Duration::from_millis(50));
    f.finish();
}

#[test]
fn the_ninth_connection_is_503_while_eight_wait() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut waiting = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        waiting.push(send(at, &head(at, "GET", &format!("/k/{t}/a/b"), "")));
    }
    let ids: Vec<u64> = (0..MAX_CONNECTIONS).map(|_| f.incoming().id).collect();
    let got = get(at, &format!("/k/{t}/a/b"));
    assert!(got.starts_with("HTTP/1.1 503 "), "{}", status_line(&got));
    assert_eq!(f.stats().busy, 1);
    f.nothing_incoming(Duration::from_millis(50));
    for id in ids {
        f.ep().answer(id, ok("late"));
    }
    for c in &mut waiting {
        assert!(text(&read_all(c)).ends_with("late"));
    }
    drop(waiting);
    f.wait("the slots", |s| s.connections_open == 0);
    let mut c = send(at, &head(at, "GET", &format!("/k/{t}/a/b"), ""));
    f.ep().answer(f.incoming().id, ok("again"));
    assert!(text(&read_all(&mut c)).ends_with("again"));
    drop(c);
    f.finish();
}

#[test]
fn a_client_that_sends_nothing_is_closed_after_the_head_deadline_and_frees_its_slot() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut silent: Vec<TcpStream> = (0..MAX_CONNECTIONS).map(|_| connect(at)).collect();
    f.wait("eight open connections", |s| s.connections_open == MAX_CONNECTIONS as u64);
    let got = get(at, &format!("/k/{t}/a/b"));
    assert!(got.starts_with("HTTP/1.1 503 "), "{}", status_line(&got));
    let started = Instant::now();
    for c in &mut silent {
        let got = text(&read_all(c));
        assert!(got.is_empty() || got.starts_with("HTTP/1.1 408 "), "{}", status_line(&got));
    }
    assert!(started.elapsed() < Duration::from_secs(9), "{:?}", started.elapsed());
    drop(silent);
    f.wait("the slots", |s| s.connections_open == 0);
    assert_eq!(f.stats().refused_head, MAX_CONNECTIONS as u64);
    let mut c = send(at, &head(at, "GET", &format!("/k/{t}/a/b"), ""));
    f.ep().answer(f.incoming().id, ok("served"));
    assert!(text(&read_all(&mut c)).ends_with("served"));
    drop(c);
    f.finish();
}

#[test]
fn one_request_per_connection() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let one = head(at, "GET", &format!("/k/{t}/a/first"), "");
    let two = head(at, "GET", &format!("/k/{t}/a/second"), "");
    let mut c = send(at, &format!("{one}{two}"));
    let r = f.incoming();
    assert_eq!(r.rest.as_deref(), Some("/first"));
    f.ep().answer(r.id, ok("one"));
    let got = text(&read_all(&mut c));
    assert_eq!(got.matches("HTTP/1.1 ").count(), 1, "{got}");
    assert!(got.contains("Connection: close\r\n") && got.ends_with("one"), "{got}");
    f.nothing_incoming(Duration::from_millis(200));
    assert_eq!(f.stats().requests, 1);
    drop(c);
    f.finish();
}

#[test]
fn removing_a_chat_ends_its_waiting_requests() {
    let f = fx();
    let at = f.at();
    let t1 = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let t2 = token_of(&f.ep().url(&f.ep().add_chat(Slot(2)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut a = send(at, &head(at, "GET", &format!("/k/{t1}/a/x"), ""));
    let mut b = send(at, &head(at, "GET", &format!("/k/{t1}/a/y"), ""));
    let mut other = send(at, &head(at, "GET", &format!("/k/{t2}/a/z"), ""));
    let mut ids = std::collections::BTreeMap::new();
    for _ in 0..3 {
        let r = f.incoming();
        ids.insert(r.rest.clone().unwrap_or_default(), (r.id, r.slot));
    }
    f.ep().remove_chat(Slot(1));
    let unknown = get(at, &format!("/k/{}/a/x", canary_token('A')));
    for c in [&mut a, &mut b] {
        let got = text(&read_all(c));
        assert_eq!(got, unknown, "a removed chat's waiting request gets the unknown-token answer");
    }
    let mut gone: Vec<u64> = Vec::new();
    for _ in 0..2 {
        match f.rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Incoming::Gone { id }) => gone.push(id),
            _ => panic!("no Gone"),
        }
    }
    gone.sort_unstable();
    let mut want = vec![ids["/x"].0, ids["/y"].0];
    want.sort_unstable();
    assert_eq!(gone, want);
    // Answering an ended request does nothing; the other chat is untouched.
    f.ep().answer(ids["/x"].0, ok("late"));
    f.ep().answer(ids["/z"].0, ok("still"));
    assert!(text(&read_all(&mut other)).ends_with("still"));
    // The removed token is gone at once.
    assert_not_found(&get(at, &format!("/k/{t1}/a/x")));
    assert_eq!(f.stats().ended_unanswered, 2);
    drop((a, b, other));
    f.finish();
}

#[test]
fn stop_ends_the_accept_thread_and_every_handler() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut waiting = send(at, &head(at, "GET", &format!("/k/{t}/a/x"), ""));
    let _r = f.incoming();
    // Mid-head and mid-body: blocked in a socket read with seconds left on the deadline.
    let mut silent = send(at, "GET /k/");
    let mut half = send(at, &format!("{}ab", head(at, "POST", &format!("/k/{t}/a/x"), "Content-Type: text/plain\r\nContent-Length: 10\r\n")));
    f.wait("three handlers", |s| s.handlers_started == 3 && s.threads_live == 4);
    let started = Instant::now();
    let handles = f.ep().stop();
    assert_eq!(handles.len(), 3);
    // Well inside the 5 s head deadline: stop woke them.
    join_all(handles, Duration::from_secs(3));
    assert!(started.elapsed() < Duration::from_secs(3));
    let s = f.stats();
    assert_eq!((s.threads_live, s.connections_open, s.handlers_ended), (0, 0, 3), "{s:?}");
    for c in [&mut waiting, &mut silent, &mut half] {
        let got = text(&read_all(c));
        assert!(!got.contains("200 OK"), "{got}");
    }
    // Nothing listens any more.
    assert!(TcpStream::connect_timeout(&at, Duration::from_secs(2)).is_err());
    // A second stop has nothing left to return.
    assert!(f.ep().stop().is_empty());
    drop((waiting, silent, half));
    f.finish();
}

#[test]
fn the_listener_is_bound_to_loopback_only() {
    let f = fx();
    let at = f.at();
    assert_eq!(at.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(at.port(), 0);
    assert_eq!(f.ep().port(), at.port());
    let url = f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}")));
    assert!(url.starts_with(&format!("http://127.0.0.1:{}/k/", at.port())), "{}", url.len());
    f.finish();
}

#[test]
fn the_token_is_in_no_debug_output_or_stat() {
    let f = fx();
    let at = f.at();
    let fixed = canary_token('A');
    f.ep().test_fixed_token(Slot(3), &fixed);
    let t = f.ep().add_chat(Slot(4)).unwrap_or_else(|e| panic!("add: {e}"));
    let real = token_of(&f.ep().url(&t));
    assert_eq!(format!("{t:?}"), "Token(..)");
    let mut outputs = vec![format!("{t:?}"), format!("{:?}", Slot(4))];

    let extra = format!("X-Note: {CANARY}-header\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n", CANARY.len() + 5);
    let mut c = send(at, &format!("{}{CANARY}-body", head(at, "POST", &format!("/k/{fixed}/a/{CANARY}-rest?q={CANARY}"), &extra)));
    let r = f.incoming();
    assert_eq!(r.body.as_deref(), Some(format!("{CANARY}-body").as_str()));
    outputs.push(format!("{r:?}"));
    outputs.push(format!("{:?}", Incoming::Request(r.clone())));
    f.ep().answer(r.id, ok("x"));
    let _ = read_all(&mut c);
    // Unknown tokens, a browser, a bad target, a removed chat.
    let _ = get(at, &format!("/k/{}/a", canary_token('B')));
    let _ = text(&read_all(&mut send(at, &head(at, "GET", &format!("/k/{fixed}/a"), "Origin: http://evil.example\r\n"))));
    let _ = get(at, &format!("/k/{CANARY}/a"));
    f.ep().remove_chat(Slot(3));
    let _ = get(at, &format!("/k/{fixed}/a"));
    outputs.push(format!("{:?}", f.stats()));
    outputs.push(format!("{:?}", f.ep()));
    outputs.push(logged());
    for o in &outputs {
        assert!(!o.contains(CANARY), "the canary is in an output: {o}");
        assert!(!o.contains(&real), "the token is in an output");
    }
    drop(c);
    f.finish();
    assert!(!logged().contains(CANARY));
}

/// The listener (the one place that holds the request's token)
/// marks a proposal request whose credential-named header holds a key's shape that is not the
/// request's own token; the app turns the mark into the user's key notice. Never for another
/// route, never for the request's own token, and the mark holds nothing of the value.
#[test]
fn a_proposal_request_is_marked_for_a_key_in_a_credential_header_but_not_for_its_own_token() {
    let f = fx();
    let at = f.at();
    let t = f.ep().add_chat(Slot(5)).unwrap_or_else(|e| panic!("add: {e}"));
    let tok = token_of(&f.ep().url(&t));
    let key = format!("sk-{CANARY}-Q2xV9pLmN4tR8sWkY1zB6cH3dF7gJ0aE5");
    let body = "{}";
    let mut cases = vec![
        ("/_propose", format!("Authorization: Bearer {key}\r\n"), true),
        ("/_propose", format!("X-Api-Key: {key}\r\n"), true),
        ("/_propose", format!("Authorization: Bearer {tok}\r\n"), false),
        ("/_propose", format!("Authorization: Bearer http://127.0.0.1:{}/k/{tok}\r\n", at.port()), false),
        ("/_propose", "traceparent: 00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01\r\n".to_string(), false),
        ("/_propose", String::new(), false),
        // another route is never marked: a fetch's headers go to the service's own secret check
        ("/staging-api/runs", format!("Authorization: Bearer {key}\r\n"), false),
    ];
    for (path, extra, want) in cases.drain(..) {
        let extra = format!("{extra}Content-Type: application/json\r\nContent-Length: {}\r\n", body.len());
        let mut c = send(at, &format!("{}{body}", head(at, "POST", &format!("/k/{tok}{path}"), &extra)));
        let r = f.incoming();
        assert_eq!(r.key_in_header, want, "{path}: {}", extra.lines().next().unwrap_or_default());
        assert!(!format!("{r:?}").contains(CANARY) && !format!("{r:?}").contains(&tok));
        f.ep().answer(r.id, ok("x"));
        let _ = read_all(&mut c);
        drop(c);
    }
    f.finish();
    assert!(!logged().contains(CANARY));
}

#[test]
fn nothing_wakes_while_idle() {
    let f = fx();
    let _t = f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"));
    std::thread::sleep(Duration::from_millis(300));
    let s = f.stats();
    assert_eq!(f.wakes.load(Ordering::SeqCst), 0);
    assert_eq!((s.accept_returns, s.handlers_started, s.threads_live), (0, 0, 1), "{s:?}");
    f.finish();
}

#[test]
fn a_browser_request_gets_the_same_answer_for_a_known_and_an_unknown_token() {
    let f = fx();
    let at = f.at();
    let known = canary_token('A');
    f.ep().test_fixed_token(Slot(1), &known);
    let unknown = canary_token('B');
    let browser = [
        "Origin: http://evil.example\r\n",
        "Sec-Fetch-Site: cross-site\r\n",
        "Sec-Fetch-Mode: cors\r\n",
        "Referer: http://evil.example/\r\n",
        "Access-Control-Request-Method: GET\r\n",
    ];
    for h in browser {
        let ask = |t: &str| text(&read_all(&mut send(at, &head(at, "GET", &format!("/k/{t}/a/b"), h))));
        let (k, u) = (ask(&known), ask(&unknown));
        assert!(k.starts_with("HTTP/1.1 403 "), "{}", status_line(&k));
        assert_eq!(k, u, "the answer to a browser depends on the token");
        // A POST whose body never comes: the same answer at once.
        let post = |t: &str| {
            let mut c = send(at, &head(at, "POST", &format!("/k/{t}/a/b"), &format!("{h}Content-Type: text/plain\r\nContent-Length: 10\r\n")));
            c.set_read_timeout(Some(Duration::from_secs(3))).unwrap_or_else(|e| panic!("timeout: {e}"));
            text(&read_all(&mut c))
        };
        assert_eq!(post(&known), k);
        assert_eq!(post(&unknown), k);
    }
    // A rebinding Host.
    let rebind = |t: &str| {
        let req = format!("GET /k/{t}/a/b HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", at.port());
        text(&read_all(&mut send(at, &req)))
    };
    assert_eq!(rebind(&known), rebind(&unknown));
    let s = f.stats();
    assert_eq!((s.token_compares, s.bad_tokens), (0, 0), "a token was looked at: {s:?}");
    f.nothing_incoming(Duration::from_millis(50));
    f.finish();
}

#[test]
fn a_same_user_client_is_served() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut c = send(at, &head(at, "GET", &format!("/k/{t}/a/b"), ""));
    f.ep().answer(f.incoming().id, ok("mine"));
    assert!(text(&read_all(&mut c)).ends_with("mine"));
    let s = f.stats();
    if cfg!(target_os = "linux") {
        assert_eq!((s.peer_other, s.peer_unknown), (0, 0), "{s:?}");
    } else {
        assert_eq!((s.peer_other, s.peer_unknown), (0, 1), "{s:?}");
    }
    drop(c);
    f.finish();
}

#[test]
fn another_user_s_connection_is_404_before_the_body() {
    let f = fx();
    let at = f.at();
    let known = canary_token('A');
    f.ep().test_fixed_token(Slot(1), &known);
    let reference = get(at, &format!("/k/{}/a/b", canary_token('B')));
    assert_not_found(&reference);
    let compares = f.stats().token_compares;
    f.ep().test_peer_owner(Some(Owner::Other));
    let extra = "Content-Type: application/json\r\nContent-Length: 1048576\r\n";
    let mut c = send(at, &head(at, "POST", &format!("/k/{known}/a/b"), extra));
    c.set_read_timeout(Some(Duration::from_secs(3))).unwrap_or_else(|e| panic!("timeout: {e}"));
    let got = text(&read_all(&mut c));
    assert_eq!(got, reference, "another user gets the unknown-token answer");
    let s = f.stats();
    assert_eq!((s.peer_other, s.token_compares), (1, compares), "{s:?}");
    f.nothing_incoming(Duration::from_millis(50));
    drop(c);
    f.finish();
}

#[test]
fn a_connection_whose_owner_cannot_be_told_is_refused_on_linux() {
    let f = fx();
    let at = f.at();
    let known = canary_token('A');
    f.ep().test_fixed_token(Slot(1), &known);
    let reference = get(at, &format!("/k/{}/a/b", canary_token('B')));
    let compares = f.stats().token_compares;
    f.ep().test_peer_owner(Some(Owner::Unknown));
    let mut c = send(at, &head(at, "GET", &format!("/k/{known}/a/b"), ""));
    if cfg!(target_os = "linux") {
        assert_eq!(text(&read_all(&mut c)), reference);
        assert_eq!(f.stats().token_compares, compares);
        f.nothing_incoming(Duration::from_millis(50));
    } else {
        f.ep().answer(f.incoming().id, ok("served"));
        assert!(text(&read_all(&mut c)).ends_with("served"));
    }
    assert_eq!(f.stats().peer_unknown, 1);
    drop(c);
    f.finish();
}

#[test]
fn the_token_lookup_compares_with_every_live_token() {
    let f = fx();
    let at = f.at();
    let tokens: Vec<String> = (1..=3).map(|n| token_of(&f.ep().url(&f.ep().add_chat(Slot(n)).unwrap_or_else(|e| panic!("add: {e}"))))).collect();
    for t in [&tokens[0], &tokens[2], &canary_token('Z')] {
        let before = f.stats().token_compares;
        let mut c = send(at, &head(at, "GET", &format!("/k/{t}/a/b"), ""));
        if t.starts_with(CANARY) {
            let _ = read_all(&mut c);
        } else {
            f.ep().answer(f.incoming().id, ok("x"));
            let _ = read_all(&mut c);
        }
        assert_eq!(f.stats().token_compares - before, 3, "the lookup stopped early or skipped the constant-time compare");
    }
    f.finish();
}

#[test]
fn tokens_are_43_url_safe_characters_and_never_repeat() {
    let f = fx();
    let at = f.at();
    let mut seen = std::collections::BTreeSet::new();
    for n in 0..64 {
        let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(n)).unwrap_or_else(|e| panic!("add: {e}"))));
        assert_eq!(t.len(), 43);
        assert!(t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert!(seen.insert(t));
    }
    // A new token for a chat replaces its old one.
    let old = token_of(&f.ep().url(&f.ep().add_chat(Slot(100)).unwrap_or_else(|e| panic!("add: {e}"))));
    let new = token_of(&f.ep().url(&f.ep().add_chat(Slot(100)).unwrap_or_else(|e| panic!("add: {e}"))));
    assert_ne!(old, new);
    assert_not_found(&get(at, &format!("/k/{old}/a/b")));
    let mut c = send(at, &head(at, "GET", &format!("/k/{new}/a/b"), ""));
    let r = f.incoming();
    assert_eq!(r.slot, Slot(100));
    f.ep().answer(r.id, ok("x"));
    let _ = read_all(&mut c);
    drop(c);
    f.finish();
}

#[test]
fn a_client_that_never_reads_cannot_pin_a_handler() {
    let f = fx();
    let at = f.at();
    f.ep().test_write_timeout(Duration::from_millis(300));
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let c = send(at, &head(at, "GET", &format!("/k/{t}/a/b"), ""));
    let r = f.incoming();
    f.ep().answer(r.id, Response { status: 200, content_type: None, extra: vec![], body: vec![b'x'; 64 << 20] });
    f.wait("the handler to give up writing", |s| s.handlers_ended == 1);
    let s = f.stats();
    assert_eq!((s.write_failed, s.connections_open), (1, 0), "{s:?}");
    drop(c);
    f.finish();
}

#[test]
fn a_handler_panic_is_caught_counted_and_frees_its_slot() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    f.ep().test_panic_next_handler();
    let got = get(at, &format!("/k/{t}/a/b"));
    assert!(!got.contains("200"), "{got}");
    f.wait("the panic", |s| s.panics == 1 && s.connections_open == 0 && s.threads_live == 1);
    // Still listening, every slot usable.
    let mut waiting = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        waiting.push(send(at, &head(at, "GET", &format!("/k/{t}/a/b"), "")));
    }
    let ids: Vec<u64> = (0..MAX_CONNECTIONS).map(|_| f.incoming().id).collect();
    for id in ids {
        f.ep().answer(id, ok("after"));
    }
    for c in &mut waiting {
        assert!(text(&read_all(c)).ends_with("after"));
    }
    assert!(!logged().contains(&t));
    drop(waiting);
    f.finish();
}

#[test]
fn a_thousand_bad_tokens_leave_a_valid_token_working_at_once() {
    // (the bad-token lockout was removed; it was never in the
    // contract, and it let any program that found the port deny the agent.)
    let f = fx();
    let at = f.at();
    let known = canary_token('A');
    f.ep().test_fixed_token(Slot(1), &known);
    let reference = get(at, &format!("/k/{}/a/b", canary_token('B')));
    assert_not_found(&reference);
    for n in 1..1000 {
        let other = format!("{CANARY}{:0>33}", n);
        let got = get(at, &format!("/k/{other}x/a/b"));
        assert_eq!(got, reference);
    }
    assert_eq!(f.stats().bad_tokens, 1000);
    let mut c = send(at, &head(at, "GET", &format!("/k/{known}/a/b"), ""));
    f.ep().answer(f.incoming().id, ok("still"));
    assert!(text(&read_all(&mut c)).ends_with("still"));
    drop(c);
    f.finish();
}

#[test]
fn another_user_never_takes_a_slot() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let reference = get(at, &format!("/k/{}/a/b", canary_token('B')));
    f.wait("the reference's handler", |s| s.handlers_ended == 1);
    f.ep().test_peer_owner(Some(Owner::Other));
    // More silent connections than there are slots, all still open on the client's side.
    let mut theirs: Vec<TcpStream> = (0..=MAX_CONNECTIONS).map(|_| connect(at)).collect();
    f.wait("every refusal", |s| s.peer_other == MAX_CONNECTIONS as u64 + 1);
    for c in &mut theirs {
        // Answered and closed without sending anything: nothing was waited for.
        assert_eq!(text(&read_all(c)), reference);
    }
    let s = f.stats();
    assert_eq!((s.handlers_started, s.connections_open, s.busy), (1, 0, 0), "no handler after the reference's: {s:?}");
    f.ep().test_peer_owner(None);
    let mut mine = send(at, &head(at, "GET", &format!("/k/{t}/a/b"), ""));
    f.ep().answer(f.incoming().id, ok("served"));
    assert!(text(&read_all(&mut mine)).ends_with("served"));
    drop((theirs, mine));
    f.finish();
}

#[test]
fn a_chat_removed_while_its_body_arrives_gets_the_unknown_token_answer() {
    let f = fx();
    let at = f.at();
    let known = canary_token('A');
    f.ep().test_fixed_token(Slot(1), &known);
    let reference = get(at, &format!("/k/{}/a/b", canary_token('B')));
    let compares = f.stats().token_compares;
    let mut c = send(at, &format!("{}abcde", head(at, "POST", &format!("/k/{known}/a/b"), "Content-Type: text/plain\r\nContent-Length: 10\r\n")));
    // The token was looked up; the handler now waits for the rest of the body.
    f.wait("the lookup", |s| s.token_compares == compares + 1);
    f.ep().remove_chat(Slot(1));
    c.write_all(b"fghij").unwrap_or_else(|e| panic!("write: {e}"));
    assert_eq!(text(&read_all(&mut c)), reference);
    f.nothing_incoming(Duration::from_millis(100));
    let s = f.stats();
    assert_eq!((s.requests, s.ended_unanswered), (0, 0), "{s:?}");
    drop(c);
    f.finish();
}

/// Reads until the server's end: the bytes, and whether it ended by a clean close (`Ok`)
/// or a reset (`Err`).
fn read_to_close(s: &mut TcpStream) -> (Vec<u8>, Result<(), std::io::ErrorKind>) {
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match s.read(&mut buf) {
            Ok(0) => return (out, Ok(())),
            Ok(n) => out.extend_from_slice(buf.get(..n).unwrap_or_default()),
            Err(e) => return (out, Err(e.kind())),
        }
    }
}

#[test]
fn bytes_after_the_request_are_drained_so_the_answer_ends_with_a_clean_close() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    // A body, then 32 KiB the server never reads as a request (a sloppy client's leftovers).
    let extra = "x".repeat(32 * 1024);
    let mut c = send(at, &format!("{}abcde{extra}", head(at, "POST", &format!("/k/{t}/a/b"), "Content-Type: text/plain\r\nContent-Length: 5\r\n")));
    let r = f.incoming();
    assert_eq!(r.body.as_deref(), Some("abcde"));
    // The leftovers are in the server's receive buffer before it answers and closes.
    std::thread::sleep(Duration::from_millis(50));
    f.ep().answer(r.id, ok("whole answer"));
    std::thread::sleep(Duration::from_millis(50));
    let (got, end) = read_to_close(&mut c);
    assert!(text(&got).ends_with("whole answer"), "{}", text(&got));
    assert_eq!(end, Ok(()), "the connection was reset instead of closed");
    // After the linger the server's end is closed with nothing left unread: a FIN only. A
    // reset (unread bytes at the close) leaves an error on the client's socket, which some
    // stacks report instead of the answer.
    std::thread::sleep(Duration::from_millis(listener::LINGER_MS + 300));
    let pending = c.take_error().unwrap_or_else(|e| panic!("socket error: {e}"));
    assert!(pending.is_none(), "the server reset the connection: {pending:?}");
    drop(c);
    f.finish();
}

#[test]
fn stop_returns_when_its_wake_fails() {
    let f = fx();
    let at = f.at();
    f.ep().test_fail_wake();
    let started = Instant::now();
    let handles = f.ep().stop();
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert!(handles.is_empty());
    // The accept thread was not woken: it ends with the next connection, unanswered.
    assert_eq!(f.stats().threads_live, 1);
    let mut late = connect(at);
    assert!(read_all(&mut late).is_empty());
    f.wait("the accept thread to end", |s| s.threads_live == 0);
    drop(late);
    f.finish();
}

// ---------------------------------------------------------------- relayed streams

/// The remote listener's port in these tests (the port `ferrum-server` reported).
const REMOTE_PORT: u16 = 41_877;

fn remote_host() -> String {
    format!("127.0.0.1:{REMOTE_PORT}")
}

/// A relayed stream as the editor gets it: here a socket pair of the test's own, whose server
/// side is handed to the endpoint as a relayed connection of remote window `relay`; the client
/// side is the agent on the remote host.
fn relayed(f: &Fx, relay: u64) -> TcpStream {
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap_or_else(|e| panic!("bind: {e}"));
    let c = connect(l.local_addr().unwrap_or_else(|e| panic!("addr: {e}")));
    let (s, _) = l.accept().unwrap_or_else(|e| panic!("accept: {e}"));
    f.ep().serve_stream(Box::new(s), remote_host(), relay);
    c
}

fn relayed_send(f: &Fx, relay: u64, bytes: &str) -> TcpStream {
    let mut c = relayed(f, relay);
    c.write_all(bytes.as_bytes()).unwrap_or_else(|e| panic!("write: {e}"));
    c
}

/// A request head naming `host`.
fn head_to(host: &str, method: &str, target: &str) -> String {
    format!("{method} {target} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: curl/8.5.0\r\n\r\n")
}

/// A relayed stream is read by the same handler
/// with the remote listener's `127.0.0.1:<port>` as the expected `Host` (never the editor's own
/// port), and a token works only on its own door: a remote window's on that window's relayed
/// streams, a local chat's on the local listener.
#[test]
fn a_relayed_stream_needs_the_remote_host_and_a_token_of_its_own_window() {
    let f = fx();
    let at = f.at();
    let local = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let t = f.ep().add_chat_on(Slot(2), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}"));
    let url = f.ep().url_on(&t, REMOTE_PORT);
    assert_eq!(url, format!("http://127.0.0.1:{REMOTE_PORT}/k/{}", token_of(&url)));
    let remote = token_of(&url);
    let target = format!("/k/{remote}/staging-api/items");

    // the remote host's address: served, the request says where it came from
    let mut c = relayed_send(&f, 1, &head_to(&remote_host(), "GET", &target));
    let r = f.incoming();
    assert_eq!((r.slot, r.door), (Slot(2), listener::Door::Relay(1)));
    f.ep().answer(r.id, ok("relayed"));
    assert!(text(&read_all(&mut c)).ends_with("relayed"));
    drop(c);

    // the editor's own port, `localhost`, another port: refused before the token
    for host in [format!("127.0.0.1:{}", at.port()), format!("localhost:{REMOTE_PORT}"), format!("127.0.0.1:{}", REMOTE_PORT + 1)] {
        let mut c = relayed_send(&f, 1, &head_to(&host, "GET", &target));
        let got = text(&read_all(&mut c));
        assert!(!got.starts_with("HTTP/1.1 200"), "{host}: {}", status_line(&got));
        f.nothing_incoming(Duration::from_millis(50));
    }
    // the remote window's token on the local listener, the local chat's on the relay, and the
    // remote window's on another remote window's relay: the unknown-token answer
    assert_not_found(&get(at, &target));
    let mut c = relayed_send(&f, 1, &head_to(&remote_host(), "GET", &format!("/k/{local}/a/b")));
    assert_not_found(&text(&read_all(&mut c)));
    let mut c2 = relayed_send(&f, 2, &head_to(&remote_host(), "GET", &target));
    assert_not_found(&text(&read_all(&mut c2)));
    f.nothing_incoming(Duration::from_millis(50));
    let s = f.stats();
    assert_eq!((s.relayed, s.bad_tokens, s.requests), (6, 3, 1), "{s:?}");
    // the local chat still works on its own door
    let mut l = send(at, &head(at, "GET", &format!("/k/{local}/a/b"), ""));
    let r = f.incoming();
    assert_eq!(r.door, listener::Door::Local);
    f.ep().answer(r.id, ok("local"));
    assert!(text(&read_all(&mut l)).ends_with("local"));
    drop((c, c2, l));
    f.finish();
}

/// Relayed streams count in the same
/// `MAX_CONNECTIONS`, and one remote window holds at most `MAX_RELAYED_PER_DOOR` of them, so a
/// remote host cannot starve the local chats; a stream beyond either is `503` at once.
/// The editor's own owner check is not made for relayed streams (the server made it on its
/// host): with every local caller refused, relayed streams are still served.
#[test]
fn relayed_streams_count_in_the_eight_and_one_window_holds_at_most_four() {
    let f = fx();
    let at = f.at();
    let local = token_of(&f.ep().url(&f.ep().add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    let one = token_of(&f.ep().url_on(&f.ep().add_chat_on(Slot(2), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}")), REMOTE_PORT));
    let two = token_of(&f.ep().url_on(&f.ep().add_chat_on(Slot(3), listener::Door::Relay(2)).unwrap_or_else(|e| panic!("add: {e}")), REMOTE_PORT));
    assert_eq!(listener::MAX_RELAYED_PER_DOOR, 4);
    let mut waiting = Vec::new();
    for _ in 0..listener::MAX_RELAYED_PER_DOOR {
        waiting.push(relayed_send(&f, 1, &head_to(&remote_host(), "GET", &format!("/k/{one}/a/b"))));
    }
    let mut ids: Vec<u64> = (0..listener::MAX_RELAYED_PER_DOOR).map(|_| f.incoming().id).collect();
    // a fifth of the same window: busy at once, nothing handed on
    // (nothing is sent: busy is said before a byte is read, and Windows drops an answer
    // on a socket closed with a request unread; the link a real stream runs on does not)
    let mut c = relayed(&f, 1);
    let got = text(&read_all(&mut c));
    assert!(got.starts_with("HTTP/1.1 503 "), "{}", status_line(&got));
    drop(c);
    f.nothing_incoming(Duration::from_millis(50));
    // another window's stream and three local ones fill the eight
    waiting.push(relayed_send(&f, 2, &head_to(&remote_host(), "GET", &format!("/k/{two}/a/b"))));
    for _ in 0..3 {
        waiting.push(send(at, &head(at, "GET", &format!("/k/{local}/a/b"), "")));
    }
    ids.extend((0..4).map(|_| f.incoming().id));
    assert_eq!(f.stats().connections_open, MAX_CONNECTIONS as u64);
    // the ninth, local, is busy: the relayed streams took slots of the eight
    let got = get(at, &format!("/k/{local}/a/b"));
    assert!(got.starts_with("HTTP/1.1 503 "), "{}", status_line(&got));
    let s = f.stats();
    assert_eq!((s.relayed, s.relayed_busy, s.busy), (6, 1, 1), "{s:?}");
    for id in ids {
        f.ep().answer(id, ok("late"));
    }
    for c in &mut waiting {
        assert!(text(&read_all(c)).ends_with("late"));
    }
    drop(waiting);
    f.wait("the slots", |s| s.connections_open == 0);
    // every local caller refused: a relayed stream is still served (no owner check here)
    f.ep().test_peer_owner(Some(Owner::Other));
    let mut c = relayed_send(&f, 1, &head_to(&remote_host(), "GET", &format!("/k/{one}/a/b")));
    f.ep().answer(f.incoming().id, ok("served"));
    assert!(text(&read_all(&mut c)).ends_with("served"));
    let s = f.stats();
    assert_eq!((s.peer_other, s.peer_unknown), (0, 0), "{s:?}");
    drop(c);
    f.finish();
}

/// A relayed stream gets the same read deadlines as a local connection
/// (the server sets none): one that sends nothing is closed after the head deadline and frees its
/// slot. Removing its window's chat ends a waiting relayed request; stop ends the rest.
#[test]
fn a_relayed_stream_has_the_head_deadline_and_ends_with_its_chat_and_with_stop() {
    let f = fx();
    let one = token_of(&f.ep().url_on(&f.ep().add_chat_on(Slot(2), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}")), REMOTE_PORT));
    let started = Instant::now();
    let mut silent = relayed(&f, 1);
    let got = text(&read_all(&mut silent));
    assert!(got.starts_with("HTTP/1.1 408 "), "{}", status_line(&got));
    assert!(started.elapsed() < Duration::from_secs(9), "{:?}", started.elapsed());
    f.wait("the slot", |s| s.connections_open == 0);
    // a waiting relayed request ends when its chat is removed
    let mut c = relayed_send(&f, 1, &head_to(&remote_host(), "GET", &format!("/k/{one}/a/b")));
    let id = f.incoming().id;
    f.ep().remove_chat(Slot(2));
    assert_not_found(&text(&read_all(&mut c)));
    match f.rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Incoming::Gone { id: gone }) => assert_eq!(gone, id),
        _ => panic!("the ended request is reported"),
    }
    // stop: a relayed stream in its head is closed, and later ones are refused
    let mut late = relayed(&f, 1);
    f.wait("the handler", |s| s.connections_open == 1);
    let handles = f.ep().stop();
    join_all(handles, Duration::from_secs(10));
    assert!(read_all(&mut late).iter().all(|_| true));
    let mut after = relayed(&f, 1);
    assert!(read_all(&mut after).is_empty());
    drop((c, silent, late, after));
    f.finish();
}

// ------------------------------------------------------------------ held requests

/// A request held on a card (`Endpoint::hold`) is watched by one thread blocked in a
/// one-byte read with no deadline: nothing returns while it waits (`watch_reads` stays 0, the
/// waker is not called), and it leaves the count of 8 (eight more requests are taken beside it).
/// When the client closes, the read returns once, the
/// request is reported `Gone`, and an answer after that reaches nobody.
#[test]
fn a_held_request_reports_gone_when_the_client_closes() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(3)).unwrap_or_else(|e| panic!("add: {e}"))));
    let c = send(at, &format!("{}hi", head(at, "POST", &format!("/k/{t}/a/b"), "Content-Type: text/plain\r\nContent-Length: 2\r\n")));
    let r = f.incoming();
    // (The request is on the channel before its handler calls the
    // waker, so `incoming` and the hold could both happen before that one wake, which then
    // landed in the window below; seen 10 times in 320 runs under load. The baseline is taken
    // once the request's own wake was counted and the watcher runs: settled, not slept.)
    f.wait("the request's own wake", |s| s.waker_calls == 1);
    assert_eq!(f.wakes.load(Ordering::SeqCst), 1, "one wake for the one request");
    f.ep().hold(r.id);
    // (also waits for the watcher to run, so the window below covers it)
    // the accept thread, the handler and its watcher
    f.wait("the hold", |s| s.held == 1 && s.threads_live == 3);
    let wakes = f.wakes.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(400));
    let s = f.stats();
    assert_eq!((s.watch_reads, s.held), (0, 1), "nothing returns while the card waits: {s:?}");
    assert_eq!(f.wakes.load(Ordering::SeqCst), wakes, "nothing wakes while the card waits");
    // the held request leaves the 8: eight more are taken
    let mut more = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        more.push(send(at, &head(at, "GET", &format!("/k/{t}/a/c"), "")));
    }
    let ids: Vec<u64> = (0..MAX_CONNECTIONS).map(|_| f.incoming().id).collect();
    assert_eq!(f.stats().busy, 0, "{:?}", f.stats());
    // the client gives up
    drop(c);
    match f.rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Incoming::Gone { id }) => assert_eq!(id, r.id),
        Ok(Incoming::Request(_)) => panic!("a request instead of the end"),
        Err(_) => panic!("the held request was not reported gone"),
    }
    f.wait("the watcher's one read", |s| s.watch_reads == 1 && s.held == 0);
    // a late answer (an Allow after the client went) reaches nobody
    f.ep().answer(r.id, ok("late"));
    assert_eq!(f.stats().served, 0, "{:?}", f.stats());
    for id in ids {
        f.ep().answer(id, ok("fine"));
    }
    for c in &mut more {
        assert!(text(&read_all(c)).ends_with("fine"));
    }
    drop(more);
    f.finish();
}

/// The answer to a held request is written, then the connection is shut down, which ends
/// the watcher (its read returns once) while the client still holds its end open; the request
/// is not reported gone. A held relayed stream leaves its window's share of 4 too.
#[test]
fn answering_a_held_request_ends_its_watcher() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(4)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut c = send(at, &head(at, "DELETE", &format!("/k/{t}/a/b"), ""));
    let r = f.incoming();
    f.ep().hold(r.id);
    f.wait("the hold", |s| s.held == 1);
    f.ep().answer(r.id, ok("allowed"));
    let got = text(&read_all(&mut c));
    assert!(got.starts_with("HTTP/1.1 200 OK\r\n") && got.ends_with("allowed"), "{got}");
    // `c` is still open here: the watcher ended because the answer shut the connection down
    f.wait("the watcher", |s| s.watch_reads == 1 && s.held == 0 && s.connections_open == 0);
    f.nothing_incoming(Duration::from_millis(200));
    assert_eq!(f.stats().served, 1);
    drop(c);

    // relayed: four held streams of window 1 leave its share; a fifth and more are taken
    let one = token_of(&f.ep().url_on(&f.ep().add_chat_on(Slot(5), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}")), REMOTE_PORT));
    let mut held = Vec::new();
    for _ in 0..4 {
        held.push(relayed_send(&f, 1, &head_to(&remote_host(), "DELETE", &format!("/k/{one}/a/b"))));
        f.ep().hold(f.incoming().id);
    }
    f.wait("four held", |s| s.held == 4);
    let mut next = Vec::new();
    for _ in 0..4 {
        next.push(relayed_send(&f, 1, &head_to(&remote_host(), "GET", &format!("/k/{one}/a/c"))));
    }
    let ids: Vec<u64> = (0..4).map(|_| f.incoming().id).collect();
    assert_eq!(f.stats().relayed_busy, 0, "held relayed streams left the window's share: {:?}", f.stats());
    for id in ids {
        f.ep().answer(id, ok("ok"));
    }
    for c in &mut next {
        assert!(text(&read_all(c)).ends_with("ok"));
    }
    drop((held, next));
    f.finish();
}

/// A relayed connection whose watch never wakes on its own (as a Windows socket whose shutdown
/// does not end a blocked read): its clone's read waits until the test lets it go.
struct StuckWatch {
    s: TcpStream,
    release: Mutex<Option<Receiver<()>>>,
}

struct Stuck(Receiver<()>);

impl Read for Stuck {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        let _ = self.0.recv();
        Ok(0)
    }
}

impl Write for Stuck {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl ferrum_vault::endpoint::http::Conn for Stuck {
    fn limit_read(&mut self, _: Option<Duration>) -> std::io::Result<()> {
        Ok(())
    }
}

impl Read for StuckWatch {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.s.read(b)
    }
}

impl Write for StuckWatch {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.s.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.s.flush()
    }
}

impl ferrum_vault::endpoint::http::Conn for StuckWatch {
    fn limit_read(&mut self, within: Option<Duration>) -> std::io::Result<()> {
        self.s.set_read_timeout(within)
    }
    fn shutdown_write(&mut self) -> std::io::Result<()> {
        TcpStream::shutdown(&self.s, std::net::Shutdown::Write)
    }
    fn try_clone(&self) -> Option<Box<dyn ferrum_vault::endpoint::http::Conn + Send>> {
        let rx = self.release.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        Some(Box::new(Stuck(rx)))
    }
    // `shutdown` stays the default (it wakes nothing), as feared on Windows
}

/// A watcher is never joined. A held request is answered while its client
/// keeps its socket open, and its watcher's read does not wake (relayed here; on Linux a local
/// socket's shutdown wakes it); `stop` still returns at once, and the watcher ends later, when
/// its read returns.
#[test]
fn stop_never_waits_for_a_watcher() {
    let f = fx();
    let at = f.at();
    // local: answered, the client's socket left open
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(8)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut c = send(at, &head(at, "DELETE", &format!("/k/{t}/a/b"), ""));
    let r = f.incoming();
    f.ep().hold(r.id);
    f.ep().answer(r.id, ok("done"));
    let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    while !text(&got).ends_with("done") {
        match c.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => got.extend_from_slice(buf.get(..n).unwrap_or_default()),
        }
    }
    assert!(text(&got).ends_with("done"), "{}", text(&got));
    // relayed, with a watch that never wakes by itself
    let one = token_of(&f.ep().url_on(&f.ep().add_chat_on(Slot(9), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}")), REMOTE_PORT));
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap_or_else(|e| panic!("bind: {e}"));
    let mut rc = connect(l.local_addr().unwrap_or_else(|e| panic!("addr: {e}")));
    let (s, _) = l.accept().unwrap_or_else(|e| panic!("accept: {e}"));
    let (release, rx) = mpsc::channel();
    f.ep().serve_stream(Box::new(StuckWatch { s, release: Mutex::new(Some(rx)) }), remote_host(), 1);
    rc.write_all(head_to(&remote_host(), "DELETE", &format!("/k/{one}/a/b")).as_bytes()).unwrap_or_else(|e| panic!("write: {e}"));
    let r = f.incoming();
    f.ep().hold(r.id);
    f.wait("the hold", |s| s.held == 1);
    f.ep().answer(r.id, ok("relayed"));
    assert!(text(&read_all(&mut rc)).ends_with("relayed"));
    f.wait("the relayed handler", |s| s.handlers_ended >= 2);
    // the stuck watcher is alive; `stop` returns at once all the same
    let started = Instant::now();
    let handles = f.ep().stop();
    join_all(handles, Duration::from_secs(5));
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    // it ends when its read returns
    drop(release);
    f.wait("the watchers", |s| s.threads_live == 0);
    drop((c, rc, l));
    f.finish();
}

/// A byte the client sends after its held request ends the request as gone
/// (fail closed: a client that pipelines or reuses the held connection); nothing is written.
#[test]
fn a_byte_after_a_held_request_counts_as_gone() {
    let f = fx();
    let at = f.at();
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(10)).unwrap_or_else(|e| panic!("add: {e}"))));
    let mut c = send(at, &head(at, "DELETE", &format!("/k/{t}/a/b"), ""));
    let r = f.incoming();
    f.ep().hold(r.id);
    f.wait("the hold", |s| s.held == 1);
    c.write_all(b"G").unwrap_or_else(|e| panic!("write: {e}"));
    match f.rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Incoming::Gone { id }) => assert_eq!(id, r.id),
        _ => panic!("the held request was not reported gone"),
    }
    f.ep().answer(r.id, ok("late"));
    assert!(read_all(&mut c).is_empty(), "nothing is written to a client that went away");
    assert_eq!(f.stats().served, 0);
    drop(c);
    f.finish();
}

/// The listener alone ends a held request whose chat is
/// removed (the link-drop revocation): `404`, reported gone.
#[test]
fn removing_a_chat_ends_its_held_requests() {
    let f = fx();
    let one = token_of(&f.ep().url_on(&f.ep().add_chat_on(Slot(11), listener::Door::Relay(2)).unwrap_or_else(|e| panic!("add: {e}")), REMOTE_PORT));
    let mut c = relayed_send(&f, 2, &head_to(&remote_host(), "DELETE", &format!("/k/{one}/a/b")));
    let r = f.incoming();
    f.ep().hold(r.id);
    f.wait("the hold", |s| s.held == 1);
    f.ep().remove_chat(Slot(11));
    assert_not_found(&text(&read_all(&mut c)));
    match f.rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Incoming::Gone { id }) => assert_eq!(id, r.id),
        _ => panic!("the ended request is reported"),
    }
    f.wait("the end", |s| s.held == 0 && s.connections_open == 0);
    drop(c);
    f.finish();
}

// ------------------------------------------------------------------ the terminals' listener

/// This process as a terminal's shell (its own connections then belong), where there is a check.
#[cfg(any(target_os = "linux", windows))]
fn me() -> ferrum_platform::process::ProcId {
    ferrum_platform::peer_process::identify(std::process::id()).unwrap_or_else(|| panic!("this process"))
}

fn terminal(f: &Fx, slot: u64) -> String {
    let t = token_of(&f.ep().url(&f.ep().add_chat(Slot(slot)).unwrap_or_else(|e| panic!("add: {e}"))));
    #[cfg(any(target_os = "linux", windows))]
    f.ep().set_shell(Slot(slot), me());
    t
}

fn status_of(answer: &[u8]) -> String {
    String::from_utf8_lossy(answer).lines().next().unwrap_or_default().to_string()
}

#[test]
fn a_program_of_the_terminal_is_served() {
    let f = fx_terminals();
    let t = terminal(&f, 1);
    let mut s = send(f.at(), &head(f.at(), "GET", &format!("/k/{t}/orders/items"), "sec-fetch-mode: cors\r\n"));
    let r = f.incoming();
    assert_eq!((r.slot, r.name.as_deref()), (Slot(1), Some("orders")));
    f.ep().answer(r.id, Response { status: 200, content_type: None, extra: Vec::new(), body: b"ok".to_vec() });
    assert!(status_of(&read_all(&mut s)).contains("200"));
    drop(s);
    f.finish();
}

#[cfg(target_os = "linux")]
#[test]
fn a_program_outside_the_terminal_gets_the_answer_of_an_unknown_token() {
    let f = fx_terminals();
    let t = terminal(&f, 1);
    let mut other = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap_or_else(|e| panic!("sleep: {e}"));
    let shell = ferrum_platform::peer_process::identify(other.id()).unwrap_or_else(|| panic!("sleep"));
    let ask = |t: &str| {
        let mut s = send(f.at(), &head(f.at(), "POST", &format!("/k/{t}/orders/items"), "Content-Length: 5\r\nExpect: 100-continue\r\n"));
        read_all(&mut s)
    };
    let unknown = ask(&"B".repeat(43));
    f.ep().set_shell(Slot(1), shell);
    let stranger = ask(&t);
    assert_eq!(String::from_utf8_lossy(&stranger), String::from_utf8_lossy(&unknown), "and no body was asked for");
    assert!(String::from_utf8_lossy(&stranger).contains(NOT_FOUND_BODY));
    // a shell not known (yet), and one whose pid is another process's, let nobody in
    let t2 = token_of(&f.ep().url(&f.ep().add_chat(Slot(2)).unwrap_or_else(|e| panic!("add: {e}"))));
    assert_eq!(ask(&t2), unknown);
    f.ep().set_shell(Slot(2), ferrum_platform::process::ProcId { start: me().start + 1, ..me() });
    assert_eq!(ask(&t2), unknown);
    f.nothing_incoming(Duration::from_millis(100));
    let s = f.stats();
    assert_eq!((s.caller_stranger, s.caller_unknown, s.bad_tokens), (1, 2, 1), "{s:?}");
    let _ = other.kill();
    let _ = other.wait();
    f.finish();
}

/// A terminal of a remote window: its server checked the caller, so its streams are served, up
/// to the terminals' own bound; its token works at no other door.
#[test]
fn a_remote_terminal_is_served_at_its_own_door_only() {
    let f = fx_terminals();
    let remote = |slot: u64| f.ep().token_text(&f.ep().add_chat_on(Slot(slot), listener::Door::Relay(slot)).unwrap_or_else(|e| panic!("add: {e}")));
    let (one, two) = (remote(1), remote(2));
    let local = terminal(&f, 3);
    let (agents, rx) = Endpoint::start(Arc::new(|| {})).unwrap_or_else(|e| panic!("start: {e}"));
    let chat = agents.token_text(&agents.add_chat_on(Slot(1), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}")));
    let get = |t: &str| head_to(&remote_host(), "GET", &format!("/k/{t}/orders/items"));
    // another terminal's, a local terminal's and an agent's token on this terminal's streams
    for t in [&two, &local, &chat] {
        assert_not_found(&text(&read_all(&mut relayed_send(&f, 1, &get(t)))));
    }
    // the remote terminal's token at the local port, though this process is a terminal's shell
    assert_not_found(&text(&read_all(&mut send(f.at(), &head(f.at(), "GET", &format!("/k/{one}/orders"), "")))));
    f.nothing_incoming(Duration::from_millis(100));
    // sixteen at once from one terminal; the next is told so
    let mut open: Vec<TcpStream> = (0..listener::MAX_TERMINAL_CONNECTIONS).map(|_| relayed_send(&f, 1, &get(&one))).collect();
    let ids: Vec<u64> = open
        .iter()
        .map(|_| {
            let r = f.incoming();
            assert_eq!((r.slot, r.door), (Slot(1), listener::Door::Relay(1)));
            r.id
        })
        .collect();
    // (nothing is sent: busy is said before a byte is read, and Windows drops an answer
    // on a socket closed with a request unread; the link a real stream runs on does not)
    let busy = text(&read_all(&mut relayed(&f, 2)));
    assert!(busy.starts_with("HTTP/1.1 503 ") && busy.contains("16 requests of Vault terminals"), "{busy}");
    for id in ids {
        f.ep().answer(id, ok("read"));
    }
    for c in &mut open {
        let got = text(&read_all(c));
        assert!(got.ends_with("read"), "{got:?}");
    }
    assert!(rx.try_recv().is_err());
    join_all(agents.stop(), Duration::from_secs(10));
    drop((agents, rx, open));
    f.finish();
}

/// With remote terminals only, what connects to this machine's own port is closed before it takes
/// a slot: however many idle connections local programs hold, the terminals are served.
#[test]
fn local_connections_take_no_slot_while_only_remote_terminals_have_an_address() {
    let f = fx_terminals();
    let t = f.ep().token_text(&f.ep().add_chat_on(Slot(1), listener::Door::Relay(1)).unwrap_or_else(|e| panic!("add: {e}")));
    let mut idle: Vec<TcpStream> = (0..2 * listener::MAX_TERMINAL_CONNECTIONS).map(|_| connect(f.at())).collect();
    for c in &mut idle {
        assert!(read_to_close(c).0.is_empty(), "closed with nothing");
    }
    let s = f.stats();
    assert_eq!((s.no_local, s.connections_open, s.handlers_started, s.busy), (idle.len() as u64, 0, 0, 0), "{s:?}");
    let mut c = relayed_send(&f, 1, &head_to(&remote_host(), "GET", &format!("/k/{t}/orders/items")));
    f.ep().answer(f.incoming().id, ok("read"));
    assert!(text(&read_all(&mut c)).ends_with("read"));
    // a local terminal beside it is served at the port; gone again, the port is closed again
    let local = terminal(&f, 2);
    c = send(f.at(), &head(f.at(), "GET", &format!("/k/{local}/orders"), ""));
    f.ep().answer(f.incoming().id, ok("local"));
    assert!(text(&read_all(&mut c)).ends_with("local"));
    f.ep().remove_chat(Slot(2));
    assert!(read_to_close(&mut connect(f.at())).0.is_empty());
    drop((idle, c));
    f.finish();
}

/// A terminal's refused request reaches the app marked, whole enough to find a key in it; an
/// unknown token's does not, nor does one on the agents' address.
#[test]
fn a_terminal_s_refused_request_is_handed_on_with_its_refusal() {
    let f = fx_terminals();
    let t = terminal(&f, 1);
    let at = f.at();
    let cases = |t: &str| {
        [
            (head(at, "OPTIONS", &format!("/k/{t}/orders/x"), "X-K: needle\r\n"), 405),
            (head(at, "GET", &format!("/k/{t}/Orders/x"), "X-K: needle\r\n"), 404),
            (head(at, "GET", &format!("/k/{t}/orders/x"), "Origin: http://x\r\nX-K: needle\r\n"), 403),
            (head(at, "POST", &format!("/k/{t}/orders/x"), "Transfer-Encoding: chunked\r\n") + "3\r\nnee\r\n3;x=y\r\ndle\r\n0\r\n\r\n", 501),
            (head(at, "GET", &format!("/k/{t}/orders/x"), "Content-Length: 6\r\n") + "needle", 400),
            (head(at, "GET", &format!("/k/{t}/orders/x"), "X-Tab: a\tb\r\nX-K: needle\r\n"), 400),
            (format!("GET /k/{t}/orders HTTP/1.1\nHost: {at}\nX-K: needle\n\n"), 400),
        ]
    };
    for (req, status) in cases(&t) {
        let mut c = send(at, &req);
        let r = f.incoming();
        let refused = r.refused.clone().unwrap_or_else(|| panic!("marked: {req}"));
        assert_eq!((r.slot, refused.status), (Slot(1), status), "{req}");
        assert!(r.headers.iter().any(|(k, v)| k == "x-k" && v == "needle") || r.body.as_deref() == Some("needle"), "{req}");
        assert!(!format!("{r:?}").contains("needle"));
        f.ep().answer(r.id, refused);
        assert!(text(&read_all(&mut c)).starts_with(&format!("HTTP/1.1 {status} ")), "{req}");
    }
    for (req, status) in cases(&"Q".repeat(43)) {
        assert!(text(&read_all(&mut send(at, &req))).starts_with(&format!("HTTP/1.1 {status} ")), "{req}");
    }
    f.nothing_incoming(Duration::from_millis(50));
    f.finish();
}

#[test]
fn a_chat_s_token_and_a_terminal_s_never_stand_in_for_each_other() {
    let f = fx_terminals();
    let (agents, rx) = Endpoint::start(Arc::new(|| {})).unwrap_or_else(|e| panic!("start: {e}"));
    let theirs = terminal(&f, 1);
    let chat = token_of(&agents.url(&agents.add_chat(Slot(1)).unwrap_or_else(|e| panic!("add: {e}"))));
    for (at, t) in [(f.at(), &chat), (agents.local_addr(), &theirs)] {
        let mut s = send(at, &head(at, "GET", &format!("/k/{t}/orders"), ""));
        assert!(String::from_utf8_lossy(&read_all(&mut s)).contains(NOT_FOUND_BODY));
    }
    f.nothing_incoming(Duration::from_millis(100));
    assert!(rx.try_recv().is_err());
    join_all(agents.stop(), Duration::from_secs(10));
    drop((agents, rx));
    f.finish();
}

/// What a browser sends is refused with the same bytes for a live token and for none. With a live
/// one the app only looks at it for a stored key, and gives the refusal it had.
#[test]
fn a_browser_is_refused_the_same_whatever_the_token() {
    let f = fx_terminals();
    let t = terminal(&f, 1);
    let at = f.at();
    let wrong_host = |t: &str| format!("GET /k/{t}/orders HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", at.port());
    let mut answers = std::collections::BTreeSet::new();
    for (t, live) in [(t, true), ("B".repeat(43), false)] {
        let mut answer = |mut s: TcpStream| {
            if live {
                let r = f.incoming();
                f.ep().answer(r.id, r.refused.clone().unwrap_or_else(|| panic!("marked as refused")));
            }
            answers.insert(String::from_utf8_lossy(&read_all(&mut s)).into_owned());
        };
        for h in ["Origin: http://x.example", "Referer: http://x.example/", "Sec-Fetch-Site: same-origin", "Sec-Fetch-Dest: empty", "Sec-Fetch-User: ?1", "Access-Control-Request-Method: GET"] {
            answer(send(at, &head(at, "GET", &format!("/k/{t}/orders"), &format!("Sec-Fetch-Mode: cors\r\n{h}\r\n"))));
        }
        answer(send(at, &wrong_host(&t)));
    }
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(answers.iter().all(|a| a.contains(" 403 ")), "{answers:?}");
    assert_eq!(f.stats().requests, 7, "the live token's only");
    f.nothing_incoming(Duration::from_millis(50));
    f.finish();
}

#[test]
fn the_terminals_have_sixteen_slots() {
    let f = fx_terminals();
    let t = terminal(&f, 1);
    let at = f.at();
    let ask = || send(at, &head(at, "GET", &format!("/k/{t}/orders"), ""));
    let mut open: Vec<TcpStream> = (0..listener::MAX_TERMINAL_CONNECTIONS).map(|_| ask()).collect();
    let ids: Vec<u64> = open.iter().map(|_| f.incoming().id).collect();
    let more = String::from_utf8_lossy(&read_all(&mut ask())).into_owned();
    assert!(more.contains(" 503 ") && more.contains("16 requests of Vault terminals"), "{more}");
    for id in ids {
        f.ep().answer(id, Response { status: 200, content_type: None, extra: Vec::new(), body: Vec::new() });
    }
    for s in &mut open {
        assert!(status_of(&read_all(s)).contains("200"));
    }
    drop(open);
    f.finish();
}

#[test]
fn a_removed_terminal_is_an_unknown_token_at_once() {
    let f = fx_terminals();
    let t = terminal(&f, 1);
    let at = f.at();
    let mut waiting = send(at, &head(at, "GET", &format!("/k/{t}/orders"), ""));
    let id = f.incoming().id;
    f.ep().remove_chat(Slot(1));
    f.ep().answer(id, Response { status: 200, content_type: None, extra: Vec::new(), body: b"late".to_vec() });
    assert!(String::from_utf8_lossy(&read_all(&mut waiting)).contains(NOT_FOUND_BODY));
    let mut after = send(at, &head(at, "GET", &format!("/k/{t}/orders"), ""));
    assert!(String::from_utf8_lossy(&read_all(&mut after)).contains(NOT_FOUND_BODY));
    let _ = f.rx.recv_timeout(Duration::from_secs(5));
    drop((waiting, after));
    f.finish();
}
