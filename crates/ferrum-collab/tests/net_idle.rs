//! Zero wakeups while idle: a guest admitted, both links up and
//! a few messages exchanged, then 4 s with nothing to do. Every thread of this process
//! except the test's own is counted (the listener's accept thread, both sides' link reader
//! and writer threads, whatever the admission left): their context switches must not move.
//! On its own test binary so no other test's threads run meanwhile. Linux only (it reads
//! `/proc/self/task/*/status`).
#![cfg(target_os = "linux")]

use ferrum_collab::keys::{Secret, SessionId};
use ferrum_collab::net::admit::JoinRequest;
use ferrum_collab::net::dialer::{Join, JoinConfig, JoinEvent};
use ferrum_collab::net::limits::{Limits, SystemClock};
use ferrum_collab::net::listener::{Decision, HostConfig, HostEvent, Listener};
use ferrum_remote_proto::msg::{self as m, Msg};
use ferrum_remote_proto::version::{MIN_COMPATIBLE, PROTOCOL_VERSION};
use ferrum_remote_proto::{Handler, Link, LinkOptions};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Count(AtomicUsize);
impl Handler for Count {
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
        link.consumed(chan, size);
        self.0.fetch_add(1, Ordering::SeqCst);
        if let Msg::Ping(p) = msg {
            link.send(chan, &Msg::Pong(m::Pong { id: p.id, payload: p.payload }));
        }
    }
    fn closed(&self, _: &str) {}
}

/// tid -> (name, voluntary + involuntary context switches) of every thread but the caller.
fn threads() -> BTreeMap<String, (String, u64)> {
    let me = std::fs::read_link("/proc/thread-self").ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
        let tid = e.file_name().to_string_lossy().into_owned();
        if Some(&tid) == me.as_ref() {
            continue;
        }
        let Ok(st) = std::fs::read_to_string(e.path().join("status")) else { continue };
        let name = st.lines().find_map(|l| l.strip_prefix("Name:")).unwrap_or("").trim().to_string();
        let n: u64 = st
            .lines()
            .filter_map(|l| l.strip_prefix("voluntary_ctxt_switches:").or_else(|| l.strip_prefix("nonvoluntary_ctxt_switches:")))
            .filter_map(|v| v.trim().parse::<u64>().ok())
            .sum();
        out.insert(tid, (name, n));
    }
    out
}

#[test]
fn an_idle_admitted_session_costs_zero_wakeups() {
    let session = SessionId::generate();
    let secret = Secret::generate();
    let cfg = HostConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        session,
        secret: secret.clone(),
        host_name: "H".into(),
        limits: Limits::default(),
        clock: Arc::new(SystemClock::new()),
    };
    let l = Listener::start(cfg, Arc::new(|| {})).unwrap();
    let j = Join::start(
        JoinConfig {
            addrs: vec![l.local_addr()],
            session,
            secret,
            request: JoinRequest { proto: PROTOCOL_VERSION, min_compat: MIN_COMPATIBLE, version: "t".into(), name: "Idle".into(), resume: None },
            connect_timeout: Duration::from_secs(5),
            bind: None,
        },
        Arc::new(|| {}),
    );
    let t = Instant::now();
    let mut admitted = None;
    let mut joined = None;
    while admitted.is_none() || joined.is_none() {
        assert!(t.elapsed() < Duration::from_secs(10));
        for e in l.poll() {
            match e {
                HostEvent::JoinRequested(t) => l.decide(t.id, Decision::Accept),
                HostEvent::Admitted(a) => admitted = Some(*a),
                HostEvent::JoinWithdrawn { .. } => panic!("withdrawn"),
            }
        }
        for e in j.poll() {
            match e {
                JoinEvent::Accepted(g) => joined = Some(*g),
                JoinEvent::Failed(e) => panic!("{e}"),
                JoinEvent::Connected { .. } => {}
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let (a, g) = (admitted.unwrap(), joined.unwrap());
    let hc = Arc::new(Count(AtomicUsize::new(0)));
    let gc = Arc::new(Count(AtomicUsize::new(0)));
    let hl = Link::start(a.reader, a.writer, hc.clone(), LinkOptions::default()).unwrap();
    let gl = Link::start(g.reader, g.writer, gc.clone(), LinkOptions::default()).unwrap();
    for i in 0..10 {
        gl.send(1, &Msg::Ping(m::Ping { id: i, payload: ferrum_remote_proto::wire::Bytes(vec![1; 100]) }));
    }
    while gc.0.load(Ordering::SeqCst) < 10 {
        assert!(t.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
    // Let everything settle (the admission's helper threads end once the link started).
    std::thread::sleep(Duration::from_millis(300));
    let before = threads();
    std::thread::sleep(Duration::from_secs(4));
    let after = threads();
    let mut woke = Vec::new();
    for (tid, (name, n)) in &after {
        let b = before.get(tid).map_or(0, |x| x.1);
        if *n != b {
            woke.push(format!("{name} ({tid}): {}", n - b));
        }
    }
    let names: Vec<&str> = after.values().map(|(n, _)| n.as_str()).collect();
    eprintln!("idle 4 s, threads {names:?}; woke: {woke:?}");
    assert!(names.iter().filter(|n| n.starts_with("ferrum-link")).count() >= 4, "{names:?}");
    assert!(names.contains(&"collab-accept"), "{names:?}");
    assert!(woke.is_empty(), "threads woke while idle: {woke:?}");
    assert!(!hl.is_closed() && !gl.is_closed());
}
