use crossbeam_channel::Receiver;
use ferrum_components::fake_release::{FakeRelease, Fault};
use ferrum_components::fetch::{Event, FetchError, Job, Request, start};
use ferrum_components::hash::Sha256;
use ferrum_components::manifest::Entry;
use ferrum_components::source::Source;
use ferrum_components::store::Store;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PATH: &str = "/v0.1.0/font.bin";

fn body(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 31 % 251) as u8).collect()
}

fn entry_for(bytes: &[u8]) -> Entry {
    let mut h = Sha256::new();
    h.update(bytes);
    Entry { id: "font".into(), file: "font.bin".into(), size: bytes.len() as u64, sha256: h.finish(), tree: None }
}

struct Rig {
    tmp: tempfile::TempDir,
    bytes: Vec<u8>,
    entry: Entry,
    server: FakeRelease,
}

impl Rig {
    fn new(n: usize) -> Rig {
        let bytes = body(n);
        let entry = entry_for(&bytes);
        let server = FakeRelease::start(vec![(PATH.into(), bytes.clone())]).unwrap();
        Rig { tmp: tempfile::tempdir().unwrap(), bytes, entry, server }
    }
    fn store(&self) -> PathBuf {
        self.tmp.path().join("components")
    }
    fn partial(&self) -> PathBuf {
        self.store().join(".partial")
    }
    fn request(&self, stall: Duration) -> Request {
        Request { entry: self.entry.clone(), version: "0.1.0".into(), source: Source::Mirror(self.server.origin()), store: self.store(), stall, keep_archive: false }
    }
    fn req(&self) -> Request {
        self.request(Duration::from_millis(500))
    }
}

fn begin(req: Request) -> (Job, Receiver<Event>) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let job = start(req, tx, Arc::new(|| {})).unwrap();
    (job, rx)
}

fn is_terminal(e: &Event) -> bool {
    !matches!(e, Event::Progress { .. })
}

/// All events up to and including the terminal one, and the terminal one.
fn run(req: Request) -> (Vec<Event>, Event) {
    let (_job, rx) = begin(req);
    collect(&rx)
}

fn collect(rx: &Receiver<Event>) -> (Vec<Event>, Event) {
    let mut all = Vec::new();
    loop {
        let e = rx.recv_timeout(Duration::from_secs(30)).expect("a terminal event within 30 s");
        all.push(e.clone());
        if is_terminal(&e) {
            return (all, e);
        }
    }
}

fn failed(e: &Event) -> &FetchError {
    match e {
        Event::Failed { error, .. } => error,
        other => panic!("expected Failed, got {other:?}"),
    }
}

fn entries(p: &Path) -> usize {
    std::fs::read_dir(p).map(|d| d.count()).unwrap_or(0)
}

