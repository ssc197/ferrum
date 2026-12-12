//! The service's protection commands: `RequirePassphrase`,
//! `StopRequiringPassphrase`, `RemoveLeftoverKey`, `AcceptKeyStoreVault`, the settle of the
//! mark, the kept file, and the form memory: a passphrase vault this run knew that became a
//! key-store vault outside this service is opened by nothing (an agent's call, an Unlock, a
//! save, a quick key) until the user accepts it. In-memory key stores and temporary
//! directories only: no test here reads, writes or deletes the real OS store or the real
//! config directory. Items are compared with `assert!(a == b, ..)`: a failure never prints a
//! key. Every passphrase holds the canary word, and the last test reads every event, answer
//! and log line for it.

#[path = "opened/mod.rs"]
mod opened;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime};

use ferrum_vault::endpoint::http::Method;
use ferrum_vault::endpoint::translate;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub::{self, ListArgs, ToolCall};
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore, MigratingKeyStore};
use ferrum_vault::model::{self, Auth, Instance, Reference, Template};
use ferrum_vault::secret::{SecretId, SecretSource, SecretValue};
use ferrum_vault::service::*;
use ferrum_vault::store::{DIR_NAME, LEGACY_DIR_NAME, VaultDir};
use ferrum_vault::vault_file::{Change, KEPT_PASSPHRASE_FILE, KdfParams, KeyKind, NewKey, PENDING_REKEY_FILE, Unlock, VAULT_FILE, VaultFile, test_hooks};
use serde_json::json;

const PASS: &str = "zq7canary horse battery staple";
const PASS2: &str = "zq7canary second passphrase 26";
const WRONG: &str = "zq7canary not the passphrase 77";
const SECRET: &str = "sk-zq7canary-1-0123456789";
const OTHER_SECRET: &str = "sk-zq7canary-2-9876543210";
const PLANTED_SECRET: &str = "sk-zq7canary-planted-55555";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
const NAME: &str = "staging-api";
const REF: &str = "staging-api/default";
const NOT_OFFERED: &str = "not available on this system";
const STOPPED: &str = "stopped by the test";
const ITEM_A: &[u8] = b"QUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUE=";
const ITEM_B: &[u8] = b"QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";
const FOREIGN: &[u8] = b"Rk9SRUlHTkZPUkVJR05GT1JFSUdORk9SRUlHTkZPUkU=";

/// One test at a time: the log is captured for the whole binary and some hooks are global.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

struct Capture(Mutex<String>);

impl log::Log for Capture {
    /// What the app writes at FERRUM_LOG=trace: the app's own filter (`ferrum::applog` uses
    /// `ferrum_platform::logfilter::allowed`), so every Ferrum target is recorded at every level
    /// and a third-party library from Warn up, as in the app (it once was `true`, which also recorded
    /// was the HTTP library's TRACE dump of the bytes it sent).
    fn enabled(&self, m: &log::Metadata) -> bool {
        ferrum_platform::logfilter::allowed(m.target(), m.level(), log::LevelFilter::Trace) // (logging fix: was `true`)
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return; // (logging fix: added, the filter above applied)
        }
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push_str(&format!("{} {}\n", r.level(), r.args()));
    }
    fn flush(&self) {}
}

/// Everything logged by this binary so far.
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

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn reference(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

fn template(name: &str, origin: &str) -> Template {
    serde_json::from_value(json!({
        "name": name,
        "base_url": format!("{origin}/api"),
        "environments": [{"name": "default", "reads": "allow"}],
        "auth": {"scheme": "bearer", "token": "token"},
        "methods": ["GET", "POST"]
    }))
    .unwrap()
}

fn save_key(r: &str, key: &str) -> Command {
    Command::SaveInstance { instance: Instance::new(&reference(r)), based_on: None, secrets: vec![("token".into(), sv(key))], keep_previous: false, seen: None, test_first: false }
}

fn set_keys(r: &str, key: &str) -> Command {
    Command::SetKeys { reference: reference(r), secrets: vec![("token".into(), sv(key))], keep_previous: false, seen: None, test_first: false }
}

fn quick(origin: &str, name: &str, key: &str) -> Command {
    let t = model::quick_template(name, &format!("{origin}/api"), Auth::Bearer { token: "token".into() }, true).unwrap();
    Command::QuickAdd { template: t, secrets: vec![("token".into(), sv(key))], plain: BTreeMap::new(), folder: Some("/w".into()), seen: None, test_first: false }
}

fn turn() -> u64 {
    static TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    TURN.fetch_add(1, Ordering::SeqCst)
}

fn hub_call(tool: ToolCall) -> Command {
    Command::HubCall(Box::new(HubCall { chat: "chat-1".into(), who: "Claude Code".into(), turn: turn(), folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool }))
}

fn list() -> Command {
    hub_call(ToolCall::List(ListArgs::default()))
}

/// A request through the local endpoint's door (`translate::to_call`), as the app sends it.
fn local(method: Method, rest: &str, body: Option<&str>) -> Command {
    let headers = if body.is_some() { vec![("Content-Type".to_string(), "application/json".to_string())] } else { Vec::new() };
    hub_call(translate::to_call(method, Some(NAME), Some(rest), None, &headers, body.map(str::to_string)).expect("a call"))
}

fn refused(r: Result<Outcome, Failure>) -> Failure {
    match r {
        Err(f) => f,
        Ok(o) => panic!("expected a refusal, got {o:?}"),
    }
}

fn hub_reply(r: Result<Outcome, Failure>) -> HubReply {
    match r {
        Ok(Outcome::Hub(h)) => h,
        other => panic!("expected a hub answer, got {other:?}"),
    }
}

fn hub_error(r: Result<Outcome, Failure>) -> (String, String) {
    match hub_reply(r) {
        HubReply::Error { code, message } => (code, message),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// The endpoint's answer to a refusal (what the agent's HTTP client gets), as text.
fn endpoint_answer(code: &str, message: &str) -> (u16, String) {
    let r = translate::of_rpc(&hub::tool_error(&json!(1), code, message), false);
    (r.status, format!("{r:?} {}", String::from_utf8_lossy(&r.body)))
}

fn hex_sha256(b: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, b).as_ref().iter().map(|x| format!("{x:02x}")).collect()
}

/// The key derivation settings in a passphrase vault's header (after the magic, version, kind
/// and the 16-byte salt).
fn header_kdf(bytes: &[u8]) -> (u32, u32, u32) {
    assert_eq!(bytes[5], 2, "a passphrase header");
    let u = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    (u(22), u(26), u(30))
}

/// A key-store vault made outside the service in `dir` (its own id, made now), holding
/// `PLANTED_SECRET` under `REF`; returns its store item.
fn plant_key_store_vault(dir: &Path) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let ks = MemoryKeyStore::new();
    let mut v = VaultFile::create(dir, NewKey::KeyStore(&ks)).unwrap();
    v.apply(vec![Change::Set { id: SecretId::conn(&reference(REF), "token"), value: sv(PLANTED_SECRET), keep_previous: false, changed: "2026-12-07".into() }]).unwrap();
    drop(v);
    ks.raw().unwrap()
}

fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn ensure_private(p: &Path) {
    ferrum_platform::private::ensure_private_dir(p).unwrap();
}

struct Fx {
    _g: Option<MutexGuard<'static, ()>>,
    d: Arc<tempfile::TempDir>,
    cfg: PathBuf,
    /// The current store item (behind `store` when that is a `MigratingKeyStore`).
    ks: Arc<MemoryKeyStore>,
    store: Arc<dyn KeyStore>,
    switch: bool,
    server: Arc<FakeServer>,
    s: Service,
    rx: Receiver<Event>,
    wakes: Arc<AtomicUsize>,
    /// The service's wall clock: the real one moved by this many milliseconds.
    wall: Arc<AtomicI64>,
    last: Option<Arc<Snapshot>>,
    /// Every event, answer and error seen, as text (the leak check reads them).
    said: Vec<String>,
}

impl Fx {
    fn bare(ks: Arc<MemoryKeyStore>, store: Arc<dyn KeyStore>, switch: bool) -> Fx {
        let g = serial();
        logged();
        let d = Arc::new(tempfile::tempdir().unwrap());
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let server = Arc::new(FakeServer::start(Script::default()).unwrap());
        let wakes = Arc::new(AtomicUsize::new(0));
        let wall = Arc::new(AtomicI64::new(0));
        let (s, rx) = Fx::service(&cfg, &store, switch, &wakes, &wall);
        let mut f = Fx { _g: Some(g), d, cfg, ks, store, switch, server, s, rx, wakes, wall, last: None, said: Vec::new() };
        f.run(Command::Load).unwrap();
        f
    }

    fn service(cfg: &Path, store: &Arc<dyn KeyStore>, switch: bool, wakes: &Arc<AtomicUsize>, wall: &Arc<AtomicI64>) -> (Service, Receiver<Event>) {
        let w = wakes.clone();
        let moved = wall.clone();
        let wall: Arc<dyn Fn() -> SystemTime + Send + Sync> = Arc::new(move || {
            let by = moved.load(Ordering::SeqCst);
            let now = SystemTime::now();
            if by >= 0 { now + Duration::from_millis(by as u64) } else { now - Duration::from_millis(by.unsigned_abs()) }
        });
        let config = ServiceConfig { config_dir: cfg.to_path_buf(), keystore: store.clone(), clock: Arc::new(SystemClock::new()), wall, kdf: KDF, protection_switch: switch, os_roots: false, version: "test".into(), user_key: None }; // (the new ServiceConfig member wall, settable here)
        Service::start(config, Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }))
    }

    fn with_store(switch: bool) -> Fx {
        let ks = Arc::new(MemoryKeyStore::new());
        Fx::bare(ks.clone(), ks, switch)
    }

    /// The template `staging-api` with its key, on for "/w".
    fn content(&mut self) {
        let t = template(NAME, &self.server.origin());
        self.run(Command::SaveTemplate { template: t, based_on: None, ca_seen: None, seen: None, replaces: None }).unwrap();
        self.run(save_key(REF, SECRET)).unwrap();
        self.run(Command::SetFolder { folder: "/w".into(), template: NAME.into(), seen: None, on: true }).unwrap();
    }

    /// A key-store vault (the default form), open, with `content`.
    fn key_store() -> Fx {
        let mut f = Fx::with_store(true);
        f.content();
        assert_eq!(f.probe(), Some(KeyKind::KeyStore));
        f
    }

    /// A passphrase vault made while the store answers (`SetPassphrase`), open, with `content`.
    fn passphrase() -> Fx {
        let mut f = Fx::with_store(true);
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        f.content();
        assert_eq!(f.probe(), Some(KeyKind::Passphrase));
        f
    }

    /// Another window on the same folder and store (a second service), after its `Load`.
    fn second(&self) -> Fx {
        let wakes = Arc::new(AtomicUsize::new(0));
        let (s, rx) = Fx::service(&self.cfg, &self.store, self.switch, &wakes, &self.wall);
        let mut f = Fx { _g: None, d: self.d.clone(), cfg: self.cfg.clone(), ks: self.ks.clone(), store: self.store.clone(), switch: self.switch, server: self.server.clone(), s, rx, wakes, wall: self.wall.clone(), last: None, said: Vec::new() };
        f.run(Command::Load).unwrap();
        f
    }

    /// This window ends; a new one starts on the same folder and store (a restart).
    fn restart(&mut self) {
        let (s, rx) = Fx::service(&self.cfg, &self.store, self.switch, &self.wakes, &self.wall);
        self.s = s;
        self.rx = rx;
        self.last = None;
        self.run(Command::Load).unwrap();
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(s) => {
                    self.said.push(format!("{s:?}"));
                    self.last = Some(s);
                }
                Event::Finished { id: got, result } if got == id => {
                    self.said.push(format!("{result:?}"));
                    if let Err(e) = &result {
                        self.said.push(e.message.clone());
                    }
                    if let Ok(Outcome::Hub(HubReply::Error { code, message })) = &result {
                        self.said.push(endpoint_answer(code, message).1);
                    }
                    return result;
                }
                e => self.said.push(format!("{e:?}")),
            }
        }
    }

    fn code(&mut self, c: Command) -> FailureCode {
        refused(self.run(c)).code
    }

    fn snap(&mut self) -> Arc<Snapshot> {
        // a command that changes nothing brings the newest snapshot
        self.run(Command::Load).unwrap();
        self.last.clone().expect("a snapshot")
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(DIR_NAME)
    }

    fn vault_bytes(&self) -> Vec<u8> {
        std::fs::read(self.root().join(VAULT_FILE)).unwrap()
    }

    fn probe(&self) -> Option<KeyKind> {
        VaultFile::probe(&self.root()).unwrap()
    }

    fn open_pass(&self, pass: &str) -> VaultFile {
        VaultFile::open(&self.root(), Unlock::Passphrase(&sv(pass))).unwrap()
    }

    fn open_store(&self) -> VaultFile {
        VaultFile::open(&self.root(), Unlock::KeyStore(&*self.store)).unwrap()
    }

    fn switch_hook(&self, f: impl FnOnce() + Send + 'static) {
        test_before_switch(&self.root(), Box::new(f));
    }

    /// No event and no wake within `ms`.
    fn quiet(&mut self, ms: u64) {
        let before = self.wakes.load(Ordering::SeqCst);
        if let Ok(e) = self.rx.recv_timeout(Duration::from_millis(ms)) {
            panic!("an event while idle: {e:?}");
        }
        assert_eq!(self.wakes.load(Ordering::SeqCst), before, "a wake while idle");
    }
}

fn secret_of(v: &VaultFile, r: &str) -> Option<String> {
    v.get(&SecretId::conn(&reference(r), "token")).map(|s| s.expose().to_string())
}

/// The vault holds what `content` saved, and its sealed copy has the template.
fn intact(v: &VaultFile) {
    assert!(secret_of(v, REF).as_deref() == Some(SECRET), "the key is there");
    assert!(v.sealed().is_some_and(|c| c.templates.contains_key(NAME)), "the sealed copy is there");
}

fn state(s: &Snapshot) -> (VaultState, Option<KeyKind>) {
    (s.vault.clone(), s.kind)
}

// ------------------------------------------------------------------------- the switches

