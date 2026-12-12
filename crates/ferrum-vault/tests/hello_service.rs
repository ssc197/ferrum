//! 5.7 Windows Hello through the service's commands, with the fake user key: turning it on,
//! Unlock, the recovery key, a cancelled or lost Windows Hello key, turning it off, where it is
//! not offered, Lock When Idle, and the form memory. An agent's call and a save never ask
//! Windows Hello (the fake counts every prompt). In-memory key stores and temporary directories
//! only.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use ferrum_vault::engine::SystemClock;
use ferrum_vault::hub::{ListArgs, ToolCall};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Instance, Reference, Template};
use ferrum_vault::recovery::RecoveryKey;
use ferrum_vault::secret::{SecretId, SecretValue};
use ferrum_vault::service::*;
use ferrum_vault::store::DIR_NAME;
use ferrum_vault::user_key::{FakeUserKey, Hardware, UserKey};
use ferrum_vault::vault_file::{Change, KdfParams, KeyKind, NewKey, VaultFile};
use serde_json::json;

const PASS: &str = "zq7canary horse battery staple";
const SECRET: &str = "sk-zq7canary-1-0123456789";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
const NAME: &str = "staging-api";
const REF: &str = "staging-api/default";

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn template() -> Template {
    serde_json::from_value(json!({
        "name": NAME,
        "base_url": "https://api.example.test/api",
        "environments": [{"name": "default", "reads": "allow"}],
        "auth": {"scheme": "bearer", "token": "token"},
        "methods": ["GET"]
    }))
    .unwrap()
}

fn save_key(key: &str, based_on: Option<String>) -> Command {
    Command::SaveInstance { instance: Instance::new(&Reference::parse(REF).unwrap()), based_on, secrets: vec![("token".into(), sv(key))], keep_previous: false, seen: None, test_first: false }
}

fn list() -> Command {
    Command::HubCall(Box::new(HubCall { chat: "chat-1".into(), who: "Claude Code".into(), turn: 1, folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool: ToolCall::List(ListArgs::default()) }))
}

struct Fx {
    _g: Option<MutexGuard<'static, ()>>,
    _d: Arc<tempfile::TempDir>,
    cfg: PathBuf,
    ks: Arc<MemoryKeyStore>,
    uk: Arc<FakeUserKey>,
    s: Service,
    rx: Receiver<Event>,
    last: Option<Arc<Snapshot>>,
}

impl Fx {
    fn service(cfg: &Path, ks: &Arc<MemoryKeyStore>, uk: Option<Arc<FakeUserKey>>) -> (Service, Receiver<Event>) {
        let config = ServiceConfig {
            config_dir: cfg.to_path_buf(),
            keystore: ks.clone(),
            clock: Arc::new(SystemClock::new()),
            wall: Arc::new(SystemTime::now),
            kdf: KDF,
            protection_switch: true,
            os_roots: false,
            version: "test".into(),
            user_key: uk.map(|u| u as Arc<dyn UserKey>),
        };
        Service::start(config, Arc::new(|| {}))
    }

    /// A key-store vault with one key, open, Windows Hello offered (`offered`) or not.
    fn new(offered: bool) -> Fx {
        let g = serial();
        let d = Arc::new(tempfile::tempdir().unwrap());
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let ks = Arc::new(MemoryKeyStore::new());
        let uk = Arc::new(FakeUserKey::new());
        let (s, rx) = Fx::service(&cfg, &ks, offered.then(|| uk.clone()));
        let mut f = Fx { _g: Some(g), _d: d, cfg, ks, uk, s, rx, last: None };
        f.run(Command::Load).unwrap();
        f.run(Command::SaveTemplate { template: template(), based_on: None, ca_seen: None, seen: None, replaces: None }).unwrap();
        f.run(save_key(SECRET, None)).unwrap();
        f.run(Command::SetFolder { folder: "/w".into(), template: NAME.into(), seen: None, on: true }).unwrap();
        f
    }

