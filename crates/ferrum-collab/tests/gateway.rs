//! The gateway with `LocalShare`, driven by a raw client on
//! a loopback TCP pair (the secure layer is tested elsewhere).
//!
//! What a guest can reach: the capabilities of 4.2; listings, finder and search results,
//! watcher events and `PathQuery` answers go through the jail (excluded files, `.git`,
//! links out of the folder, `..` forms, other roots: all "not found", never a real path);
//! file operations, git, terminals, language servers, agents, replace and the remote
//! documents channel are refused; the two collaboration channels reach the app; at most
//! 16 channels.
#![cfg(unix)]

use ferrum_collab::gateway::{CollabChannel, Gateway, GatewayConfig, GatewayEvent, MAX_CHANNELS, PlatformResolve};
use ferrum_collab::jail::{DEFAULT_EXCLUDES, Jail, Rules};
use ferrum_remote_proto::frame::CONTROL;
use ferrum_remote_proto::msg::{self as m, Msg, code};
use ferrum_remote_proto::{Handler, Link, LinkOptions, RemotePath};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

struct Inbox {
    msgs: Mutex<Vec<(u32, Msg)>>,
    cv: Condvar,
    /// Grant no credit (a guest that stops reading).
    stall: std::sync::atomic::AtomicBool,
}

impl Handler for Inbox {
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32) {
        if !self.stall.load(std::sync::atomic::Ordering::SeqCst) {
            link.consumed(chan, size);
        }
        self.msgs.lock().unwrap().push((chan, msg));
        self.cv.notify_all();
    }
    fn closed(&self, _reason: &str) {
        self.cv.notify_all();
    }
}

struct Client {
    link: Link,
    inbox: Arc<Inbox>,
    sock: TcpStream,
}

impl Client {
    fn send(&self, chan: u32, msg: impl Into<Msg>) {
        assert!(self.link.send(chan, &msg.into()));
    }

    /// The first message on `chan` that `f` accepts (removed from the inbox).
    fn wait<T>(&self, chan: u32, what: &str, f: impl Fn(&Msg) -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut g = self.inbox.msgs.lock().unwrap();
        loop {
            if let Some(i) = g.iter().position(|(c, m)| *c == chan && f(m).is_some()) {
                let (_, msg) = g.remove(i);
                return f(&msg).unwrap();
            }
            let now = Instant::now();
            assert!(now < deadline, "timed out waiting for {what} on channel {chan}; inbox: {:?}", g.iter().map(|(c, m)| (*c, m.name())).collect::<Vec<_>>());
            g = self.inbox.cv.wait_timeout(g, deadline - now).unwrap().0;
        }
    }

    fn error(&self, chan: u32, id: u64) -> m::Error {
        self.wait(chan, "an error", |x| match x {
            Msg::Error(e) if e.id == id => Some(e.clone()),
            _ => None,
        })
    }

    fn channel_error(&self, chan: u32) -> m::ChannelError {
        self.wait(chan, "a channel error", |x| match x {
            Msg::ChannelError(e) => Some(e.clone()),
            _ => None,
        })
    }
}

struct Env {
    _dir: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
    gw: Gateway,
    client: Client,
    woke: Arc<std::sync::atomic::AtomicUsize>,
}

