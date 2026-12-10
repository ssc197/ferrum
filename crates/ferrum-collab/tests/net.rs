//! the secure transport, over loopback TCP.
//!
//! Handshake and a `Link` echo over it (and a remote `Connection` over it); wrong secret,
//! wrong session id, a flipped bit in a record, truncated and oversized handshake
//! messages; 1 000 unauthenticated connections; admission accept / reject / guest cancel /
//! resume tokens (valid, reused, expired by a virtual clock, removed); full, version,
//! pending cap, repeated rejections; security codes equal, and different through a
//! man-in-the-middle that knows the link; fuzz of the admission codec and the record
//! reader; the secret never reaches the log. Throughput: 100 MiB through the secure link
//! (printed, bound loosely). The idle test is `tests/net_idle.rs` (it needs a process of
//! its own).
//!
//! Addresses: the whole of `127.0.0.0/8` is loopback on Linux and Windows, so tests that
//! need distinct peers bind their client sockets to `127.0.0.x`.

use ferrum_collab::keys::{Secret, SessionId};
use ferrum_collab::net::admit::{self, JoinReply, JoinRequest, RejectReason};
use ferrum_collab::net::dialer::{Join, JoinConfig, JoinError, JoinEvent, Joined};
use ferrum_collab::net::limits::{Limits, ManualClock};
use ferrum_collab::net::listener::{Admitted, Decision, HostConfig, HostEvent, JoinTicket, Listener};
use ferrum_collab::net::noise;
use ferrum_collab::net::record::{self, SecureReader, SecureWriter};
use ferrum_remote_proto::arb::Gen;
use ferrum_remote_proto::frame::CONTROL;
use ferrum_remote_proto::msg::{self as m, Msg};
use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::{Handler, Link, LinkOptions};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------
// Log capture (one logger per process): every test's log lines, checked for the secret.

struct Capture(Mutex<String>);
impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        use std::fmt::Write as _;
        let _ = writeln!(self.0.lock().unwrap(), "{} {}: {}", r.level(), r.target(), r.args());
    }
    fn flush(&self) {}
}
fn capture() -> &'static Capture {
    static C: OnceLock<&'static Capture> = OnceLock::new();
    C.get_or_init(|| {
        let c: &'static Capture = Box::leak(Box::new(Capture(Mutex::new(String::new()))));
        let _ = log::set_logger(c);
        log::set_max_level(log::LevelFilter::Trace);
        c
    })
}

// ---------------------------------------------------------------------------------------
// Helpers.

fn lo(n: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(127, 0, 0, n))
}

struct Host {
    l: Listener,
    clock: Arc<ManualClock>,
    session: SessionId,
    secret: Secret,
}

fn host_with(limits: Limits) -> Host {
    capture();
    let session = SessionId::generate();
    let secret = Secret::generate();
    let clock = Arc::new(ManualClock::default());
    let cfg = HostConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        session,
        secret: secret.clone(),
        host_name: "Hostess".into(),
        limits,
        clock: clock.clone(),
    };
    let l = Listener::start(cfg, Arc::new(|| {})).expect("listen");
    Host { l, clock, session, secret }
}

fn host() -> Host {
    host_with(Limits::default())
}

fn request(name: &str) -> JoinRequest {
    JoinRequest { proto: PROTOCOL_VERSION, min_compat: MIN_COMPATIBLE, version: "test".into(), name: name.into(), resume: None }
}

fn join_cfg(h: &Host, name: &str, from: IpAddr) -> JoinConfig {
    JoinConfig {
        addrs: vec![h.l.local_addr()],
        session: h.session,
        secret: h.secret.clone(),
        request: request(name),
        connect_timeout: Duration::from_secs(5),
        bind: Some(from),
    }
}

fn wait<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
    let t = Instant::now();
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(t.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Host events are taken in arrival order; `next_host` returns the first one `f` accepts and
/// keeps the others for later calls.
struct HostQ {
    pending: Vec<HostEvent>,
}
impl HostQ {
    fn new() -> HostQ {
        HostQ { pending: Vec::new() }
    }
    fn next<T>(&mut self, h: &Host, what: &str, mut f: impl FnMut(&HostEvent) -> bool, take: impl Fn(HostEvent) -> T) -> T {
        wait(what, Duration::from_secs(10), || {
            self.pending.extend(h.l.poll());
            let i = self.pending.iter().position(&mut f)?;
            Some(take(self.pending.remove(i)))
        })
    }
    fn request(&mut self, h: &Host) -> JoinTicket {
        self.next(h, "a join request", |e| matches!(e, HostEvent::JoinRequested(_)), |e| match e {
            HostEvent::JoinRequested(t) => t,
            _ => unreachable!(),
        })
    }
    fn admitted(&mut self, h: &Host) -> Admitted {
        self.next(h, "an admission", |e| matches!(e, HostEvent::Admitted(_)), |e| match e {
            HostEvent::Admitted(a) => *a,
            _ => unreachable!(),
        })
    }
    fn withdrawn(&mut self, h: &Host) -> u64 {
        self.next(h, "a withdrawal", |e| matches!(e, HostEvent::JoinWithdrawn { .. }), |e| match e {
            HostEvent::JoinWithdrawn { ticket } => ticket,
            _ => unreachable!(),
        })
    }
    fn none_requested(&mut self, h: &Host) -> bool {
        self.pending.extend(h.l.poll());
        !self.pending.iter().any(|e| matches!(e, HostEvent::JoinRequested(_)))
    }
}

/// Every event of `j` until it finishes: (security code if seen, outcome).
fn finish(j: &Join) -> (Option<u32>, Result<Joined, JoinError>) {
    let mut code = None;
    let out = wait("the join to finish", Duration::from_secs(15), || {
        for e in j.poll() {
            match e {
                JoinEvent::Connected { security_code, .. } => code = Some(security_code),
                JoinEvent::Accepted(g) => return Some(Ok(*g)),
                JoinEvent::Failed(e) => return Some(Err(e)),
            }
        }
        None
    });
    (code, out)
}

fn connected_code(j: &Join) -> u32 {
    wait("the guest's security code", Duration::from_secs(10), || {
        j.poll().into_iter().next().map(|e| match e {
            JoinEvent::Connected { security_code, .. } => security_code,
            JoinEvent::Failed(e) => panic!("join failed: {e}"),
            JoinEvent::Accepted(_) => panic!("accepted before the code was reported"),
        })
    })
}

fn connect_from(from: IpAddr, to: SocketAddr) -> std::io::Result<TcpStream> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)?;
    s.bind(&SocketAddr::new(from, 0).into())?;
    s.connect_timeout(&to.into(), Duration::from_secs(5))?;
    Ok(s.into())
}