    /// Another window on the same folder; Windows Hello offered or not.
    fn second(&self, offered: bool) -> Fx {
        let (s, rx) = Fx::service(&self.cfg, &self.ks, offered.then(|| self.uk.clone()));
        let mut f = Fx { _g: None, _d: self._d.clone(), cfg: self.cfg.clone(), ks: self.ks.clone(), uk: self.uk.clone(), s, rx, last: None };
        f.run(Command::Load).unwrap();
        f
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        let id = self.s.send(c);
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(s) => self.last = Some(s),
                Event::Finished { id: got, result } if got == id => return result,
                _ => {}
            }
        }
    }

    fn fails(&mut self, c: Command) -> Failure {
        match self.run(c) {
            Err(f) => f,
            Ok(o) => panic!("expected a refusal, got {o:?}"),
        }
    }

    fn snap(&mut self) -> Arc<Snapshot> {
        self.run(Command::Load).unwrap();
        self.last.clone().expect("a snapshot")
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(DIR_NAME)
    }

    /// Windows Hello on (from the open key-store vault); returns the recovery key.
    fn hello_on(&mut self) -> RecoveryKey {
        let rk = RecoveryKey::generate().unwrap();
        self.run(Command::RequireUserKey { recovery: rk.clone(), current: None }).unwrap();
        rk
    }

    fn agent_list_is_locked(&mut self) {
        match self.run(list()) {
            Ok(Outcome::Hub(HubReply::Error { code, .. })) => assert_eq!(code, "vault_locked"),
            other => panic!("expected vault_locked, got {other:?}"),
        }
    }
}

#[test]
fn turning_it_on_then_unlock() {
    let mut f = Fx::new(true);
    assert!(f.snap().user_key_offered);
    f.hello_on();
    let s = f.snap();
    assert_eq!(s.kind, Some(KeyKind::UserKey));
    assert_eq!(s.vault, VaultState::Open);
    assert_eq!(s.user_key_hardware, Some(Hardware::Tpm));
    assert!(f.ks.raw().is_none(), "the old store item is gone");
    assert_eq!(VaultFile::probe(&f.root()).unwrap(), Some(KeyKind::UserKey));
    f.run(Command::Lock).unwrap();
    assert_eq!(f.snap().vault, VaultState::Locked);
    assert_eq!(f.snap().user_key_hardware, Some(Hardware::Tpm), "known while locked (the header)");
    let prompts = f.uk.signs();
    // An agent's call and a save never ask Windows Hello.
    f.agent_list_is_locked();
    assert_eq!(f.fails(save_key("sk-zq7canary-2-0000000000", None)).code, FailureCode::VaultLocked);
    assert_eq!(f.uk.signs(), prompts, "no prompt for an agent or a save");
    // A passphrase Unlock is refused, the user's Windows Hello Unlock opens it.
    assert_eq!(f.fails(Command::Unlock { passphrase: sv(PASS) }).message, UNLOCKS_WITH_HELLO);
    f.run(Command::UnlockWithUserKey).unwrap();
    assert_eq!(f.uk.signs(), prompts + 1);
    assert_eq!(f.snap().vault, VaultState::Open);
    match f.run(list()) {
        Ok(Outcome::Hub(HubReply::Error { code, .. })) => assert_ne!(code, "vault_locked"),
        Ok(Outcome::Hub(_)) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_cancelled_or_lost_windows_hello_leaves_it_locked_not_failed() {
    let mut f = Fx::new(true);
    let rk = f.hello_on();
    f.run(Command::Lock).unwrap();
    f.uk.cancel_next();
    let e = f.fails(Command::UnlockWithUserKey);
    assert_eq!(e.code, FailureCode::UserKey);
    assert!(e.message.contains("cancelled"), "{}", e.message);
    assert_eq!(f.snap().vault, VaultState::Locked);
    f.uk.forget_all();
    let e = f.fails(Command::UnlockWithUserKey);
    assert_eq!((e.code, e.message.as_str()), (FailureCode::UserKey, HELLO_KEY_GONE));
    assert_eq!(f.snap().vault, VaultState::Locked);
    // The recovery key opens it, and says what to do next.
    assert_eq!(f.fails(Command::RecoverWithRecoveryKey { key: RecoveryKey::generate().unwrap() }).message, WRONG_RECOVERY_KEY);
    f.run(Command::RecoverWithRecoveryKey { key: rk }).unwrap();
    let s = f.snap();
    assert_eq!(s.vault, VaultState::Open);
    assert!(s.notices.iter().any(|n| n == RECOVERED_WITH_KEY));
    // Set up again: a new key and a new recovery key.
    let rk2 = f.hello_on();
    assert_eq!(f.uk.credentials(), 1);
    f.run(Command::Lock).unwrap();
    f.run(Command::UnlockWithUserKey).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::RecoverWithRecoveryKey { key: rk2 }).unwrap();
}

#[test]
fn turning_it_off_to_a_passphrase_and_to_the_store() {
    let mut f = Fx::new(true);
    f.hello_on();
    f.run(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).unwrap();
    assert_eq!(f.snap().kind, Some(KeyKind::Passphrase));
    assert_eq!(f.uk.credentials(), 0);
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    // passphrase -> Windows Hello needs the passphrase
    let rk = RecoveryKey::generate().unwrap();
    assert_eq!(f.fails(Command::RequireUserKey { recovery: rk.clone(), current: None }).code, FailureCode::Invalid);
    assert_eq!(f.fails(Command::RequireUserKey { recovery: rk.clone(), current: Some(sv("zq7canary wrong one 12345")) }).code, FailureCode::WrongPassphrase);
    f.run(Command::RequireUserKey { recovery: rk.clone(), current: Some(sv(PASS)) }).unwrap();
    assert_eq!(f.snap().kind, Some(KeyKind::UserKey));
    // off to the store with the recovery key
    f.run(Command::StopRequiringUserKey { passphrase: None, recovery: Some(rk) }).unwrap();
    let s = f.snap();
    assert_eq!((s.kind, s.vault.clone()), (Some(KeyKind::KeyStore), VaultState::Open));
    assert!(f.ks.raw().is_some());
    assert_eq!(f.uk.credentials(), 0);
}

#[test]
fn off_needs_the_open_vault_and_the_user() {
    let mut f = Fx::new(true);
    f.hello_on();
    f.run(Command::Lock).unwrap();
    assert_eq!(f.fails(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).code, FailureCode::VaultLocked);
    f.run(Command::UnlockWithUserKey).unwrap();
    f.uk.cancel_next();
    assert_eq!(f.fails(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).code, FailureCode::UserKey);
    assert_eq!(f.fails(Command::StopRequiringUserKey { passphrase: None, recovery: Some(RecoveryKey::generate().unwrap()) }).message, WRONG_RECOVERY_KEY);
    assert_eq!(f.snap().kind, Some(KeyKind::UserKey));
}

#[test]
fn not_offered_refuses_and_the_recovery_key_still_works() {
    let mut f = Fx::new(false);
    assert!(!f.snap().user_key_offered);
    assert_eq!(f.fails(Command::RequireUserKey { recovery: RecoveryKey::generate().unwrap(), current: None }).message, HELLO_NOT_OFFERED);
    // A Windows Hello vault made by a window where it is offered.
    let mut w = f.second(true);
    let rk = w.hello_on();
    drop(w);
    let mut g = f.second(false);
    assert_eq!(g.snap().kind, Some(KeyKind::UserKey));
    assert_eq!(g.fails(Command::UnlockWithUserKey).message, HELLO_NOT_OFFERED);
    g.run(Command::RecoverWithRecoveryKey { key: rk.clone() }).unwrap();
    // and turns it off from there, with the recovery key
    g.run(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: Some(rk) }).unwrap();
    assert_eq!(g.snap().kind, Some(KeyKind::Passphrase));
}

