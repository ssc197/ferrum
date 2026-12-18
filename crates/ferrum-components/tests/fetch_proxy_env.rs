//! Alone in its own test binary on purpose: it sets process environment variables, which is
//! only sound before any other thread exists. Do not add another test to this file.

use ferrum_components::fake_release::FakeRelease;
use ferrum_components::fetch::{Event, Request, start};
use ferrum_components::hash::Sha256;
use ferrum_components::manifest::Entry;
use ferrum_components::source::Source;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn loopback_ignores_the_proxy_environment() {
    // A closed port: a request that went through the proxy would fail.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let proxy = format!("http://127.0.0.1:{closed}");
    // SAFETY: first statements of the only test in this process; no other thread exists yet.
    unsafe {
        for k in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "ALL_PROXY", "all_proxy"] {
            std::env::set_var(k, &proxy);
        }
        for k in ["NO_PROXY", "no_proxy"] {
            std::env::remove_var(k);
        }
    }
    let body = vec![7u8; 5000];
    let mut h = Sha256::new();
    h.update(&body);
    let entry = Entry { id: "font".into(), file: "font.bin".into(), size: body.len() as u64, sha256: h.finish(), tree: None };
    let server = FakeRelease::start(vec![("/v0.1.0/font.bin".into(), body)]).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let (tx, rx) = crossbeam_channel::unbounded();
    let req = Request {
        entry,
        version: "0.1.0".into(),
        source: Source::Mirror(server.origin()),
        store: tmp.path().join("components"),
        stall: Duration::from_millis(500),
        keep_archive: false,
    };
    let _job = start(req, tx, Arc::new(|| {})).unwrap();
    loop {
        match rx.recv_timeout(Duration::from_secs(30)).expect("an event") {
            Event::Done { .. } => break,
            Event::Progress { .. } => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(server.hits("/v0.1.0/font.bin"), 1);
}