#[test]
fn require_passphrase_switches_and_the_snapshot_follows() {
    let mut f = Fx::key_store();
    let old = f.ks.raw().unwrap();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(!s.form_changed && s.key_leftover.is_none(), "{s:?}");
    assert!(f.ks.raw().is_none(), "the old key's item is gone");
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert!(VaultFile::check_key_item(&f.root(), &old) != ferrum_vault::vault_file::KeyCheck::Opens, "the old key opens nothing");
    intact(&f.open_pass(PASS));
    // A save goes into the passphrase vault.
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert!(secret_of(&f.open_pass(PASS), REF).as_deref() == Some(OTHER_SECRET));
    f.run(set_keys(REF, SECRET)).unwrap();
    f.run(Command::Lock).unwrap();
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
    assert_eq!(f.code(set_keys(REF, OTHER_SECRET)), FailureCode::VaultLocked, "it asks for the passphrase");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(f.ks.raw().is_none());
}

#[test]
fn stop_requiring_switches_back() {
    let mut f = Fx::passphrase();
    assert!(f.ks.raw().is_none());
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed && s.key_leftover.is_none());
    assert!(f.ks.raw().is_some(), "the key is in the store");
    assert_eq!(f.probe(), Some(KeyKind::KeyStore));
    intact(&f.open_store());
    assert_eq!(files(&f.root()).iter().filter(|n| *n == KEPT_PASSPHRASE_FILE).count(), 1, "the kept file stays in this run");
    // Locked, it opens from the store at the next command, without a question.
    f.run(Command::Lock).unwrap();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert!(secret_of(&f.open_store(), REF).as_deref() == Some(OTHER_SECRET));
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::KeyStore)));
}

/// Mutation ("trust the open vault"): with the vault open and marked, a wrong passphrase
/// would settle (a store read) and write the deferred records before the switch refused it.
#[test]
fn stop_requiring_with_a_wrong_passphrase_is_wrong_passphrase_and_changes_nothing() {
    let mut f = Fx::key_store();
    f.ks.fail_delete(true);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    assert!(f.snap().key_leftover.is_some(), "marked");
    let (loads, bytes) = (f.ks.loads(), f.vault_bytes());
    let e = refused(f.run(Command::StopRequiringPassphrase { current: sv(WRONG) }));
    assert_eq!(e.code, FailureCode::WrongPassphrase, "{e:?}");
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(f.vault_bytes() == bytes, "nothing written");
    assert!(!f.root().join(KEPT_PASSPHRASE_FILE).exists() && !f.root().join(PENDING_REKEY_FILE).exists());
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)), "still open as it was");
    // And locked.
    f.run(Command::Lock).unwrap();
    let loads = f.ks.loads();
    assert_eq!(f.code(Command::StopRequiringPassphrase { current: sv(WRONG) }), FailureCode::WrongPassphrase);
    assert_eq!(f.ks.loads(), loads);
    assert!(f.vault_bytes() == bytes);
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
}

/// Mutation ("report removed").
#[test]
fn a_failed_delete_shows_in_the_snapshot_and_try_again_clears_it() {
    let mut f = Fx::key_store();
    let old = f.ks.raw().unwrap();
    f.ks.fail_delete(true);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    let why = s.key_leftover.clone().expect("the leftover is shown");
    assert!(!why.is_empty());
    assert!(f.ks.raw().as_deref() == Some(&old[..]), "the item is still there");
    assert!(refused(f.run(Command::RemoveLeftoverKey)).message.contains(&why), "Try Again with the store still failing");
    f.run(Command::Lock).unwrap();
    assert!(f.snap().key_leftover.is_none(), "None while locked");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.snap().key_leftover.is_some(), "the unlock's settle answered Kept again");
    f.ks.fail_delete(false);
    f.run(Command::RemoveLeftoverKey).unwrap();
    assert!(f.snap().key_leftover.is_none());
    assert!(f.ks.raw().is_none());
    // Try Again needs the open vault.
    f.run(Command::Lock).unwrap();
    assert_eq!(f.code(Command::RemoveLeftoverKey), FailureCode::VaultLocked);
}

#[test]
fn a_foreign_item_is_not_a_leftover() {
    let mut f = Fx::passphrase();
    let mut v = f.open_pass(PASS);
    test_hooks::set_mark(&mut v, &[ITEM_A]).unwrap();
    drop(v);
    f.ks.store(FOREIGN).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.snap().key_leftover.is_none(), "a foreign item is not this vault's leftover");
    assert!(f.ks.raw().as_deref() == Some(FOREIGN), "untouched");
    assert_eq!(test_hooks::mark_len(&f.open_pass(PASS)), 0, "the mark is settled");
}

#[test]
fn the_next_unlock_finishes_a_crashed_switch() {
    let mut f = Fx::key_store();
    let old = f.ks.raw().unwrap();
    f.switch_hook(|| test_hooks::stop_at(Some(test_hooks::Stop::OnCommitted)));
    let e = refused(f.run(Command::RequirePassphrase { new: sv(PASS) }));
    assert_eq!(e.message, STOPPED);
    f.restart();
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
    assert!(f.ks.raw().as_deref() == Some(&old[..]), "nothing deleted before the read-back");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(f.ks.raw().is_none(), "the unlock's settle removed the old key");
    intact(&f.open_pass(PASS));
}

#[test]
fn an_earlier_leftover_survives_a_crashed_off() {
    let mut f = Fx::key_store();
    let old = f.ks.raw().unwrap();
    f.ks.fail_delete(true);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    f.switch_hook(|| test_hooks::stop_at(Some(test_hooks::Stop::OffMarked)));
    assert_eq!(refused(f.run(Command::StopRequiringPassphrase { current: sv(PASS) })).message, STOPPED);
    f.restart();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(s.key_leftover.is_some(), "the earlier item is still there");
    assert!(f.ks.raw().as_deref() == Some(&old[..]));
    f.ks.fail_delete(false);
    f.run(Command::RemoveLeftoverKey).unwrap();
    assert!(f.snap().key_leftover.is_none());
    assert!(f.ks.raw().is_none(), "the store is empty");
    assert_eq!(test_hooks::mark_len(&f.open_pass(PASS)), 0);
    intact(&f.open_pass(PASS));
}

/// Mutation ("settle on any open", from `reprobe` too).
#[test]
fn an_agents_call_beside_a_marked_vault_reads_no_store() {
    let mut f = Fx::key_store();
    let old = f.ks.raw().unwrap();
    f.ks.fail_delete(true);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    f.ks.fail_delete(false);
    // Another window writes the vault: this one's next command reads it again.
    let mut other = f.open_pass(PASS);
    assert!(test_hooks::is_marked(&other, &old));
    test_hooks::write_member(&mut other, "future_member", json!({"a": 1})).unwrap();
    drop(other);
    let loads = f.ks.loads();
    let _ = f.run(list());
    let _ = f.run(local(Method::Get, "/v1/items", None));
    assert_eq!(f.ks.loads(), loads, "an agent's call reads no store");
    assert!(f.ks.raw().as_deref() == Some(&old[..]), "and deletes nothing");
    assert!(test_hooks::is_marked(&f.open_pass(PASS), &old), "the mark waits for the user");
}

#[test]
fn an_agents_call_never_switches_or_unlocks() {
    let mut f = Fx::key_store();
    let (item, bytes) = (f.ks.raw().unwrap(), f.vault_bytes());
    f.run(Command::Lock).unwrap();
    let loads = f.ks.loads();
    for c in [list(), local(Method::Get, "/v1/items", None), local(Method::Post, "/v1/items", Some("{}"))] {
        let (code, _) = hub_error(f.run(c));
        assert_eq!(code, "vault_locked");
    }
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(f.vault_bytes() == bytes && f.ks.raw().as_deref() == Some(&item[..]), "no switch");
    assert_eq!(state(&f.last.clone().unwrap()), (VaultState::Locked, Some(KeyKind::KeyStore)));
    // A locked passphrase vault: the same.
    let mut f = {
        drop(f);
        Fx::passphrase()
    };
    f.run(Command::Lock).unwrap();
    let (loads, bytes) = (f.ks.loads(), f.vault_bytes());
    for c in [list(), local(Method::Get, "/v1/items", None)] {
        assert_eq!(hub_error(f.run(c)).0, "vault_locked");
    }
    assert_eq!(f.ks.loads(), loads);
    assert!(f.vault_bytes() == bytes && f.ks.raw().is_none());
    assert_eq!(state(&f.last.clone().unwrap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
}

/// Mutation ("explicit open in RequirePassphrase").
#[test]
fn a_vault_replaced_since_the_dialog_is_not_converted() {
    let mut f = Fx::key_store();
    let _ = f.snap();
    // Another window: Start Over, then a new key-store vault by its first key.
    let mut b = f.second();
    b.run(Command::StartOver).unwrap();
    let r = b.run(quick(&b.server.origin(), "other-key", OTHER_SECRET));
    assert_eq!(b.probe(), Some(KeyKind::KeyStore), "{r:?} {:?}", b.last);
    let (bytes, item) = (f.vault_bytes(), f.ks.raw().unwrap());
    let e = refused(f.run(Command::RequirePassphrase { new: sv(PASS) }));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultLocked, ELSEWHERE));
    assert!(f.vault_bytes() == bytes, "the new vault is not converted");
    assert!(f.ks.raw().as_deref() == Some(&item[..]), "its store item is untouched");
    assert_eq!(f.probe(), Some(KeyKind::KeyStore));
}

/// The swap: a passphrase vault replaced by a key-store vault of another id, its key
/// planted in the store. Nothing opens it: not an agent's call (the first command after the
/// swap), not a save, not a quick key, not an empty Unlock. Guards against several mutations.
#[test]
fn a_passphrase_vault_replaced_by_a_key_store_vault_is_opened_by_nothing() {
    let mut f = Fx::passphrase();
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    let planted = std::fs::read(planted_dir.join(VAULT_FILE)).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), &planted).unwrap();
    f.ks.store(&item).unwrap();
    let loads = f.ks.loads();
    // An agent's call first: refused, and the window already knows.
    assert_eq!(hub_error(f.run(list())).0, "vault_locked");
    let s = f.last.clone().unwrap();
    assert!(s.form_changed, "{s:?}");
    assert_eq!(s.vault, VaultState::Failed(FORM_CHANGED.into()));
    let (code, message) = hub_error(f.run(local(Method::Get, "/v1/items", None)));
    assert_eq!((code.as_str(), endpoint_answer(&code, &message).0), ("vault_locked", 423));
    // A quick key and a save write no new key into the swapped-in vault.
    for c in [quick(&f.server.origin(), "second-key", OTHER_SECRET), save_key(REF, OTHER_SECRET), set_keys(REF, OTHER_SECRET), Command::Unlock { passphrase: sv("") }] {
        let e = refused(f.run(c));
        assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
    }
    assert_eq!(hub_error(f.run(list())).0, "vault_locked");
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(std::fs::read(f.root().join(VAULT_FILE)).unwrap() == planted, "the planted file is untouched");
    assert!(f.ks.raw().as_deref() == Some(&item[..]));
    let s = f.snap();
    assert!(s.form_changed);
    assert_eq!(s.vault, VaultState::Failed(FORM_CHANGED.into()));
    assert!(f.server.requests().is_empty(), "no key went anywhere");
}

/// The attacker who copied the old key and the old key-store file before "on": the same id,
/// a higher generation.
#[test]
fn the_replaced_vault_with_the_same_id_and_a_higher_generation_is_refused_too() {
    let mut f = Fx::key_store();
    let (old_item, old_bytes) = (f.ks.raw().unwrap(), f.vault_bytes());
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let now = f.open_pass(PASS).generation();
    // The copy, written forward under the old key.
    let copy = f.d.path().join("copy");
    ensure_private(&copy);
    std::fs::write(copy.join(VAULT_FILE), &old_bytes).unwrap();
    let mk = MemoryKeyStore::new();
    mk.store(&old_item).unwrap();
    let mut v = VaultFile::open(&copy, Unlock::KeyStore(&mk)).unwrap();
    while v.generation() <= now + 2 {
        v.apply(vec![Change::Set { id: SecretId::conn(&reference(REF), "token"), value: sv(PLANTED_SECRET), keep_previous: false, changed: "2026-12-07".into() }]).unwrap();
    }
    drop(v);
    let planted = std::fs::read(copy.join(VAULT_FILE)).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), &planted).unwrap();
    f.ks.store(&old_item).unwrap();
    let loads = f.ks.loads();
    assert_eq!(hub_error(f.run(list())).0, "vault_locked");
    // A quick key and a save write no new key into the swapped-in vault.
    for c in [quick(&f.server.origin(), "second-key", OTHER_SECRET), save_key(REF, OTHER_SECRET), set_keys(REF, OTHER_SECRET), Command::Unlock { passphrase: sv("") }] {
        let e = refused(f.run(c));
        assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
    }
    assert_eq!(f.ks.loads(), loads);
    assert!(std::fs::read(f.root().join(VAULT_FILE)).unwrap() == planted, "nothing written into it");
    assert!(f.snap().form_changed);
}

/// Mutation ("the memory is cleared when the file is absent").
#[test]
fn the_form_memory_survives_the_file_being_absent() {
    let mut f = Fx::passphrase();
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    assert!(matches!(f.snap().vault, VaultState::Failed(_)), "removed while open");
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    let planted = std::fs::read(planted_dir.join(VAULT_FILE)).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), &planted).unwrap();
    f.ks.store(&item).unwrap();
    let loads = f.ks.loads();
    for c in [set_keys(REF, OTHER_SECRET), Command::Unlock { passphrase: sv("") }] {
        let e = refused(f.run(c));
        assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
    }
    assert!(f.snap().form_changed);
    assert_eq!(f.ks.loads(), loads);
    assert!(std::fs::read(f.root().join(VAULT_FILE)).unwrap() == planted);
}

#[test]
fn accept_key_store_vault_opens_it_and_only_then() {
    let mut f = Fx::passphrase();
    assert_eq!(f.code(Command::AcceptKeyStoreVault), FailureCode::Invalid, "nothing to accept");
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)), "nothing changed");
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&item).unwrap();
    assert!(f.snap().form_changed);
    f.run(Command::AcceptKeyStoreVault).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed);
    assert_eq!(f.code(Command::AcceptKeyStoreVault), FailureCode::Invalid, "only once");
    assert!(secret_of(&f.open_store(), REF).as_deref() == Some(PLANTED_SECRET), "the accepted vault");
    // From now on it is used as any key-store vault: Lock, and it opens without a question.
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv("") }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed);
}