/// Read until EOF or error; the bytes read. A host that "answers nothing" gives `[]`.
fn read_to_close(s: &mut TcpStream) -> Vec<u8> {
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut v = Vec::new();
    let mut b = [0u8; 256];
    loop {
        match s.read(&mut b) {
            Ok(0) | Err(_) => return v,
            Ok(n) => v.extend_from_slice(&b[..n]),
        }
    }
}

/// Echoes every message back on its channel (Ping becomes Pong); records the close reason.
struct Echo {
    closed: Mutex<Option<String>>,
    got: AtomicU64,
}
impl Echo {
    fn new() -> Arc<Echo> {
        Arc::new(Echo { closed: Mutex::new(None), got: AtomicU64::new(0) })
    }
    fn reason(&self) -> Option<String> {
        self.closed.lock().unwrap().clone()
    }
}
impl Handler for Echo {
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
        link.consumed(chan, size);
        self.got.fetch_add(size as u64, Ordering::SeqCst);
        match msg {
            Msg::Ping(p) => {
                link.send(chan, &Msg::Pong(m::Pong { id: p.id, payload: p.payload }));
            }
            Msg::Hello(_) => {
                link.send(
                    CONTROL,
                    &Msg::Welcome(m::Welcome {
                        proto: PROTOCOL_VERSION,
                        min_compat: MIN_COMPATIBLE,
                        build_id: "collab-host".into(),
                        version: "0".into(),
                        caps: vec!["collab".into()],
                        pid: 0,
                        arch: String::new(),
                        os: String::new(),
                    }),
                );
            }
            _ => {}
        }
    }
    fn closed(&self, reason: &str) {
        *self.closed.lock().unwrap() = Some(reason.to_string());
    }
}

/// Collects Pongs.
struct Pongs {
    got: Mutex<Vec<u64>>,
    closed: Mutex<Option<String>>,
}
impl Handler for Pongs {
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
        link.consumed(chan, size);
        if let Msg::Pong(p) = msg {
            self.got.lock().unwrap().push(p.id);
        }
    }
    fn closed(&self, reason: &str) {
        *self.closed.lock().unwrap() = Some(reason.to_string());
    }
}

/// A guest admitted by `h` (accepting its request), with both sides' secure halves.
fn admit_one(h: &Host, q: &mut HostQ, name: &str) -> (Admitted, Joined) {
    let j = Join::start(join_cfg(h, name, lo(1)), Arc::new(|| {}));
    let t = q.request(h);
    assert_eq!(t.name, name);
    h.l.decide(t.id, Decision::Accept);
    let a = q.admitted(h);
    let (_, g) = finish(&j);
    (a, g.expect("joined"))
}

// ---------------------------------------------------------------------------------------
// Handshake, link, connection.

#[test]
fn handshake_admission_and_link_echo() {
    let h = host();
    let mut q = HostQ::new();
    let t0 = Instant::now();
    let j = Join::start(join_cfg(&h, "Guest One", lo(1)), Arc::new(|| {}));
    let guest_code = connected_code(&j);
    let handshake = t0.elapsed();
    let t = q.request(&h);
    assert_eq!(t.name, "Guest One");
    assert_eq!(t.version, "test");
    assert_eq!(t.peer.ip(), lo(1));
    assert_eq!(t.security_code, guest_code, "both sides show the same security code");
    assert!(t.security_code < 1_000_000);
    assert_eq!(noise::format_security_code(493_201), "493 201");
    assert_eq!(noise::format_security_code(7), "000 007");
    h.l.decide(t.id, Decision::Accept);
    let a = q.admitted(&h);
    let (_, g) = finish(&j);
    let g = g.expect("joined");
    eprintln!("handshake (connect to security code) {handshake:?}; admitted after {:?}", t0.elapsed());
    assert_eq!(a.participant, g.participant);
    assert!(a.participant >= 1);
    assert_eq!(g.host_name, "Hostess");
    assert!(!a.resumed);
    assert_eq!(a.ticket, Some(t.id));

    let echo = Echo::new();
    let hl = Link::start(a.reader, a.writer, echo.clone(), h.l.limits().link_options()).unwrap();
    let pongs = Arc::new(Pongs { got: Mutex::new(Vec::new()), closed: Mutex::new(None) });
    let gl = Link::start(g.reader, g.writer, pongs.clone(), LinkOptions::default()).unwrap();
    for i in 0..100u64 {
        let payload = vec![(i % 251) as u8; (i as usize * 997) % 70_000];
        assert!(gl.send(3, &Msg::Ping(m::Ping { id: i, payload: ferrum_remote_proto::wire::Bytes(payload) })));
    }
    wait("100 pongs", Duration::from_secs(10), || (pongs.got.lock().unwrap().len() == 100).then_some(()));
    assert_eq!(*pongs.got.lock().unwrap(), (0..100).collect::<Vec<_>>());
    // Ending the guest's link ends the host's (the socket is shut down).
    gl.close("guest leaves");
    wait("the host's link to close", Duration::from_secs(10), || echo.reason());
    assert!(hl.is_closed());
    h.l.participant_left(a.participant, false);
}

