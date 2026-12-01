//! `Connection::over_stream`: a connection over a stream the caller already has (a
//! collaboration guest's secure stream), with no child process. Tested over loopback TCP
//! against a minimal in-process server speaking the protocol.

use ferrum_remote::msg_types as m;
use ferrum_remote::*;
use ferrum_remote_proto::frame::CONTROL;
use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::{Handler, Link, LinkOptions};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Answers `Hello` with `Welcome` and `Ping` with `Pong`; records why it closed.
struct MiniServer {
    closed: Mutex<Option<String>>,
    /// The protocol version it announces.
    proto: u16,
}

impl Handler for MiniServer {
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
        link.consumed(chan, size);
        match msg {
            Msg::Hello(_) => {
                link.send(
                    CONTROL,
                    &Msg::Welcome(m::Welcome {
                        proto: self.proto,
                        min_compat: MIN_COMPATIBLE,
                        build_id: "mini".into(),
                        version: "0".into(),
                        caps: vec!["tree".into()],
                        pid: 0,
                        arch: "x86_64".into(),
                        os: "test".into(),
                    }),
                );
            }
            Msg::Ping(p) => {
                link.send(chan, &Msg::Pong(m::Pong { id: p.id, payload: p.payload }));
            }
            _ => {}
        }
    }
    fn closed(&self, reason: &str) {
        *self.closed.lock().unwrap() = Some(reason.to_string());
    }
}

fn pair() -> (TcpStream, TcpStream) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (s, _) = l.accept().unwrap();
    (c, s)
}

fn wait_for(conn: &Connection, what: impl Fn(&ConnEvent) -> bool) -> Vec<ConnEvent> {
    let t = Instant::now();
    let mut seen = Vec::new();
    while t.elapsed() < Duration::from_secs(10) {
        seen.extend(conn.poll());
        if seen.iter().any(&what) {
            return seen;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("event not seen: {seen:?}");
}

#[test]
fn over_stream_handshake_ping_and_no_reconnect() {
    let (c, s) = pair();
    let server = Arc::new(MiniServer { closed: Mutex::new(None), proto: PROTOCOL_VERSION });
    let _sl = Link::start(s.try_clone().unwrap(), s, server.clone(), LinkOptions::default()).unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = wakes.clone();
    let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }), "Collaboration: test host")
    .unwrap();
    assert_eq!(conn.label(), "Collaboration: test host");
    let ev = wait_for(&conn, |e| matches!(e, ConnEvent::Connected(_)));
    let info = ev.iter().find_map(|e| if let ConnEvent::Connected(i) = e { Some(i.clone()) } else { None }).unwrap();
    assert_eq!(info.build_id, "mini");
    assert!(conn.server_has("tree"));
    assert!(wakes.load(Ordering::SeqCst) > 0);
    assert!(conn.child_pid().is_none());
    assert!(conn.ping_blocking(1000, Duration::from_secs(5)).is_some());
    let e = conn.reconnect().unwrap_err().to_string();
    assert!(e.contains("cannot be reconnected"), "{e}");
    // The failed reconnect left the connection as it was.
    assert!(conn.is_connected());
    assert!(conn.ping_blocking(10, Duration::from_secs(5)).is_some());
}

#[test]
fn over_stream_peer_gone_is_a_disconnect() {
    let (c, s) = pair();
    let server = Arc::new(MiniServer { closed: Mutex::new(None), proto: PROTOCOL_VERSION });
    let sl = Link::start(s.try_clone().unwrap(), s.try_clone().unwrap(), server.clone(), LinkOptions::default()).unwrap();
    let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "peer").unwrap();
    wait_for(&conn, |e| matches!(e, ConnEvent::Connected(_)));
    sl.close("test");
    s.shutdown(Shutdown::Both).unwrap();
    let ev = wait_for(&conn, |e| matches!(e, ConnEvent::Disconnected { .. }));
    assert!(matches!(conn.state(), ConnState::Disconnected(_)), "{ev:?}");
}

#[test]
fn dropping_the_connection_ends_the_stream() {
    let (c, s) = pair();
    let server = Arc::new(MiniServer { closed: Mutex::new(None), proto: PROTOCOL_VERSION });
    let _sl = Link::start(s.try_clone().unwrap(), s, server.clone(), LinkOptions::default()).unwrap();
    // The writer half carries the shutdown: when the link's writer thread ends, the stream
    // is shut down, so the peer sees the end even though the reader half is a clone.
    struct ShutOnDrop(TcpStream);
    impl std::io::Write for ShutOnDrop {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }
    impl Drop for ShutOnDrop {
        fn drop(&mut self) {
            let _ = self.0.shutdown(Shutdown::Both);
        }
    }
    let conn = Connection::over_stream(c.try_clone().unwrap(), ShutOnDrop(c), Arc::new(|| {}), "peer").unwrap();
    wait_for(&conn, |e| matches!(e, ConnEvent::Connected(_)));
    drop(conn);
    let t = Instant::now();
    while server.closed.lock().unwrap().is_none() {
        assert!(t.elapsed() < Duration::from_secs(10), "the server never saw the end of the stream");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Protocol 13 (collaboration) is additive: a protocol 13 client uses a
/// protocol 12 server (which announces no `collab` capability) exactly as before.
#[test]
fn a_protocol_12_server_is_still_accepted() {
    const { assert!(PROTOCOL_VERSION >= 13) };
    let (c, s) = pair();
    let server = Arc::new(MiniServer { closed: Mutex::new(None), proto: 12 });
    let _sl = Link::start(s.try_clone().unwrap(), s, server.clone(), LinkOptions::default()).unwrap();
    let conn = Connection::over_stream(c.try_clone().unwrap(), c, Arc::new(|| {}), "old server").unwrap();
    let ev = wait_for(&conn, |e| matches!(e, ConnEvent::Connected(_)));
    let info = ev.iter().find_map(|e| if let ConnEvent::Connected(i) = e { Some(i.clone()) } else { None }).unwrap();
    assert_eq!(info.proto, 12);
    assert!(!conn.server_has(ferrum_remote_proto::version::CAP_COLLAB));
    assert!(conn.ping_blocking(1, Duration::from_secs(5)).is_some());
}