fn rp(s: &str) -> RemotePath {
    RemotePath::parse(s).unwrap()
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let root = base.join("proj");
    let outside = base.join("outside");
    for d in [root.join("src"), root.join(".git"), root.join("keys"), outside.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(root.join("src/main.rs"), "fn main() { /* needle */ }\n").unwrap();
    std::fs::write(root.join("notes.txt"), "a needle\n").unwrap();
    std::fs::write(root.join(".env"), "TOKEN=needle\n").unwrap();
    std::fs::write(root.join(".git/config"), "[core] needle\n").unwrap();
    std::fs::write(root.join("keys/server.pem"), "needle\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "host secret needle\n").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), root.join("leak.txt")).unwrap();
    std::os::unix::fs::symlink(root.join(".env"), root.join("env-link")).unwrap();
    let excludes: Vec<String> = DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect();
    let jail = Jail::new(root.clone(), "proj", &excludes, Rules::host()).unwrap();
    let cfg = GatewayConfig { jail: Arc::new(jail), resolve: Arc::new(PlatformResolve), version: "test".into(), max_channels: MAX_CHANNELS, relay: None };
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (s, _) = l.accept().unwrap();
    let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let w2 = woke.clone();
    let gw = Gateway::start(s.try_clone().unwrap(), s, cfg, Arc::new(move || {
        w2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }))
    .unwrap();
    let inbox = Arc::new(Inbox { msgs: Mutex::new(Vec::new()), cv: Condvar::new(), stall: std::sync::atomic::AtomicBool::new(false) });
    let link = Link::start(c.try_clone().unwrap(), c.try_clone().unwrap(), inbox.clone(), LinkOptions::default()).unwrap();
    Env { _dir: dir, root, outside, gw, client: Client { link, inbox, sock: c }, woke }
}

#[test]
fn welcome_announces_only_the_guest_capabilities() {
    let e = env();
    e.client.send(CONTROL, m::Hello { proto: 13, min_compat: 1, build_id: "t".into(), version: "t".into(), caps: vec![] });
    let w = e.client.wait(CONTROL, "Welcome", |x| match x {
        Msg::Welcome(w) => Some(w.clone()),
        _ => None,
    });
    assert_eq!(w.caps, ["tree", "watcher", "finder", "search", "collab"]);
    assert_eq!(w.pid, 0, "the host's pid is not the guest's business");
    // The environment is fixed and minimal: home is the virtual root.
    e.client.send(CONTROL, m::EnvQuery { id: 7 });
    let env = e.client.wait(CONTROL, "EnvInfo", |x| match x {
        Msg::EnvInfo(i) if i.id == 7 => Some(i.clone()),
        _ => None,
    });
    assert_eq!(env.home, rp("/proj"));
    assert!(env.shell.is_empty() && env.user.is_empty() && env.path.is_empty());
    // Requests outside the allow-list.
    e.client.send(CONTROL, m::SettingsQuery { id: 8, root: rp("/proj") });
    assert_eq!(e.client.error(CONTROL, 8).code, code::UNSUPPORTED);
    e.client.send(CONTROL, m::MkTemp { id: 9, prefix: "x".into() });
    assert_eq!(e.client.error(CONTROL, 9).code, code::UNSUPPORTED);
    // A guest cannot shut the host down: nothing happens, the link stays.
    e.client.send(CONTROL, m::Shutdown {});
    e.client.send(CONTROL, m::Ping { id: 10, payload: ferrum_remote_proto::wire::Bytes(vec![1]) });
    e.client.wait(CONTROL, "Pong", |x| matches!(x, Msg::Pong(p) if p.id == 10).then_some(()));
    assert!(!e.gw.is_closed());
}

#[test]
fn path_queries_go_through_the_jail() {
    let e = env();
    let q = |id: u64, p: &str| e.client.send(CONTROL, m::PathQuery { id, path: rp(p), canonicalize: true });
    q(1, "/proj/src/main.rs");
    let info = e.client.wait(CONTROL, "PathInfo", |x| match x {
        Msg::PathInfo(i) if i.id == 1 => Some(i.clone()),
        _ => None,
    });
    assert_eq!((info.kind, info.canonical.clone()), (1, Some(rp("/proj/src/main.rs"))));
    assert!(!info.ident && info.dev == 0 && info.ino == 0 && info.stamp.is_none(), "no host identity: {info:?}");
    q(2, "/proj");
    let info = e.client.wait(CONTROL, "PathInfo", |x| match x {
        Msg::PathInfo(i) if i.id == 2 => Some(i.clone()),
        _ => None,
    });
    assert_eq!((info.kind, info.canonical), (2, Some(rp("/proj"))));
    for (id, p) in [
        (10, "/proj/.env"),
        (11, "/proj/.git/config"),
        (12, "/proj/.git"),
        (13, "/proj/keys/server.pem"),
        (14, "/proj/out/secret.txt"),
        (15, "/proj/leak.txt"),
        (16, "/proj/env-link"),
        (17, "/proj/../outside/secret.txt"),
        (18, "/proj/src/../../outside"),
        (19, "/outside/secret.txt"),
        (20, "/proj/"),
        (21, "/proj/missing.txt"),
    ] {
        q(id, p);
        let err = e.client.error(CONTROL, id);
        assert_eq!((err.code, err.message.as_str()), (code::NOT_FOUND, "not found"), "{p}");
    }
    let real = e.outside.to_string_lossy().into_owned();
    let all = format!("{:?}", e.client.inbox.msgs.lock().unwrap());
    assert!(!all.contains(&real), "a real host path reached the guest");
}

#[test]
fn listings_hide_what_guests_may_not_see() {
    let e = env();
    let tree = 3;
    e.client.send(tree, m::OpenTree { root: rp("/proj"), excludes: vec![], use_trash: true });
    let list = |id: u64, dir: &str| {
        e.client.send(tree, m::ListDir { id, dir: rp(dir), parent_ignored: false, limit: 1000 });
        e.client.wait(tree, "Listing", |x| match x {
            Msg::Listing(l) if l.id == id => Some(l.clone()),
            _ => None,
        })
    };
    let l = list(1, "/proj");
    let names: Vec<String> = l.entries.iter().map(|x| String::from_utf8_lossy(&x.name.0).into_owned()).collect();
    assert_eq!(l.error, None);
    for n in ["src", "notes.txt", "out", "leak.txt", "env-link"] {
        assert!(names.contains(&n.to_string()), "{n} listed: {names:?}");
    }
    for n in [".env", ".git"] {
        assert!(!names.contains(&n.to_string()), "{n} hidden: {names:?}");
    }
    let keys = list(2, "/proj/keys");
    assert!(keys.entries.is_empty(), "server.pem hidden: {keys:?}");
    for (id, dir) in [(3, "/proj/.git"), (4, "/proj/out"), (5, "/proj/../outside"), (6, "/outside")] {
        let l = list(id, dir);
        assert_eq!((l.entries.len(), l.error.as_deref()), (0, Some("not found")), "{dir}");
    }
    // Guests cannot change files and folders.
    e.client.send(tree, m::FileOp { id: 40, op: m::FileOpKind::Delete, path: rp("/proj/notes.txt"), dest: None, new_name: None, permanent: true });
    let err = e.client.error(tree, 40);
    assert_eq!(err.code, code::REFUSED);
    assert_eq!(err.message, "Guests cannot change files and folders in this version.");
    assert!(e.root.join("notes.txt").exists());
}

#[test]
fn finder_and_search_results_are_filtered() {
    let e = env();
    let (finder, search) = (5, 7);
    e.client.send(finder, m::OpenFinder { root: rp("/proj"), limit: 100, server_events: false });
    e.client.send(finder, m::FinderQuery { query: String::new() });
    let deadline = Instant::now() + Duration::from_secs(20);
    let res = loop {
        let r = e.client.wait(finder, "FinderResults", |x| match x {
            Msg::FinderResults(r) => Some(r.clone()),
            _ => None,
        });
        if !r.indexing && !r.matches.is_empty() {
            break r;
        }
        assert!(Instant::now() < deadline);
    };
    let paths: Vec<String> = res.matches.iter().map(|x| x.path.display().into_owned()).collect();
    assert!(paths.contains(&"/proj/src/main.rs".to_string()), "{paths:?}");
    assert!(paths.iter().all(|p| p.starts_with("/proj/")), "virtual paths only: {paths:?}");
    for bad in [".env", ".git", ".pem", "secret.txt"] {
        assert!(!paths.iter().any(|p| p.contains(bad)), "{bad} found: {paths:?}");
    }
    e.client.send(
        search,
        m::OpenSearch {
            root: rp("/proj"),
            query: m::SearchQueryW { pattern: "needle".into(), regex: false, case_sensitive: false, whole_word: false, include_globs: vec![], exclude_globs: vec![], max_results: 1000 },
        },
    );
    let done = e.client.wait(search, "SearchDone", |x| match x {
        Msg::SearchDone(d) => Some(d.clone()),
        _ => None,
    });
    let files: Vec<String> = e
        .client
        .inbox
        .msgs
        .lock()
        .unwrap()
        .iter()
        .filter(|(c, _)| *c == search)
        .filter_map(|(_, x)| match x {
            Msg::SearchFiles(f) => Some(f.files.iter().map(|f| f.path.display().into_owned()).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(files.contains(&"/proj/src/main.rs".to_string()) && files.contains(&"/proj/notes.txt".to_string()), "{files:?}");
    for bad in [".env", ".git", ".pem", "secret"] {
        assert!(!files.iter().any(|p| p.contains(bad)), "{bad} searched: {files:?}");
    }
    assert_eq!(done.files_with_matches as usize, files.len(), "the totals count only what the guest saw");
    // A finder or search rooted elsewhere does not open.
    e.client.send(11, m::OpenSearch { root: rp("/proj/../outside"), query: m::SearchQueryW { pattern: "x".into(), regex: false, case_sensitive: false, whole_word: false, include_globs: vec![], exclude_globs: vec![], max_results: 10 } });
    assert_eq!(e.client.channel_error(11).code, code::NOT_FOUND);
}

#[test]
fn other_services_are_refused() {
    let e = env();
    let opens: Vec<Msg> = vec![
        m::OpenGit { dir: rp("/proj"), watch: false, trusted: true, server_events: false }.into(),
        m::OpenFs {}.into(),
        m::OpenLsp {}.into(),
        m::OpenReplace { files: vec![rp("/proj/notes.txt")], query: m::SearchQueryW { pattern: "needle".into(), regex: false, case_sensitive: false, whole_word: false, include_globs: vec![], exclude_globs: vec![], max_results: 1 }, replacement: "x".into() }.into(),
    ];
    for (i, o) in opens.into_iter().enumerate() {
        let chan = 100 + i as u32;
        let name = o.name();
        e.client.send(chan, o);
        assert_eq!(e.client.channel_error(chan).code, code::UNSUPPORTED, "{name}");
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(std::fs::read_to_string(e.root.join("notes.txt")).unwrap(), "a needle\n", "nothing replaced");
}

#[test]
fn collaboration_channels_reach_the_app_and_the_end_is_reported() {
    let e = env();
    e.client.send(21, m::OpenCollabSession {});
    e.client.send(23, m::OpenCollabDocs {});
    e.client.wait(21, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    e.client.wait(23, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    // A second session channel is refused.
    e.client.send(25, m::OpenCollabSession {});
    assert_eq!(e.client.channel_error(25).code, code::INVALID);
    e.client.send(21, m::Leave {});
    e.client.send(23, m::DocOpen { id: 1, path: rp("/proj/notes.txt") });
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got = Vec::new();
    while got.len() < 4 && Instant::now() < deadline {
        got.extend(e.gw.poll());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(matches!(&got[0], GatewayEvent::Opened(CollabChannel::Session)), "{got:?}");
    assert!(matches!(&got[1], GatewayEvent::Opened(CollabChannel::Docs)), "{got:?}");
    assert!(matches!(&got[2], GatewayEvent::Message(CollabChannel::Session, Msg::Leave(_), _)), "{got:?}");
    assert!(matches!(&got[3], GatewayEvent::Message(CollabChannel::Docs, Msg::DocOpen(o), _) if o.id == 1), "{got:?}");
    assert!(e.woke.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    // The app answers on its channels.
    assert!(e.gw.send(CollabChannel::Session, &Msg::SessionEnded(m::SessionEnded { reason: 1 })));
    e.client.wait(21, "SessionEnded", |x| matches!(x, Msg::SessionEnded(_)).then_some(()));
    // The guest goes away: reported once.
    e.client.link.close("bye");
    let _ = e.client.sock.shutdown(std::net::Shutdown::Both);
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut closed = 0;
    while Instant::now() < deadline && closed == 0 {
        closed += e.gw.poll().iter().filter(|x| matches!(x, GatewayEvent::Closed(_))).count();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(closed, 1);
    std::thread::sleep(Duration::from_millis(50));
    assert!(e.gw.poll().is_empty());
}

#[test]
fn at_most_sixteen_channels() {
    let e = env();
    // (Trees: watchers, finders and searches per guest below 16.)
    for i in 0..MAX_CHANNELS as u32 {
        e.client.send(1000 + i, m::OpenTree { root: rp("/proj"), excludes: vec![], use_trash: true });
        e.client.wait(1000 + i, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    }
    e.client.send(2000, m::OpenTree { root: rp("/proj"), excludes: vec![], use_trash: true });
    assert_eq!(e.client.channel_error(2000).code, code::BUSY);
}

#[test]
fn watcher_events_are_virtual_and_filtered() {
    let e = env();
    let w = 9;
    e.client.send(w, m::OpenWatcher { debounce_ms: 20 });
    e.client.send(w, m::Watch { target: 0, on: true, path: rp("/proj") });
    // A watch of a refused path is silently ignored.
    e.client.send(w, m::Watch { target: 0, on: true, path: rp("/proj/out") });
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(e.root.join(".env.local"), "x").unwrap();
    std::fs::write(e.outside.join("new.txt"), "x").unwrap();
    std::fs::write(e.root.join("fresh.txt"), "x").unwrap();
    let ev = e.client.wait(w, "FsEvents with fresh.txt", |x| match x {
        Msg::FsEvents(f) if f.events.iter().any(|v| v.path == rp("/proj/fresh.txt")) => Some(f.clone()),
        _ => None,
    });
    std::thread::sleep(Duration::from_millis(300));
    let all = format!("{ev:?} {:?}", e.client.inbox.msgs.lock().unwrap());
    assert!(!all.contains(".env.local") && !all.contains("new.txt"), "{all}");
}

fn search_q(pattern: &str, include: &[&str], max_results: u64) -> m::SearchQueryW {
    m::SearchQueryW { pattern: pattern.into(), regex: true, case_sensitive: true, whole_word: false, include_globs: include.iter().map(|s| s.to_string()).collect(), exclude_globs: vec![], max_results }
}

fn search_done(e: &Env, chan: u32, q: m::SearchQueryW) -> m::SearchDone {
    e.client.send(chan, m::OpenSearch { root: rp("/proj"), query: q });
    e.client.wait(chan, "SearchDone", |x| match x {
        Msg::SearchDone(d) => Some(d.clone()),
        _ => None,
    })
}

/// An excluded file is never opened by a guest's search, whatever its
/// include globs say. Before, `**/.env` searched `.env` and `SearchDone.truncated` with
/// `max_results` 0 told whether its content matched: a guest read it one probe at a time.
#[test]
fn search_never_reads_excluded_files() {
    let e = env();
    let yes = search_done(&e, 31, search_q("^TOKEN=n", &["**/.env", ".env", "**/*.pem"], 0));
    let no = search_done(&e, 33, search_q("^TOKEN=z", &["**/.env", ".env", "**/*.pem"], 0));
    assert_eq!(yes, no, "the answer must not depend on an excluded file's content");
    assert!(!yes.truncated && yes.files_with_matches == 0, "{yes:?}");
    // The same through a link inside the root that points at it.
    let l = search_done(&e, 35, search_q("TOKEN", &["env-link"], 0));
    assert!(!l.truncated && l.files_with_matches == 0, "{l:?}");
}

/// `FinderApply` cannot make the finder walk a link out of the root.
#[test]
fn finder_apply_does_not_follow_links_out_of_the_root() {
    let e = env();
    std::fs::create_dir_all(e.outside.join("sub")).unwrap();
    std::fs::write(e.outside.join("sub/hostonly-name.txt"), "x").unwrap();
    let f = 41;
    e.client.send(f, m::OpenFinder { root: rp("/proj"), limit: 100, server_events: false });
    e.client.send(f, m::FinderQuery { query: "hostonly".into() });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = e.client.wait(f, "FinderResults", |x| match x {
            Msg::FinderResults(r) => Some(r.clone()),
            _ => None,
        });
        if !r.indexing {
            break;
        }
        assert!(Instant::now() < deadline);
    }
    e.client.send(f, m::FinderApply { events: vec![m::FsEventW { path: rp("/proj/out/sub"), kind: m::FsKind::Created }, m::FsEventW { path: rp("/proj/out"), kind: m::FsKind::Created }] });
    e.client.send(f, m::FinderQuery { query: "hostonly-name".into() });
    std::thread::sleep(Duration::from_millis(800));
    e.client.send(f, m::FinderQuery { query: "hostonly-name.txt".into() });
    std::thread::sleep(Duration::from_millis(500));
    let found: Vec<String> = e
        .client
        .inbox
        .msgs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, x)| match x {
            Msg::FinderResults(r) => Some(r.matches.iter().map(|m| m.path.display().into_owned()).collect::<Vec<_>>()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(!found.iter().any(|p| p.contains("hostonly")), "a file outside the root reached the guest: {found:?}");
}

/// Watches are bounded per channel, and a path that does not exist is not
/// watched: 20 000 `Watch`es of missing directories cost the host nothing lasting, and a
/// real watch afterwards still reports at once.
#[test]
fn watches_are_bounded() {
    let e = env();
    let w = 43;
    e.client.send(w, m::OpenWatcher { debounce_ms: 20 });
    for i in 0..20_000 {
        e.client.send(w, m::Watch { target: 0, on: true, path: rp(&format!("/proj/missing/d{i}")) });
    }
    e.client.send(w, m::Watch { target: 0, on: true, path: rp("/proj/src") });
    // Once the worker took them all (a ping on the same channel order is not available, so
    // write until the event comes), the real watch reports.
    let t = Instant::now();
    let mut i = 0;
    loop {
        std::fs::write(e.root.join(format!("src/late{i}.rs")), "x").unwrap();
        i += 1;
        std::thread::sleep(Duration::from_millis(200));
        let got = e.client.inbox.msgs.lock().unwrap().iter().any(|(c, x)| *c == w && matches!(x, Msg::FsEvents(f) if f.events.iter().any(|v| v.path.display().contains("/proj/src/late"))));
        if got {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "no event after {:?}", t.elapsed());
    }
}

/// and watchers bounded per guest): a second search ends the first; a third finder and a
/// fifth watcher are refused.
#[test]
fn per_guest_service_bounds() {
    let e = env();
    e.client.send(51, m::OpenSearch { root: rp("/proj"), query: search_q("needle", &[], 1000) });
    e.client.wait(51, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    e.client.send(53, m::OpenSearch { root: rp("/proj"), query: search_q("needle", &[], 1000) });
    e.client.wait(51, "Closed (replaced)", |x| matches!(x, Msg::Closed(_)).then_some(()));
    e.client.wait(53, "SearchDone", |x| matches!(x, Msg::SearchDone(_)).then_some(()));
    for c in [61, 63] {
        e.client.send(c, m::OpenFinder { root: rp("/proj"), limit: 10, server_events: false });
        e.client.wait(c, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    }
    e.client.send(65, m::OpenFinder { root: rp("/proj"), limit: 10, server_events: false });
    assert_eq!(e.client.channel_error(65).code, code::BUSY);
    for c in [71, 73, 75, 77] {
        e.client.send(c, m::OpenWatcher { debounce_ms: 50 });
        e.client.wait(c, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    }
    e.client.send(79, m::OpenWatcher { debounce_ms: 50 });
    assert_eq!(e.client.channel_error(79).code, code::BUSY);
}

/// its documents channel leaves the host's sender thread waiting in `send_blocking`; that
/// wait must not hold the gateway's channel map, or every other call (the UI thread's
/// `consumed` and `send`, the link reader's handling of the guest's messages) waits too
/// and the host's window freezes.
#[test]
fn a_stuck_documents_channel_blocks_nothing_else() {
    let e = env();
    e.client.send(21, m::OpenCollabSession {});
    e.client.send(23, m::OpenCollabDocs {});
    e.client.wait(21, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    e.client.wait(23, "Opened", |x| matches!(x, Msg::Opened(_)).then_some(()));
    e.client.inbox.stall.store(true, std::sync::atomic::Ordering::SeqCst);
    let chunk = Msg::DocSnap(m::DocSnap { doc: 1, generation: 1, data: "x".repeat(256 << 10) });
    std::thread::scope(|s| {
        let gw = &e.gw;
        let stuck = s.spawn(move || {
            // Until the window is full and the call waits (it ends when the link closes).
            while gw.send_blocking(CollabChannel::Docs, &chunk) {}
        });
        std::thread::sleep(Duration::from_millis(500));
        assert!(!stuck.is_finished(), "the documents channel is stuck");
        let t = Instant::now();
        assert!(e.gw.send(CollabChannel::Session, &Msg::Notice(m::Notice { code: 1, text: "still here".into() })));
        e.gw.consumed(CollabChannel::Docs, 1);
        assert!(e.gw.has(CollabChannel::Session));
        assert!(t.elapsed() < Duration::from_millis(200), "blocked for {:?}", t.elapsed());
        e.gw.close("done");
    });
}