fn wait_empty(p: &Path, within: Duration) -> bool {
    let t = Instant::now();
    loop {
        if entries(p) == 0 {
            return true;
        }
        if t.elapsed() > within {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn downloads_and_installs() {
    let r = Rig::new(100_000);
    let (_, last) = run(r.req());
    let want = Store::new(r.store()).path_of(&r.entry, "0.1.0");
    assert_eq!(last, Event::Done { id: "font".into(), path: want.clone() });
    assert_eq!(std::fs::read(&want).unwrap(), r.bytes);
    assert_eq!(r.server.hits(PATH), 1);
}

#[test]
fn tampered_body_is_refused() {
    let r = Rig::new(50_000);
    r.server.set_fault(PATH, Some(Fault::Tamper));
    let (_, last) = run(r.req());
    assert_eq!(failed(&last), &FetchError::Mismatch);
    assert!(!r.store().join("font").exists());
    assert_eq!(entries(&r.partial()), 0);
}

#[test]
fn oversize_body_stops_at_the_cap() {
    for f in [Fault::Oversize(1 << 20), Fault::OversizeNoLength(1 << 20)] {
        let r = Rig::new(200_000);
        r.server.set_fault(PATH, Some(f.clone()));
        let (all, last) = run(r.req());
        assert_eq!(failed(&last), &FetchError::TooLarge, "{f:?}");
        if f == Fault::Oversize(1 << 20) {
            // The Content-Length check refuses before a single byte is read.
            assert!(all.iter().all(|e| !matches!(e, Event::Progress { .. })), "{all:?}");
        }
        assert_eq!(entries(&r.partial()), 0, "{f:?}");
        assert!(!r.store().join("font").exists());
    }
}

#[test]
fn truncated_then_retry_installs_once() {
    let r = Rig::new(50_000);
    r.server.set_fault(PATH, Some(Fault::DropAfter(1000)));
    let (_, last) = run(r.req());
    assert_eq!(failed(&last), &FetchError::Truncated { got: 1000, expected: 50_000 });
    assert_eq!(entries(&r.partial()), 0);
    r.server.set_fault(PATH, None);
    let (_, last) = run(r.req());
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
    let dir = r.store().join("font").join("0.1.0");
    assert_eq!(entries(&dir), 1);
    // A short body with an honest Content-Length is also a truncation.
    let r2 = Rig::new(50_000);
    r2.server.set_fault(PATH, Some(Fault::Truncate(300)));
    let (_, last) = run(r2.req());
    assert_eq!(failed(&last), &FetchError::Truncated { got: 300, expected: 50_000 });
}

#[test]
fn status_404_is_reported() {
    let r = Rig::new(1000);
    let mut req = r.req();
    req.version = "9.9.9".into();
    let (_, last) = run(req);
    assert_eq!(failed(&last), &FetchError::Status(404));
    assert_eq!(entries(&r.partial()), 0);
}

#[test]
fn same_origin_redirect_is_followed() {
    let bytes = body(20_000);
    let server = FakeRelease::start(vec![(PATH.into(), vec![]), ("/elsewhere/f".into(), bytes.clone())]).unwrap();
    server.set_fault(PATH, Some(Fault::Redirect("/elsewhere/f".into())));
    let tmp = tempfile::tempdir().unwrap();
    let req = Request {
        entry: entry_for(&bytes),
        version: "0.1.0".into(),
        source: Source::Mirror(server.origin()),
        store: tmp.path().join("c"),
        stall: Duration::from_millis(500),
        keep_archive: false,
    };
    let (_, last) = run(req);
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
    assert_eq!(server.hits("/elsewhere/f"), 1);
}

#[test]
fn other_origin_redirect_is_refused() {
    let r = Rig::new(1000);
    let other = FakeRelease::start(vec![("/x".into(), r.bytes.clone())]).unwrap();
    r.server.set_fault(PATH, Some(Fault::Redirect(format!("{}/x", other.origin()))));
    let (_, last) = run(r.req());
    assert!(matches!(failed(&last), FetchError::Redirect(_)), "{last:?}");
    assert_eq!(other.hits("/x"), 0);
    assert_eq!(entries(&r.partial()), 0);
}

#[test]
fn stall_is_reported() {
    let r = Rig::new(50_000);
    r.server.set_fault(PATH, Some(Fault::Stall));
    let t = Instant::now();
    let (_, last) = run(r.req());
    assert_eq!(failed(&last), &FetchError::Stalled);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert_eq!(entries(&r.partial()), 0);
}

#[test]
fn cancel_removes_the_partial() {
    let r = Rig::new(50_000);
    r.server.set_fault(PATH, Some(Fault::Stall));
    let (job, rx) = begin(r.request(Duration::from_secs(5)));
    let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(first, Event::Progress { .. }), "{first:?}");
    let t = Instant::now();
    job.cancel();
    let e = rx.recv_timeout(Duration::from_secs(1)).expect("Cancelled at once");
    assert_eq!(failed(&e), &FetchError::Cancelled);
    assert!(t.elapsed() < Duration::from_secs(1));
    assert!(wait_empty(&r.partial(), Duration::from_secs(6)), "partial left behind");
    // The blocked read ends at the stall timeout; nothing more is ever sent.
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_err());
    assert!(rx.try_recv().is_err());
}

#[test]
fn cancel_after_done_sends_nothing() {
    let r = Rig::new(10_000);
    let (job, rx) = begin(r.req());
    let (_, last) = collect(&rx);
    assert!(matches!(last, Event::Done { .. }));
    job.cancel();
    job.cancel();
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn hold_until_releases() {
    let r = Rig::new(50_000);
    let release = r.tmp.path().join("release");
    r.server.set_fault(PATH, Some(Fault::HoldUntil { after: 1000, release: release.clone() }));
    let (_job, rx) = begin(r.request(Duration::from_secs(5)));
    let first = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(first, Event::Progress { .. }), "{first:?}");
    assert!(rx.recv_timeout(Duration::from_millis(700)).map_or(true, |e| !is_terminal(&e)));
    std::fs::write(&release, b"go").unwrap();
    let (_, last) = collect(&rx);
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
}

#[test]
fn store_root_with_missing_parents_is_created() {
    let r = Rig::new(5000);
    let mut req = r.req();
    req.store = r.tmp.path().join("a").join("b").join("components");
    let (_, last) = run(req);
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
}

#[test]
fn stale_partial_is_removed() {
    let r = Rig::new(5000);
    let p = r.partial();
    std::fs::create_dir_all(&p).unwrap();
    let old = p.join("old");
    let new = p.join("new");
    std::fs::write(&old, b"x").unwrap();
    std::fs::write(&new, b"y").unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 3600)).unwrap();
    drop(f);
    #[cfg(unix)]
    let victim = {
        let victim = r.tmp.path().join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&victim).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 3600)).unwrap();
        std::os::unix::fs::symlink(&victim, p.join("link")).unwrap();
        victim
    };
    let (_, last) = run(r.req());
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
    assert!(!old.exists());
    assert!(new.exists());
    #[cfg(unix)]
    {
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(std::fs::symlink_metadata(p.join("link")).is_ok(), "the link itself is not a regular file: left alone");
    }
}

