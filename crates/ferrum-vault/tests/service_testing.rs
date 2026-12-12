//! Testing connections inside the service: one test,
//! a bulk test with progress and cancel, Save and Test (and Save Anyway), a locked vault and
//! results for rows that vanished. No real network: the catalogs fixture on 127.0.0.1.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{CatalogKey, Fault, FakeServer, Script};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Instance, LastTest, Reference, Template};
use ferrum_vault::secret::{SecretSource, SecretValue};
use ferrum_vault::service::*;
use ferrum_vault::store::VaultDir;
use ferrum_vault::vault_file::{KdfParams, Unlock, VAULT_FILE, VaultFile};

const CSV: &str = include_str!("fixtures/catalogs-keys.csv");
const PASS: &str = "correct horse battery staple";

fn config(dir: &Path, ks: Arc<MemoryKeyStore>) -> ServiceConfig {
    ServiceConfig {
        config_dir: dir.to_path_buf(),
        keystore: ks,
        clock: Arc::new(SystemClock::new()),
        wall: std::sync::Arc::new(std::time::SystemTime::now), // (the new ServiceConfig member wall)
        kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
        protection_switch: false, // (the new ServiceConfig member; no switch here)
        os_roots: false,
        version: "test".into(),
        user_key: None,
    }
}

fn template(origin: &str, per_second: u32) -> Template {
    serde_json::from_value(serde_json::json!({
        "name": "catalogs",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "test": {"method": "GET", "path": "/echo", "expect": "200-299"},
        "limits": {"per_second": per_second, "concurrent": 8}
    }))
    .unwrap()
}

fn reference_of(k: &CatalogKey) -> Reference {
    Reference::parse(&format!("catalogs/{}/{}", k.project, k.env)).unwrap()
}

/// `k`'s reference with `pair`'s values.
fn save_as(k: &CatalogKey, pair: &CatalogKey, test_first: bool) -> Command {
    Command::SaveInstance {
        based_on: None, // The new member (the digest of the entry the form opened on)
        instance: Instance::new(&reference_of(k)),
        secrets: vec![
            ("public_key".into(), SecretValue::from_str_copy(&pair.public_key)),
            ("secret_key".into(), SecretValue::from_str_copy(&pair.secret_key)),
        ],
        keep_previous: false,
        seen: None, test_first,
    }
}

struct Fixture {
    _d: tempfile::TempDir,
    cfg: PathBuf,
    ks: Arc<MemoryKeyStore>,
    server: FakeServer,
    keys: Vec<CatalogKey>,
    s: Service,
    rx: Receiver<Event>,
    woke: Arc<AtomicUsize>,
    last: Option<Arc<Snapshot>>,
    /// Every `TestProgress` seen, in order.
    progress: Vec<(u64, usize, usize, usize)>,
    /// `Finished` events for other ids that arrived while waiting for one.
    early: Vec<(u64, Result<Outcome, Failure>)>,
}

impl Fixture {
    fn new(ks: MemoryKeyStore, script: impl FnOnce(&mut Script)) -> Fixture {
        let (mut sc, keys) = Script::catalogs(CSV);
        script(&mut sc);
        let server = FakeServer::start(sc).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        let ks = Arc::new(ks);
        let (s, rx, woke) = start(&cfg, ks.clone());
        let mut f = Fixture { _d: d, cfg, ks, server, keys, s, rx, woke, last: None, progress: Vec::new(), early: Vec::new() };
        f.run(Command::Load).unwrap();
        let t = template(&f.server.origin(), 100);
        f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        f
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        self.wait(id)
    }

    fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
        if let Some(i) = self.early.iter().position(|(got, _)| *got == id) {
            return self.early.remove(i).1;
        }
        loop {
            match self.rx.recv_timeout(Duration::from_secs(20)).expect("no event within 20 s") {
                Event::Snapshot(s) => {
                    if let Some(old) = &self.last {
                        assert!(s.rev > old.rev, "snapshots go forward");
                    }
                    self.last = Some(s);
                }
                Event::TestProgress { run, done, total, failed } => self.progress.push((run, done, total, failed)),
                Event::Finished { id: got, result } if got == id => return result,
                Event::Finished { id: got, result } => self.early.push((got, result)),
                Event::HubRecord { .. } => {} // (the new event; no hub call here)
            }
        }
    }

    /// Save the first `n` keys (no test).
    fn save_keys(&mut self, n: usize) -> Vec<Reference> {
        let keys = self.keys[..n].to_vec();
        for k in &keys {
            self.run(save_as(k, k, false)).unwrap();
        }
        keys.iter().map(reference_of).collect()
    }

    fn snap(&self) -> &Snapshot {
        self.last.as_ref().expect("a snapshot")
    }

    fn last_test(&self, r: &Reference) -> Option<LastTest> {
        self.snap().connections.instance(r).expect("the instance").last_test.clone()
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }
}