#[test]
fn guest_connection_over_the_secure_stream() {
    let h = host();
    let mut q = HostQ::new();
    let (a, g) = admit_one(&h, &mut q, "Remote");
    let echo = Echo::new();
    let _hl = Link::start(a.reader, a.writer, echo.clone(), h.l.limits().link_options()).unwrap();
    let conn = ferrum_remote::Connection::over_stream(g.reader, g.writer, Arc::new(|| {}), "Collaboration: Hostess").unwrap();
    wait("Welcome", Duration::from_secs(10), || {
        conn.poll().into_iter().find(|e| matches!(e, ferrum_remote::ConnEvent::Connected(_)))
    });
    assert!(conn.server_has("collab"));
    let rtt = conn.ping_blocking(100, Duration::from_secs(5)).expect("pong");
    eprintln!("ping over the secure stream: {rtt:?}");
    drop(conn);
    wait("the host's link to close", Duration::from_secs(10), || echo.reason());
}

#[test]
fn wrong_secret_gets_no_answer() {
    let h = host();
    let mut q = HostQ::new();
    let mut cfg = join_cfg(&h, "Mallory", lo(1));
    cfg.secret = Secret::generate();
    let j = Join::start(cfg, Arc::new(|| {}));
    let (code, out) = finish(&j);
    assert!(code.is_none());
    let e = out.expect_err("refused");
    assert!(matches!(e, JoinError::LinkInvalid), "{e:?}");
    assert_eq!(e.to_string(), "This collaboration session link is no longer valid.");
    assert!(q.none_requested(&h));
    assert_eq!(h.l.stats().handshake_failures, 1);

    // On the wire: a valid preamble and a first message under another key get no byte back.
    let mut s = TcpStream::connect(h.l.local_addr()).unwrap();
    let other = Secret::generate();
    let pre = noise::preamble(&h.session);
    let mut hs = noise::initiator(&h.session, &other).unwrap();
    let mut msg1 = [0u8; 128];
    let n = hs.write_message(&[], &mut msg1).unwrap();
    s.write_all(&pre).unwrap();
    s.write_all(&(n as u16).to_le_bytes()).unwrap();
    s.write_all(&msg1[..n]).unwrap();
    assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
}

#[test]
fn wrong_session_id_gets_no_answer() {
    let h = host();
    let mut q = HostQ::new();
    let mut cfg = join_cfg(&h, "Lost", lo(1));
    cfg.session = SessionId::generate();
    let j = Join::start(cfg, Arc::new(|| {}));
    let (_, out) = finish(&j);
    assert!(matches!(out, Err(JoinError::LinkInvalid)), "{:?}", out.err());
    assert!(q.none_requested(&h));

    // Raw: another session id in the preamble, then a perfectly good first message for it.
    let mut s = TcpStream::connect(h.l.local_addr()).unwrap();
    let sid = SessionId::generate();
    let mut hs = noise::initiator(&sid, &h.secret).unwrap();
    let mut msg1 = [0u8; 128];
    let n = hs.write_message(&[], &mut msg1).unwrap();
    // (Windows: the host may have closed already, and the writes fail.)
    let _ = s.write_all(&noise::preamble(&sid));
    let _ = s.write_all(&(n as u16).to_le_bytes());
    let _ = s.write_all(&msg1[..n]);
    assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
    // A preamble of another protocol or wire version: the same silence.
    for bad in [b"FERRUMRP\x01\x00".to_vec(), [&b"FERRUMCB"[..], &[2, 0], &h.session.0[..]].concat()] {
        let mut s = TcpStream::connect(h.l.local_addr()).unwrap();
        let _ = s.write_all(&bad);
        assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
    }
}

#[test]
fn truncated_and_oversized_handshake_messages() {
    let h = host();
    let pre = noise::preamble(&h.session);
    let mut hs = noise::initiator(&h.session, &h.secret).unwrap();
    let mut msg1 = [0u8; 128];
    let n = hs.write_message(&[], &mut msg1).unwrap();
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        ("truncated preamble", pre[..10].to_vec(), true),
        ("oversized first message", [&pre[..], &200u16.to_le_bytes(), &[0u8; 200]].concat(), false),
        ("empty first message", [&pre[..], &0u16.to_le_bytes()].concat(), false),
        ("truncated first message", [&pre[..], &(n as u16).to_le_bytes(), &msg1[..n - 5]].concat(), true),
        ("first message with a byte too many", [&pre[..], &(n as u16 + 1).to_le_bytes(), &msg1[..n], &[0]].concat(), false),
    ];
    for (what, bytes, half_close) in cases {
        let mut s = TcpStream::connect(h.l.local_addr()).unwrap();
        s.write_all(&bytes).unwrap();
        if half_close {
            s.shutdown(Shutdown::Write).unwrap();
        }
        assert_eq!(read_to_close(&mut s), Vec::<u8>::new(), "{what}");
    }
    assert!(h.l.stats().handshake_failures >= 5);

    // The guest side: a host whose second message is oversized, truncated, or forged.
    for (what, reply) in [
        ("oversized", [&300u16.to_le_bytes()[..], &[0u8; 300]].concat()),
        ("truncated", [&48u16.to_le_bytes()[..], &[1u8; 20]].concat()),
        ("forged", [&48u16.to_le_bytes()[..], &[7u8; 48]].concat()),
    ] {
        let fake = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = fake.local_addr().unwrap();
        let th = std::thread::spawn(move || {
            let (mut s, _) = fake.accept().unwrap();
            let mut b = vec![0u8; pre.len() + 2 + n];
            s.read_exact(&mut b).unwrap();
            s.write_all(&reply).unwrap();
            let _ = s.shutdown(Shutdown::Write);
            let _ = read_to_close(&mut s);
        });
        let mut cfg = join_cfg(&h, "G", lo(1));
        cfg.addrs = vec![addr];
        let (code, out) = finish(&Join::start(cfg, Arc::new(|| {})));
        assert!(code.is_none(), "{what}");
        let e = out.expect_err("must fail");
        assert!(matches!(e, JoinError::Protocol(_) | JoinError::LinkInvalid), "{what}: {e:?}");
        th.join().unwrap();
    }
}

// ---------------------------------------------------------------------------------------
// Records.