#[test]
fn offline_is_a_network_error() {
    let r = Rig::new(1000);
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut req = r.req();
    req.source = Source::Mirror(format!("http://127.0.0.1:{closed}"));
    let (_, last) = run(req);
    assert!(matches!(failed(&last), FetchError::Network(_)), "{last:?}");
    assert!(failed(&last).message().starts_with("Could not reach the release server: "));
}

#[test]
fn folder_source_copies_and_verifies() {
    let r = Rig::new(30_000);
    let dir = r.tmp.path().join("share");
    std::fs::create_dir_all(&dir).unwrap();
    let mut req = r.req();
    req.source = Source::Folder(dir.clone());
    let (_, last) = run(Request { source: Source::Folder(dir.clone()), ..r.req() });
    assert!(matches!(failed(&last), FetchError::NotInFolder(p) if p == &dir.join("font.bin")), "{last:?}");
    let mut bad = r.bytes.clone();
    bad[5] ^= 1;
    std::fs::write(dir.join("font.bin"), &bad).unwrap();
    let (_, last) = run(Request { source: Source::Folder(dir.clone()), ..r.req() });
    assert_eq!(failed(&last), &FetchError::Mismatch);
    std::fs::write(dir.join("font.bin"), &r.bytes).unwrap();
    let (_, last) = run(req);
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
    assert_eq!(r.server.hits(PATH), 0);
    assert_eq!(entries(&r.partial()), 0);
}

#[cfg(unix)]
#[test]
fn read_only_store_reports_and_leaves_nothing() {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::metadata("/proc/self").map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap_or(1) == 0 {
        eprintln!("skipped: running as root");
        return;
    }
    let r = Rig::new(5000);
    let parent = r.tmp.path().join("ro");
    std::fs::create_dir(&parent).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut req = r.req();
    req.store = parent.join("components");
    let (_, last) = run(req);
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    let e = failed(&last).clone();
    assert!(matches!(e, FetchError::Store(_)), "{e:?}");
    let m = e.message();
    assert!(!m.contains("Could not store"), "{m}");
    assert!(m.starts_with("Ferrum could not save the download: "), "{m}");
    assert_eq!(entries(&parent), 0);
}