#[test]
fn not_set_up_is_said() {
    let mut f = Fx::new(true);
    f.uk.set_unavailable(true);
    let e = f.fails(Command::RequireUserKey { recovery: RecoveryKey::generate().unwrap(), current: None });
    assert_eq!((e.code, e.message.as_str()), (FailureCode::UserKey, HELLO_NOT_SET_UP));
    assert_eq!(f.snap().kind, Some(KeyKind::KeyStore));
}

#[test]
fn lock_when_idle_is_offered_for_windows_hello() {
    let mut f = Fx::new(true);
    assert_eq!(f.fails(Command::SetAutoLock { minutes: Some(5) }).code, FailureCode::Invalid, "not for the store");
    f.hello_on();
    f.run(Command::SetAutoLock { minutes: Some(5) }).unwrap();
    let s = f.snap();
    assert_eq!(s.auto_lock, Some(5));
    assert!(s.idle_lock_at.is_some());
}

/// Turning Windows Hello on sets Lock When Idle to 15 minutes where it was Never (from the store,
/// whose time is not used, always), in the switch's own write: no second write after it.
#[test]
fn windows_hello_starts_at_15_minutes_where_lock_when_idle_was_never() {
    let mut f = Fx::new(true);
    assert_eq!(f.snap().auto_lock, None);
    f.hello_on();
    let s = f.snap();
    assert_eq!((s.kind, s.auto_lock), (Some(KeyKind::UserKey), Some(15)));
    assert!(s.idle_lock_at.is_some());
    assert!(!f.root().join("vault.bin.rekey").exists());
    // A passphrase vault with Never: 15 too.
    f.run(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).unwrap();
    f.run(Command::SetAutoLock { minutes: None }).unwrap();
    assert_eq!(f.snap().auto_lock, None);
    f.run(Command::RequireUserKey { recovery: RecoveryKey::generate().unwrap(), current: Some(sv(PASS)) }).unwrap();
    assert_eq!(f.snap().auto_lock, Some(15));
    // Another window reads it from the file.
    let mut g = f.second(true);
    g.run(Command::UnlockWithUserKey).unwrap();
    assert_eq!(g.snap().auto_lock, Some(15));
}