#[test]
fn a_second_service_after_a_legitimate_off_needs_the_accept() {
    let mut a = Fx::passphrase();
    let mut b = a.second();
    b.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    a.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let e = refused(b.run(set_keys(REF, OTHER_SECRET)));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
    assert!(b.snap().form_changed);
    b.run(Command::AcceptKeyStoreVault).unwrap();
    assert_eq!(state(&b.snap()), (VaultState::Open, Some(KeyKind::KeyStore)));
    intact(&b.open_store());
    b.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert!(secret_of(&a.open_store(), REF).as_deref() == Some(OTHER_SECRET), "A's vault, written by B");
}

#[test]
fn a_second_service_after_on_asks_for_the_passphrase() {
    let mut a = Fx::key_store();
    let mut b = a.second();
    b.run(set_keys(REF, OTHER_SECRET)).unwrap();
    a.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let e = refused(b.run(set_keys(REF, SECRET)));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultLocked, UNLOCK_TO_CHANGE));
    let s = b.snap();
    assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::Passphrase)));
    assert!(!s.form_changed);
    b.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    b.run(set_keys(REF, SECRET)).unwrap();
    intact(&a.open_pass(PASS));
}

/// The documented limit: a new service has no memory of the form; it opens a planted
/// key-store vault, and the status row shows the form (`Snapshot.kind`).
#[test]
fn a_fresh_service_opens_a_planted_key_store_vault() {
    let mut f = Fx::passphrase();
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&item).unwrap();
    f.restart();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed);
}

#[test]
fn a_failed_read_back_closes_the_vault_and_says_reopen() {
    let mut f = Fx::key_store();
    let old = f.ks.raw().unwrap();
    f.switch_hook(|| test_hooks::fail_read_back(3));
    let e = refused(f.run(Command::RequirePassphrase { new: sv(PASS) }));
    assert_eq!(e.code, FailureCode::Reopen, "{e:?}");
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)), "the form the file's header says");
    assert!(f.ks.raw().as_deref() == Some(&old[..]), "nothing deleted");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(f.ks.raw().is_none(), "the unlock finished it");
    intact(&f.open_pass(PASS));
    // "Off" the same way: the next command opens it from the store (what the header now says).
    f.switch_hook(|| test_hooks::fail_read_back(3));
    let e = refused(f.run(Command::StopRequiringPassphrase { current: sv(PASS) }));
    assert_eq!(e.code, FailureCode::Reopen, "{e:?}");
    assert_eq!(state(&f.last.clone().unwrap()), (VaultState::Locked, Some(KeyKind::KeyStore)));
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed, "this service's own off");
}

/// Mutation ("a reprobe may finish a pending file").
#[test]
fn no_reload_or_reprobe_promotes_a_pending_file() {
    let mut f = Fx::passphrase();
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    let pending = std::fs::read(planted_dir.join(VAULT_FILE)).unwrap();
    f.ks.store(&item).unwrap();
    let loads = f.ks.loads();
    // Before each command: vault.bin touched again (the same bytes; every command reads it
    // again) and the planted pending file there (a passphrase open of the library's own removes
    // it; this test is about the service's reload and reprobe).
    let plant = |f: &Fx| {
        let bytes = f.vault_bytes();
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(f.root().join(VAULT_FILE), &bytes).unwrap();
        std::fs::write(f.root().join(PENDING_REKEY_FILE), &pending).unwrap();
    };
    plant(&f);
    f.run(Command::Load).unwrap();
    plant(&f);
    let _ = f.run(list());
    plant(&f);
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    plant(&f);
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(f.ks.raw().as_deref() == Some(&item[..]));
    assert!(secret_of(&f.open_pass(PASS), REF).as_deref() == Some(OTHER_SECRET));
}

/// Mutation (the scripted run's store asked anyway; here a store other than the run's).
#[test]
fn the_unavailable_store_of_a_scripted_release_run_refuses_both() {
    let _g = serial();
    logged();
    let d = tempfile::tempdir().unwrap();
    let wakes = Arc::new(AtomicUsize::new(0));
    // A key-store vault made by an earlier (interactive) run.
    let cfg = d.path().join("a");
    let root = cfg.join(DIR_NAME);
    plant_key_store_vault(&root);
    let none = Arc::new(MemoryKeyStore::unavailable("a scripted run of a release build does not use the OS key store"));
    let store: Arc<dyn KeyStore> = none.clone();
    let wall = Arc::new(AtomicI64::new(0)); // (the fixture's wall clock)
    let (s, rx) = Fx::service(&cfg, &store, true, &wakes, &wall); // (the wall clock)
    let mut f = Fx { _g: None, d: Arc::new(tempfile::tempdir().unwrap()), cfg: cfg.clone(), ks: none.clone(), store: store.clone(), switch: true, server: Arc::new(FakeServer::start(Script::default()).unwrap()), s, rx, wakes: wakes.clone(), wall: wall.clone(), last: None, said: Vec::new() }; // (the wall clock)
    f.run(Command::Load).unwrap();
    let bytes = f.vault_bytes();
    let e = refused(f.run(Command::RequirePassphrase { new: sv(PASS) }));
    assert_eq!(e.code, FailureCode::NoKeyStore, "{e:?}");
    assert!(f.vault_bytes() == bytes, "no write");
    assert!(files(&root).iter().all(|n| n != PENDING_REKEY_FILE));
    drop(f);
    // A passphrase vault: off needs the store.
    let cfg = d.path().join("b");
    let root = cfg.join(DIR_NAME);
    std::fs::create_dir_all(&root).unwrap();
    let mut v = VaultFile::create(&root, NewKey::Passphrase(&sv(PASS), KDF)).unwrap();
    v.apply(vec![Change::Set { id: SecretId::conn(&reference(REF), "token"), value: sv(SECRET), keep_previous: false, changed: "2026-12-07".into() }]).unwrap();
    drop(v);
    let (s, rx) = Fx::service(&cfg, &store, true, &wakes, &wall); // (the wall clock)
    let mut f = Fx { _g: None, d: Arc::new(tempfile::tempdir().unwrap()), cfg: cfg.clone(), ks: none.clone(), store: store.clone(), switch: true, server: Arc::new(FakeServer::start(Script::default()).unwrap()), s, rx, wakes, wall, last: None, said: Vec::new() }; // (the wall clock)
    f.run(Command::Load).unwrap();
    let bytes = f.vault_bytes();
    let e = refused(f.run(Command::StopRequiringPassphrase { current: sv(PASS) }));
    assert_eq!(e.code, FailureCode::NoKeyStore, "{e:?}");
    assert!(f.vault_bytes() == bytes, "no write");
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert!(files(&root).iter().all(|n| n != PENDING_REKEY_FILE && n != KEPT_PASSPHRASE_FILE), "{:?}", files(&root));
    assert!(none.raw().is_none(), "no item anywhere");
}

/// Mutation ("`protection_switch` is not read"). `AcceptKeyStoreVault` is not
/// one of them (the way out of FORM_CHANGED exists wherever the memory does).
#[test]
fn protection_switch_off_refuses_all_three() {
    let mut f = Fx::with_store(false);
    f.content();
    let (loads, bytes, item) = (f.ks.loads(), f.vault_bytes(), f.ks.raw());
    for c in [Command::RequirePassphrase { new: sv(PASS) }, Command::StopRequiringPassphrase { current: sv(PASS) }, Command::RemoveLeftoverKey] { // (AcceptKeyStoreVault left the list)
        let e = refused(f.run(c));
        assert_eq!(e.code, FailureCode::Invalid);
        assert!(e.message.contains(NOT_OFFERED), "{e:?}");
    }
    let e = refused(f.run(Command::AcceptKeyStoreVault)); // (refused only because nothing waits)
    assert_eq!(e.code, FailureCode::Invalid);
    assert!(!e.message.contains(NOT_OFFERED), "{e:?}");
    assert_eq!(f.ks.loads(), loads, "nothing read");
    assert!(f.vault_bytes() == bytes && f.ks.raw() == item, "nothing written");
    assert_eq!(f.probe(), Some(KeyKind::KeyStore));
}

#[test]
fn require_passphrase_on_a_passphrase_vault_is_refused() {
    let mut f = Fx::passphrase();
    let bytes = f.vault_bytes();
    let e = refused(f.run(Command::RequirePassphrase { new: sv(PASS2) }));
    assert_eq!(e.code, FailureCode::Invalid);
    assert!(e.message.contains("already needs a passphrase"), "{e:?}");
    assert!(f.vault_bytes() == bytes && f.ks.raw().is_none());
    // No vault: nothing to convert.
    drop(f);
    let mut f = Fx::with_store(true);
    assert_eq!(f.code(Command::RequirePassphrase { new: sv(PASS) }), FailureCode::NoVault);
    assert!(!f.root().join(VAULT_FILE).exists());
}

#[test]
fn stop_requiring_on_a_key_store_vault_is_refused() {
    let mut f = Fx::key_store();
    let (bytes, item) = (f.vault_bytes(), f.ks.raw());
    let e = refused(f.run(Command::StopRequiringPassphrase { current: sv(PASS) }));
    assert_eq!(e.code, FailureCode::Invalid, "{e:?}");
    assert!(f.vault_bytes() == bytes && f.ks.raw() == item);
}

#[test]
fn a_weak_new_passphrase_is_refused_before_anything() {
    let mut f = Fx::key_store();
    f.run(Command::Lock).unwrap();
    let (loads, bytes) = (f.ks.loads(), f.vault_bytes());
    for weak in ["zq7can", "zq7canary\nwith a line break", ""] {
        let e = refused(f.run(Command::RequirePassphrase { new: sv(weak) }));
        assert_eq!(e.code, FailureCode::Invalid);
        assert!(e.message.starts_with("the passphrase is "), "{e:?}");
    }
    assert_eq!(f.ks.loads(), loads, "the vault was not even opened");
    assert!(f.vault_bytes() == bytes);
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::KeyStore)));
}

#[test]
fn the_kept_file_goes_at_the_first_store_open_of_a_later_service() {
    let mut f = Fx::passphrase();
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let kept = f.root().join(KEPT_PASSPHRASE_FILE);
    assert!(kept.exists());
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv("") }).unwrap();
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(kept.exists(), "not in the service that turned it off");
    f.restart();
    assert!(kept.exists(), "the load opens nothing");
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert!(!kept.exists(), "the first store open of a later service");
}

#[test]
fn the_deferred_list_is_written_before_the_switch() {
    let mut f = Fx::passphrase();
    f.run(Command::Lock).unwrap();
    // A switch turned off while locked: recorded, written at the open.
    f.run(Command::SetFolder { folder: "/w".into(), template: NAME.into(), seen: None, on: false }).unwrap();
    let bytes = f.vault_bytes();
    test_fail_deferred_writes(&f.root(), 2);
    let e = refused(f.run(Command::StopRequiringPassphrase { current: sv(PASS) }));
    assert_ne!(e.code, FailureCode::Reopen, "{e:?}");
    assert!(f.vault_bytes() == bytes, "nothing converted past a record that failed");
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert!(!f.root().join(KEPT_PASSPHRASE_FILE).exists() && f.ks.raw().is_none());
    test_fail_deferred_writes(&f.root(), 0);
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let on = |v: &VaultFile| v.sealed().unwrap().folders.get("/w").is_some_and(|x| x.on.iter().any(|t| t == NAME));
    let v = f.open_store();
    assert!(!on(&v), "the record reached the vault before the switch");
    intact(&v);
    // The kept passphrase copy holds the record too (it was written under the old form first).
    let kept_dir = f.d.path().join("kept");
    ensure_private(&kept_dir);
    std::fs::copy(f.root().join(KEPT_PASSPHRASE_FILE), kept_dir.join(VAULT_FILE)).unwrap();
    let k = VaultFile::open(&kept_dir, Unlock::Passphrase(&sv(PASS))).unwrap();
    assert!(!on(&k));
}

#[test]
fn the_service_is_silent_when_idle_after_a_switch() {
    let mut f = Fx::key_store();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    f.quiet(700);
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    f.quiet(700);
    f.switch_hook(|| test_hooks::fail_read_back(3));
    let _ = f.run(Command::RequirePassphrase { new: sv(PASS) });
    f.quiet(700);
}

// ------------------------------------------------------------------- Agent Mode and the sealed copy

/// Vault in Agent Mode and the sealed copy survive both switches (the notes after the merge
/// with the follow-ups).
#[test]
fn agent_mode_survives_both_switches() {
    let mut f = Fx::key_store();
    f.run(Command::SetAgentMode { on: true }).unwrap();
    assert_eq!(f.snap().agent_mode, Some(true));
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!((s.agent_mode, s.kind), (Some(true), Some(KeyKind::Passphrase)));
    assert!(s.drift.is_empty(), "{:?}", s.drift);
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv("") }).unwrap();
    let s = f.snap();
    assert_eq!((s.agent_mode, s.kind), (Some(true), Some(KeyKind::KeyStore)));
    assert!(s.drift.is_empty(), "{:?}", s.drift);
}

/// Carried note (a): "off" settles the mark before it starts. Two records of an earlier
/// switch whose items are gone (read under both names) are cleared first; without that, "off",
/// which does not read the legacy name outside the legacy folder, would keep both and refuse to
/// add its own.
#[test]
fn stop_requiring_settles_the_mark_first() {
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let store: Arc<dyn KeyStore> = Arc::new(MigratingKeyStore::new(cur.clone(), old.clone()));
    let mut f = Fx::bare(cur, store, true);
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    f.content();
    let mut v = f.open_pass(PASS);
    test_hooks::set_mark(&mut v, &[ITEM_A, ITEM_B]).unwrap();
    drop(v);
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::KeyStore)));
    intact(&f.open_store());
    assert!(old.raw().is_none(), "nothing written under the legacy name");
}

/// Carried note (b): the vault the service turns on has the default key derivation settings,
/// whatever the configuration's (the tests' are lighter).
#[test]
fn the_switch_writes_the_default_key_derivation() {
    let mut f = Fx::key_store();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let d = KdfParams::DEFAULT;
    assert_eq!(header_kdf(&f.vault_bytes()), (d.m_kib, d.t, d.p));
    // An older passphrase vault of the lighter settings is turned off and on again: the default.
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    f.run(Command::RequirePassphrase { new: sv(PASS2) }).unwrap();
    assert_eq!(header_kdf(&f.vault_bytes()), (d.m_kib, d.t, d.p));
}

