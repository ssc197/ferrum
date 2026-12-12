//! The vault service thread: load, snapshots,
//! the vault's lifecycle, templates and instances.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrum_vault::engine::SystemClock;
use ferrum_vault::keystore::{MemoryKeyStore, Setup};
use ferrum_vault::model::{Instance, Reference, Template};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::*;
use ferrum_vault::store::{CONNECTIONS_FILE, VaultDir};
use ferrum_vault::secret::SecretSource;
use ferrum_vault::vault_file::{KdfParams, KeyKind, Unlock, VAULT_FILE, VaultFile};

const CANARY: &str = "sk-canary-0123456789";
const PASS: &str = "correct horse battery staple";

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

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

fn start(dir: &Path, ks: Arc<MemoryKeyStore>) -> (Service, Receiver<Event>, Arc<AtomicUsize>) {
    let woke = Arc::new(AtomicUsize::new(0));
    let w = woke.clone();
    let (s, rx) = Service::start(config(dir, ks), Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    (s, rx, woke)
}

/// Wait for `Finished { id }`, keeping the newest snapshot in `last`.
fn wait(rx: &Receiver<Event>, id: u64, last: &mut Option<Arc<Snapshot>>) -> Result<Outcome, Failure> {
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("no event within 10 s") {
            Event::Snapshot(s) => {
                if let Some(old) = last {
                    assert!(s.rev > old.rev, "snapshots go forward");
                }
                *last = Some(s);
            }
            Event::Finished { id: got, result } if got == id => return result,
            Event::Finished { .. } | Event::TestProgress { .. } => {}
            Event::HubRecord { .. } => {} // (the new event; no hub call here)
        }
    }
}

