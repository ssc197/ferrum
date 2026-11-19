//! The multiplexer over in-memory bounded pipes: flow control bounds memory when a
//! consumer stops, interleaving keeps a small request fast during a flood, skew-tolerant
//! dispatch, close propagation.
#![allow(clippy::type_complexity)]

use crossbeam::*;
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::{Handler, Link, LinkOptions};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

mod crossbeam {
    pub use std::sync::mpsc::{Receiver, Sender, channel};
}

/// A bounded in-memory pipe (like an OS pipe with a 64 KiB buffer).
#[derive(Clone)]
struct Pipe(Arc<(Mutex<(VecDeque<u8>, bool)>, Condvar)>);

impl Pipe {
    fn new() -> Pipe {
        Pipe(Arc::new((Mutex::new((VecDeque::new(), false)), Condvar::new())))
    }
    fn close(&self) {
        self.0.0.lock().unwrap().1 = true;
        self.0.1.notify_all();
    }
}

const PIPE_CAP: usize = 64 * 1024;

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut g = self.0.0.lock().unwrap();
        while g.0.is_empty() && !g.1 {
            g = self.0.1.wait(g).unwrap();
        }
        let n = buf.len().min(g.0.len());
        for b in buf.iter_mut().take(n) {
            *b = g.0.pop_front().unwrap();
        }
        self.0.1.notify_all();
        Ok(n)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut g = self.0.0.lock().unwrap();
        while g.0.len() >= PIPE_CAP && !g.1 {
            g = self.0.1.wait(g).unwrap();
        }
        if g.1 {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed"));
        }
        let n = buf.len().min(PIPE_CAP - g.0.len());
        g.0.extend(&buf[..n]);
        self.0.1.notify_all();
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Records messages; channels in `hold` are not consumed until released.
struct Rec {
    tx: Mutex<Sender<(u32, Msg, u32)>>,
    closed: Mutex<Option<String>>,
    held_bytes: AtomicUsize,
    hold: u32,
}

impl Handler for Rec {
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
        if chan == self.hold {
            self.held_bytes.fetch_add(size as usize, Ordering::SeqCst);
        } else {
            link.consumed(chan, size);
        }
        let _ = self.tx.lock().unwrap().send((chan, msg, size));
    }
    fn closed(&self, reason: &str) {
        *self.closed.lock().unwrap() = Some(reason.to_string());
    }
}

fn pair(hold: u32) -> (Link, Link, Arc<Rec>, Receiver<(u32, Msg, u32)>, Arc<Rec>, Receiver<(u32, Msg, u32)>, Pipe, Pipe) {
    let (a2b, b2a) = (Pipe::new(), Pipe::new());
    let (ta, ra) = channel();
    let (tb, rb) = channel();
    let ha = Arc::new(Rec { tx: Mutex::new(ta), closed: Mutex::new(None), held_bytes: AtomicUsize::new(0), hold: u32::MAX });
    let hb = Arc::new(Rec { tx: Mutex::new(tb), closed: Mutex::new(None), held_bytes: AtomicUsize::new(0), hold });
    let a = Link::start(b2a.clone(), a2b.clone(), ha.clone(), LinkOptions { preamble_scan: 4096, ..Default::default() }).unwrap();
    let b = Link::start(a2b.clone(), b2a.clone(), hb.clone(), LinkOptions::default()).unwrap();
    (a, b, ha, ra, hb, rb, a2b, b2a)
}

fn ping(id: u64, n: usize) -> Msg {
    Msg::Ping(msg::Ping { id, payload: Bytes(vec![7; n]) })
}

#[test]
fn messages_cross_in_order_per_channel() {
    let (a, _b, _ha, _ra, _hb, rb, ..) = pair(u32::MAX);
    for i in 0..1000u64 {
        assert!(a.send((i % 3) as u32 + 1, &ping(i, (i as usize * 37) % 200_000)));
    }
    let mut last = [None::<u64>; 4];
    for _ in 0..1000 {
        let (chan, m, _) = rb.recv_timeout(Duration::from_secs(10)).unwrap();
        let Msg::Ping(p) = m else { panic!() };
        if let Some(prev) = last[chan as usize] {
            assert!(p.id > prev);
        }
        last[chan as usize] = Some(p.id);
        assert_eq!(p.payload.0.len(), (p.id as usize * 37) % 200_000);
    }
}