/// Quick keys: QuickAdd's Save and Test waits in the service while the form switches; its
/// Save Anyway writes into the vault in its new form (opened again from the store when the
/// file's header now says key store), or refuses while the vault waits for the passphrase:
/// never into a dropped handle.
#[test]
fn quick_add_save_anyway_across_a_switch() {
    let mut f = Fx::key_store();
    let with_test = |f: &Fx, name: &str, key: &str| {
        let mut t = model::quick_template(name, &format!("{}/api", f.server.origin()), Auth::Bearer { token: "token".into() }, true).unwrap();
        t.test = Some(serde_json::from_value(json!({"method": "GET", "path": "/status/500", "expect": "200-299"})).unwrap());
        Command::QuickAdd { template: t, secrets: vec![("token".into(), sv(key))], plain: BTreeMap::new(), folder: Some("/w".into()), seen: None, test_first: true }
    };
    let wait = |f: &mut Fx, name: &str, key: &str| match f.run(with_test(f, name, key)) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        other => panic!("{other:?}"),
    };
    // "On" done: into the passphrase vault.
    let pending = wait(&mut f, "quick-one", OTHER_SECRET);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    f.run(Command::ResolvePending { pending, save: true }).unwrap();
    let v = f.open_pass(PASS);
    assert!(secret_of(&v, "quick-one/default").as_deref() == Some(OTHER_SECRET), "written into the passphrase vault");
    intact(&v);
    drop(v);
    assert!(f.ks.raw().is_none(), "no key item made again");
    // "Off" in place but not read back: the vault is closed; the save opens it from the store.
    let pending = wait(&mut f, "quick-two", PLANTED_SECRET);
    f.switch_hook(|| test_hooks::fail_read_back(3));
    assert_eq!(f.code(Command::StopRequiringPassphrase { current: sv(PASS) }), FailureCode::Reopen);
    f.run(Command::ResolvePending { pending, save: true }).unwrap();
    let v = f.open_store();
    assert!(secret_of(&v, "quick-two/default").as_deref() == Some(PLANTED_SECRET), "written into the key-store vault");
    assert!(secret_of(&v, "quick-one/default").as_deref() == Some(OTHER_SECRET));
    drop(v);
    // "On" in place but not read back: the vault waits for the passphrase; the save is refused.
    let pending = wait(&mut f, "quick-three", SECRET);
    f.switch_hook(|| test_hooks::fail_read_back(3));
    assert_eq!(f.code(Command::RequirePassphrase { new: sv(PASS2) }), FailureCode::Reopen);
    let bytes = f.vault_bytes();
    let e = refused(f.run(Command::ResolvePending { pending, save: true }));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultLocked, UNLOCK_TO_CHANGE));
    assert!(f.vault_bytes() == bytes, "nothing written");
    f.run(Command::Unlock { passphrase: sv(PASS2) }).unwrap();
    let v = f.open_pass(PASS2);
    assert!(secret_of(&v, "quick-three/default").is_none());
    assert!(secret_of(&v, "quick-two/default").as_deref() == Some(PLANTED_SECRET));
}

/// Quick keys and the local endpoint: a request held on a card while the form switches is
/// answered as with a locked vault (`423` at the endpoint) and sends nothing, whether the switch
/// is done or must be opened again.
#[test]
fn a_held_card_through_a_switch_answers_locked_and_sends_nothing() {
    let mut f = Fx::key_store();
    let card = |r: Result<Outcome, Failure>| match hub_reply(r) {
        HubReply::NeedsCard(c) => c.call,
        other => panic!("expected a card, got {other:?}"),
    };
    let c = card(f.run(local(Method::Post, "/v1/items", Some("{\"a\":1}"))));
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let (code, message) = hub_error(f.run(Command::HubDecide { call: c, decision: CardDecision::AllowOnce }));
    assert_eq!((code.as_str(), endpoint_answer(&code, &message).0), ("vault_locked", 423), "{message}");
    // Read back failed: the vault is closed.
    let c = card(f.run(local(Method::Post, "/v1/items", Some("{\"a\":2}"))));
    f.switch_hook(|| test_hooks::fail_read_back(3));
    assert_eq!(f.code(Command::StopRequiringPassphrase { current: sv(PASS) }), FailureCode::Reopen);
    let (code, message) = hub_error(f.run(Command::HubDecide { call: c, decision: CardDecision::AllowOnce }));
    assert_eq!((code.as_str(), endpoint_answer(&code, &message).0), ("vault_locked", 423), "{message}");
    assert!(f.server.requests().is_empty(), "nothing was sent");
}

/// Carried note (e): Start Over moves a file of an unfinished switch aside even when vault.bin
/// is gone (never deleted, never left to be taken for the next vault).
#[test]
fn start_over_moves_a_lone_pending_file_aside() {
    let mut f = Fx::passphrase();
    let pending = f.vault_bytes();
    std::fs::write(f.root().join(PENDING_REKEY_FILE), &pending).unwrap();
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    assert!(matches!(f.snap().vault, VaultState::Failed(_)));
    f.run(Command::StartOver).unwrap();
    assert!(!f.root().join(PENDING_REKEY_FILE).exists(), "moved aside");
    let aside: Vec<String> = files(&f.root()).into_iter().filter(|n| n.starts_with("vault.bin.rekey.damaged-")).collect();
    assert_eq!(aside.len(), 1, "{:?}", files(&f.root()));
    assert!(std::fs::read(f.root().join(&aside[0])).unwrap() == pending, "byte for byte");
    let s = f.snap();
    assert!(!s.form_changed);
    assert!(matches!(s.vault, VaultState::None { .. }), "{:?}", s.vault);
}

/// Carried note (d): the copy of a legacy key before the folder moves is made under the lock and
/// only beside a key-store vault: a folder whose vault turned passphrase meanwhile gets no item.
#[test]
fn a_legacy_key_is_never_copied_beside_a_passphrase_vault() {
    let _g = serial();
    let t = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let legacy = t.path().join(LEGACY_DIR_NAME);
    ensure_private(&legacy);
    std::fs::write(legacy.join("connections.json"), b"{\"templates\": []}\n").unwrap();
    drop(VaultFile::create(&legacy, NewKey::KeyStore(&*old)).unwrap());
    // Another process turns the vault passphrase between the probe and the copy.
    let passphrase_bytes = {
        let p = t.path().join("p");
        std::fs::create_dir_all(&p).unwrap();
        drop(VaultFile::create(&p, NewKey::Passphrase(&sv(PASS), KDF)).unwrap());
        std::fs::read(p.join(VAULT_FILE)).unwrap()
    };
    let target = legacy.join(VAULT_FILE);
    test_hooks::after_lock(Some(Box::new(move || std::fs::write(&target, &passphrase_bytes).unwrap())));
    let d = VaultDir::open(t.path(), &ks).unwrap();
    test_hooks::after_lock(None);
    assert!(cur.raw().is_none(), "no key item beside a passphrase vault");
    assert_eq!(VaultFile::probe(d.root()).unwrap(), Some(KeyKind::Passphrase));
    // Without the race the key is copied as before.
    let t = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let legacy = t.path().join(LEGACY_DIR_NAME);
    ensure_private(&legacy);
    std::fs::write(legacy.join("connections.json"), b"{\"templates\": []}\n").unwrap();
    drop(VaultFile::create(&legacy, NewKey::KeyStore(&*old)).unwrap());
    let d = VaultDir::open(t.path(), &ks).unwrap();
    assert!(cur.raw().is_some() && cur.raw() == old.raw(), "copied");
    assert_eq!(d.root(), t.path().join(DIR_NAME));
}

/// Carried note (f): a lost commit of "on" (vault.bin the old key-store file, the passphrase
/// pending file beside it, the store empty) is recovered by nothing an agent or the local
/// endpoint sends: no file moves, no store read.
#[test]
fn nothing_recovers_on_an_agents_or_the_endpoints_call() {
    let mut f = Fx::key_store();
    let old_bytes = f.vault_bytes();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let pending = f.vault_bytes();
    std::fs::write(f.root().join(PENDING_REKEY_FILE), &pending).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), &old_bytes).unwrap();
    assert!(f.ks.raw().is_none());
    f.restart();
    let before = files(&f.root());
    let loads = f.ks.loads();
    for c in [list(), local(Method::Get, "/v1/items", None), local(Method::Post, "/v1/items", Some("{}"))] {
        // the file touched again (same bytes): each agent's command reads its header again
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(f.root().join(VAULT_FILE), &old_bytes).unwrap();
        let (code, _) = hub_error(f.run(c));
        assert_eq!(code, "vault_locked");
    }
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert_eq!(files(&f.root()), before, "nothing moved");
    assert!(f.vault_bytes() == old_bytes);
    assert!(std::fs::read(f.root().join(PENDING_REKEY_FILE)).unwrap() == pending);
}

// ------------------------------------------------------------------------------ no secret

#[test]
fn no_passphrase_key_or_fingerprint_in_any_event_or_log() {
    let mut f = Fx::key_store();
    let k1 = f.ks.raw().unwrap();
    // A card waiting through the switch (the endpoint's door).
    let card = match hub_reply(f.run(local(Method::Post, "/v1/items", Some("{\"a\":1}")))) {
        HubReply::NeedsCard(c) => c.call,
        other => panic!("{other:?}"),
    };
    f.ks.fail_delete(true);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let _ = f.run(Command::HubDecide { call: card, decision: CardDecision::AllowOnce });
    let _ = f.run(Command::RemoveLeftoverKey);
    f.ks.fail_delete(false);
    f.run(Command::RemoveLeftoverKey).unwrap();
    let _ = f.run(Command::StopRequiringPassphrase { current: sv(WRONG) });
    let _ = f.run(Command::RequirePassphrase { new: sv(PASS2) });
    let _ = f.run(Command::RequirePassphrase { new: sv("zq7can") });
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let k2 = f.ks.raw().unwrap();
    f.run(Command::RequirePassphrase { new: sv(PASS2) }).unwrap();
    f.switch_hook(|| test_hooks::fail_read_back(3));
    let _ = f.run(Command::StopRequiringPassphrase { current: sv(PASS2) });
    let k3 = f.ks.raw().unwrap();
    let _ = f.run(Command::Unlock { passphrase: sv("") });
    let _ = f.run(list());
    let _ = f.run(local(Method::Get, "/v1/items", None));
    // The swap and its acceptance.
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let planted_dir = f.d.path().join("planted");
    let k4 = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&k4).unwrap();
    let _ = f.run(list());
    let _ = f.run(Command::Unlock { passphrase: sv(PASS) });
    f.run(Command::AcceptKeyStoreVault).unwrap();
    let _ = f.run(local(Method::Get, "/v1/items", None));
    let _ = f.snap();
    let mut text = f.said.join("\n");
    text.push_str(&logged());
    assert!(!text.is_empty());
    for p in [PASS, PASS2, WRONG, SECRET, OTHER_SECRET, PLANTED_SECRET, "zq7canary", "zq7can"] {
        assert!(!text.contains(p), "an event or the log holds a passphrase or a key");
    }
    for k in [&k1, &k2, &k3, &k4] {
        let item = String::from_utf8_lossy(k).to_string();
        assert!(!text.contains(&item), "an event or the log holds a store item");
        assert!(!text.contains(&item[..12]), "an event or the log holds part of a store item");
        let fp = hex_sha256(k);
        assert!(!text.contains(&fp) && !text.contains(&fp[..16]) && !text.contains(&fp.to_uppercase()), "an event or the log holds a fingerprint");
    }
    for k in [ITEM_A, ITEM_B, FOREIGN] {
        assert!(!text.contains(&hex_sha256(k)));
    }
}

/// Window B held the key-store vault, A turned the passphrase on, B saw
/// it and never unlocked. A key-store copy of the same id at a higher generation is put back
/// with its old key: B opens nothing and writes no key into it.
#[test]
fn a_window_that_only_saw_the_passphrase_vault_opens_no_key_store_vault_put_back() {
    let mut a = Fx::key_store();
    let mut b = a.second();
    b.run(set_keys(REF, OTHER_SECRET)).unwrap();
    let (old_item, old_bytes) = (a.ks.raw().unwrap(), a.vault_bytes());
    a.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let now = a.open_pass(PASS).generation();
    assert_eq!(state(&b.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)), "B saw the switch");
    let copy = a.d.path().join("copy");
    ensure_private(&copy);
    std::fs::write(copy.join(VAULT_FILE), &old_bytes).unwrap();
    let mk = MemoryKeyStore::new();
    mk.store(&old_item).unwrap();
    let mut v = VaultFile::open(&copy, Unlock::KeyStore(&mk)).unwrap();
    while v.generation() <= now + 2 {
        v.apply(vec![Change::Set { id: SecretId::conn(&reference(REF), "token"), value: sv(PLANTED_SECRET), keep_previous: false, changed: "2026-12-07".into() }]).unwrap();
    }
    drop(v);
    let planted = std::fs::read(copy.join(VAULT_FILE)).unwrap();
    std::fs::write(b.root().join(VAULT_FILE), &planted).unwrap();
    a.ks.store(&old_item).unwrap();
    let loads = b.ks.loads();
    for c in [quick(&b.server.origin(), "new-key", SECRET), save_key(REF, SECRET), set_keys(REF, SECRET), Command::Unlock { passphrase: sv("") }] {
        let e = refused(b.run(c));
        assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
    }
    assert_eq!(b.ks.loads(), loads, "no store read");
    assert!(std::fs::read(b.root().join(VAULT_FILE)).unwrap() == planted, "the planted file is untouched");
    assert!(b.snap().form_changed);
}