fn template() -> Template {
    serde_json::from_value(serde_json::json!({
        "name": "catalogs",
        "base_url": "https://example.invalid/p/{project}/{env}",
        "has_projects": true,
        "environments": [{"name": "stage"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"}
    }))
    .unwrap()
}

fn named(name: &str) -> Template {
    let mut t = template();
    t.name = name.into();
    t
}

fn reference(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

/// The one place a `SaveInstance` is built.
fn save(r: &str, secrets: &[(&str, &str)]) -> Command {
    Command::SaveInstance {
        based_on: None, // The new member (the digest of the entry the form opened on)
        instance: Instance::new(&reference(r)),
        secrets: secrets.iter().map(|(f, v)| (f.to_string(), sv(v))).collect(),
        keep_previous: false,
        seen: None, test_first: false,
    }
}

const PAIR: [(&str, &str); 2] = [("public_key", "pk-ex-public-000111"), ("secret_key", CANARY)];

/// A service with `catalogs` saved, after `Load`.
struct Fixture {
    _d: tempfile::TempDir,
    cfg: PathBuf,
    ks: Arc<MemoryKeyStore>,
    s: Service,
    rx: Receiver<Event>,
    woke: Arc<AtomicUsize>,
    last: Option<Arc<Snapshot>>,
}

impl Fixture {
    fn new(ks: MemoryKeyStore) -> Fixture {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        let ks = Arc::new(ks);
        let (s, rx, woke) = start(&cfg, ks.clone());
        let mut f = Fixture { _d: d, cfg, ks, s, rx, woke, last: None };
        f.run(Command::Load).unwrap();
        f.run(Command::SaveTemplate { based_on: None, template: template(), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        f
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        wait(&self.rx, id, &mut self.last)
    }

    fn snap(&self) -> &Snapshot {
        self.last.as_ref().expect("a snapshot")
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }

    fn code(&mut self, c: Command) -> FailureCode {
        match self.run(c) {
            Err(f) => f.code,
            Ok(o) => panic!("expected a failure, got {o:?}"),
        }
    }
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { all_files(&p, out) } else { out.push(p) }
    }
}

#[test]
fn load_sends_a_snapshot_and_creates_nothing() {
    let d = tempfile::tempdir().unwrap();
    let cfg = d.path().join("config");
    let (s, rx, woke) = start(&cfg, Arc::new(MemoryKeyStore::new()));
    let mut last = None;
    let id = s.send(Command::Load);
    assert!(matches!(wait(&rx, id, &mut last), Ok(Outcome::Done)));
    let snap = last.expect("Load sends a snapshot");
    assert_eq!(snap.vault, VaultState::None { setup: Setup::KeyStore });
    assert_eq!(snap.kind, None);
    assert!(snap.connections.templates.is_empty());
    assert!(snap.previous.is_empty());
    let mut files = Vec::new();
    if cfg.exists() {
        all_files(&cfg, &mut files);
    }
    assert!(files.is_empty(), "{files:?}");
    drop(s);
    assert_eq!(woke.load(Ordering::SeqCst), 1);
}

#[test]
fn save_template_validates_and_writes_connections_json() {
    let mut f = Fixture::new(MemoryKeyStore::new());
    let bad = f.run(Command::SaveTemplate { based_on: None, template: named("Ferrum"), ca_seen: None, seen: None, replaces: None }).unwrap_err(); // The new based_on member
    assert_eq!(bad.code, FailureCode::Invalid, "{}", bad.message);
    assert_eq!(f.snap().connections.templates.len(), 1);
    assert_eq!(f.snap().connections.templates[0].name, "catalogs");
    let on_disk = VaultDir::open(&f.cfg, &MemoryKeyStore::new()).unwrap().load_connections().unwrap();
    assert_eq!(on_disk.templates, vec![template()]);
    // Replacing keeps one template; replacing a missing one is Gone.
    let mut t = template();
    t.description = "Catalogs".into();
    f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert_eq!(f.snap().connections.templates[0].description, "Catalogs");
    assert_eq!(f.code(Command::SaveTemplate { based_on: None, template: named("towns"), ca_seen: None, seen: None, replaces: Some("towns".into()) }), FailureCode::Gone); // The new based_on member
    assert_eq!(f.code(Command::SaveTemplate { based_on: None, template: template(), ca_seen: None, seen: None, replaces: None }), FailureCode::Invalid); // The new based_on member
}

#[test]
fn first_secret_creates_a_key_store_vault_in_one_write() {
    let mut f = Fixture::new(MemoryKeyStore::new());
    assert!(!f.root().join(VAULT_FILE).exists());
    let rev = f.snap().rev;
    // The service sends a command's events and only then calls the waker: wait until the
    // two commands of `Fixture::new` (Load, SaveTemplate) have both woken it.
    let t = std::time::Instant::now();
    while f.woke.load(Ordering::SeqCst) < 2 && t.elapsed() < Duration::from_secs(5) {
        std::thread::yield_now();
    }
    let woke = f.woke.load(Ordering::SeqCst);
    assert_eq!(woke, 2, "one wake per command so far");
    // Exactly: one snapshot, then Finished, then one waker call.
    let id = f.s.send(save("catalogs/catalog/stage", &PAIR));
    match f.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Event::Snapshot(s) => f.last = Some(s),
        e => panic!("{e:?}"),
    }
    match f.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
        Event::Finished { id: got, result: Ok(Outcome::Done) } => assert_eq!(got, id),
        e => panic!("{e:?}"),
    }
    let t = std::time::Instant::now();
    while f.woke.load(Ordering::SeqCst) == woke && t.elapsed() < Duration::from_secs(5) {
        std::thread::yield_now();
    }
    assert!(f.rx.recv_timeout(Duration::from_millis(100)).is_err());
    assert_eq!(f.woke.load(Ordering::SeqCst), woke + 1);
    assert!(f.root().join(VAULT_FILE).exists());
    assert!(f.root().join(CONNECTIONS_FILE).exists());
    let snap = f.snap();
    assert_eq!(snap.rev, rev + 1, "one snapshot for the command");
    assert_eq!(snap.kind, Some(KeyKind::KeyStore));
    assert_eq!(snap.vault, VaultState::Open);
    assert!(f.ks.raw().is_some(), "the key went to the store");
    let inst = snap.connections.instance(&reference("catalogs/catalog/stage")).unwrap();
    assert_eq!(inst.fields_set["secret_key"].len, 20);
    assert_eq!(inst.fields_set["public_key"].len, 19);
    assert_eq!(inst.fields_set["secret_key"].changed, ferrum_vault::today_utc());
    assert!(!format!("{snap:?}").contains("canary"));
    // Both values went in ONE apply: the new vault's generation 0, then 1.
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*f.ks)).unwrap();
    assert_eq!(v.generation(), 1);
    assert_eq!(v.len(), 2);
    let mut files = Vec::new();
    all_files(&f.root(), &mut files);
    for p in &files {
        assert!(!contains(&std::fs::read(p).unwrap(), "canary"), "{} holds the value", p.display());
    }
}