fn start(dir: &Path, ks: Arc<MemoryKeyStore>) -> (Service, Receiver<Event>, Arc<AtomicUsize>) {
    let woke = Arc::new(AtomicUsize::new(0));
    let w = woke.clone();
    let (s, rx) = Service::start(config(dir, ks), Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    (s, rx, woke)
}

fn tests_outcome(r: Result<Outcome, Failure>) -> (usize, usize, bool) {
    match r {
        Ok(Outcome::Tests { done, failed, cancelled }) => (done, failed, cancelled),
        r => panic!("expected Tests, got {r:?}"),
    }
}

#[test]
fn a_test_records_the_status_and_writes_a_test_log_line() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let refs = f.save_keys(1);
    assert!(f.server.requests().is_empty(), "a plain save sends nothing");
    assert_eq!(tests_outcome(f.run(Command::Test { refs: refs.clone() })), (1, 0, false));
    let lt = f.last_test(&refs[0]).expect("last_test");
    assert_eq!(lt.status, Some(200));
    assert!(lt.ok, "{lt:?}");
    assert_eq!(lt.error, None);
    assert!(lt.ms.is_some());
    assert_eq!(f.server.requests().len(), 1);
    assert_eq!(f.server.requests()[0].target, format!("/p/{}/{}/echo", f.keys[0].project, f.keys[0].env));
    // Saved to connections.json, too.
    let on_disk = std::fs::read_to_string(f.root().join("connections.json")).unwrap();
    assert!(on_disk.contains("last_test"), "{on_disk}");
    let log = std::fs::read_to_string(f.root().join("log").join("catalogs.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    let line: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(line["who"], "test");
    assert!(!log.contains("canary"), "{log}");
    assert!(!format!("{:?}", f.snap()).contains("canary"));
}

#[test]
fn a_wrong_key_is_401_and_a_dead_port_is_could_not_connect() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let (a, b) = (f.keys[0].clone(), f.keys[1].clone());
    f.run(save_as(&a, &b, false)).unwrap();
    assert_eq!(tests_outcome(f.run(Command::Test { refs: vec![reference_of(&a)] })), (1, 1, false));
    let lt = f.last_test(&reference_of(&a)).unwrap();
    assert!(!lt.ok);
    assert_eq!(lt.status, Some(401));
    // A closed port.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut inst = Instance::new(&reference_of(&b));
    inst.base_url = Some(format!("http://127.0.0.1:{port}/p/{{project}}/{{env}}"));
    let Command::SaveInstance { based_on: None, secrets, .. } = save_as(&b, &b, false) else { unreachable!() }; // The new based_on member
    f.run(Command::SaveInstance { based_on: None, instance: inst, secrets, keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
    assert_eq!(tests_outcome(f.run(Command::Test { refs: vec![reference_of(&b)] })), (1, 1, false));
    let lt = f.last_test(&reference_of(&b)).unwrap();
    assert!(!lt.ok);
    assert_eq!(lt.status, None);
    assert_eq!(lt.error.as_deref(), Some("could not connect"));
    // A template without a test request.
    let mut t = template(&f.server.origin(), 100);
    t.test = None;
    f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    let e = f.run(Command::Test { refs: vec![reference_of(&a)] }).unwrap_err();
    assert_eq!(e.code, FailureCode::Invalid);
    assert_eq!(e.message, "This template has no test request.");
}

#[test]
fn a_bulk_test_reports_progress_and_sends_one_request_each() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let refs = f.save_keys(30);
    let id = f.s.send(Command::Test { refs: refs.clone() });
    assert_eq!(tests_outcome(f.wait(id)), (30, 0, false));
    let last = *f.progress.last().expect("progress");
    assert_eq!(last, (id, 30, 30, 0));
    assert!(f.progress.iter().all(|p| p.0 == id && p.2 == 30));
    assert!(f.progress.windows(2).all(|w| w[0].1 <= w[1].1), "progress goes forward");
    assert_eq!(f.server.requests().len(), 30);
    for r in &refs {
        assert_eq!(f.last_test(r).unwrap().status, Some(200), "{r}");
    }
}

#[test]
fn cancel_stops_a_bulk_test() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let t = template(&f.server.origin(), 5);
    f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    let refs = f.save_keys(60);
    let id = f.s.send(Command::Test { refs });
    // Wait for the first progress, then cancel.
    loop {
        match f.rx.recv_timeout(Duration::from_secs(20)).expect("progress") {
            Event::TestProgress { run, .. } => {
                assert_eq!(run, id);
                break;
            }
            Event::Snapshot(s) => f.last = Some(s),
            e => panic!("{e:?}"),
        }
    }
    let cancel = f.s.send(Command::CancelTests { run: id });
    let mut cancelled = None;
    let mut result = None;
    while cancelled.is_none() || result.is_none() {
        match f.rx.recv_timeout(Duration::from_secs(20)).expect("an event") {
            Event::Finished { id: got, result: r } if got == cancel => cancelled = Some(r),
            Event::Finished { id: got, result: r } if got == id => result = Some(r),
            _ => {}
        }
    }
    assert!(matches!(cancelled, Some(Ok(Outcome::Done))));
    let (done, _, was) = tests_outcome(result.unwrap());
    assert!(was);
    assert!(done < 60, "{done}");
    assert!(f.server.requests().len() < 60, "{}", f.server.requests().len());
}

#[test]
fn save_and_test_keeps_failing_keys_out() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let (a, b) = (f.keys[0].clone(), f.keys[1].clone());
    match f.run(save_as(&a, &b, true)) {
        Ok(Outcome::TestFailed { test, .. }) => {
            assert!(!test.ok);
            assert_eq!(test.status, Some(401));
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(f.server.requests().len(), 1, "the test ran");
    assert!(f.snap().connections.instance(&reference_of(&a)).is_none());
    assert!(!f.root().join(VAULT_FILE).exists(), "nothing was written");
    // The right pair is saved, with the passing test.
    assert!(matches!(f.run(save_as(&a, &a, true)), Ok(Outcome::Done)));
    let inst = f.snap().connections.instance(&reference_of(&a)).unwrap().clone();
    assert_eq!(inst.fields_set.len(), 2);
    let lt = inst.last_test.expect("Save and Test records the test");
    assert!(lt.ok);
    assert_eq!(lt.status, Some(200));
    assert!(f.root().join(VAULT_FILE).exists());
    assert!(!format!("{:?}", f.snap()).contains("canary"));
}

#[test]
fn save_anyway_writes_the_kept_values() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let (a, b) = (f.keys[0].clone(), f.keys[1].clone());
    let pending = match f.run(save_as(&a, &b, true)) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        r => panic!("{r:?}"),
    };
    assert!(matches!(f.run(Command::ResolvePending { pending, save: true }), Ok(Outcome::Done)));
    let inst = f.snap().connections.instance(&reference_of(&a)).unwrap().clone();
    assert_eq!(inst.fields_set["public_key"].len, b.public_key.len());
    assert_eq!(inst.fields_set["secret_key"].len, b.secret_key.len());
    let lt = inst.last_test.expect("Save Anyway records the failing test");
    assert!(!lt.ok);
    assert_eq!(lt.status, Some(401));
    // One write: the new vault's generation 0, then 1.
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*f.ks)).unwrap();
    assert_eq!(v.generation(), 1);
    assert_eq!(v.len(), 2);
    // The pending values are gone with the save.
    assert_eq!(f.run(Command::ResolvePending { pending, save: true }).unwrap_err().code, FailureCode::Gone);
}