/// A window that saw a passphrase vault and never unlocked it; vault.bin
/// is deleted: the next quick key makes no key-store vault, the file is reported removed.
#[test]
fn a_vanished_passphrase_vault_is_reported_not_replaced() {
    let mut a = Fx::passphrase();
    let mut b = a.second();
    assert_eq!(state(&b.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
    std::fs::remove_file(b.root().join(VAULT_FILE)).unwrap();
    let e = refused(b.run(quick(&b.server.origin(), "new-key", OTHER_SECRET)));
    assert_eq!(e.code, FailureCode::VaultFailed, "{e:?}");
    assert!(e.message.contains("removed"), "{e:?}");
    assert!(refused(b.run(save_key(REF, OTHER_SECRET))).message.contains("removed"));
    assert!(!b.root().join(VAULT_FILE).exists(), "no vault made");
    assert!(b.ks.raw().is_none(), "no key item made");
    assert!(matches!(b.snap().vault, VaultState::Failed(_)));
    // Start Over is the way to a new vault, as for a window that had it open.
    b.run(Command::StartOver).unwrap();
    assert!(matches!(b.snap().vault, VaultState::None { .. }));
    let _ = &mut a;
}

/// Where the switch is not offered (the app today), a passphrase
/// window whose vault another window replaced by Start Over and a quick key shows the changed
/// form, writes nothing, and the user's Accept opens the other window's vault as it is.
#[test]
fn accept_is_the_way_out_where_the_switch_is_not_offered() {
    let mut a = Fx::with_store(false);
    a.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    a.content();
    let mut b = a.second();
    b.run(Command::StartOver).unwrap();
    b.run(quick(&b.server.origin(), "b-key", OTHER_SECRET)).unwrap();
    assert_eq!(b.probe(), Some(KeyKind::KeyStore));
    let (bytes, item) = (b.vault_bytes(), b.ks.raw());
    for c in [set_keys(REF, SECRET), quick(&a.server.origin(), "a-key", SECRET), Command::Unlock { passphrase: sv("") }] {
        let e = refused(a.run(c));
        assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
    }
    assert!(a.snap().form_changed);
    assert!(b.vault_bytes() == bytes && b.ks.raw() == item, "nothing written before the accept");
    let aside = |f: &Fx| files(&f.root()).into_iter().filter(|n| n.starts_with("vault.bin.damaged-")).count();
    let moved = aside(&a);
    a.run(Command::AcceptKeyStoreVault).unwrap();
    let s = a.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed);
    assert!(b.vault_bytes() == bytes, "B's vault as it was");
    assert_eq!(aside(&a), moved, "nothing of B's moved aside");
    assert!(secret_of(&a.open_store(), "b-key/default").as_deref() == Some(OTHER_SECRET));
    assert!(s.connections.template("b-key").is_some(), "A shows B's vault");
}

/// A window running at the same time keeps another window's kept
/// passphrase copy: it was not there when this window loaded.
#[test]
fn a_concurrent_window_keeps_the_kept_file_of_anothers_off() {
    let mut a = Fx::key_store();
    let mut b = a.second();
    a.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    a.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let kept = a.root().join(KEPT_PASSPHRASE_FILE);
    assert!(kept.exists());
    // B's first store open (B never saw the passphrase form: no command ran in between)
    b.run(set_keys(REF, SECRET)).unwrap();
    assert_eq!(state(&b.snap()), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(kept.exists(), "not B's to drop: B's run is not later than A's off");
}

/// An "off" that failed keeps the memory: a swap after it is still refused.
#[test]
fn a_failed_off_keeps_the_memory() {
    let mut f = Fx::passphrase();
    f.ks.store(FOREIGN).unwrap();
    assert_eq!(f.code(Command::StopRequiringPassphrase { current: sv(PASS) }), FailureCode::ForeignKeyItem);
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&item).unwrap();
    let e = refused(f.run(Command::Unlock { passphrase: sv("") }));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
}

/// "on" that must be opened again remembers the passphrase form.
#[test]
fn an_on_that_must_be_reopened_remembers_the_passphrase() {
    let mut f = Fx::key_store();
    f.switch_hook(|| test_hooks::fail_read_back(3));
    assert_eq!(f.code(Command::RequirePassphrase { new: sv(PASS) }), FailureCode::Reopen);
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&item).unwrap();
    let e = refused(f.run(Command::Unlock { passphrase: sv("") }));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, FORM_CHANGED));
}

/// The swap undone (the passphrase file back): the passphrase opens it again
/// without Start Over.
#[test]
fn the_passphrase_vault_put_back_opens_with_the_passphrase() {
    let mut f = Fx::passphrase();
    let original = f.vault_bytes();
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&item).unwrap();
    assert!(f.snap().form_changed);
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(f.root().join(VAULT_FILE), &original).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::Passphrase)), "it asks for the passphrase");
    assert!(!s.form_changed, "no changed-form dialog for the passphrase vault itself");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(!s.form_changed);
}

/// Another process stores a DIFFERENT item under the new name between the
/// read and the lock: the legacy folder is kept (judged as an item found before), the item is
/// left as it is.
#[test]
fn a_different_item_stored_meanwhile_keeps_the_legacy_folder() {
    let _g = serial();
    let t = tempfile::tempdir().unwrap();
    let (cur, old) = (Arc::new(MemoryKeyStore::new()), Arc::new(MemoryKeyStore::new()));
    let ks = MigratingKeyStore::new(cur.clone(), old.clone());
    let legacy = t.path().join(LEGACY_DIR_NAME);
    ensure_private(&legacy);
    std::fs::write(legacy.join("connections.json"), b"{\"templates\": []}\n").unwrap();
    drop(VaultFile::create(&legacy, NewKey::KeyStore(&*old)).unwrap());
    let c = cur.clone();
    test_hooks::after_lock(Some(Box::new(move || c.store(FOREIGN).unwrap())));
    let d = VaultDir::open(t.path(), &ks).unwrap();
    test_hooks::after_lock(None);
    assert_eq!(d.root(), legacy, "not moved");
    assert!(cur.raw().as_deref() == Some(FOREIGN), "the other item is left as it is");
    assert!(legacy.join(VAULT_FILE).exists());
}

/// Start Over when the pending file's header cannot be read: it is moved aside,
/// not taken for "nothing there".
#[cfg(unix)]
#[test]
fn start_over_moves_an_unreadable_pending_file_aside() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = Fx::passphrase();
    let pending = f.root().join(PENDING_REKEY_FILE);
    std::fs::write(&pending, f.vault_bytes()).unwrap();
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    std::fs::set_permissions(&pending, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(std::fs::read(&pending).is_err(), "the precondition: the pending file must not read; this test cannot show anything as root, run it as a normal user");
    f.run(Command::StartOver).unwrap();
    assert!(!pending.exists(), "moved aside");
    assert_eq!(files(&f.root()).iter().filter(|n| n.starts_with("vault.bin.rekey.damaged-")).count(), 1, "{:?}", files(&f.root()));
}

// ------------------------------------------------- recovery, the load rule, Start Over

/// The built state of a lost commit of "on": vault.bin the old key-store
/// file, the passphrase pending file beside it, the store empty; then a new run's Load. Returns
/// (the old file, the pending file).
fn lost_on(f: &mut Fx) -> (Vec<u8>, Vec<u8>) {
    let old = f.vault_bytes();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let pending = f.vault_bytes();
    std::fs::write(f.root().join(PENDING_REKEY_FILE), &pending).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), &old).unwrap();
    assert!(f.ks.raw().is_none());
    f.restart();
    (old, pending)
}

/// Every file of the vault folder with its bytes.
fn folder(f: &Fx) -> Vec<(String, Vec<u8>)> {
    files(&f.root()).into_iter().filter(|n| n != "vault.lock").map(|n| (n.clone(), std::fs::read(f.root().join(&n)).unwrap_or_default())).collect()
}

fn aside(f: &Fx, prefix: &str) -> Vec<Vec<u8>> {
    files(&f.root()).into_iter().filter(|n| n.starts_with(prefix)).map(|n| std::fs::read(f.root().join(n)).unwrap()).collect()
}

fn last(f: &Fx) -> Arc<Snapshot> {
    f.last.clone().expect("a snapshot")
}

#[test]
fn a_lost_commit_of_on_is_recoverable_and_recovered() {
    let mut f = Fx::key_store();
    let (old, _) = lost_on(&mut f);
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::KeyStore)), "the load opens nothing");
    assert!(!s.recoverable, "not known before the store was asked");
    // The user's first command asks the store, which holds no key for it.
    let e = refused(f.run(set_keys(REF, OTHER_SECRET)));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, RECOVER));
    let s = last(&f);
    assert_eq!(s.vault, VaultState::Failed(RECOVER.into()));
    assert!(s.recoverable);
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(!s.recoverable && !s.form_changed, "{s:?}");
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    intact(&f.open_pass(PASS));
    assert!(!f.root().join(PENDING_REKEY_FILE).exists());
    assert!(aside(&f, "vault.bin.damaged-") == vec![old], "the old file is moved aside, byte for byte");
    // It is this run's passphrase vault now: a save goes into it, Lock asks for the passphrase.
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert!(secret_of(&f.open_pass(PASS), REF).as_deref() == Some(OTHER_SECRET));
    f.run(Command::Lock).unwrap();
    assert_eq!(f.code(set_keys(REF, SECRET)), FailureCode::VaultLocked);
    assert!(f.ks.raw().is_none(), "no key item made");
}

/// Mutation ("an absent vault.bin is not set up"). Quick keys: QuickAdd's create path refuses
/// there too.
#[test]
fn an_absent_vault_bin_beside_a_pending_file_is_never_not_set_up() {
    let mut f = Fx::key_store();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    let pending = f.vault_bytes();
    std::fs::write(f.root().join(PENDING_REKEY_FILE), &pending).unwrap();
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    // This run (which knew the passphrase form), then a new run (which knows nothing).
    for restart in [false, true] {
        if restart {
            f.restart();
        }
        let s = f.snap();
        assert_eq!(s.vault, VaultState::Failed(RECOVER.into()), "restart {restart}: {s:?}");
        assert!(s.recoverable);
        for c in [set_keys(REF, OTHER_SECRET), save_key(REF, OTHER_SECRET), quick(&f.server.origin(), "new-key", OTHER_SECRET), Command::SetPassphrase { new: sv(PASS2) }] {
            let e = refused(f.run(c));
            assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, RECOVER), "restart {restart}");
        }
        assert!(!f.root().join(VAULT_FILE).exists(), "no vault made");
        assert!(f.ks.raw().is_none(), "the store was never written");
        assert!(std::fs::read(f.root().join(PENDING_REKEY_FILE)).unwrap() == pending, "the pending file as it was");
    }
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
    intact(&f.open_pass(PASS));
}

/// The store's write of "off" lost: the kept file is the passphrase vault as at the switch. In the
/// same run that turned it off (the run's generation floor is the key-store file's, higher than
/// the kept copy's: the user's recovery is not refused for it).
#[test]
fn a_lost_store_write_of_off_is_recovered_from_the_kept_file() {
    let mut f = Fx::passphrase();
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    // A key saved after the switch is not in the kept copy.
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    let after = f.vault_bytes();
    f.ks.delete().unwrap();
    f.run(Command::Lock).unwrap();
    let e = refused(f.run(Command::Unlock { passphrase: sv("") }));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, RECOVER));
    assert!(last(&f).recoverable);
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "{s:?}");
    assert!(s.notices.iter().any(|n| n == RECOVERED_FROM_KEPT), "{:?}", s.notices);
    intact(&f.open_pass(PASS));
    assert!(!f.root().join(KEPT_PASSPHRASE_FILE).exists());
    assert!(aside(&f, "vault.bin.damaged-") == vec![after], "the key-store file, with the later key, is kept aside");
    // A new run asks for the passphrase.
    f.restart();
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
}

#[test]
fn recovery_with_a_wrong_passphrase_is_wrong_passphrase_and_moves_nothing() {
    let mut f = Fx::key_store();
    lost_on(&mut f);
    assert_eq!(f.code(set_keys(REF, OTHER_SECRET)), FailureCode::VaultFailed);
    let before = folder(&f);
    let e = refused(f.run(Command::RecoverWithPassphrase { passphrase: sv(WRONG) }));
    assert_eq!(e.code, FailureCode::WrongPassphrase, "{e:?}");
    assert!(folder(&f) == before, "nothing moved, nothing written");
    let s = last(&f);
    assert_eq!(s.vault, VaultState::Failed(RECOVER.into()));
    assert!(s.recoverable, "still waiting for the passphrase");
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    intact(&f.open_pass(PASS));
}

/// Mutation (recovery without its own command's check).
#[test]
fn recovery_is_refused_when_nothing_is_recoverable() {
    // An open passphrase vault.
    let mut f = Fx::passphrase();
    assert_eq!(f.code(Command::RecoverWithPassphrase { passphrase: sv(PASS) }), FailureCode::Invalid);
    // Locked, with a kept file beside it: the vault opens as it is.
    f.run(Command::Lock).unwrap();
    std::fs::write(f.root().join(KEPT_PASSPHRASE_FILE), f.vault_bytes()).unwrap();
    let before = folder(&f);
    assert_eq!(f.code(Command::RecoverWithPassphrase { passphrase: sv(PASS) }), FailureCode::Invalid);
    assert!(folder(&f) == before);
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
    drop(f);
    // A lost commit of "on" that the user's store open has not met yet: nothing is known to
    // be wrong, nothing is recovered.
    let mut f = Fx::key_store();
    lost_on(&mut f);
    let (before, loads) = (folder(&f), f.ks.loads());
    assert_eq!(f.code(Command::RecoverWithPassphrase { passphrase: sv(PASS) }), FailureCode::Invalid);
    assert!(folder(&f) == before, "nothing moved");
    assert_eq!(f.ks.loads(), loads, "no store read");
}

/// Mutation (recovery on the way to another command). The service twin of the existing
/// `nothing_recovers_on_an_agents_or_the_endpoints_call`, with vault.bin gone beside the pending
/// file of "on" and an agent's call the first command to see it (the state is known from the
/// headers alone).
#[test]
fn an_agents_call_never_recovers() {
    let mut f = Fx::key_store();
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    std::fs::write(f.root().join(PENDING_REKEY_FILE), f.vault_bytes()).unwrap();
    f.restart();
    assert_eq!(state(&last(&f)), (VaultState::Locked, Some(KeyKind::Passphrase)));
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    let (before, loads) = (folder(&f), f.ks.loads());
    let mut first = true;
    for c in [list(), local(Method::Get, "/v1/items", None), local(Method::Post, "/v1/items", Some("{}"))] {
        assert_eq!(hub_error(f.run(c)).0, "vault_locked");
        if std::mem::take(&mut first) {
            let s = last(&f);
            assert_eq!(s.vault, VaultState::Failed(RECOVER.into()), "the agent's call saw it");
            assert!(s.recoverable, "it waits for the user");
        }
    }
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(folder(&f) == before, "nothing moved");
    // The present vault.bin (the store not asked yet): the same.
    drop(f);
    let mut f = Fx::key_store();
    let (old, _) = lost_on(&mut f);
    let (before, loads) = (folder(&f), f.ks.loads());
    for c in [list(), local(Method::Get, "/v1/items", None)] {
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(f.root().join(VAULT_FILE), &old).unwrap();
        assert_eq!(hub_error(f.run(c)).0, "vault_locked");
    }
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(folder(&f) == before, "nothing moved");
    assert!(!last(&f).recoverable, "only the user's store open finds it");
}