#[test]
fn progress_is_throttled() {
    let r = Rig::new(4 << 20);
    let (all, last) = run(r.req());
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
    let dones: Vec<u64> = all.iter().filter_map(|e| if let Event::Progress { done, total, .. } = e { assert_eq!(*total, 4 << 20); Some(*done) } else { None }).collect();
    assert!(dones.len() <= 101, "{}", dones.len());
    assert!(dones.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(*dones.last().unwrap(), 4 << 20);
}

#[test]
fn messages_are_exact() {
    let m = |e: FetchError| e.message();
    assert_eq!(m(FetchError::Mismatch), "The download did not match the expected checksum. Nothing was installed.");
    assert_eq!(m(FetchError::TooLarge), "The download was larger than expected. Nothing was installed.");
    assert_eq!(m(FetchError::Truncated { got: 3, expected: 9 }), "The download ended early (3 of 9 bytes). Nothing was installed.");
    assert_eq!(m(FetchError::Redirect("to x".into())), "The download was redirected somewhere Ferrum does not download from (to x). Nothing was installed.");
    assert_eq!(m(FetchError::Status(503)), "The release server answered 503. Nothing was installed.");
    assert_eq!(m(FetchError::Network("down".into())), "Could not reach the release server: down. Nothing was installed.");
    assert_eq!(m(FetchError::Stalled), "The download stopped receiving data. Nothing was installed.");
    assert_eq!(m(FetchError::Cancelled), "The download was cancelled.");
    assert_eq!(m(FetchError::Store("full".into())), "Ferrum could not save the download: full. Nothing was installed.");
    assert_eq!(m(FetchError::NotInFolder("/x/f".into())), "/x/f was not found in the components folder. Nothing was installed.");
}

#[cfg(unix)]
fn old_file_outside(r: &Rig) -> (PathBuf, PathBuf) {
    let outside = r.tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let old = outside.join("old");
    std::fs::write(&old, b"keep").unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 3600)).unwrap();
    (outside, old)
}

#[cfg(unix)]
#[test]
fn stale_cleanup_does_not_follow_a_symlinked_partial_dir() {
    let r = Rig::new(5000);
    let (outside, old) = old_file_outside(&r);
    std::fs::create_dir_all(r.store()).unwrap();
    std::os::unix::fs::symlink(&outside, r.partial()).unwrap();
    let (_, last) = run(r.req());
    assert!(matches!(failed(&last), FetchError::Store(_)), "{last:?}");
    assert!(old.exists());
}

#[cfg(unix)]
#[test]
fn stale_cleanup_does_not_follow_a_symlinked_store_root() {
    let r = Rig::new(5000);
    let (outside, old) = old_file_outside(&r);
    let inner = outside.join(".partial");
    std::fs::create_dir_all(&inner).unwrap();
    let old2 = inner.join("old");
    std::fs::rename(&old, &old2).unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&old2).unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(30 * 3600)).unwrap();
    std::os::unix::fs::symlink(&outside, r.store()).unwrap();
    let (_, last) = run(r.req());
    assert!(matches!(failed(&last), FetchError::Store(_)), "{last:?}");
    assert!(old2.exists());
}

/// The folder source opens the file as Install from File does: a link is refused, never followed,
/// and a FIFO in place of the file is refused at once instead of blocking the download for ever.
#[cfg(unix)]
#[test]
fn folder_source_refuses_a_link_and_a_fifo() {
    let r = Rig::new(5000);
    let dir = r.tmp.path().join("share");
    std::fs::create_dir_all(&dir).unwrap();
    let real = r.tmp.path().join("real.bin");
    std::fs::write(&real, &r.bytes).unwrap();
    std::os::unix::fs::symlink(&real, dir.join("font.bin")).unwrap();
    let (_, last) = run(Request { source: Source::Folder(dir.clone()), ..r.req() });
    assert!(matches!(&last, Event::Failed { error: FetchError::Store(m), .. } if m.contains("not a regular file")), "a link was followed: {last:?}");
    assert_eq!(entries(&r.partial()), 0);
    std::fs::remove_file(dir.join("font.bin")).unwrap();
    assert!(std::process::Command::new("mkfifo").arg(dir.join("font.bin")).status().unwrap().success());
    let (tx, rx) = std::sync::mpsc::channel();
    let req = Request { source: Source::Folder(dir), ..r.req() };
    std::thread::spawn(move || {
        let _ = tx.send(run(req).1);
    });
    let last = rx.recv_timeout(Duration::from_secs(10));
    assert!(last.is_ok(), "the download blocked on a FIFO");
    assert!(matches!(&last, Ok(Event::Failed { error: FetchError::Store(m), .. }) if m.contains("not a regular file")), "{last:?}");
}

#[test]
fn folder_with_a_directory_in_place_of_the_file_is_a_store_error() {
    let r = Rig::new(5000);
    let dir = r.tmp.path().join("share");
    std::fs::create_dir_all(dir.join("font.bin")).unwrap();
    let (_, last) = run(Request { source: Source::Folder(dir), ..r.req() });
    assert!(matches!(failed(&last), FetchError::Store(_)), "{last:?}");
    assert!(!failed(&last).message().contains("release server"));
    assert_eq!(entries(&r.partial()), 0);
}