#[test]
fn declining_wipes_them() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let (a, b) = (f.keys[0].clone(), f.keys[1].clone());
    let pending = match f.run(save_as(&a, &b, true)) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        r => panic!("{r:?}"),
    };
    assert!(matches!(f.run(Command::ResolvePending { pending, save: false }), Ok(Outcome::Done)));
    assert!(f.snap().connections.instance(&reference_of(&a)).is_none());
    assert_eq!(f.run(Command::ResolvePending { pending, save: true }).unwrap_err().code, FailureCode::Gone);
    assert!(!f.root().join(VAULT_FILE).exists());
    // A newer pending save, and Lock, wipe an older one.
    let old = match f.run(save_as(&a, &b, true)) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        r => panic!("{r:?}"),
    };
    let new = match f.run(save_as(&b, &a, true)) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        r => panic!("{r:?}"),
    };
    assert_eq!(f.run(Command::ResolvePending { pending: old, save: true }).unwrap_err().code, FailureCode::Gone);
    f.run(Command::Lock).unwrap();
    assert_eq!(f.run(Command::ResolvePending { pending: new, save: true }).unwrap_err().code, FailureCode::Gone);
    assert!(f.snap().connections.instances.is_empty());
}

#[test]
fn a_locked_vault_fails_once_and_sends_nothing() {
    let mut f = Fixture::new(MemoryKeyStore::unavailable("no keyring"), |_| {});
    f.run(Command::SetPassphrase { new: SecretValue::from_str_copy(PASS) }).unwrap();
    let refs = f.save_keys(30);
    // A second window: its vault is locked.
    let (s, rx, _) = start(&f.cfg, f.ks.clone());
    let id = s.send(Command::Load);
    let mut events = Vec::new();
    let mut finished = Vec::new();
    let test = s.send(Command::Test { refs: refs.clone() });
    while finished.len() < 2 {
        match rx.recv_timeout(Duration::from_secs(10)).expect("an event") {
            Event::Finished { id: got, result } => finished.push((got, result)),
            e => events.push(e),
        }
    }
    assert_eq!(finished[0].0, id);
    assert_eq!(finished[1].0, test);
    let e = finished.pop().unwrap().1.unwrap_err();
    assert_eq!(e.code, FailureCode::VaultLocked);
    assert_eq!(e.message, "the vault is locked");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "one message, nothing after");
    assert!(!events.iter().any(|e| matches!(e, Event::TestProgress { .. })));
    let snap = events.iter().rev().find_map(|e| match e {
        Event::Snapshot(s) => Some(s.clone()),
        _ => None,
    });
    let snap = snap.expect("Load sends a snapshot");
    assert_eq!(snap.vault, VaultState::Locked);
    for r in &refs {
        assert_eq!(snap.connections.instance(r).unwrap().last_test, None, "{r} unchanged");
    }
    assert!(f.server.requests().is_empty());
}