#[test]
fn without_a_key_store_a_passphrase_comes_first() {
    let mut f = Fixture::new(MemoryKeyStore::unavailable("no keyring"));
    match &f.snap().vault {
        VaultState::None { setup: Setup::Passphrase { why } } => assert!(why.contains("no keyring"), "{why}"),
        s => panic!("{s:?}"),
    }
    assert_eq!(f.code(save("catalogs/catalog/stage", &PAIR)), FailureCode::NoVault);
    assert!(!f.root().join(VAULT_FILE).exists());
    assert_eq!(f.code(Command::SetPassphrase { new: sv("short") }), FailureCode::Invalid);
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    assert_eq!(f.snap().vault, VaultState::Open);
    assert_eq!(f.snap().kind, Some(KeyKind::Passphrase));
    f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    assert!(f.snap().connections.instance(&reference("catalogs/catalog/stage")).unwrap().fields_set.contains_key("secret_key"));

    // A second window on the same directory.
    let (s2, rx2, _) = start(&f.cfg, f.ks.clone());
    let mut last = None;
    let run = |c: Command, last: &mut Option<Arc<Snapshot>>| wait(&rx2, s2.send(c), last);
    run(Command::Load, &mut last).unwrap();
    assert_eq!(last.as_ref().unwrap().vault, VaultState::Locked);
    assert_eq!(last.as_ref().unwrap().kind, Some(KeyKind::Passphrase));
    assert_eq!(run(save("catalogs/catalog/tst", &PAIR), &mut last).unwrap_err().code, FailureCode::VaultLocked);
    assert_eq!(run(Command::Unlock { passphrase: sv("not the passphrase") }, &mut last).unwrap_err().code, FailureCode::WrongPassphrase);
    assert_eq!(last.as_ref().unwrap().vault, VaultState::Locked);
    run(Command::Unlock { passphrase: sv(PASS) }, &mut last).unwrap();
    assert_eq!(last.as_ref().unwrap().vault, VaultState::Open);
    run(save("catalogs/catalog/tst", &PAIR), &mut last).unwrap();
}

#[test]
fn lock_forgets_the_passphrase_vault() {
    let mut f = Fixture::new(MemoryKeyStore::unavailable("no keyring"));
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    f.run(Command::Lock).unwrap();
    assert_eq!(f.snap().vault, VaultState::Locked);
    assert_eq!(f.code(Command::RemoveKeys { reference: reference("catalogs/catalog/stage") }), FailureCode::VaultLocked);
    assert!(!f.snap().connections.instance(&reference("catalogs/catalog/stage")).unwrap().fields_set.is_empty());
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    f.run(Command::RemoveKeys { reference: reference("catalogs/catalog/stage") }).unwrap();
    assert!(f.snap().connections.instance(&reference("catalogs/catalog/stage")).unwrap().fields_set.is_empty());
}

#[test]
fn change_passphrase_needs_the_old_one() {
    let mut f = Fixture::new(MemoryKeyStore::unavailable("no keyring"));
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    let new = "a different passphrase";
    assert_eq!(f.code(Command::ChangePassphrase { old: sv("not the passphrase"), new: sv(new) }), FailureCode::WrongPassphrase);
    f.run(Command::ChangePassphrase { old: sv(PASS), new: sv(new) }).unwrap();
    assert_eq!(f.snap().vault, VaultState::Open);
    f.run(Command::Lock).unwrap();
    assert_eq!(f.code(Command::Unlock { passphrase: sv(PASS) }), FailureCode::WrongPassphrase);
    f.run(Command::Unlock { passphrase: sv(new) }).unwrap();
    // The keys survived the change.
    f.run(Command::RemoveKeys { reference: reference("catalogs/catalog/stage") }).unwrap();
    // A key-store vault has no passphrase to change.
    let mut g = Fixture::new(MemoryKeyStore::new());
    g.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    assert_eq!(g.code(Command::ChangePassphrase { old: sv(PASS), new: sv(new) }), FailureCode::Invalid);
}