#[test]
fn stalled_consumer_bounds_memory_and_small_requests_still_pass() {
    // Channel 5's consumer never consumes. A producer floods it with send_blocking.
    let (a, b, _ha, ra, hb, rb, ..) = pair(5);
    let sent = Arc::new(AtomicUsize::new(0));
    let (a2, sent2) = (a.clone(), sent.clone());
    let flood = std::thread::spawn(move || {
        for i in 0..2000u64 {
            if !a2.send_blocking(5, &ping(i, 60_000)) {
                return;
            }
            sent2.fetch_add(60_000, Ordering::SeqCst);
        }
    });
    std::thread::sleep(Duration::from_millis(500));
    let held = hb.held_bytes.load(Ordering::SeqCst);
    let queued = a.queued(5);
    let window = ferrum_remote_proto::frame::DEFAULT_WINDOW as usize;
    // Receiver holds at most window + one message; the sender's queue at most one window
    // plus the message it is adding.
    assert!(held <= window + 2 * 65_536, "receiver holds {held}");
    assert!(queued <= window + 65_536, "sender queued {queued}");
    assert!(sent.load(Ordering::SeqCst) < 4 * window, "producer was not stopped");
    // During the stall, a request on another channel round-trips quickly.
    let t = Instant::now();
    a.send(7, &ping(1, 10));
    let mut early = Vec::new();
    loop {
        let (chan, _, size) = rb.recv_timeout(Duration::from_secs(5)).unwrap();
        if chan == 7 {
            break;
        }
        early.push(size);
    }
    b.send(7, &ping(2, 10));
    let (chan, _, _) = ra.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(chan, 7);
    assert!(t.elapsed() < Duration::from_millis(200), "round trip took {:?}", t.elapsed());
    // Release: consume everything held so far, then keep consuming; the flood completes.
    let mut total = early.len();
    for size in early {
        b.consumed(5, size);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while total < 2000 {
        let (chan, _, size) = rb.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
        if chan == 5 {
            b.consumed(5, size);
            total += 1;
        }
    }
    flood.join().unwrap();
}

#[test]
fn interleaving_keeps_latency_low_during_a_flood() {
    // Channel 5 streams 64 MiB while consumed promptly; channel 9 ping-pongs.
    let (a, b, _ha, ra, _hb, rb, ..) = pair(u32::MAX);
    let a2 = a.clone();
    let flood = std::thread::spawn(move || {
        for i in 0..1024u64 {
            a2.send_blocking(5, &ping(i, 65_000));
        }
    });
    let b2 = b.clone();
    // Echo channel 9 back from b's side.
    let echo = std::thread::spawn(move || {
        let mut n = 0;
        while n < 1024 + 50 {
            let Ok((chan, m, _)) = rb.recv_timeout(Duration::from_secs(30)) else { break };
            n += 1;
            if chan == 9 {
                b2.send(9, &m);
            }
        }
    });
    let mut lat = Vec::new();
    for i in 0..50 {
        let t = Instant::now();
        a.send(9, &ping(i, 16));
        loop {
            let (chan, _, _) = ra.recv_timeout(Duration::from_secs(10)).unwrap();
            if chan == 9 {
                break;
            }
        }
        lat.push(t.elapsed());
        std::thread::sleep(Duration::from_millis(2));
    }
    lat.sort();
    let p95 = lat[lat.len() * 95 / 100];
    assert!(p95 < Duration::from_millis(100), "p95 {p95:?} during flood");
    flood.join().unwrap();
    echo.join().unwrap();
}

#[test]
fn garbage_before_preamble_is_tolerated_and_eof_closes() {
    let (a2b, b2a) = (Pipe::new(), Pipe::new());
    let (ta, _ra) = channel();
    let (tb, rb) = channel();
    let ha = Arc::new(Rec { tx: Mutex::new(ta), closed: Mutex::new(None), held_bytes: AtomicUsize::new(0), hold: u32::MAX });
    let hb = Arc::new(Rec { tx: Mutex::new(tb), closed: Mutex::new(None), held_bytes: AtomicUsize::new(0), hold: u32::MAX });
    // b's input starts with a banner.
    a2b.clone().write_all(b"Welcome to Ubuntu\r\nwsl: warning\n").unwrap();
    let a = Link::start(b2a.clone(), a2b.clone(), ha.clone(), LinkOptions::default()).unwrap();
    let _b = Link::start(a2b.clone(), b2a.clone(), hb.clone(), LinkOptions { preamble_scan: 64 * 1024, ..Default::default() }).unwrap();
    a.send(1, &ping(5, 5));
    let (chan, m, _) = rb.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(chan, 1);
    assert_eq!(m, ping(5, 5));
    a2b.close();
    let t = Instant::now();
    while hb.closed.lock().unwrap().is_none() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(hb.closed.lock().unwrap().as_deref(), Some("end of stream"));
}

#[test]
fn strict_side_rejects_garbage() {
    let (a2b, b2a) = (Pipe::new(), Pipe::new());
    let (tb, _rb) = channel();
    let hb = Arc::new(Rec { tx: Mutex::new(tb), closed: Mutex::new(None), held_bytes: AtomicUsize::new(0), hold: u32::MAX });
    a2b.clone().write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let _b = Link::start(a2b.clone(), b2a.clone(), hb.clone(), LinkOptions::default()).unwrap();
    let t = Instant::now();
    while hb.closed.lock().unwrap().is_none() {
        assert!(t.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(hb.closed.lock().unwrap().as_ref().unwrap().contains("not speaking"));
}