/// A passphrase vault's own Lock When Idle is kept when it turns Windows Hello on.
#[test]
fn a_passphrase_vaults_lock_when_idle_is_kept() {
    let mut f = Fx::new(true);
    f.hello_on();
    f.run(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).unwrap();
    for m in [5, 60] {
        f.run(Command::SetAutoLock { minutes: Some(m) }).unwrap();
        f.run(Command::RequireUserKey { recovery: RecoveryKey::generate().unwrap(), current: Some(sv(PASS)) }).unwrap();
        let s = f.snap();
        assert_eq!((s.kind, s.auto_lock), (Some(KeyKind::UserKey), Some(m)), "{m} minutes");
        f.run(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).unwrap();
    }
}

/// Set Up Windows Hello Again keeps the time set, Never included.
#[test]
fn set_up_again_keeps_lock_when_idle() {
    let mut f = Fx::new(true);
    f.hello_on();
    for m in [Some(60), None, Some(5)] {
        f.run(Command::SetAutoLock { minutes: m }).unwrap();
        f.hello_on();
        assert_eq!(f.snap().auto_lock, m, "{m:?}");
    }
}

/// Turning Windows Hello off keeps the time set: a passphrase vault uses it; the store ignores it.
#[test]
fn turning_it_off_keeps_lock_when_idle() {
    let mut f = Fx::new(true);
    f.hello_on();
    f.run(Command::SetAutoLock { minutes: Some(60) }).unwrap();
    f.run(Command::StopRequiringUserKey { passphrase: Some(sv(PASS)), recovery: None }).unwrap();
    let s = f.snap();
    assert_eq!((s.kind, s.auto_lock), (Some(KeyKind::Passphrase), Some(60)));
    f.run(Command::RequireUserKey { recovery: RecoveryKey::generate().unwrap(), current: Some(sv(PASS)) }).unwrap();
    f.run(Command::StopRequiringUserKey { passphrase: None, recovery: None }).unwrap();
    let s = f.snap();
    assert_eq!((s.kind, s.auto_lock), (Some(KeyKind::KeyStore), None), "the store does not use it");
    f.run(Command::RequirePassphrase { new: sv(PASS) }).unwrap();
    assert_eq!(f.snap().auto_lock, Some(60), "kept in the file");
}

#[test]
fn a_key_store_vault_put_in_its_place_is_opened_by_nothing() {
    let mut f = Fx::new(true);
    f.hello_on();
    f.run(Command::Lock).unwrap();
    // Outside the service: a key-store vault in its place, under the store.
    let root = f.root();
    std::fs::remove_file(root.join("vault.bin")).unwrap();
    let mut v = VaultFile::create(&root, NewKey::KeyStore(&*f.ks)).unwrap();
    v.apply(vec![Change::Set { id: SecretId::conn(&Reference::parse(REF).unwrap(), "token"), value: sv("sk-zq7canary-planted-55555"), keep_previous: false, changed: "2026-12-12".into() }]).unwrap();
    drop(v);
    let s = f.snap();
    assert_eq!(s.vault, VaultState::Failed(FORM_CHANGED.into()));
    assert!(s.form_changed);
    f.agent_list_is_locked();
}

#[test]
fn another_window_follows_the_switch() {
    let mut f = Fx::new(true);
    let mut g = f.second(true);
    g.run(Command::Load).unwrap();
    f.hello_on();
    let s = g.snap();
    assert_eq!(s.kind, Some(KeyKind::UserKey));
    assert_ne!(s.vault, VaultState::Open, "the other window asks again");
    g.run(Command::UnlockWithUserKey).unwrap();
    assert_eq!(g.snap().vault, VaultState::Open);
}