#[test]
fn a_damaged_vault_is_never_overwritten() {
    let mut f = Fixture::new(MemoryKeyStore::new());
    f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    let path = f.root().join(VAULT_FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    let n = bytes.len();
    bytes[n - 1] ^= 0x01;
    std::fs::write(&path, &bytes).unwrap();
    // A new window, so the change is seen whatever the clock's resolution.
    let (s, rx, _) = start(&f.cfg, f.ks.clone());
    let mut last = None;
    let run = |c: Command, last: &mut Option<Arc<Snapshot>>| wait(&rx, s.send(c), last);
    run(Command::Load, &mut last).unwrap();
    let e = run(save("catalogs/catalog/tst", &PAIR), &mut last).unwrap_err();
    assert_eq!(e.code, FailureCode::VaultFailed, "{}", e.message);
    assert!(matches!(last.as_ref().unwrap().vault, VaultState::Failed(_)), "{:?}", last.as_ref().unwrap().vault);
    assert_eq!(run(Command::RemoveKeys { reference: reference("catalogs/catalog/stage") }, &mut last).unwrap_err().code, FailureCode::VaultFailed);
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the damaged file is left as it is");
    run(Command::StartOver, &mut last).unwrap();
    let today = ferrum_vault::today_utc();
    assert!(f.root().join(format!("{VAULT_FILE}.damaged-{today}")).exists());
    assert!(!path.exists());
    let snap = last.as_ref().unwrap();
    assert_eq!(snap.vault, VaultState::None { setup: Setup::KeyStore });
    assert_eq!(snap.kind, None);
    // The keys are gone with the old vault: no field is "set" any more.
    assert!(snap.connections.instance(&reference("catalogs/catalog/stage")).unwrap().fields_set.is_empty());
    // The template file is from before this run, so the first save asks for review and
    // writes nothing (the sealed-copy rule, not a weakening); the save confirmed
    // with the digest then goes on as before.
    let conns = std::fs::read(f.root().join("connections.json")).unwrap();
    let digest = match run(save("catalogs/catalog/tst", &PAIR), &mut last) {
        Ok(Outcome::NeedsReview { digest, .. }) => digest,
        r => panic!("expected NeedsReview, got {r:?}"),
    };
    assert!(!path.exists(), "NeedsReview writes no vault");
    assert_eq!(std::fs::read(f.root().join("connections.json")).unwrap(), conns, "nor connections.json");
    let mut confirmed = save("catalogs/catalog/tst", &PAIR);
    if let Command::SaveInstance { based_on: None, seen, .. } = &mut confirmed { // The new based_on member
        *seen = Some(digest);
    }
    run(confirmed, &mut last).unwrap();
    assert_eq!(last.as_ref().unwrap().vault, VaultState::Open);
}

#[test]
fn another_windows_changes_are_seen_before_the_next_command() {
    let mut f = Fixture::new(MemoryKeyStore::new());
    let other = VaultDir::open(&f.cfg, &MemoryKeyStore::new()).unwrap();
    let mut c = other.load_connections().unwrap();
    c.add_template(named("other")).unwrap();
    other.save_connections(&c).unwrap();
    f.run(Command::SaveTemplate { based_on: None, template: named("third"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    let names: Vec<&str> = f.snap().connections.templates.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["catalogs", "other", "third"]);
    let on_disk = other.load_connections().unwrap();
    assert_eq!(on_disk.templates.len(), 3);
}

#[test]
fn a_command_before_load_never_writes_over_the_file() {
    let d = tempfile::tempdir().unwrap();
    let cfg = d.path().join("config");
    let other = VaultDir::open(&cfg, &MemoryKeyStore::new()).unwrap();
    let mut c = other.load_connections().unwrap();
    c.add_template(template()).unwrap();
    c.add_template(named("other")).unwrap();
    other.save_connections(&c).unwrap();
    let (s, rx, _) = start(&cfg, Arc::new(MemoryKeyStore::new()));
    let mut last = None;
    // The first command is not Load.
    wait(&rx, s.send(Command::SaveTemplate { based_on: None, template: named("third"), ca_seen: None, seen: None, replaces: None }), &mut last).unwrap(); // The new based_on member
    let names: Vec<String> = other.load_connections().unwrap().templates.into_iter().map(|t| t.name).collect();
    assert_eq!(names, ["catalogs", "other", "third"]);
    assert_eq!(last.unwrap().connections.templates.len(), 3);
    // An instance save before Load keeps the existing template, too.
    let (s2, rx2, _) = start(&cfg, Arc::new(MemoryKeyStore::new()));
    let mut last = None;
    wait(&rx2, s2.send(save("catalogs/catalog/stage", &PAIR)), &mut last).unwrap();
    assert_eq!(other.load_connections().unwrap().templates.len(), 3);
}

#[test]
fn delete_template_removes_its_instances_and_secrets() {
    let mut f = Fixture::new(MemoryKeyStore::unavailable("no keyring"));
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    f.run(save("catalogs/borough/prod", &PAIR)).unwrap();
    f.run(Command::SaveTemplate { based_on: None, template: named("towns"), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    f.run(save("towns/hill/tst", &PAIR)).unwrap();
    f.run(Command::Lock).unwrap();
    assert_eq!(f.code(Command::DeleteTemplate { name: "catalogs".into() }), FailureCode::VaultLocked);
    assert_eq!(f.snap().connections.instances.len(), 3);
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    f.run(Command::DeleteTemplate { name: "catalogs".into() }).unwrap();
    assert_eq!(f.code(Command::DeleteTemplate { name: "catalogs".into() }), FailureCode::Gone);
    let snap = f.snap();
    assert!(snap.connections.template("catalogs").is_none());
    assert_eq!(snap.connections.instances.len(), 1);
    // The vault holds only the towns secrets now.
    let v = VaultFile::open(&f.root(), Unlock::Passphrase(&sv(PASS))).unwrap();
    let ids: Vec<String> = v.ids().map(|i| i.as_str().to_string()).collect();
    assert_eq!(ids, ["conn:towns/hill/tst#public_key", "conn:towns/hill/tst#secret_key"]);
    // An instance without keys goes without the vault.
    f.run(Command::SaveTemplate { based_on: None, template: template(), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    f.run(save("catalogs/catalog/stage", &[])).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::DeleteInstance { reference: reference("catalogs/catalog/stage") }).unwrap();
    assert_eq!(f.code(Command::DeleteInstance { reference: reference("towns/hill/tst") }), FailureCode::VaultLocked);
    assert_eq!(f.code(Command::DeleteInstance { reference: reference("towns/none/tst") }), FailureCode::Gone);
}

#[test]
fn too_short_a_value_is_refused_with_the_reason() {
    let mut f = Fixture::new(MemoryKeyStore::new());
    let e = f.run(save("catalogs/catalog/stage", &[("public_key", "pk-ex-public-000111"), ("secret_key", "short")])).unwrap_err();
    assert_eq!(e.code, FailureCode::Invalid);
    assert!(e.message.contains("too short to be kept out of responses safely"), "{}", e.message);
    assert!(!e.message.contains("short\""), "{}", e.message);
    assert!(!f.root().join(VAULT_FILE).exists(), "nothing was written");
    assert!(f.snap().connections.instances.is_empty());
    // A field the template does not have, and a reference it does not fit.
    assert_eq!(f.code(save("catalogs/catalog/stage", &[("token", CANARY)])), FailureCode::Invalid);
    assert_eq!(f.code(save("catalogs/stage", &PAIR)), FailureCode::Invalid);
    assert_eq!(f.code(save("catalogs/catalog/dev", &PAIR)), FailureCode::Invalid);
}

#[test]
fn debug_of_commands_prints_no_value() {
    let c = Command::Unlock { passphrase: sv(PASS) };
    let d = format!("{c:?}");
    assert!(!d.contains("horse"), "{d}");
    let c = save("catalogs/catalog/stage", &PAIR);
    let d = format!("{c:?}");
    assert!(!d.contains("canary") && !d.contains("000111"), "{d}");
    let c = Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") };
    let d = format!("{c:?}");
    assert!(!d.contains("horse") && !d.contains("different"), "{d}");
    let mut f = Fixture::new(MemoryKeyStore::new());
    f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
    let e = f.run(save("catalogs/catalog/stage", &[("secret_key", "sk-canary\u{7}bell")])).unwrap_err();
    assert!(!e.message.contains("canary"), "{}", e.message);
    assert!(!format!("{e:?}").contains("canary"));
    assert!(!format!("{:?}", f.snap()).contains("canary"));
}

#[test]
fn the_service_is_silent_when_idle() {
    let d = tempfile::tempdir().unwrap();
    // The waker runs on the service thread: it records the thread's name.
    let names = Arc::new(Mutex::new(Vec::new()));
    let n2 = names.clone();
    let waker: Waker = Arc::new(move || n2.lock().unwrap().push(std::thread::current().name().map(str::to_string)));
    let (s, rx) = Service::start(config(&d.path().join("config"), Arc::new(MemoryKeyStore::new())), waker);
    let mut last = None;
    wait(&rx, s.send(Command::Load), &mut last).unwrap();
    // The service sends a command's events and only then calls the waker: `Finished` can be
    // read here before Load's wake is recorded. Wait for that one wake, then count.
    let t = std::time::Instant::now();
    while names.lock().unwrap().is_empty() && t.elapsed() < Duration::from_secs(5) {
        std::thread::yield_now();
    }
    // (a copy: a failed assertion must not poison the lock the waker takes)
    let seen = names.lock().unwrap().clone();
    assert_eq!(seen, [Some("vault-service".to_string())], "one wake for Load, on the service thread");
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "no event while idle");
    let seen = names.lock().unwrap().len();
    assert_eq!(seen, 1, "no waker call while idle");
    // The thread ends with the handle, without a wake.
    drop(s);
    assert!(matches!(rx.recv_timeout(Duration::from_secs(5)), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)));
    let seen = names.lock().unwrap().len();
    assert_eq!(seen, 1, "no waker call at shutdown");
}

#[test]
fn the_key_account_is_per_overridden_directory() {
    assert_eq!(key_account(None), "vault-key-v1");
    assert_eq!(key_account(None), ferrum_vault::keystore::ACCOUNT);
    let a = key_account(Some(Path::new("/home/u/.config/ferrum-test-a")));
    let b = key_account(Some(Path::new("/home/u/.config/ferrum-test-b")));
    assert_ne!(a, b);
    for acc in [&a, &b] {
        let hex = acc.strip_prefix("vault-key-v1:").unwrap_or_else(|| panic!("{acc}"));
        assert_eq!(hex.len(), 16, "{acc}");
        assert!(hex.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{acc}");
    }
    assert_eq!(a, key_account(Some(Path::new("/home/u/.config/ferrum-test-a"))), "stable");
    // FNV-1a 64 of the empty input is its offset basis.
    assert_eq!(key_account(Some(Path::new(""))), "vault-key-v1:cbf29ce484222325");
}

/// A vault.bin of a newer format (an unknown key kind or header version): the state says
/// [`NEWER`], never "damaged"; nothing opens, writes, moves or removes it, Start Over (either
/// kind) included, and the keyring item stays as it is.
#[test]
fn a_vault_of_a_newer_format_is_left_as_it_is() {
    use ferrum_vault::vault_file::NEWER;
    for (at, byte) in [(5usize, 99u8), (4, 9)] {
        let mut f = Fixture::new(MemoryKeyStore::new());
        f.run(save("catalogs/catalog/stage", &PAIR)).unwrap();
        let path = f.root().join(VAULT_FILE);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[at] = byte;
        std::fs::write(&path, &bytes).unwrap();
        let mut names = Vec::new();
        all_files(&f.cfg, &mut names);
        names.sort();
        let item = f.ks.raw();
        let (s, rx, _) = start(&f.cfg, f.ks.clone());
        let mut last = None;
        let run = |c: Command, last: &mut Option<Arc<Snapshot>>| wait(&rx, s.send(c), last);
        run(Command::Load, &mut last).unwrap();
        let e = run(save("catalogs/catalog/tst", &PAIR), &mut last).unwrap_err();
        assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, NEWER), "byte {at} = {byte}");
        assert_eq!(last.as_ref().unwrap().vault, VaultState::Failed(NEWER.into()));
        assert!(run(Command::Unlock { passphrase: sv("any passphrase here") }, &mut last).is_err());
        assert!(run(Command::RemoveKeys { reference: reference("catalogs/catalog/stage") }, &mut last).is_err());
        let e = run(Command::StartOver, &mut last).unwrap_err();
        assert_eq!(e.message, NEWER, "Start Over is refused");
        let e = run(Command::StartOverWithPassphrase { new: sv("a new passphrase") }, &mut last).unwrap_err();
        assert_eq!(e.message, NEWER, "Start Over with a passphrase is refused");
        assert!(run(Command::RecoverWithPassphrase { passphrase: sv("any passphrase here") }, &mut last).is_err());
        assert!(run(Command::AcceptKeyStoreVault, &mut last).is_err());
        assert_eq!(last.as_ref().unwrap().vault, VaultState::Failed(NEWER.into()));
        assert!(!last.as_ref().unwrap().recoverable && !last.as_ref().unwrap().form_changed);
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the file is unchanged");
        let mut now = Vec::new();
        all_files(&f.cfg, &mut now);
        now.sort();
        let vault_files = |v: &[PathBuf]| v.iter().filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(VAULT_FILE)).cloned().collect::<Vec<_>>();
        assert_eq!(vault_files(&now), vault_files(&names), "nothing moved aside or added");
        assert_eq!(f.ks.raw(), item, "the keyring item is unchanged");
    }
}