#[test]
fn the_before_hook_runs_on_the_download_thread_before_the_store_is_touched() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    let r = Rig::new(30_000);
    let store = r.store();
    let ran = Arc::new(AtomicBool::new(false));
    let seen: Arc<Mutex<Option<(bool, bool)>>> = Arc::new(Mutex::new(None));
    let (ran2, seen2, store2) = (ran.clone(), seen.clone(), store.clone());
    let caller = std::thread::current().id();
    let (tx, rx) = crossbeam_channel::unbounded();
    let _job = ferrum_components::fetch::start_after(r.req(), tx, Arc::new(|| {}), move || {
        *seen2.lock().unwrap() = Some((std::thread::current().id() != caller, store2.exists()));
        ran2.store(true, Ordering::SeqCst);
    })
    .unwrap();
    let (_, last) = collect(&rx);
    assert!(matches!(last, Event::Done { .. }), "{last:?}");
    assert!(ran.load(Ordering::SeqCst), "the hook ran");
    assert_eq!(*seen.lock().unwrap(), Some((true, false)), "on the worker, before the store exists");
}

/// A job cancelled while its `before` hook waits is reported cancelled at once and never touches
/// the store once the hook returns.
#[test]
fn a_download_cancelled_while_it_waits_never_starts() {
    let r = Rig::new(30_000);
    let (go_tx, go_rx) = crossbeam_channel::bounded::<()>(1);
    let (tx, rx) = crossbeam_channel::unbounded();
    let job = ferrum_components::fetch::start_after(r.req(), tx, Arc::new(|| {}), move || {
        go_rx.recv().unwrap();
    })
    .unwrap();
    job.cancel();
    drop(job);
    go_tx.send(()).unwrap();
    // The channel closes when the worker thread ends.
    let events: Vec<Event> = rx.iter().collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(&events[0], Event::Failed { error: FetchError::Cancelled, .. }), "{events:?}");
    assert!(!r.store().exists(), "the store was not touched");
    assert_eq!(r.server.hits(PATH), 0);
}

/// A `before` hook that panics still ends the job with one terminal event.
#[test]
fn a_panicking_before_hook_still_ends_the_job() {
    let r = Rig::new(30_000);
    let (tx, rx) = crossbeam_channel::unbounded();
    let job = ferrum_components::fetch::start_after(r.req(), tx, Arc::new(|| {}), || panic!("hook failed")).unwrap();
    drop(job);
    let events: Vec<Event> = rx.iter().collect();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(&events[0], Event::Failed { .. }), "{events:?}");
}

/// A refused redirect names the scheme and host only: never the user name, the password, the path,
/// the query or the fragment of the address the server sent.
#[test]
fn a_refused_redirect_shows_only_scheme_and_host() {
    use ferrum_components::fetch::redirect_target;
    let gh = "https://github.com/a";
    for loc in [
        "https://zq7canary:zq7canary@evil.example/zq7canary?k=zq7canary",
        "https://zq7canary@github.com/zq7canary",
        "https://evil.example:8443/zq7canary/x?zq7canary=1#zq7canary",
        "http://evil.example/zq7canary?q=zq7canary",
        "https://[zq7canary/x",
    ] {
        let err = redirect_target(gh, loc, 0).unwrap_err();
        let (msg, dbg) = (err.message(), format!("{err:?}"));
        assert!(!msg.contains("zq7canary") && !dbg.contains("zq7canary"), "{loc}: {msg} / {dbg}");
    }
    let msg = redirect_target(gh, "https://evil.example:8443/zq7canary?k=1", 0).unwrap_err().message();
    assert!(msg.contains("to https://evil.example:8443)"), "{msg}");
}

fn request_of(server: &FakeRelease, entry: &Entry, version: &str, store: &Path) -> Request {
    Request { entry: entry.clone(), version: version.into(), source: Source::Mirror(server.origin()), store: store.to_path_buf(), stall: Duration::from_millis(500), keep_archive: false }
}