/// Mutation ("the load rule only on the user's command"): a crashed "off" (Stop::OffStored:
/// vault.bin still the passphrase vault, a verified key-store pending file beside it, its key K2
/// in the store). A new run's Load, and another window's agent's call as its first command after
/// the crash, remove the pending file with no store read; K2 goes at the user's Unlock.
#[test]
fn any_load_removes_a_pending_file_beside_a_passphrase_vault() {
    for agent in [false, true] {
        let mut a = Fx::passphrase();
        let mut b = a.second();
        a.switch_hook(|| test_hooks::stop_at(Some(test_hooks::Stop::OffStored)));
        assert_eq!(refused(a.run(Command::StopRequiringPassphrase { current: sv(PASS) })).message, STOPPED);
        let pending = a.root().join(PENDING_REKEY_FILE);
        assert!(pending.exists(), "the crash left the pending file");
        assert_eq!(a.probe(), Some(KeyKind::Passphrase));
        let k2 = a.ks.raw().expect("K2 stored");
        let loads = a.ks.loads();
        if agent {
            assert_eq!(hub_error(b.run(list())).0, "vault_locked");
            assert_eq!(state(&last(&b)), (VaultState::Locked, Some(KeyKind::Passphrase)));
        } else {
            a.restart();
            assert_eq!(state(&last(&a)), (VaultState::Locked, Some(KeyKind::Passphrase)));
        }
        assert!(!pending.exists(), "agent {agent}: the pending file is gone");
        assert_eq!(a.ks.loads(), loads, "agent {agent}: no store read");
        assert!(a.ks.raw().as_deref() == Some(&k2[..]), "K2 waits for the user");
        let w = if agent { &mut b } else { &mut a };
        w.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
        assert_eq!(state(&last(w)), (VaultState::Open, Some(KeyKind::Passphrase)));
        assert!(w.ks.raw().is_none(), "the unlock's settle removed K2");
        intact(&w.open_pass(PASS));
    }
}

/// Pinned, not changed: a first vault made by SetPassphrase is a passphrase vault even where the
/// store answers.
#[test]
fn set_passphrase_makes_a_passphrase_vault_even_when_a_store_answers() {
    let mut f = Fx::with_store(true);
    assert!(matches!(last(&f).vault, VaultState::None { setup: ferrum_vault::keystore::Setup::KeyStore }), "{:?}", last(&f).vault);
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert!(f.ks.raw().is_none(), "no store item");
    f.content();
    intact(&f.open_pass(PASS));
    assert!(f.ks.raw().is_none());
}

/// Mutation ("create by the default after the move"). Quick keys: the next key goes into the new
/// passphrase vault. Vault in Agent Mode is off after it, as after Start Over.
#[test]
fn start_over_with_a_passphrase_never_leaves_a_key_store_vault() {
    let mut f = Fx::passphrase();
    f.run(Command::SetAgentMode { on: true }).unwrap();
    assert_eq!(f.snap().agent_mode, Some(true));
    let old = f.vault_bytes();
    f.run(Command::StartOverWithPassphrase { new: sv(PASS2) }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(!s.form_changed && !s.recoverable);
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert!(f.ks.raw().is_none(), "no store item");
    assert!(secret_of(&f.open_pass(PASS2), REF).is_none(), "a new, empty vault");
    assert!(aside(&f, "vault.bin.damaged-") == vec![old]);
    assert!(s.connections.instances.iter().all(|i| i.fields_set.is_empty()) && !s.connections.agent_mode, "{:?}", s.connections);
    f.run(quick(&f.server.origin(), "next-key", OTHER_SECRET)).unwrap();
    assert!(secret_of(&f.open_pass(PASS2), "next-key/default").as_deref() == Some(OTHER_SECRET));
    assert!(f.ks.raw().is_none());
    f.restart();
    assert_eq!(state(&last(&f)), (VaultState::Locked, Some(KeyKind::Passphrase)));
}

/// Mutation ("header only"): this run knew the passphrase form, the file is gone (and then a
/// key-store vault is in its place): accepted.
#[test]
fn start_over_with_a_passphrase_is_accepted_for_a_vault_removed_while_open() {
    let mut f = Fx::passphrase();
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    let s = f.snap();
    assert!(matches!(&s.vault, VaultState::Failed(m) if m.contains("removed")), "{s:?}");
    f.run(Command::StartOverWithPassphrase { new: sv(PASS2) }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(secret_of(&f.open_pass(PASS2), REF).is_none());
    drop(f);
    // Removed, then a key-store vault put in its place (FORM_CHANGED).
    let mut f = Fx::passphrase();
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    let _ = f.snap();
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    let planted = std::fs::read(planted_dir.join(VAULT_FILE)).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), &planted).unwrap();
    f.ks.store(&item).unwrap();
    assert!(f.snap().form_changed);
    f.run(Command::StartOverWithPassphrase { new: sv(PASS2) }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert!(!s.form_changed);
    assert!(aside(&f, "vault.bin.damaged-") == vec![planted], "the planted file is moved aside, never deleted");
    assert!(f.ks.raw().as_deref() == Some(&item[..]), "its item is not touched");
}

#[test]
fn start_over_with_a_passphrase_is_accepted_for_an_unreadable_header() {
    let mut f = Fx::key_store();
    let garbage = b"not a vault file at all, only text\n".to_vec();
    std::fs::write(f.root().join(VAULT_FILE), &garbage).unwrap();
    assert!(matches!(f.snap().vault, VaultState::Failed(_)));
    f.run(Command::StartOverWithPassphrase { new: sv(PASS2) }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
    assert_eq!(f.probe(), Some(KeyKind::Passphrase));
    assert!(aside(&f, "vault.bin.damaged-") == vec![garbage]);
}

/// Mutation ("accept it for a key-store vault").
#[test]
fn start_over_with_a_passphrase_is_refused_for_a_key_store_vault() {
    let mut f = Fx::key_store();
    let (bytes, item) = (f.vault_bytes(), f.ks.raw());
    let check = |f: &mut Fx| {
        let e = refused(f.run(Command::StartOverWithPassphrase { new: sv(PASS2) }));
        assert_eq!(e.code, FailureCode::Invalid, "{e:?}");
        assert!(f.vault_bytes() == bytes && f.ks.raw() == item, "nothing moved, nothing written");
        assert!(aside(f, "vault.bin.damaged-").is_empty());
    };
    check(&mut f);
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::KeyStore)));
    f.run(Command::Lock).unwrap();
    check(&mut f);
    // A new run, which knows the form from the header alone.
    f.restart();
    check(&mut f);
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::KeyStore)));
}

#[test]
fn start_over_with_a_weak_passphrase_moves_nothing() {
    let mut f = Fx::passphrase();
    let before = folder(&f);
    for weak in ["zq7can", "zq7canary\nwith a line break", ""] {
        let e = refused(f.run(Command::StartOverWithPassphrase { new: sv(weak) }));
        assert_eq!(e.code, FailureCode::Invalid);
        assert!(e.message.starts_with("the passphrase is "), "{e:?}");
    }
    assert!(folder(&f) == before);
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)));
}

/// Start Over never deletes a pending or kept file, through either command.
#[test]
fn start_over_keeps_the_pending_and_the_kept_file_through_the_service() {
    for with_passphrase in [false, true] {
        let mut f = Fx::passphrase();
        let copy = f.vault_bytes();
        std::fs::write(f.root().join(PENDING_REKEY_FILE), &copy).unwrap();
        std::fs::write(f.root().join(KEPT_PASSPHRASE_FILE), &copy).unwrap();
        let _ = f.snap();
        let c = if with_passphrase { Command::StartOverWithPassphrase { new: sv(PASS2) } } else { Command::StartOver };
        f.run(c).unwrap();
        assert!(!f.root().join(PENDING_REKEY_FILE).exists() && !f.root().join(KEPT_PASSPHRASE_FILE).exists());
        assert!(aside(&f, "vault.bin.rekey.damaged-") == vec![copy.clone()], "{:?}", files(&f.root()));
        assert!(aside(&f, "vault.bin.passphrase-kept.damaged-") == vec![copy.clone()], "{:?}", files(&f.root()));
        assert!(aside(&f, "vault.bin.damaged-") == vec![copy.clone()]);
        if with_passphrase {
            assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
        } else {
            assert!(matches!(last(&f).vault, VaultState::None { .. }));
        }
    }
}

/// Plain Start Over is as before (the next vault is the store's), and the run forgets the
/// passphrase form: a key-store vault made after it is no "replaced" vault.
#[test]
fn plain_start_over_is_unchanged_and_resets_the_memory() {
    let mut f = Fx::passphrase();
    f.run(Command::StartOver).unwrap();
    let s = last(&f);
    assert!(matches!(s.vault, VaultState::None { setup: ferrum_vault::keystore::Setup::KeyStore }), "{s:?}");
    assert!(!s.form_changed && !s.recoverable);
    // Another window makes the next vault, by the store.
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    std::fs::write(f.root().join(VAULT_FILE), std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.ks.store(&item).unwrap();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap_or_else(|e| panic!("{e:?}"));
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(!s.form_changed);
    drop(f);
    // And this run's own next vault: by the store.
    let mut f = Fx::passphrase();
    f.run(Command::StartOver).unwrap();
    f.run(quick(&f.server.origin(), "next-key", OTHER_SECRET)).unwrap();
    assert_eq!(f.probe(), Some(KeyKind::KeyStore));
    assert!(f.ks.raw().is_some());
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::KeyStore)));
}

/// A run that loaded beside an older kept file keeps a fresh
/// one another window's "off" wrote meanwhile (only the file that was there at its load goes).
#[test]
fn a_run_that_loaded_beside_an_older_kept_file_keeps_a_fresh_one() {
    let mut a = Fx::passphrase();
    a.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let kept = a.root().join(KEPT_PASSPHRASE_FILE);
    let older = std::fs::read(&kept).unwrap();
    let mut b = a.second();
    std::thread::sleep(Duration::from_millis(20));
    a.run(Command::RequirePassphrase { new: sv(PASS2) }).unwrap();
    a.run(Command::StopRequiringPassphrase { current: sv(PASS2) }).unwrap();
    let fresh = std::fs::read(&kept).expect("a fresh kept file");
    assert!(fresh != older);
    // B's first store open.
    b.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert_eq!(state(&last(&b)), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert!(std::fs::read(&kept).ok() == Some(fresh), "not B's to drop");
    // A later run's first store open drops it, as before.
    b.restart();
    b.run(set_keys(REF, SECRET)).unwrap();
    assert!(!kept.exists());
}

/// The load rule at every command, not only when vault.bin changed: a key-store pending file put
/// beside an unchanged passphrase vault (with its key in the store) is gone after the next
/// command, an agent's included, with no store read.
#[test]
fn the_load_rule_runs_at_every_command() {
    let mut f = Fx::passphrase();
    let planted_dir = f.d.path().join("planted");
    let item = plant_key_store_vault(&planted_dir);
    f.ks.store(&item).unwrap();
    let pending = f.root().join(PENDING_REKEY_FILE);
    let loads = f.ks.loads();
    std::fs::write(&pending, std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    let _ = f.run(list());
    assert!(!pending.exists(), "an agent's call");
    std::fs::write(&pending, std::fs::read(planted_dir.join(VAULT_FILE)).unwrap()).unwrap();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    assert!(!pending.exists(), "the user's command");
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(f.ks.raw().as_deref() == Some(&item[..]), "the item is not this vault's: left as it is");
}

/// A copy of vault.bin saved earlier in this run is put
/// back as the pending file (and, the same, as the kept file) after vault.bin is deleted. The
/// passphrase opens it, but it is below the floor of this run: refused, the folder byte for byte
/// as it was, and the vault this run wrote is not rolled back.
#[test]
fn recovery_never_takes_a_copy_below_this_runs_floor() {
    for name in [PENDING_REKEY_FILE, KEPT_PASSPHRASE_FILE] {
        let mut f = Fx::passphrase();
        let saved = f.vault_bytes();
        f.run(set_keys(REF, OTHER_SECRET)).unwrap();
        std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
        std::fs::write(f.root().join(name), &saved).unwrap();
        let s = f.snap();
        assert_eq!(s.vault, VaultState::Failed(RECOVER.into()), "{name}");
        assert!(s.recoverable);
        let before = folder(&f);
        let e = refused(f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }));
        assert_eq!(e.code, FailureCode::VaultFailed, "{name}: {e:?}");
        assert!(e.message.contains("older copy"), "{name}: {e:?}");
        assert!(folder(&f) == before, "{name}: nothing moved");
        assert!(!f.root().join(VAULT_FILE).exists());
        let s = last(&f);
        assert!(matches!(s.vault, VaultState::Failed(_)) && !s.recoverable, "{name}: {s:?}");
        // a second try is refused the same way (the run is in the replaced state)
        assert_eq!(f.code(Command::RecoverWithPassphrase { passphrase: sv(PASS) }), FailureCode::Invalid);
        assert!(folder(&f) == before);
    }
}

/// An older vault (one an earlier Start Over moved aside) put back as
/// the pending file beside a vault.bin that does not parse. Refused before anything moves (the
/// garbled vault.bin is not moved aside, the old file does not become vault.bin).
#[test]
fn recovery_never_takes_an_older_vault_of_another_id() {
    let mut f = Fx::passphrase();
    let first = f.vault_bytes();
    f.run(Command::StartOver).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    f.run(save_key(REF, SECRET)).unwrap();
    std::fs::write(f.root().join(VAULT_FILE), b"not a vault file at all, only text\n").unwrap();
    std::fs::write(f.root().join(PENDING_REKEY_FILE), &first).unwrap();
    let s = f.snap();
    assert_eq!(s.vault, VaultState::Failed(RECOVER.into()), "{s:?}");
    let before = folder(&f);
    let e = refused(f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }));
    assert_eq!(e.code, FailureCode::VaultFailed, "{e:?}");
    assert!(e.message.contains("older copy"), "{e:?}");
    assert!(folder(&f) == before, "nothing moved");
}