#[test]
fn a_result_for_a_deleted_instance_is_dropped() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    // keys[0] is catalog/stage; keys[3] is another project.
    let slow = f.keys[0].project.clone();
    assert_ne!(f.keys[3].project, slow);
    f.server.set_script({
        let (mut sc, _) = Script::catalogs(CSV);
        sc.faults.insert(slow, Fault { delay_ms: 300, ..Fault::default() });
        sc
    });
    let (a, other) = (f.keys[0].clone(), f.keys[3].clone());
    f.run(save_as(&a, &a, false)).unwrap();
    f.run(save_as(&other, &other, false)).unwrap();
    let id = f.s.send(Command::Test { refs: vec![reference_of(&a), reference_of(&other)] });
    let del = f.s.send(Command::DeleteInstance { reference: reference_of(&a) });
    assert!(matches!(f.wait(del), Ok(Outcome::Done)));
    let (done, _, cancelled) = tests_outcome(f.wait(id));
    assert_eq!(done, 2);
    assert!(!cancelled);
    assert!(f.snap().connections.instance(&reference_of(&a)).is_none(), "not recreated");
    assert_eq!(f.last_test(&reference_of(&other)).unwrap().status, Some(200));
    let on_disk = VaultDir::open(&f.cfg, &MemoryKeyStore::new()).unwrap().load_connections().unwrap();
    assert!(on_disk.instance(&reference_of(&a)).is_none(), "not written back");
    assert_eq!(on_disk.instances.len(), 1);
    // Deleting the template while its tests run: nothing comes back to life either.
    f.run(save_as(&a, &a, false)).unwrap();
    let id = f.s.send(Command::Test { refs: vec![reference_of(&a)] });
    f.run(Command::DeleteTemplate { name: "catalogs".into() }).unwrap();
    tests_outcome(f.wait(id));
    assert!(f.snap().connections.templates.is_empty());
    assert!(f.snap().connections.instances.is_empty());
}

#[test]
fn no_worker_is_left_after_a_run() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let refs = f.save_keys(10);
    assert_eq!(tests_outcome(f.run(Command::Test { refs })), (10, 0, false));
    let t = Instant::now();
    let mut seen = f.woke.load(Ordering::SeqCst);
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let now = f.woke.load(Ordering::SeqCst);
        if now == seen {
            break;
        }
        seen = now;
        assert!(t.elapsed() < Duration::from_secs(2), "the waker keeps being called");
    }
    assert!(f.rx.recv_timeout(Duration::from_millis(300)).is_err(), "no event after the run");
    assert_eq!(f.woke.load(Ordering::SeqCst), seen);
}

#[test]
fn a_stale_result_never_lands_on_new_keys() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let slow = f.keys[0].project.clone();
    f.server.set_script({
        let (mut sc, _) = Script::catalogs(CSV);
        sc.faults.insert(slow, Fault { delay_ms: 300, ..Fault::default() });
        sc
    });
    let (a, b) = (f.keys[0].clone(), f.keys[1].clone());
    f.run(save_as(&a, &a, false)).unwrap();
    // The run tests the right keys (a pass); meanwhile other keys are saved plainly.
    let id = f.s.send(Command::Test { refs: vec![reference_of(&a)] });
    assert!(matches!(f.run(save_as(&a, &b, false)), Ok(Outcome::Done)));
    tests_outcome(f.wait(id));
    assert_eq!(f.last_test(&reference_of(&a)), None, "the old keys' pass is not shown for the new ones");
    // A Save and Test of new keys during a run keeps its own result, not the run's.
    f.run(save_as(&a, &a, false)).unwrap();
    let id = f.s.send(Command::Test { refs: vec![reference_of(&a)] });
    let save = f.s.send(opened::opened(&f.cfg, save_as(&a, &b, true))); // Sent as a form opened on the files
    let pending = match f.wait(save) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        r => panic!("{r:?}"),
    };
    tests_outcome(f.wait(id));
    assert!(matches!(f.run(Command::ResolvePending { pending, save: true }), Ok(Outcome::Done)));
    let lt = f.last_test(&reference_of(&a)).unwrap();
    assert_eq!(lt.status, Some(401), "Save Anyway's failing test stays");
    // The same keys re-saved (same lengths, same day) still count as a change.
    f.run(save_as(&a, &a, false)).unwrap();
    let id = f.s.send(Command::Test { refs: vec![reference_of(&a)] });
    f.run(save_as(&a, &a, false)).unwrap();
    tests_outcome(f.wait(id));
    assert_eq!(f.last_test(&reference_of(&a)), None);
}