/// A TCP forwarder between a guest and the host that flips one bit of the guest's stream
/// when told to.
struct Tamper {
    addr: SocketAddr,
    flip_at: Arc<AtomicU64>,
}
fn tamper_proxy(to: SocketAddr) -> Tamper {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let flip_at = Arc::new(AtomicU64::new(u64::MAX));
    let f = flip_at.clone();
    std::thread::spawn(move || {
        let (g, _) = l.accept().unwrap();
        let hs = TcpStream::connect(to).unwrap();
        let (g2, h2) = (g.try_clone().unwrap(), hs.try_clone().unwrap());
        std::thread::spawn(move || pump(h2, g2, None));
        pump(g, hs, Some(f));
    });
    Tamper { addr, flip_at }
}
fn pump(mut from: TcpStream, mut to: TcpStream, flip: Option<Arc<AtomicU64>>) {
    let mut seen = 0u64;
    let mut b = [0u8; 4096];
    loop {
        let n = match from.read(&mut b) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if let Some(f) = &flip {
            let at = f.load(Ordering::SeqCst);
            if at >= seen && at < seen + n as u64 {
                b[(at - seen) as usize] ^= 0x10;
            }
        }
        seen += n as u64;
        if to.write_all(&b[..n]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

#[test]
fn a_flipped_bit_in_a_record_closes_the_connection() {
    let h = host();
    let mut q = HostQ::new();
    let proxy = tamper_proxy(h.l.local_addr());
    let mut cfg = join_cfg(&h, "Flip", lo(1));
    cfg.addrs = vec![proxy.addr];
    cfg.bind = None;
    let j = Join::start(cfg, Arc::new(|| {}));
    let t = q.request(&h);
    h.l.decide(t.id, Decision::Accept);
    let a = q.admitted(&h);
    let g = finish(&j).1.expect("joined");
    let echo = Echo::new();
    let _hl = Link::start(a.reader, a.writer, echo.clone(), LinkOptions::default()).unwrap();
    let pongs = Arc::new(Pongs { got: Mutex::new(Vec::new()), closed: Mutex::new(None) });
    let gl = Link::start(g.reader, g.writer, pongs.clone(), LinkOptions::default()).unwrap();
    gl.send(1, &Msg::Ping(m::Ping { id: 1, payload: ferrum_remote_proto::wire::Bytes(vec![1; 10]) }));
    wait("a pong", Duration::from_secs(10), || (!pongs.got.lock().unwrap().is_empty()).then_some(()));
    // Flip a bit a little ahead of what the guest has sent so far: inside its next record.
    let sent = echo.got.load(Ordering::SeqCst);
    assert!(sent > 0);
    proxy.flip_at.store(2000, Ordering::SeqCst);
    gl.send(1, &Msg::Ping(m::Ping { id: 2, payload: ferrum_remote_proto::wire::Bytes(vec![2; 8000]) }));
    let reason = wait("the host to drop the connection", Duration::from_secs(10), || echo.reason());
    assert!(reason.contains("authenticate"), "{reason}");
    wait("the guest to see the end", Duration::from_secs(10), || pongs.closed.lock().unwrap().clone());
    assert_eq!(*pongs.got.lock().unwrap(), vec![1]);
}

/// A transport pair from a real handshake over a socket pair.
fn transports() -> (noise::Established, noise::Established) {
    let sid = SessionId::generate();
    let secret = Secret::generate();
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let s2 = secret.clone();
    let th = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        noise::respond(&mut s, &sid, &s2).unwrap()
    });
    let mut c = TcpStream::connect(addr).unwrap();
    let i = noise::initiate(&mut c, &sid, &secret).unwrap();
    let r = th.join().unwrap();
    assert_eq!(i.security_code, r.security_code);
    (i, r)
}

#[test]
fn records_round_trip_and_refuse_tampering() {
    let (i, r) = transports();
    let mut wire = Vec::new();
    {
        let mut w = SecureWriter::new(&mut wire, i.transport.clone(), None);
        let big: Vec<u8> = (0..100_000u32).map(|x| (x % 253) as u8).collect();
        w.write_all(b"hello").unwrap();
        w.flush().unwrap();
        w.write_all(&big).unwrap();
        w.flush().unwrap();
        w.flush().unwrap(); // nothing pending: no empty record
    }
    // 5 bytes in one record, 100 000 in ceil(100000 / 16384) = 7.
    let mut off = 0;
    let mut records = 0;
    while off < wire.len() {
        let len = u16::from_le_bytes([wire[off], wire[off + 1]]) as usize;
        assert!((16..=record::MAX_RECORD).contains(&len));
        off += 2 + len;
        records += 1;
    }
    assert_eq!(off, wire.len());
    assert_eq!(records, 8);
    let mut rd = SecureReader::new(&wire[..], r.transport.clone(), None);
    let mut out = Vec::new();
    rd.read_to_end(&mut out).unwrap();
    assert_eq!(out.len(), 100_005);
    assert_eq!(&out[..5], b"hello");

    // Every single-bit flip anywhere in the first two records is refused (never accepted,
    // never a panic), and the closer runs.
    let first_two = 2 + u16::from_le_bytes([wire[0], wire[1]]) as usize;
    let first_two = first_two + 2 + u16::from_le_bytes([wire[first_two], wire[first_two + 1]]) as usize;
    for bit in 0..first_two * 8 {
        let mut w2 = wire[..first_two].to_vec();
        w2[bit / 8] ^= 1 << (bit % 8);
        let closed = Arc::new(AtomicBool::new(false));
        let c2 = closed.clone();
        let mut rd = SecureReader::new(&w2[..], r.transport.clone(), Some(Arc::new(move || c2.store(true, Ordering::SeqCst))));
        let mut out = Vec::new();
        let res = rd.read_to_end(&mut out);
        assert!(res.is_err(), "bit {bit} accepted");
        if bit >= 16 {
            assert!(closed.load(Ordering::SeqCst), "bit {bit}: closer not called");
        }
        // Sticky: the reader stays failed.
        assert!(rd.read(&mut [0u8; 10]).is_err());
    }
    // Replay / reorder: the second record alone fails (its nonce is 1, the reader expects 0).
    let l0 = 2 + u16::from_le_bytes([wire[0], wire[1]]) as usize;
    let mut rd = SecureReader::new(&wire[l0..], r.transport.clone(), None);
    assert!(rd.read(&mut [0u8; 10]).is_err());
    // A record of the other direction (the reader's own key) fails.
    let mut back = Vec::new();
    {
        let mut w = SecureWriter::new(&mut back, r.transport.clone(), None);
        w.write_all(b"x").unwrap();
        w.flush().unwrap();
    }
    assert!(SecureReader::new(&back[..], r.transport.clone(), None).read(&mut [0u8; 4]).is_err());
    // Oversized length field.
    let mut bad = (record::MAX_RECORD as u16 + 1).to_le_bytes().to_vec();
    bad.extend(vec![0u8; record::MAX_RECORD + 1]);
    assert!(SecureReader::new(&bad[..], r.transport.clone(), None).read(&mut [0u8; 4]).is_err());
}

#[test]
fn fuzz_record_reader() {
    let (i, r) = transports();
    let iters: usize = std::env::var("FERRUM_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let mut g = Gen::new(0xC011AB);
    let mut valid = Vec::new();
    {
        let mut w = SecureWriter::new(&mut valid, i.transport.clone(), None);
        for k in 0..20 {
            w.write_all(&vec![k as u8; k * 1500]).unwrap();
            w.flush().unwrap();
        }
    }
    for it in 0..iters {
        let bytes: Vec<u8> = if it % 2 == 0 {
            let n = g.below(40_000);
            (0..n).map(|_| g.next_u64() as u8).collect()
        } else {
            let mut v = valid.clone();
            for _ in 0..1 + g.below(4) {
                match g.below(3) {
                    0 => {
                        let k = g.below(v.len());
                        v[k] ^= 1 << g.below(8);
                    }
                    1 => v.truncate(g.below(v.len() + 1)),
                    _ => {
                        let k = g.below(v.len());
                        v.insert(k, g.next_u64() as u8);
                    }
                }
            }
            v
        };
        let mut rd = SecureReader::new(&bytes[..], r.transport.clone(), None);
        let mut sink = [0u8; 4096];
        let mut total = 0usize;
        while let Ok(n) = rd.read(&mut sink) {
            if n == 0 {
                break;
            }
            total += n;
            assert!(total <= bytes.len(), "more plaintext than input");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Admission.

#[test]
fn admission_reject_and_guest_cancel() {
    let h = host();
    let mut q = HostQ::new();
    // Reject.
    let j = Join::start(join_cfg(&h, "No", lo(1)), Arc::new(|| {}));
    let t = q.request(&h);
    h.l.decide(t.id, Decision::Reject);
    let e = finish(&j).1.expect_err("rejected");
    assert!(matches!(e, JoinError::Rejected(RejectReason::ByHost)), "{e:?}");
    assert_eq!(e.to_string(), "The host did not accept your request to join.");
    // Guest cancel: the host's request is withdrawn.
    let j = Join::start(join_cfg(&h, "Shy", lo(1)), Arc::new(|| {}));
    let t = q.request(&h);
    j.cancel();
    let e = finish(&j).1.expect_err("cancelled");
    assert!(matches!(e, JoinError::Cancelled), "{e:?}");
    assert_eq!(q.withdrawn(&h), t.id);
    // A decision on a withdrawn ticket is ignored.
    h.l.decide(t.id, Decision::Accept);
    std::thread::sleep(Duration::from_millis(50));
    q.pending.extend(h.l.poll());
    assert!(!q.pending.iter().any(|e| matches!(e, HostEvent::Admitted(_))));
    wait("no connection left unadmitted", Duration::from_secs(10), || (h.l.stats().unadmitted == 0).then_some(()));
}

#[test]
fn resume_tokens_valid_reused_expired_removed() {
    let h = host();
    let mut q = HostQ::new();
    let (a, g) = admit_one(&h, &mut q, "Roamer");
    let id = a.participant;
    let tok1 = g.resume;
    drop((a, g));
    // Still connected: a token of a participant that has not left is not honoured.
    h.l.participant_left(id, false);
    h.clock.advance(Duration::from_secs(9 * 60));

    // Valid: no request shown, same participant, a new token.
    let mut cfg = join_cfg(&h, "Roamer", lo(1));
    cfg.request.resume = Some(tok1);
    let (_, out) = finish(&Join::start(cfg.clone(), Arc::new(|| {})));
    let g2 = out.expect("resumed");
    let a2 = q.admitted(&h);
    assert!(a2.resumed);
    assert_eq!(a2.ticket, None);
    assert_eq!(a2.participant, id);
    assert_eq!(g2.participant, id);
    assert_ne!(g2.resume, tok1);
    assert!(q.none_requested(&h));
    drop((a2, g2));
    h.l.participant_left(id, false);

    // Reused: the first token was single use; the request is shown like any other.
    let j = Join::start(cfg.clone(), Arc::new(|| {}));
    let t = q.request(&h);
    h.l.decide(t.id, Decision::Reject);
    assert!(matches!(finish(&j).1, Err(JoinError::Rejected(RejectReason::ByHost))));

    // Expired: a fresh participant leaves, 10 minutes pass.
    let (a, g) = admit_one(&h, &mut q, "Late");
    let (id3, tok3) = (a.participant, g.resume);
    assert!(id3 > id, "participant ids are never reused");
    drop((a, g));
    h.l.participant_left(id3, false);
    h.clock.advance(Duration::from_secs(10 * 60 + 1));
    let mut cfg = join_cfg(&h, "Late", lo(1));
    cfg.request.resume = Some(tok3);
    let j = Join::start(cfg, Arc::new(|| {}));
    let t = q.request(&h);
    h.l.decide(t.id, Decision::Accept);
    let a = q.admitted(&h);
    assert!(!a.resumed);
    assert_ne!(a.participant, id3);
    let g = finish(&j).1.expect("joined");
    let (id4, tok4) = (a.participant, g.resume);
    drop((a, g));

    // Removed by the host: the token is answered `removed`, with no request shown.
    h.l.participant_left(id4, true);
    let mut cfg = join_cfg(&h, "Late", lo(1));
    cfg.request.resume = Some(tok4);
    let e = finish(&Join::start(cfg, Arc::new(|| {}))).1.expect_err("refused");
    assert!(matches!(e, JoinError::Rejected(RejectReason::Removed)), "{e:?}");
    assert!(q.none_requested(&h));
}

#[test]
fn full_session_version_and_pending_cap() {
    let h = host_with(Limits { max_participants: 2, ..Limits::default() });
    let mut q = HostQ::new();
    let (a, g) = admit_one(&h, &mut q, "Only");
    // Host + 1 guest = 2: the next is told the session is full, without asking the host.
    let e = finish(&Join::start(join_cfg(&h, "Extra", lo(1)), Arc::new(|| {}))).1.expect_err("full");
    assert!(matches!(e, JoinError::Rejected(RejectReason::Full)), "{e:?}");
    assert_eq!(e.to_string(), "This collaboration session is full (8 participants).");
    assert!(q.none_requested(&h));
    drop((a, g));

    // Version: a guest whose protocol the host cannot speak.
    let h = host();
    let mut cfg = join_cfg(&h, "Old", lo(1));
    cfg.request.proto = 0;
    cfg.request.min_compat = 0;
    let e = finish(&Join::start(cfg, Arc::new(|| {}))).1.expect_err("version");
    assert!(matches!(e, JoinError::Rejected(RejectReason::Version)), "{e:?}");

    // At most 4 requests shown at a time; the 5th and 6th wait and appear as slots free.
    let mut q = HostQ::new();
    let joins: Vec<Join> = (0..6).map(|k| Join::start(join_cfg(&h, &format!("G{k}"), lo(10 + k)), Arc::new(|| {}))).collect();
    let mut shown: Vec<JoinTicket> = (0..4).map(|_| q.request(&h)).collect();
    std::thread::sleep(Duration::from_millis(300));
    assert!(q.none_requested(&h), "a fifth request was shown");
    assert_eq!(h.l.stats().unadmitted, 6);
    h.l.decide(shown.remove(0).id, Decision::Reject);
    shown.push(q.request(&h));
    h.l.decide(shown.remove(0).id, Decision::Reject);
    shown.push(q.request(&h));
    for t in shown {
        h.l.decide(t.id, Decision::Reject);
    }
    for j in &joins {
        assert!(matches!(finish(j).1, Err(JoinError::Rejected(RejectReason::ByHost))));
    }
}

#[test]
fn three_rejections_silence_an_address() {
    let h = host();
    let mut q = HostQ::new();
    for _ in 0..3 {
        let j = Join::start(join_cfg(&h, "Pest", lo(7)), Arc::new(|| {}));
        let t = q.request(&h);
        h.l.decide(t.id, Decision::Reject);
        assert!(matches!(finish(&j).1, Err(JoinError::Rejected(RejectReason::ByHost))));
    }
    let e = finish(&Join::start(join_cfg(&h, "Pest", lo(7)), Arc::new(|| {}))).1.expect_err("dropped");
    assert!(!matches!(e, JoinError::Rejected(_)), "{e:?}");
    std::thread::sleep(Duration::from_millis(100));
    assert!(q.none_requested(&h));
    // Another address is still heard.
    let j = Join::start(join_cfg(&h, "Friend", lo(8)), Arc::new(|| {}));
    let t = q.request(&h);
    h.l.decide(t.id, Decision::Reject);
    let _ = finish(&j);
}

#[test]
fn stopping_ends_pending_requests() {
    let h = host();
    let mut q = HostQ::new();
    let j = Join::start(join_cfg(&h, "Waiting", lo(1)), Arc::new(|| {}));
    q.request(&h);
    h.l.stop();
    let e = finish(&j).1.expect_err("ended");
    assert!(matches!(e, JoinError::Rejected(RejectReason::SessionEnded)), "{e:?}");
    // Nothing listens any more.
    assert!(TcpStream::connect_timeout(&h.l.local_addr(), Duration::from_secs(2)).is_err());
}

// ---------------------------------------------------------------------------------------
// Pre-authentication bounds.

#[test]
fn a_thousand_unauthenticated_connections() {
    let h = host_with(Limits { handshake_timeout: Duration::from_millis(500), ..Limits::default() });
    let target = h.l.local_addr();
    let t0 = Instant::now();
    // 1 000 connections from 25 addresses, 40 each: garbage, silence, half a preamble.
    std::thread::scope(|sc| {
        for a in 0..25u8 {
            sc.spawn(move || {
                for k in 0..40 {
                    let Ok(mut s) = connect_from(lo(100 + a), target) else { continue };
                    match k % 3 {
                        0 => {
                            let _ = s.write_all(&[0x41; 64]);
                        }
                        1 => {}
                        _ => {
                            let _ = s.write_all(b"FERRUMCB\x01");
                        }
                    }
                    if k % 5 == 0 {
                        // Some hold their slot until the host's handshake timeout.
                        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = s.read(&mut [0u8; 1]);
                    }
                }
            });
        }
    });
    let st = h.l.stats();
    eprintln!("1000 unauthenticated connections in {:?}: {st:?}", t0.elapsed());
    assert!(st.max_unadmitted_seen <= 8, "{st:?}");
    assert!(st.max_unadmitted_per_addr_seen <= 2, "{st:?}");
    assert!(st.refused_at_accept > 0, "{st:?}");
    assert_eq!(st.admitted, 0);
    // Every address failed 5 times within the (virtual) minute: all are refused now.
    let mut s = connect_from(lo(100), target).unwrap();
    s.write_all(&noise::preamble(&h.session)).unwrap();
    assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
    wait("the slots to drain", Duration::from_secs(10), || (h.l.stats().unadmitted == 0).then_some(()));
    // An honest guest from another address joins.
    let mut q = HostQ::new();
    let j = Join::start(join_cfg(&h, "Honest", lo(1)), Arc::new(|| {}));
    let t = q.request(&h);
    h.l.decide(t.id, Decision::Accept);
    assert!(finish(&j).1.is_ok());
    // After the minute, the noisy addresses may try again.
    h.clock.advance(Duration::from_secs(61));
    let before = h.l.stats().refused_at_accept;
    let mut s = connect_from(lo(100), target).unwrap();
    s.write_all(&[0u8; 30]).unwrap();
    assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
    assert_eq!(h.l.stats().refused_at_accept, before);
}

#[test]
fn handshake_timeout_closes_a_silent_peer() {
    let h = host_with(Limits { handshake_timeout: Duration::from_millis(300), ..Limits::default() });
    let mut s = TcpStream::connect(h.l.local_addr()).unwrap();
    let t = Instant::now();
    assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
    let took = t.elapsed();
    assert!(took >= Duration::from_millis(250) && took < Duration::from_secs(5), "{took:?}");
    assert_eq!(h.l.stats().handshake_failures, 1);
    assert_eq!(Limits::default().handshake_timeout, Duration::from_secs(5));
}

/// The handshake time is one deadline, not a timeout per read: a peer that
/// sends its preamble a byte at a time (each byte well inside the timeout) is closed when
/// the deadline passes, and that counts as a failure.
#[test]
fn a_trickling_peer_is_closed_at_the_handshake_deadline() {
    let h = host_with(Limits { handshake_timeout: Duration::from_millis(400), ..Limits::default() });
    let mut s = TcpStream::connect(h.l.local_addr()).unwrap();
    let mut w = s.try_clone().unwrap();
    let pre = noise::preamble(&h.session);
    let trickle = std::thread::spawn(move || {
        for b in pre {
            if w.write_all(&[b]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
    let t = Instant::now();
    assert_eq!(read_to_close(&mut s), Vec::<u8>::new());
    let took = t.elapsed();
    let _ = trickle.join();
    assert!(took < Duration::from_millis(1500), "held for {took:?} (the preamble alone takes 3.9 s)");
    assert_eq!(h.l.stats().handshake_failures, 1);
}

// ---------------------------------------------------------------------------------------
// Security codes and a man in the middle.

#[test]
fn a_man_in_the_middle_with_the_link_shows_different_codes() {
    let h = host();
    let mut q = HostQ::new();
    let mitm = TcpListener::bind("127.0.0.1:0").unwrap();
    let mitm_addr = mitm.local_addr().unwrap();
    let (sid, secret, target) = (h.session, h.secret.clone(), h.l.local_addr());
    let mitm_codes = Arc::new(Mutex::new(None));
    let mc = mitm_codes.clone();
    std::thread::spawn(move || {
        let (mut g, _) = mitm.accept().unwrap();
        let to_guest = noise::respond(&mut g, &sid, &secret).unwrap();
        let mut hs = TcpStream::connect(target).unwrap();
        let to_host = noise::initiate(&mut hs, &sid, &secret).unwrap();
        *mc.lock().unwrap() = Some((to_guest.security_code, to_host.security_code));
        let (gr, gw) = (
            SecureReader::new(g.try_clone().unwrap(), to_guest.transport.clone(), None),
            SecureWriter::new(g, to_guest.transport, None),
        );
        let (hr, hw) = (SecureReader::new(hs.try_clone().unwrap(), to_host.transport.clone(), None), SecureWriter::new(hs, to_host.transport, None));
        std::thread::spawn(move || relay(hr, gw));
        relay(gr, hw);
    });
    let mut cfg = join_cfg(&h, "Victim", lo(1));
    cfg.addrs = vec![mitm_addr];
    cfg.bind = None;
    let j = Join::start(cfg, Arc::new(|| {}));
    let guest_code = connected_code(&j);
    let t = q.request(&h);
    let (mg, mh) = mitm_codes.lock().unwrap().unwrap();
    assert_eq!(guest_code, mg);
    assert_eq!(t.security_code, mh);
    assert_ne!(guest_code, t.security_code, "the codes must differ through a man in the middle");
    // (Approving without comparing codes lets the relay through: the accepted risk of 9.4.)
    h.l.decide(t.id, Decision::Accept);
    assert!(finish(&j).1.is_ok());
}

fn relay<R: Read, W: Write>(mut r: R, mut w: W) {
    let mut b = [0u8; 16 * 1024];
    while let Ok(n) = r.read(&mut b) {
        if n == 0 || w.write_all(&b[..n]).and_then(|_| w.flush()).is_err() {
            break;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Admission codec.

#[test]
fn admission_codec_round_trip_and_bounds() {
    let r = JoinRequest { proto: 13, min_compat: 1, version: "0.1.0".into(), name: "Zoë ✓".into(), resume: Some([9; 32]) };
    assert_eq!(JoinRequest::decode(&r.encode()).unwrap(), r);
    let r2 = JoinRequest { resume: None, ..r.clone() };
    assert_eq!(JoinRequest::decode(&r2.encode()).unwrap(), r2);
    for rep in [
        JoinReply::Accepted { participant: 3, resume: [7; 32], host_name: "H".into() },
        JoinReply::Rejected { reason: RejectReason::Full },
        JoinReply::Rejected { reason: RejectReason::Other(77) },
    ] {
        assert_eq!(JoinReply::decode(&rep.encode()).unwrap(), rep);
    }
    // Trailing fields of a newer peer are ignored.
    let mut longer = r.encode();
    longer.extend_from_slice(&[1, 2, 3]);
    assert_eq!(JoinRequest::decode(&longer).unwrap(), r);
    // Bounds: a name that makes the message exceed 1 KiB cannot be encoded or decoded.
    let huge = JoinRequest { name: "x".repeat(2000), ..r.clone() };
    let mut out = Vec::new();
    assert!(admit::write_message(&mut out, &huge.encode()).is_err());
    let mut framed = (1500u16).to_le_bytes().to_vec();
    framed.extend(vec![0u8; 1500]);
    assert!(admit::read_message(&mut &framed[..]).is_err());
    // Invalid UTF-8, a bad option tag, truncation.
    let mut bad = r.encode();
    let name_at = bad.len() - 33 - "Zoë ✓".len();
    bad[name_at] = 0xff;
    assert!(JoinRequest::decode(&bad).is_err());
    let mut bad = r.encode();
    let tag = bad.len() - 33;
    bad[tag] = 2;
    assert!(JoinRequest::decode(&bad).is_err());
    for n in 0..r.encode().len() {
        assert!(JoinRequest::decode(&r.encode()[..n]).is_err(), "prefix {n}");
    }
    // Debug never shows a resume token.
    assert!(!format!("{r:?}").contains("9, 9"));
}

#[test]
fn fuzz_admission_codec() {
    let iters: usize = std::env::var("FERRUM_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(200_000);
    let mut g = Gen::new(0xAD417);
    let seeds = [
        request("seed").encode(),
        JoinRequest { resume: Some([1; 32]), ..request("x") }.encode(),
        JoinReply::Accepted { participant: 1, resume: [2; 32], host_name: "host".into() }.encode(),
        JoinReply::Rejected { reason: RejectReason::Version }.encode(),
    ];
    for it in 0..iters {
        let v: Vec<u8> = if it % 3 == 0 {
            (0..g.below(80)).map(|_| g.next_u64() as u8).collect()
        } else {
            let mut v = seeds[g.below(seeds.len())].clone();
            for _ in 0..1 + g.below(3) {
                if v.is_empty() {
                    break;
                }
                let k = g.below(v.len());
                match g.below(3) {
                    0 => v[k] = g.next_u64() as u8,
                    1 => v.truncate(k),
                    _ => v.insert(k, g.next_u64() as u8),
                }
            }
            v
        };
        let _ = JoinRequest::decode(&v);
        let _ = JoinReply::decode(&v);
        let mut framed = (v.len() as u16).to_le_bytes().to_vec();
        framed.extend_from_slice(&v);
        let _ = admit::read_message(&mut &framed[..]);
    }
}

// ---------------------------------------------------------------------------------------
// The secret and the log.

#[test]
fn the_secret_never_reaches_the_log() {
    let h = host();
    let mut q = HostQ::new();
    let (a, g) = admit_one(&h, &mut q, "Logged");
    drop((a, g));
    let mut cfg = join_cfg(&h, "Wrong", lo(1));
    cfg.secret = Secret::generate();
    let _ = finish(&Join::start(cfg, Arc::new(|| {})));
    assert_eq!(format!("{:?}", h.secret), "Secret(<redacted>)");
    assert!(!format!("{:?}", join_cfg(&h, "x", lo(1))).contains(&hex(h.secret.expose())));
    let log = capture().0.lock().unwrap().clone();
    assert!(log.contains("collab"), "the test should have logged something: {log}");
    let b = h.secret.expose();
    for needle in [hex(b), hex_upper(b), format!("{:?}", b), format!("{:?}", &b[..8]), b64url(b)] {
        assert!(!log.contains(&needle), "the secret appears in the log as {needle}");
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
fn hex_upper(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}
fn b64url(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..=c.len() {
            s.push(A[(n >> (18 - 6 * k) & 63) as usize] as char);
        }
    }
    s
}

// ---------------------------------------------------------------------------------------
// Throughput.

#[test]
fn throughput_100_mib() {
    let h = host();
    let mut q = HostQ::new();
    let (a, g) = admit_one(&h, &mut q, "Bulk");
    let echo = Echo::new();
    let _hl = Link::start(a.reader, a.writer, echo.clone(), LinkOptions::default()).unwrap();
    let pongs = Arc::new(Pongs { got: Mutex::new(Vec::new()), closed: Mutex::new(None) });
    let gl = Link::start(g.reader, g.writer, pongs, LinkOptions::default()).unwrap();
    let chunk = vec![0xA5u8; 1 << 20];
    let t = Instant::now();
    for _ in 0..100 {
        // `DocData` is not answered by `Echo`: a one-way stream of 1 MiB messages.
        gl.send_blocking(5, &Msg::DocData(m::DocData { id: 0, bytes: ferrum_remote_proto::wire::Bytes(chunk.clone()) }));
    }
    wait("100 MiB to arrive", Duration::from_secs(60), || (echo.got.load(Ordering::SeqCst) >= 100 << 20).then_some(()));
    let took = t.elapsed();
    eprintln!("100 MiB through the secure link in {took:?} ({:.0} MiB/s)", 100.0 / took.as_secs_f64());
    assert!(took < Duration::from_secs(30), "{took:?}");
}

/// An admitted link must outlive the handshake's timeout. A
/// Windows socket handle keeps its own read timeout, so a timeout left on the handle the
/// link reads from ended every session after 5 s idle ("os error 10060").
#[test]
fn an_admitted_link_outlives_the_handshake_timeout() {
    let h = host_with(Limits { handshake_timeout: Duration::from_millis(300), ..Limits::default() });
    let mut q = HostQ::new();
    let (a, g) = admit_one(&h, &mut q, "Patient");
    let echo = Echo::new();
    let _hl = Link::start(a.reader, a.writer, echo.clone(), h.l.limits().link_options()).unwrap();
    let pongs = Arc::new(Pongs { got: Mutex::new(Vec::new()), closed: Mutex::new(None) });
    let gl = Link::start(g.reader, g.writer, pongs.clone(), LinkOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    assert!(gl.send(3, &Msg::Ping(m::Ping { id: 7, payload: ferrum_remote_proto::wire::Bytes(vec![1; 10]) })));
    wait("a pong after the idle time", Duration::from_secs(10), || (pongs.got.lock().unwrap().len() == 1).then_some(()));
    assert!(echo.reason().is_none(), "the host's link ended: {:?}", echo.reason());
    gl.close("done");
}