/// The kept file of this run's own "off" is the one copy below the floor recovery
/// takes, also when the off's read-back failed (Reopen): exactly that copy (its id and
/// generation recorded at the off).
#[test]
fn recovery_takes_the_kept_copy_of_this_runs_own_off_after_a_reopen() {
    let mut f = Fx::passphrase();
    f.switch_hook(|| test_hooks::fail_read_back(3));
    assert_eq!(f.code(Command::StopRequiringPassphrase { current: sv(PASS) }), FailureCode::Reopen);
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    f.ks.delete().unwrap();
    f.run(Command::Lock).unwrap();
    assert_eq!(refused(f.run(Command::Unlock { passphrase: sv("") })).message, RECOVER);
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
    intact(&f.open_pass(PASS));
}

/// It has no floor in memory (the documented limit:
/// after a restart Ferrum cannot tell an older copy). What still holds there: the passphrase is
/// needed, nothing moves when it is wrong, a passphrase vault.bin is never replaced. What does
/// not: an older copy of the vault, put back as the pending file beside a removed vault.bin, is
/// taken (as that copy put back as vault.bin itself would be opened by the passphrase).
#[test]
fn a_new_run_has_no_floor_for_recovery() {
    let mut f = Fx::passphrase();
    let saved = f.vault_bytes();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    let newer = f.vault_bytes();
    // A passphrase vault.bin is never replaced, in a new run either.
    std::fs::write(f.root().join(PENDING_REKEY_FILE), &saved).unwrap();
    f.restart();
    assert_eq!(state(&last(&f)), (VaultState::Locked, Some(KeyKind::Passphrase)));
    assert_eq!(f.code(Command::RecoverWithPassphrase { passphrase: sv(PASS) }), FailureCode::Invalid);
    assert!(f.vault_bytes() == newer);
    // vault.bin removed: a wrong passphrase moves nothing.
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    f.restart();
    assert_eq!(last(&f).vault, VaultState::Failed(RECOVER.into()));
    let before = folder(&f);
    assert_eq!(f.code(Command::RecoverWithPassphrase { passphrase: sv(WRONG) }), FailureCode::WrongPassphrase);
    assert!(folder(&f) == before);
    // The limit: the older copy is taken.
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    assert!(f.vault_bytes() == saved, "the older copy is vault.bin now");
    intact(&f.open_pass(PASS));
}

/// "Off" in this run, its genuine kept file saved by someone. Returns the saved bytes.
fn off_and_save_kept(f: &mut Fx) -> Vec<u8> {
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    std::fs::read(f.root().join(KEPT_PASSPHRASE_FILE)).unwrap()
}

/// vault.bin deleted and `kept` put back as the kept file: recovery must refuse it, the folder
/// byte for byte as it was.
fn replay_is_refused(f: &mut Fx, kept: &[u8], why: &str) {
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    std::fs::write(f.root().join(KEPT_PASSPHRASE_FILE), kept).unwrap();
    let s = f.snap();
    assert_eq!(s.vault, VaultState::Failed(RECOVER.into()), "{why}: {s:?}");
    let before = folder(f);
    let e = refused(f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }));
    assert_eq!(e.code, FailureCode::VaultFailed, "{why}: {e:?}");
    assert!(e.message.contains("older copy"), "{why}: {e:?}");
    assert!(folder(f) == before, "{why}: nothing moved");
}

/// The kept copy of this run's "off" was recovered (the
/// store key lost), the vault was written since; the saved kept copy put back is below the floor.
#[test]
fn the_own_kept_copy_is_taken_once() {
    let mut f = Fx::passphrase();
    let kept = off_and_save_kept(&mut f);
    f.ks.delete().unwrap();
    f.run(Command::Lock).unwrap();
    assert_eq!(refused(f.run(Command::Unlock { passphrase: sv("") })).message, RECOVER);
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    replay_is_refused(&mut f, &kept, "after its recovery");
}

/// The passphrase turned on again in this run (with the same passphrase), the vault
/// written since: the saved kept copy of the earlier "off" is below the floor.
#[test]
fn the_own_kept_copy_expires_when_the_passphrase_is_on_again() {
    let mut f = Fx::passphrase();
    let kept = off_and_save_kept(&mut f);
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    replay_is_refused(&mut f, &kept, "on again here");
}

/// Another window turned the passphrase on again and wrote; this run only saw the
/// passphrase file (it never held it): the saved kept copy of its own "off" is below the floor.
#[test]
fn the_own_kept_copy_expires_when_another_window_turns_it_on_again() {
    let mut f = Fx::passphrase();
    let kept = off_and_save_kept(&mut f);
    let mut b = f.second();
    b.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    // this run sees the passphrase file
    assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)));
    b.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    b.run(set_keys(REF, OTHER_SECRET)).unwrap();
    replay_is_refused(&mut f, &kept, "on again elsewhere");
}

/// A run that already saw an older copy put back loses the exception, even
/// for the genuine kept file of its own "off".
#[test]
fn a_run_that_saw_an_older_copy_put_back_loses_the_own_kept_exception() {
    let mut f = Fx::passphrase();
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    let older = f.vault_bytes();
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(f.root().join(VAULT_FILE), &older).unwrap();
    let s = f.snap();
    assert!(matches!(&s.vault, VaultState::Failed(m) if m.contains("older copy")), "{s:?}");
    // vault.bin goes; the genuine kept file of this run's off is beside it
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    let s = f.snap();
    assert_eq!(s.vault, VaultState::Failed(RECOVER.into()), "{s:?}");
    let before = folder(&f);
    let e = refused(f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }));
    assert!(e.message.contains("older copy"), "{e:?}");
    assert!(folder(&f) == before, "nothing moved");
}

// ------------------------------------------------------------------------- Lock When Idle

/// A minute of the settable wall clock, in milliseconds.
const MINUTE: i64 = 60_000;

impl Fx {
    /// Move the service's wall clock by `ms` (back when negative).
    fn advance(&self, ms: i64) {
        self.wall.fetch_add(ms, Ordering::SeqCst);
    }

    fn auto_lock(&mut self, minutes: Option<u32>) {
        self.run(Command::SetAutoLock { minutes }).unwrap();
    }

    /// The deadline the newest snapshot gives (a `Load`, which is never a use).
    fn deadline(&mut self) -> Option<SystemTime> {
        self.snap().idle_lock_at
    }
}

/// A request through the local endpoint that waits for its card: the `HubCall`'s id.
fn card_of(f: &mut Fx, n: u32) -> u64 {
    match hub_reply(f.run(local(Method::Post, "/v1/items", Some(&format!("{{\"n\":{n}}}"))))) {
        HubReply::NeedsCard(c) => c.call,
        other => panic!("expected a card, got {other:?}"),
    }
}

fn later_by(a: SystemTime, b: SystemTime) -> Duration {
    b.duration_since(a).unwrap_or_else(|_| panic!("the deadline moved back"))
}

/// Mutation ("dropped by the switch"): the value is a member of vault.bin's plaintext, kept by a
/// change of passphrase, by "off" (a key-store vault never locks by it, and the file still holds
/// it), by "on" and by recovery from the kept file.
#[test]
fn auto_lock_is_kept_in_the_vault_and_survives_a_change_of_passphrase_both_switches_and_recovery() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(15));
    let s = f.snap();
    assert_eq!(s.auto_lock, Some(15));
    assert!(s.idle_lock_at.is_some(), "{s:?}");
    assert_eq!(f.open_pass(PASS).auto_lock_minutes(), Some(15), "in vault.bin");
    f.run(Command::ChangePassphrase { old: sv(PASS), new: sv(PASS2) }).unwrap();
    assert_eq!(f.snap().auto_lock, Some(15), "a change of passphrase");
    assert_eq!(f.open_pass(PASS2).auto_lock_minutes(), Some(15));
    f.run(Command::StopRequiringPassphrase { current: sv(PASS2) }).unwrap();
    let s = f.snap();
    assert_eq!((s.auto_lock, s.idle_lock_at), (None, None), "a key-store vault never locks by it: {s:?}");
    assert_eq!(f.open_store().auto_lock_minutes(), Some(15), "off: still in the file");
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    assert_eq!(f.snap().auto_lock, Some(15), "on");
    assert_eq!(f.open_pass(PASS).auto_lock_minutes(), Some(15));
    // recovery from the kept file of an "off" whose store write was lost
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    f.ks.delete().unwrap();
    f.run(Command::Lock).unwrap();
    assert_eq!(f.code(Command::Unlock { passphrase: sv("") }), FailureCode::VaultFailed);
    f.run(Command::RecoverWithPassphrase { passphrase: sv(PASS) }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "{s:?}");
    assert_eq!(s.auto_lock, Some(15), "recovery");
    assert!(s.idle_lock_at.is_some(), "the recovery is the user's: the time runs from it");
    assert_eq!(f.open_pass(PASS).auto_lock_minutes(), Some(15));
}

/// Mutation ("allowed for a key-store vault").
#[test]
fn auto_lock_is_refused_for_a_key_store_vault_a_locked_vault_and_odd_values() {
    let mut f = Fx::key_store();
    let bytes = f.vault_bytes();
    let e = refused(f.run(Command::SetAutoLock { minutes: Some(5) }));
    assert_eq!((e.code, e.message.as_str()), (FailureCode::Invalid, AUTO_LOCK_NEEDS_PASSPHRASE));
    assert!(f.vault_bytes() == bytes, "nothing written");
    assert_eq!(f.open_store().auto_lock_minutes(), None);
    let s = f.snap();
    assert_eq!((s.auto_lock, s.idle_lock_at), (None, None));
    drop(f);
    let mut f = Fx::passphrase();
    let bytes = f.vault_bytes();
    for m in [0, 1, 4, 10, 30, 59, 61, 120, u32::MAX] {
        assert_eq!(f.code(Command::SetAutoLock { minutes: Some(m) }), FailureCode::Invalid, "{m} minutes");
    }
    assert!(f.vault_bytes() == bytes, "nothing written");
    assert_eq!(f.snap().auto_lock, None);
    f.run(Command::Lock).unwrap();
    for m in [None, Some(5)] {
        let e = refused(f.run(Command::SetAutoLock { minutes: m }));
        assert_eq!(e.code, FailureCode::VaultLocked, "{m:?}: {e:?}");
    }
    assert!(f.vault_bytes() == bytes, "nothing written while locked");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    for m in [Some(5), Some(15), Some(60), None] {
        f.auto_lock(m);
        assert_eq!(f.open_pass(PASS).auto_lock_minutes(), m);
    }
}

/// Mutation ("the timer is the only check"): the service checks the wall clock before a use.
#[test]
fn a_use_after_the_limit_locks_first() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(15));
    f.advance(14 * MINUTE);
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    f.advance(16 * MINUTE);
    let e = refused(f.run(set_keys(REF, SECRET)));
    assert_eq!(e.code, FailureCode::VaultLocked, "{e:?}");
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::Passphrase)));
    assert_eq!(s.idle_lock_at, None);
    assert!(secret_of(&f.open_pass(PASS), REF).as_deref() == Some(OTHER_SECRET), "nothing written after the limit");
    // the user's Unlock starts it again
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.deadline().is_some());
}

/// Mutation ("hub calls count as use"): an agent's calls every 4 minutes never move the deadline
/// of 5 minutes; the call at minute 8 meets a locked vault.
#[test]
fn an_agents_calls_do_not_keep_the_vault_unlocked() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    let at = f.deadline().expect("a deadline");
    for minute in [4, 8, 12, 16, 20] {
        f.advance(4 * MINUTE);
        let r = f.run(list());
        if minute < 8 {
            assert!(matches!(hub_reply(r), HubReply::Result(_)), "minute {minute}: answered");
            assert_eq!(f.deadline(), Some(at), "minute {minute}: never moved by an agent");
        } else {
            let (code, _) = hub_error(r);
            assert_eq!(code, "vault_locked", "minute {minute}");
            assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)), "minute {minute}");
        }
    }
    assert_eq!(f.snap().idle_lock_at, None);
}

/// The merge of main (propose key): an agent's proposal of a key, at the service's door for it (a
/// `HubCall` holding `ToolCall::Propose`, answered "proposals are not handled by the vault"), every
/// 2 minutes against Lock When Idle of 5 minutes, never moves the deadline (a proposal is
/// not a use); past the limit the vault is locked, and the agent's next call meets it locked.
#[test]
fn an_agents_proposals_do_not_keep_the_vault_unlocked() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    let at = f.deadline().expect("a deadline");
    let args = json!({"name": "proposed-key", "address": "https://api.example.com/v1", "sent_as": "bearer"});
    let checked = ferrum_vault::propose::check(args.as_object().unwrap()).expect("the proposal is checked");
    for minute in [2, 4, 6] {
        f.advance(2 * MINUTE);
        let (code, message) = hub_error(f.run(hub_call(ToolCall::Propose(Ok(Box::new(checked.clone()))))));
        assert_eq!((code.as_str(), message.as_str()), ("bad_request", PROPOSE_NOT_HANDLED), "minute {minute}");
        if minute < 6 {
            assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)), "minute {minute}: still open");
            assert_eq!(f.deadline(), Some(at), "minute {minute}: never moved by a proposal");
        } else {
            assert_eq!(state(&f.snap()), (VaultState::Locked, Some(KeyKind::Passphrase)), "minute {minute}: locked after the limit");
        }
    }
    assert_eq!(hub_error(f.run(list())).0, "vault_locked");
    assert_eq!(f.snap().idle_lock_at, None);
}

/// An agent's call (an endpoint request too) after the deadline meets a locked vault: the service
/// locks first, reads no store and sends nothing.
#[test]
fn an_agents_call_after_the_deadline_locks_first() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    f.advance(5 * MINUTE + 1000);
    let loads = f.ks.loads();
    let (code, message) = hub_error(f.run(local(Method::Get, "/v1/items", None)));
    assert_eq!((code.as_str(), endpoint_answer(&code, &message).0), ("vault_locked", 423), "{message}");
    assert_eq!(state(&last(&f)), (VaultState::Locked, Some(KeyKind::Passphrase)));
    let (code, _) = hub_error(f.run(list()));
    assert_eq!(code, "vault_locked");
    assert_eq!(f.ks.loads(), loads, "no store read");
    assert!(f.server.requests().is_empty(), "nothing was sent");
}