/// A language server is fetched from the one release every version of Ferrum shares and kept
/// under the server's own version; any other component comes from the release of the version.
/// A later version of Ferrum that names the same file has it already.
#[test]
fn a_language_server_comes_from_the_shared_release_and_outlives_a_version() {
    const FILE: &str = "ferrum-lsp-taplo-0.10.0-linux-x86_64";
    let (shared, versioned) = (format!("/language-servers/{FILE}"), format!("/v0.1.0/{FILE}"));
    let bytes = body(50_000);
    let mut lsp = entry_for(&bytes);
    (lsp.id, lsp.file) = ("lsp-taplo-linux-x86_64".into(), FILE.into());
    let font = entry_for(&bytes);
    let server = FakeRelease::start(vec![(shared.clone(), bytes.clone()), (PATH.into(), bytes.clone())]).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("components");
    let store = Store::new(root.clone());

    let (_, last) = run(request_of(&server, &lsp, "0.1.0", &root));
    let at = root.join("lsp-taplo-linux-x86_64").join("0.10.0").join(FILE);
    assert_eq!(last, Event::Done { id: lsp.id.clone(), path: at.clone() });
    assert_eq!((server.hits(&shared), server.hits(&versioned)), (1, 0));
    let (_, last) = run(request_of(&server, &font, "0.1.0", &root));
    assert_eq!(last, Event::Done { id: "font".into(), path: root.join("font").join("0.1.0").join("font.bin") });
    assert_eq!(server.hits(PATH), 1);

    // The next version of Ferrum: the server's file is where it looks, checked, with no request.
    assert_eq!(store.path_of(&lsp, "0.2.0"), at);
    assert!(ferrum_components::store::open_verified(&store.path_of(&lsp, "0.2.0"), &lsp).is_ok());
    assert!(!store.path_of(&font, "0.2.0").exists(), "every other component is the version's own");
    assert_eq!((server.hits(&shared), server.hits("/v0.2.0/font.bin"), server.hits(&format!("/v0.2.0/{FILE}"))), (1, 0, 0));
}

/// A newer file of a server that arrives short, or with other bytes, leaves the older copy where
/// it is; once the whole file has arrived and passed its check, the older copy is gone.
#[test]
fn an_older_copy_of_a_language_server_goes_only_when_the_newer_one_is_checked() {
    const OLD: &str = "ferrum-lsp-taplo-0.10.0-linux-x86_64";
    const NEW: &str = "ferrum-lsp-taplo-0.11.0-linux-x86_64";
    let (old_bytes, new_bytes) = (body(40_000), body(60_000));
    let mut old = entry_for(&old_bytes);
    (old.id, old.file) = ("lsp-taplo-linux-x86_64".into(), OLD.into());
    let mut new = entry_for(&new_bytes);
    (new.id, new.file) = ("lsp-taplo-linux-x86_64".into(), NEW.into());
    let new_path = format!("/language-servers/{NEW}");
    let server = FakeRelease::start(vec![(format!("/language-servers/{OLD}"), old_bytes.clone()), (new_path.clone(), new_bytes.clone())]).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("components");
    let (_, last) = run(request_of(&server, &old, "0.1.0", &root));
    let old_at = root.join("lsp-taplo-linux-x86_64").join("0.10.0").join(OLD);
    assert_eq!(last, Event::Done { id: old.id.clone(), path: old_at.clone() });

    for fault in [Fault::Truncate(1000), Fault::DropAfter(1000), Fault::Tamper, Fault::Status(404)] {
        server.set_fault(&new_path, Some(fault.clone()));
        let (_, last) = run(request_of(&server, &new, "0.2.0", &root));
        assert!(matches!(last, Event::Failed { .. }), "{fault:?}: {last:?}");
        assert_eq!(std::fs::read(&old_at).unwrap(), old_bytes, "{fault:?}: the older copy is whole");
        assert!(!root.join("lsp-taplo-linux-x86_64").join("0.11.0").join(NEW).exists(), "{fault:?}");
    }
    server.set_fault(&new_path, None);
    let (_, last) = run(request_of(&server, &new, "0.2.0", &root));
    let new_at = root.join("lsp-taplo-linux-x86_64").join("0.11.0").join(NEW);
    assert_eq!(last, Event::Done { id: new.id.clone(), path: new_at.clone() });
    assert_eq!(std::fs::read(&new_at).unwrap(), new_bytes);
    assert!(!old_at.exists() && !old_at.parent().unwrap().exists(), "the older copy is gone");
}