/// Mutation ("HubCancel is a use"): the user's click on a card (Deny, Allow Once) moves the
/// deadline; the app's own cancel of a card, a closed chat and a decision naming no held card
/// do not.
#[test]
fn the_users_click_on_a_card_is_a_use_and_an_app_made_decision_is_not() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(15));
    let t0 = f.deadline().expect("a deadline");
    f.advance(MINUTE);
    let c1 = card_of(&mut f, 1);
    assert_eq!(f.deadline(), Some(t0), "the agent's call");
    f.advance(MINUTE);
    f.run(Command::HubCancel { call: c1 }).unwrap();
    assert_eq!(f.deadline(), Some(t0), "the app's cancel of a card");
    let _c2 = card_of(&mut f, 2);
    f.advance(MINUTE);
    f.run(Command::HubChatClosed { chat: "chat-1".into() }).unwrap();
    assert_eq!(f.deadline(), Some(t0), "a closed chat");
    f.advance(MINUTE);
    let _ = f.run(Command::HubDecide { call: 999_999, decision: CardDecision::Deny });
    assert_eq!(f.deadline(), Some(t0), "a decision naming no held card");
    let c3 = card_of(&mut f, 3);
    f.advance(MINUTE);
    let _ = f.run(Command::HubDecide { call: c3, decision: CardDecision::Deny });
    let t1 = f.deadline().expect("a deadline");
    assert!(later_by(t0, t1) >= Duration::from_secs(5 * 60), "Deny is the user's click");
    let c4 = card_of(&mut f, 4);
    f.advance(MINUTE);
    let _ = f.run(Command::HubDecide { call: c4, decision: CardDecision::AllowOnce });
    let t2 = f.deadline().expect("a deadline");
    assert!(later_by(t1, t2) >= Duration::from_secs(60), "Allow Once is the user's click");
}

/// Neither a `Load` (the app's Refresh), nor another window's write, nor a snapshot moves the
/// deadline; another window's new value applies from this window's last use.
#[test]
fn a_refresh_or_another_windows_write_is_not_a_use() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(15));
    let t0 = f.deadline().expect("a deadline");
    let mut g = f.second();
    g.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    for _ in 0..3 {
        f.advance(MINUTE);
        f.run(Command::Load).unwrap();
        g.run(set_keys(REF, OTHER_SECRET)).unwrap();
        f.run(Command::ReadLog { template: NAME.into(), project: None, environment: None, last: 5 }).unwrap();
        assert_eq!(f.deadline(), Some(t0), "this window did nothing");
    }
    g.run(Command::SetAutoLock { minutes: Some(60) }).unwrap();
    let t = f.deadline().expect("a deadline");
    assert_eq!(later_by(t0, t), Duration::from_secs(45 * 60), "60 minutes from this window's last use");
    drop(g);
    assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)));
}

#[test]
fn a_use_inside_the_limit_moves_the_deadline() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(15));
    let t0 = f.deadline().expect("a deadline");
    f.advance(10 * MINUTE);
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    // the use's own snapshot carries the new deadline
    let t1 = last(&f).idle_lock_at.expect("a deadline");
    let moved = later_by(t0, t1);
    assert!(moved >= Duration::from_secs(600) && moved < Duration::from_secs(630), "{moved:?}");
    f.advance(10 * MINUTE);
    f.run(set_keys(REF, SECRET)).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)), "20 minutes since the first, 10 since the last use");
}

/// A wall clock earlier than the last use (set back, or a resume that misread it) locks.
#[test]
fn a_clock_that_went_back_locks() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(15));
    f.advance(-MINUTE);
    assert_eq!(f.code(set_keys(REF, OTHER_SECRET)), FailureCode::VaultLocked);
    assert_eq!(state(&last(&f)), (VaultState::Locked, Some(KeyKind::Passphrase)));
    assert!(secret_of(&f.open_pass(PASS), REF).as_deref() == Some(SECRET));
}

/// Mutation ("the value from settings"): Never (the default) never locks, whatever a plain file
/// says.
#[test]
fn never_never_locks() {
    let mut f = Fx::passphrase();
    std::fs::write(f.cfg.join("settings.json"), "{\"vault.lockWhenIdle\": 5}").unwrap();
    f.restart();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let s = f.snap();
    assert_eq!((s.auto_lock, s.idle_lock_at), (None, None), "{s:?}");
    f.advance(3 * 60 * MINUTE);
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    f.auto_lock(Some(5));
    f.auto_lock(None);
    assert_eq!(f.deadline(), None);
    f.advance(24 * 60 * MINUTE);
    f.run(set_keys(REF, SECRET)).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)));
}

/// The service arms nothing: with a time set it sends no event and calls no waker while idle,
/// also past the deadline (it locks at the next command, never by itself).
#[test]
fn the_service_arms_nothing() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    let _ = f.snap();
    f.quiet(1000);
    f.advance(10 * MINUTE);
    f.quiet(300);
}

/// A stored time the menu does not offer (0, 7, `u32::MAX`, written by another build)
/// counts as 5 minutes, the strictest: the vault opens, stays open inside 5 minutes, SetAutoLock
/// repairs it, and left alone it locks after 5 minutes.
#[test]
fn an_odd_stored_time_counts_as_five_minutes() {
    for odd in [0, u32::MAX] {
        let mut f = Fx::passphrase();
        // planted in vault.bin by the library (another build's write), then picked up by a load
        f.open_pass(PASS).set_auto_lock_minutes(Some(odd)).unwrap();
        f.run(Command::Lock).unwrap();
        f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
        let s = f.snap();
        assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "{odd}: opens");
        assert_eq!(s.auto_lock, Some(5), "{odd}: read as 5 minutes");
        f.advance(4 * MINUTE);
        let s = f.snap();
        assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "{odd}: open inside 5 minutes");
        f.advance(2 * MINUTE);
        let s = f.snap();
        assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::Passphrase)), "{odd}: locked after 5 minutes");
        // repaired: the user's value replaces it
        f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
        f.auto_lock(None);
        assert_eq!(f.open_pass(PASS).auto_lock_minutes(), None, "{odd}: repaired");
        f.advance(60 * MINUTE);
        assert_eq!(state(&f.snap()), (VaultState::Open, Some(KeyKind::Passphrase)), "{odd}: Never");
        drop(f);
    }
}

/// The app's timer asks for `LockIfIdle` with the deadline it was armed for. A use
/// that came in just before (its snapshot still on the way) moved the deadline: the vault stays
/// open and the moved deadline is in the next snapshot. At the real deadline it locks; where no
/// deadline is known it does nothing. Never a use.
#[test]
fn lock_if_idle_keeps_a_vault_used_just_before_the_deadline() {
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    let t0 = f.deadline().expect("a deadline");
    f.advance(5 * MINUTE - 2_000);
    f.run(set_keys(REF, OTHER_SECRET)).unwrap();
    let t1 = last(&f).idle_lock_at.expect("moved");
    assert!(later_by(t0, t1) >= Duration::from_secs(4 * 60), "the use moved it");
    f.advance(3_000);
    f.run(Command::LockIfIdle { at: t0 }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "used since: stays open");
    assert_eq!(s.idle_lock_at, Some(t1), "the moved deadline, not moved by LockIfIdle");
    // a timer that fires a little early on the wall clock still locks at its own deadline
    f.advance(5 * MINUTE - 10_000);
    f.run(Command::LockIfIdle { at: t1 }).unwrap();
    let s = last(&f);
    assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::Passphrase)), "at the real deadline: locked");
    assert_eq!(s.idle_lock_at, None);
    // no deadline known (Never, set meanwhile): a late timer does nothing (was
    // "no deadline: locked"; the expected state changed from Locked to Open)
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    f.auto_lock(None);
    f.run(Command::LockIfIdle { at: t1 }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::Passphrase)), "no deadline: stays open"); // (changed from Locked, "no deadline: locked")
}

/// `LockIfIdle` where no deadline is known does nothing. A timer that fires
/// late, while Lock When Idle is being set to Never or Stop Requiring a Passphrase runs, meets a
/// vault without a deadline: the vault stays open (a real deadline is still checked before every
/// command by the service's own idle check).
#[test]
fn lock_if_idle_without_a_deadline_does_nothing() {
    // Never, set while the timer was armed
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    let t0 = f.deadline().expect("a deadline");
    f.auto_lock(None);
    f.advance(6 * MINUTE);
    f.run(Command::LockIfIdle { at: t0 }).unwrap();
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "Never: stays open");
    assert_eq!(s.idle_lock_at, None);
    drop(f);
    // a key-store vault after Stop Requiring a Passphrase
    let mut f = Fx::passphrase();
    f.auto_lock(Some(5));
    let t0 = f.deadline().expect("a deadline");
    f.run(Command::StopRequiringPassphrase { current: sv(PASS) }).unwrap();
    f.advance(6 * MINUTE);
    let loads = f.ks.loads();
    f.run(Command::LockIfIdle { at: t0 }).unwrap();
    assert_eq!(state(&last(&f)), (VaultState::Open, Some(KeyKind::KeyStore)), "off: stays open");
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::KeyStore)));
    assert_eq!(f.ks.loads(), loads, "not locked, so not opened from the store again");
}

// ------------------------------------------------------------------------- the proposal's mark

impl Fx {
    /// The answer to the command `id` sent earlier (snapshots kept as `run` keeps them).
    fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(s) => self.last = Some(s),
                Event::Finished { id: got, result } if got == id => return result,
                _ => {}
            }
        }
    }

    /// A passphrase vault with the template `staging-api` set up from Claude Code's proposal and
    /// not used yet, with its key, on for "/w".
    fn proposed() -> Fx {
        let mut f = Fx::with_store(true);
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        let mut v = serde_json::to_value(template(NAME, &f.server.origin())).unwrap();
        v["proposed"] = json!({"agent": "claude-code", "on": "2026-12-07", "used": false});
        let t: Template = serde_json::from_value(v).unwrap();
        f.run(Command::SaveTemplate { template: t, based_on: None, ca_seen: None, seen: None, replaces: None }).unwrap();
        f.run(save_key(REF, SECRET)).unwrap();
        f.run(Command::SetFolder { folder: "/w".into(), template: NAME.into(), seen: None, on: true }).unwrap();
        f
    }

    /// The proposal's mark says used: in the sealed copy, and in `connections.json`.
    fn marks(&self) -> (Option<bool>, Option<bool>) {
        let copy = self.open_pass(PASS).sealed().and_then(|c| c.templates.get(NAME)).and_then(|t| t.proposed.as_ref()).map(|p| p.used);
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(self.root().join("connections.json")).unwrap()).unwrap();
        let file = doc["templates"].as_array().unwrap().iter().find(|t| t["name"] == NAME).and_then(|t| t.get("proposed")).map(|p| p["used"].as_bool().unwrap_or(false));
        (copy, file)
    }
}

/// A read through the local endpoint that the server answers after 1.5 s.
fn slow_read() -> Command {
    hub_call(translate::to_call(Method::Get, Some(NAME), Some("/slow"), Some("ms=1500"), &[], None).expect("a call"))
}

/// The card of a proposed key's first request: its call.
fn proposal_card(f: &mut Fx) -> u64 {
    match hub_reply(f.run(slow_read())) {
        HubReply::NeedsCard(c) => {
            assert!(c.proposed.as_ref().is_some_and(|p| !p.used), "the first-use card: {c:?}");
            c.call
        }
        other => panic!("expected a card, got {other:?}"),
    }
}

/// The user's Allow Once of `call`, sent; returns when the server got the request.
fn allow_and_wait_for_the_request(f: &mut Fx, call: u64) -> u64 {
    let before = f.server.requests().len();
    let id = f.s.send(Command::HubDecide { call, decision: CardDecision::AllowOnce });
    let t = std::time::Instant::now();
    while f.server.requests().len() == before {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    id
}

/// `lock_if_idle()` runs before `mark_used` in the service's `fetched`: the user
/// allows the first request of a proposed key; while the server holds the answer the wall clock
/// passes the idle deadline. The answer still goes to the agent with its record (the user's
/// allowed call), but the mark is an agent's write into the open vault: the vault locks first and
/// the mark stays unused (`vault.bin` not written), so the next request shows the first-use card
/// again. Control: without the clock moving the mark is written, and it moves no deadline.
#[test]
fn a_proposal_mark_after_the_idle_deadline_locks_and_stays_unused() {
    let mut f = Fx::proposed();
    f.auto_lock(Some(5));
    assert_eq!(f.marks(), (Some(false), Some(false)));
    let call = proposal_card(&mut f);
    let id = allow_and_wait_for_the_request(&mut f, call);
    let bytes = f.vault_bytes();
    f.advance(6 * MINUTE);
    match f.wait(id) {
        Ok(Outcome::Hub(HubReply::Result(v))) => assert_eq!(v["status"], 200, "{v}"),
        other => panic!("expected the answer, got {other:?}"),
    }
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Locked, Some(KeyKind::Passphrase)), "{s:?}");
    assert_eq!(s.idle_lock_at, None);
    assert!(f.vault_bytes() == bytes, "vault.bin was written after the deadline");
    assert_eq!(f.marks(), (Some(false), Some(false)), "the mark stays unused");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(f.marks(), (Some(false), Some(false)), "after Unlock too");
    let call = proposal_card(&mut f);
    assert_eq!(hub_error(f.run(Command::HubDecide { call, decision: CardDecision::Deny })).0, "denied");
    drop(f);
    // control: the clock does not move; the mark is written and is not a use
    let mut f = Fx::proposed();
    f.auto_lock(Some(5));
    let call = proposal_card(&mut f);
    let id = allow_and_wait_for_the_request(&mut f, call);
    let arrived = SystemTime::now();
    match f.wait(id) {
        Ok(Outcome::Hub(HubReply::Result(v))) => assert_eq!(v["status"], 200, "{v}"),
        other => panic!("expected the answer, got {other:?}"),
    }
    let s = f.snap();
    assert_eq!(state(&s), (VaultState::Open, Some(KeyKind::Passphrase)), "{s:?}");
    assert_eq!(f.marks(), (Some(true), Some(true)), "the mark is written");
    let at = s.idle_lock_at.expect("a deadline");
    assert!(at <= arrived + Duration::from_secs(5 * 60), "the mark (after the 1.5 s answer) moved the deadline: it is not a use");
}
