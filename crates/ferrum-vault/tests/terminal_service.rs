//! What a program in a Vault terminal may use, as the vault service decides it: by the switch of
//! Vault terminals only (kept in the vault, off by default, apart from the agents' switch), only
//! reads the key's rules let run without asking, and every other request refused with a fixed
//! sentence and nothing sent. No plain file turns the switch on.

#[path = "opened/mod.rs"]
mod opened;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ferrum_vault::endpoint::translate::of_rpc;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub::{self, Route, ToolCall};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Instance, Reads, Reference, Template};
use ferrum_vault::seal::{Sealed, TerminalUse};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::*;
use ferrum_vault::vault_file::{KdfParams, Unlock, VaultFile};
use serde_json::{Value, json};

const PASS: &str = "correct horse battery staple";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
const KEY: &str = "tk-terminal-01/23+45";
const NAME: &str = "orders";

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn orders(origin: &str) -> Value {
    json!({
        "name": NAME,
        "base_url": format!("{origin}/api"),
        "has_projects": false,
        "environments": [{"name": "default", "reads": "allow"}],
        "auth": {"scheme": "bearer", "token": "token"},
        "methods": ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"],
        "read_posts": ["/search"],
        "agent_headers": ["x-http-method-override"],
        "limits": {"per_second": 100, "concurrent": 8, "timeout_secs": 20}
    })
}

fn tool(name: &str, args: Value) -> ToolCall {
    match hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})) {
        Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    }
}

struct Fx {
    _g: MutexGuard<'static, ()>,
    _d: tempfile::TempDir,
    cfg: PathBuf,
    server: FakeServer,
    s: Service,
    rx: Receiver<Event>,
    template: Value,
    last: Option<Arc<Snapshot>>,
}

fn service(cfg: &Path) -> (Service, Receiver<Event>) {
    let ks = Arc::new(MemoryKeyStore::unavailable("no keyring"));
    let config = ServiceConfig { config_dir: cfg.to_path_buf(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None };
    Service::start(config, Arc::new(|| {}))
}

impl Fx {
    /// The key saved through the service, with the terminals' switch and the agents' as asked.
    fn new(edit: impl FnOnce(&mut Value), terminals: bool, agents: bool) -> Fx {
        let g = serial();
        let server = FakeServer::start(Script::default()).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let (s, rx) = service(&cfg);
        let mut template = orders(&server.origin());
        edit(&mut template);
        let mut f = Fx { _g: g, _d: d, cfg, server, s, rx, template, last: None };
        f.run(Command::Load).unwrap();
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        f.add(f.template.clone());
        if terminals {
            f.switch(NAME, true).unwrap();
        }
        if agents {
            f.run(Command::SetFolder { folder: "/w".into(), template: NAME.into(), seen: None, on: true }).unwrap();
        }
        f
    }

    fn on() -> Fx {
        Fx::new(|_| {}, true, false)
    }

    fn add(&mut self, t: Value) {
        let t: Template = serde_json::from_value(t).unwrap();
        self.run(Command::SaveTemplate { based_on: None, template: t.clone(), ca_seen: None, seen: None, replaces: None }).unwrap();
        for e in &t.environments {
            let i = Instance::new(&Reference::parse(&format!("{}/{}", t.name, e.name)).unwrap());
            self.run(Command::SaveInstance { based_on: None, instance: i, secrets: vec![("token".into(), sv(KEY))], keep_previous: false, seen: None, test_first: false }).unwrap();
        }
    }

    fn save(&mut self, edit: impl FnOnce(&mut Value)) {
        edit(&mut self.template);
        let t: Template = serde_json::from_value(self.template.clone()).unwrap();
        self.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some(NAME.into()) }).unwrap();
    }

    fn switch(&mut self, name: &str, on: bool) -> Result<Outcome, Failure> {
        self.run(Command::SetTerminal { folder: "/w".into(), template: name.into(), seen: None, on })
    }

    fn names(&mut self, name: &str, address: Option<&str>, dummy: Option<&str>) -> Result<Outcome, Failure> {
        self.run(Command::SetTerminalNames { folder: "/w".into(), template: name.into(), address: address.map(Into::into), dummy: dummy.map(Into::into) })
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Finished { id: got, result } if got == id => return result,
                Event::Snapshot(s) => self.last = Some(s),
                _ => {}
            }
        }
    }

    fn call(window: HubWindow, turn: u64, tool: ToolCall) -> Command {
        let (chat, who) = if window == HubWindow::Terminal { ("vault-terminal:1", "Vault terminal") } else { ("chat-1", "Claude Code") };
        Command::HubCall(Box::new(HubCall { chat: chat.into(), who: who.into(), turn, folder: Some("/w".into()), window, mode: ChatMode::Asking, tool }))
    }

    fn ask(&mut self, window: HubWindow, args: Value) -> HubReply {
        static TURN: AtomicU64 = AtomicU64::new(1);
        match self.run(Fx::call(window, TURN.fetch_add(1, Ordering::SeqCst), tool("fetch", args))) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("{other:?}"),
        }
    }

    fn terminal(&mut self, args: Value) -> HubReply {
        self.ask(HubWindow::Terminal, args)
    }

    /// The request is refused with exactly `sentence` (as the address would say it), logged as
    /// a terminal's, and nothing reaches the service.
    fn refused(&mut self, args: Value, sentence: &str) {
        let sent = self.server.requests().len();
        let said = err(self.terminal(args.clone()));
        assert_eq!(said, ("denied".to_string(), sentence.to_string()), "{args}");
        assert_eq!(self.server.requests().len(), sent, "nothing was sent: {args}");
        let log = self.log();
        let line = log.last().expect("a line of the log");
        assert!(line.contains("Vault terminal") && line.contains("refused"), "{line}");
        // and the local address passes the sentence on as it is
        let body = of_rpc(&hub::tool_error(&json!(1), "denied", sentence), false).body;
        assert!(String::from_utf8_lossy(&body).contains(sentence), "{}", String::from_utf8_lossy(&body));
    }

    fn log(&mut self) -> Vec<String> {
        match self.run(Command::ReadLog { template: NAME.into(), project: None, environment: None, last: 200 }) {
            Ok(Outcome::Log(l)) => l,
            other => panic!("{other:?}"),
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME).join(name)
    }

    fn vault(&self) -> VaultFile {
        VaultFile::open(&self.cfg.join(ferrum_vault::store::DIR_NAME), Unlock::Passphrase(&sv(PASS))).unwrap()
    }

    fn copy(&self) -> Sealed {
        self.vault().sealed().cloned().unwrap_or_default()
    }

    fn used(&self, name: &str) -> Option<TerminalUse> {
        self.copy().terminals.get("/w").and_then(|f| f.get(name)).cloned()
    }

    fn restart(&mut self) {
        (self.s, self.rx) = service(&self.cfg);
        self.run(Command::Load).unwrap();
        self.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    }
}

fn err(r: HubReply) -> (String, String) {
    match r {
        HubReply::Error { code, message } => (code, message),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn ok(r: HubReply) -> Value {
    match r {
        HubReply::Result(v) => v,
        other => panic!("expected a result, got {other:?}"),
    }
}

fn get(path: &str) -> Value {
    json!({"connection": NAME, "method": "GET", "path": path})
}

const OFF: &str = hub::TERMINAL_OFF;

// ------------------------------------------------------------------ the switch

#[test]
fn a_read_runs_with_the_switch_on_and_the_log_names_the_terminal() {
    let mut f = Fx::on();
    assert_eq!(ok(f.terminal(get("/echo")))["status"], 200);
    ok(f.terminal(json!({"connection": NAME, "method": "HEAD", "path": "/echo"})));
    let got = f.server.requests();
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    let log = f.log();
    assert!(log.iter().all(|l| l.contains("Vault terminal") && l.contains("read (allowed by rule)") && !l.contains("Claude")), "{log:?}");
}

#[test]
fn the_switch_is_off_until_the_user_turns_it_on_and_apart_from_the_agents() {
    let mut f = Fx::new(|_| {}, false, true);
    assert_eq!(err(f.terminal(get("/echo"))), ("unknown_connection".into(), OFF.into()));
    assert_eq!(f.server.requests().len(), 0, "the agents' switch lets no terminal in");
    ok(f.ask(HubWindow::Editor, get("/echo")));
    // and the other way round
    f.switch(NAME, true).unwrap();
    f.run(Command::SetFolder { folder: "/w".into(), template: NAME.into(), seen: None, on: false }).unwrap();
    ok(f.terminal(get("/echo")));
    assert_eq!(err(f.ask(HubWindow::Editor, get("/echo"))).0, "unknown_connection");
    // off takes effect at the next request
    f.switch(NAME, false).unwrap();
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
    assert_eq!(f.server.requests().len(), 2);
    assert!(f.copy().terminals.is_empty(), "nothing is left behind");
}

#[test]
fn a_read_grant_given_on_an_agents_card_lets_no_terminal_read() {
    let mut f = Fx::new(|t| t["environments"][0]["reads"] = json!("ask"), true, true);
    let HubReply::NeedsCard(c) = f.ask(HubWindow::Editor, get("/echo")) else { panic!("a card") };
    let Ok(Outcome::Hub(r)) = f.run(Command::HubDecide { call: c.call, decision: CardDecision::AllowReadsInFolder }) else { panic!("an answer") };
    ok(r);
    ok(f.ask(HubWindow::Editor, get("/echo")));
    f.refused(get("/echo"), hub::TERMINAL_ASKS);
}

#[test]
fn no_plain_file_turns_the_switch_on() {
    let mut f = Fx::new(|_| {}, false, false);
    // every member another program could think of, in both plain files
    let forged = json!({"/w": {"on": [NAME], "reads": {(format!("{NAME}/default")): "allow"}, "terminals": {(NAME): {"on": true}}, "terminal": [NAME]}, "terminals": {"on": [NAME]}});
    std::fs::write(f.file("folders.json"), forged.to_string()).unwrap();
    let mut doc: Value = serde_json::from_slice(&std::fs::read(f.file("connections.json")).unwrap()).unwrap();
    doc["terminals"] = json!({"/w": {(NAME): {"on": true}}});
    doc["templates"][0]["terminals"] = json!(true);
    std::fs::write(f.file("connections.json"), doc.to_string()).unwrap();
    f.run(Command::Load).unwrap();
    assert_eq!(err(f.terminal(get("/echo"))).0, "unknown_connection");
    // nor does the user's answer to the changed files, either way
    let d = f.last.clone().unwrap().drift.clone();
    let all: Vec<String> = d.iter().map(|d| d.hash.clone()).collect();
    f.run(Command::ConfirmSettings { allow: all, seen: ferrum_vault::seal::drift_digest(&d) }).unwrap();
    assert_eq!(err(f.terminal(get("/echo"))).0, "unknown_connection");
    f.restart();
    assert_eq!(err(f.terminal(get("/echo"))).0, "unknown_connection");
    assert_eq!(f.server.requests().len(), 0);
    assert!(f.copy().terminals.is_empty());
}

#[test]
fn the_settings_are_in_the_vault_only_and_last_a_restart() {
    let mut f = Fx::on();
    f.names(NAME, Some("ORDERS_BASE_URL"), Some("ORDERS_API_KEY")).unwrap();
    for n in ["folders.json", "connections.json"] {
        let t = std::fs::read_to_string(f.file(n)).unwrap_or_default();
        assert!(!t.contains("ORDERS_") && !t.contains("terminal"), "{n}: {t}");
    }
    f.restart();
    let shown = f.last.clone().unwrap().terminals.clone();
    assert_eq!(shown["/w"][NAME], TerminalUse { on: true, address: Some("ORDERS_BASE_URL".into()), dummy: Some("ORDERS_API_KEY".into()) });
    ok(f.terminal(get("/echo")));
    // the snapshot of a locked vault shows none
    f.run(Command::Lock).unwrap();
    assert!(f.last.as_ref().unwrap().terminals.is_empty());
    assert_eq!(err(f.terminal(get("/echo"))).0, "vault_locked");
    assert_eq!(f.switch(NAME, false).unwrap_err().code, FailureCode::VaultLocked);
}

#[test]
fn a_copy_written_before_it_reads_with_every_switch_off() {
    let old: Sealed = serde_json::from_str(r#"{"templates":{},"instances":{},"agent_mode":false,"folders":{"/w":{"on":["orders"],"grants":[],"covered":{}}},"prev_bounds":{},"ca":{}}"#).unwrap();
    assert!(old.terminals.is_empty());
    // and a copy with none is written as before
    assert!(!serde_json::to_string(&old).unwrap().contains("terminals"));
}

#[test]
fn a_moved_address_turns_the_switch_off_and_a_deleted_key_leaves_nothing() {
    let mut f = Fx::on();
    f.names(NAME, Some("ORDERS_BASE_URL"), None).unwrap();
    let origin = f.server.origin();
    f.save(|t| t["base_url"] = json!(format!("{origin}/other")));
    let u = f.used(NAME).expect("the names stay");
    assert_eq!((u.on, u.address.as_deref()), (false, Some("ORDERS_BASE_URL")));
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
    f.switch(NAME, true).unwrap();
    f.run(Command::DeleteTemplate { name: NAME.into() }).unwrap();
    assert!(f.copy().terminals.is_empty());
    // a new key of that name starts with the switch off
    f.add(f.template.clone());
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
    assert_eq!(f.server.requests().len(), 0);
}

/// Give the key its one environment and a key value (again).
fn add_instance(f: &mut Fx, value: &str) {
    let i = Instance::new(&Reference::parse("orders/default").unwrap());
    f.run(Command::SaveInstance { based_on: None, instance: i, secrets: vec![("token".into(), sv(value))], keep_previous: false, seen: None, test_first: false }).unwrap();
}

fn delete_instance(f: &mut Fx) {
    f.run(Command::DeleteInstance { reference: Reference::parse("orders/default").unwrap() }).unwrap();
}

/// The switch was given for one service: it does not follow the name to another one, whatever
/// the order of the steps.
#[test]
fn an_address_moved_while_the_key_has_no_environment_saved_turns_the_switch_off() {
    let other = FakeServer::start(Script::default()).unwrap();
    let base = format!("{}/api", other.origin());
    // the environment goes: so does the switch, the names stay
    let mut f = Fx::on();
    f.names(NAME, Some("ORDERS_BASE_URL"), None).unwrap();
    delete_instance(&mut f);
    let u = f.used(NAME).expect("the names stay");
    assert_eq!((u.on, u.address.as_deref()), (false, Some("ORDERS_BASE_URL")));
    f.save(|t| t["base_url"] = json!(base));
    add_instance(&mut f, "another-key-0987654321");
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
    // turned on with no environment saved, then the address moves
    delete_instance(&mut f);
    f.switch(NAME, true).unwrap();
    f.save(|t| t["base_url"] = json!(format!("{base}/v2")));
    assert!(!f.used(NAME).unwrap().on);
    f.switch(NAME, true).unwrap();
    f.save(|t| t["environments"][0]["base_url"] = json!(base));
    assert!(!f.used(NAME).unwrap().on, "an environment's own address too");
    add_instance(&mut f, "another-key-0987654321");
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
    assert_eq!((other.requests().len(), f.server.requests().len()), (0, 0));
    // other changes keep it
    f.switch(NAME, true).unwrap();
    f.save(|t| t["notes"] = json!("a note"));
    ok(f.terminal(get("/echo")));
}

/// The agents' switch, in the vault and in `folders.json`, goes with the address too when no
/// environment is saved as it moves.
#[test]
fn an_address_moved_with_no_environment_saved_turns_the_agents_switch_off_too() {
    let other = FakeServer::start(Script::default()).unwrap();
    let base = format!("{}/api", other.origin());
    let steps: [&dyn Fn(&mut Value); 2] = [&|t| t["base_url"] = json!(base), &|t| t["environments"][0]["base_url"] = json!(base)];
    for step in steps {
        let mut f = Fx::new(|_| {}, false, true);
        let on = |f: &Fx| (f.copy().folders.get("/w").is_some_and(|s| s.on.iter().any(|t| t == NAME)), std::fs::read_to_string(f.file("folders.json")).unwrap().contains(NAME));
        ok(f.ask(HubWindow::Editor, get("/echo")));
        delete_instance(&mut f);
        // another change keeps it
        f.save(|t| t["notes"] = json!("a note"));
        assert_eq!(on(&f), (true, true));
        f.save(step);
        assert_eq!(on(&f), (false, false));
        add_instance(&mut f, "another-key-0987654321");
        assert_eq!(err(f.ask(HubWindow::Editor, get("/echo"))).0, "unknown_connection");
        assert_eq!((other.requests().len(), f.server.requests().len()), (0, 1));
    }
}

/// The same with the environment deleted while the vault is locked.
#[test]
fn a_key_deleted_while_locked_takes_the_switch_along() {
    let mut f = Fx::on();
    // (a removal of an instance with keys opens the vault first: it has none here)
    f.run(Command::RemoveKeys { reference: Reference::parse("orders/default").unwrap() }).unwrap();
    f.run(Command::Lock).unwrap();
    delete_instance(&mut f);
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.used(NAME).is_none_or(|u| !u.on));
}

/// The switch lives in the vault: an older vault file put in its place while Ferrum runs is not
/// taken for the one that is open.
#[test]
fn an_older_vault_file_put_back_turns_nothing_on_while_ferrum_runs() {
    let mut f = Fx::on();
    let old = std::fs::read(f.file("vault.bin")).unwrap();
    f.switch(NAME, false).unwrap();
    std::fs::write(f.file("vault.bin"), old).unwrap();
    err(f.terminal(get("/echo")));
    assert_eq!(f.server.requests().len(), 0);
}

#[test]
fn requests_at_once_never_pass_the_daily_budget() {
    let f = Fx::new(|t| t["limits"]["per_day"] = json!(3), true, false);
    let ids: Vec<u64> = (0..40).map(|i| f.s.send(Fx::call(HubWindow::Terminal, i, tool("fetch", get("/echo"))))).collect();
    let (mut left, mut ran) = (ids.len(), 0);
    while left > 0 {
        if let Event::Finished { id, result } = f.rx.recv_timeout(Duration::from_secs(30)).expect("an answer")
            && ids.contains(&id)
        {
            left -= 1;
            ran += usize::from(matches!(result, Ok(Outcome::Hub(HubReply::Result(_)))));
        }
    }
    assert_eq!((ran, f.server.requests().len()), (3, 3));
}

#[test]
fn a_base_moved_in_the_file_and_confirmed_turns_the_switch_off() {
    let mut f = Fx::on();
    let mut doc: Value = serde_json::from_slice(&std::fs::read(f.file("connections.json")).unwrap()).unwrap();
    doc["templates"][0]["base_url"] = json!(format!("{}/moved", f.server.origin()));
    std::fs::write(f.file("connections.json"), doc.to_string()).unwrap();
    f.run(Command::Load).unwrap();
    // until then the vault's own address is used, not the file's
    ok(f.terminal(get("/echo")));
    assert!(f.server.requests()[0].target.starts_with("/api/"));
    let d = f.last.clone().unwrap().drift.clone();
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: ferrum_vault::seal::drift_digest(&d) }).unwrap();
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
}

/// The same with no environment saved: the address a file brought is another service's too.
#[test]
fn an_address_moved_in_the_file_with_no_environment_saved_turns_the_switch_off() {
    let mut f = Fx::on();
    delete_instance(&mut f);
    f.switch(NAME, true).unwrap();
    let mut doc: Value = serde_json::from_slice(&std::fs::read(f.file("connections.json")).unwrap()).unwrap();
    doc["templates"][0]["base_url"] = json!(format!("{}/moved", f.server.origin()));
    std::fs::write(f.file("connections.json"), doc.to_string()).unwrap();
    f.run(Command::Load).unwrap();
    let d = f.last.clone().unwrap().drift.clone();
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: ferrum_vault::seal::drift_digest(&d) }).unwrap();
    assert!(f.used(NAME).is_none_or(|u| !u.on));
}

#[test]
fn a_confirm_of_other_changes_keeps_the_switch_and_a_rename_takes_it_along() {
    let mut f = Fx::on();
    let mut doc: Value = serde_json::from_slice(&std::fs::read(f.file("connections.json")).unwrap()).unwrap();
    doc["templates"][0]["notes"] = json!("other notes");
    std::fs::write(f.file("connections.json"), doc.to_string()).unwrap();
    f.run(Command::Load).unwrap();
    let d = f.last.clone().unwrap().drift.clone();
    assert!(!d.is_empty());
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: ferrum_vault::seal::drift_digest(&d) }).unwrap();
    ok(f.terminal(get("/echo")));
    f.run(Command::RenameTemplate { from: NAME.into(), seen: None, to: "bills".into() }).unwrap();
    assert!(f.used("bills").is_some_and(|u| u.on) && f.used(NAME).is_none());
    // a copy of the key starts off
    f.run(Command::DuplicateTemplate { from: "bills".into(), seen: None, to: "bills-2".into() }).unwrap();
    assert!(f.used("bills-2").is_none());
}

#[test]
fn the_switch_needs_a_real_key_and_folder() {
    let mut f = Fx::on();
    assert!(f.switch("missing", true).is_err());
    assert!(f.run(Command::SetTerminal { folder: String::new(), template: NAME.into(), seen: None, on: true }).is_err());
}

// ------------------------------------------------------------------ the names

#[test]
fn names_are_checked_and_turn_nothing_on() {
    let mut f = Fx::new(|_| {}, false, false);
    let mut other = f.template.clone();
    other["name"] = json!("other");
    f.add(other);
    f.names(NAME, Some("ORDERS_BASE_URL"), Some("ORDERS_API_KEY")).unwrap();
    assert!(!f.used(NAME).unwrap().on);
    assert_eq!(err(f.terminal(get("/echo"))).1, OFF);
    for (a, d) in [
        (Some("orders_base_url"), None),
        (Some("X"), Some("ORDERS_API_KEY")),
        (Some("ORDERS_api_key"), None),
        (Some("SAME"), Some("same")),
        (Some(""), None),
        (Some("1ABC"), None),
        (Some("A-B"), None),
        (Some("A=B"), None),
        (Some("A B"), None),
        (Some("A\nB"), None),
        (Some("\u{c4}B"), None),
        (None, Some("ONLY_DUMMY")),
    ] {
        assert!(f.names("other", a, d).is_err(), "{a:?} {d:?}");
    }
    let long = "A".repeat(65);
    assert!(f.names("other", Some(&long), None).is_err());
    assert!(f.used("other").is_none());
    f.names("other", Some("OTHER_BASE_URL"), None).unwrap();
    // a key can keep or change its own names, and forget them
    f.names(NAME, Some("ORDERS_API_KEY"), Some("ORDERS_BASE_URL")).unwrap();
    f.names(NAME, None, None).unwrap();
    assert!(f.used(NAME).is_none());
}

// ------------------------------------------------------------------ what is refused

#[test]
fn every_write_is_refused_and_nothing_is_sent() {
    let mut f = Fx::on();
    for m in ["POST", "PUT", "PATCH", "DELETE"] {
        f.refused(json!({"connection": NAME, "method": m, "path": "/items", "body": {"a": 1}}), hub::TERMINAL_READS_ONLY);
    }
    // a POST the key counts as a read is no GET
    f.refused(json!({"connection": NAME, "method": "POST", "path": "/search", "body": {"q": 1}}), hub::TERMINAL_READS_ONLY);
    // a read that names another method
    f.refused(json!({"connection": NAME, "method": "GET", "path": "/items", "headers": {"x-http-method-override": "DELETE"}}), hub::TERMINAL_READS_ONLY);
    f.refused(json!({"connection": NAME, "method": "GET", "path": "/items", "query": {"_method": "DELETE"}}), hub::TERMINAL_READS_ONLY);
}

#[test]
fn a_read_that_asks_is_refused_and_nothing_is_sent() {
    let mut f = Fx::new(|t| t["environments"][0]["reads"] = json!("ask"), true, false);
    f.refused(get("/echo"), hub::TERMINAL_ASKS);
    assert_eq!(f.copy().templates[NAME].environments[0].reads, Reads::Ask);
}

#[test]
fn a_protected_environment_is_refused_and_nothing_is_sent() {
    let mut f = Fx::new(|t| t["environments"][0]["protected"] = json!(true), true, false);
    f.refused(get("/echo"), hub::TERMINAL_PROTECTED);
}

#[test]
fn path_rules_decide_as_for_agents() {
    let mut f = Fx::new(
        |t| t["path_rules"] = json!([{"method": "GET", "path": "/echo", "then": "allow"}, {"method": "GET", "path": "/ask", "then": "ask"}, {"method": "*", "path": "/no/*", "then": "block"}]),
        true,
        false,
    );
    ok(f.terminal(get("/echo")));
    f.refused(get("/list"), hub::TERMINAL_NO_RULE);
    f.refused(get("/ask"), hub::TERMINAL_ASKS);
    assert_eq!(err(f.terminal(get("/no/x"))).0, "not_allowed");
    assert_eq!(f.server.requests().len(), 1);
}

#[test]
fn a_spent_budget_is_refused_and_agents_and_terminals_share_it() {
    let mut f = Fx::new(|t| t["limits"]["per_day"] = json!(2), true, true);
    ok(f.terminal(get("/echo")));
    ok(f.ask(HubWindow::Editor, get("/echo")));
    f.refused(get("/echo"), hub::TERMINAL_BUDGET);
    assert!(matches!(f.ask(HubWindow::Editor, get("/echo")), HubReply::NeedsCard(_)));
}

#[test]
fn a_proposed_key_not_used_yet_is_refused() {
    let mut f = Fx::new(|t| t["proposed"] = json!({"agent": "codex", "on": "2026-01-02", "used": false}), true, false);
    f.refused(get("/echo"), hub::TERMINAL_FIRST_USE);
}

/// The lines of the terminals' own log.
fn own_log(f: &mut Fx) -> Vec<String> {
    match f.run(Command::ReadLog { template: ferrum_vault::log::TERMINALS.into(), project: None, environment: None, last: 200 }) {
        Ok(Outcome::Log(l)) => l,
        other => panic!("{other:?}"),
    }
}

/// The index request of a terminal's program, with `headers`.
fn index(headers: &[(&str, String)]) -> ToolCall {
    at_address(None, headers)
}

/// `GET <address>[/orders<path>]` with `headers`, as the address takes it.
fn at_address(path: Option<&str>, headers: &[(&str, String)]) -> ToolCall {
    let headers: Vec<(String, String)> = headers.iter().map(|(n, v)| (n.to_string(), v.clone())).collect();
    ferrum_vault::endpoint::translate::to_call(ferrum_vault::endpoint::http::Method::Get, path.map(|_| NAME), path, None, &headers, None).unwrap()
}

/// Every place a request can hold a key: the first one is the last answer the terminal gets.
#[test]
fn a_stored_key_in_a_request_ends_the_terminal() {
    let hits = [
        tool("fetch", json!({"connection": NAME, "method": "GET", "path": "/echo", "query": {"k": KEY}})),
        tool("fetch", json!({"connection": KEY, "method": "GET", "path": "/echo"})),
        // an app that still sends the real key, as it would without the terminal
        at_address(Some("/echo"), &[("authorization", format!("Bearer {KEY}"))]),
        at_address(Some("/echo"), &[("x-api-key", KEY.into())]),
        tool("describe_connection", json!({"template": KEY})),
        index(&[("x-g", format!("aaaaaaaa {KEY} bbbbbbbb"))]),
        // refused for another reason too: that one would leave the address working
        tool("fetch", json!({"connection": NAME, "method": "POST", "path": "/echo", "headers": {"x-api-key": KEY}})),
        tool("fetch", json!({"connection": NAME, "method": "DELETE", "path": "/echo", "body": {"a": [KEY]}})),
        tool("fetch", json!({"connection": "no-such", "method": "GET", "path": "/echo", "headers": {"x-api-key": KEY}})),
        ferrum_vault::endpoint::translate::to_check(format!("/_propose?k={}", KEY.replace('/', "%2F")), Vec::new(), None),
        ferrum_vault::endpoint::translate::to_check("/_propose".into(), vec![("authorization".into(), format!("Bearer {KEY}"))], None),
        ferrum_vault::endpoint::translate::to_check("/_propose".into(), Vec::new(), Some(json!({"note": KEY}).to_string())),
    ];
    for hit in hits {
        let mut f = Fx::on();
        let mut ask = |turn, t| match f.run(Fx::call(HubWindow::Terminal, turn, t)) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("{other:?}"),
        };
        ok(ask(1, index(&[])));
        assert_eq!(err(ask(2, hit.clone())), ("secret_in_request".to_string(), hub::TERMINAL_KEY_SENT.to_string()), "{hit:?}");
        // whatever comes next, the same key again or none, has the same answer
        for t in [hit.clone(), tool("fetch", get("/echo")), index(&[]), tool("describe_connection", json!({"template": NAME})), tool("fetch", json!({"connection": NAME, "method": "POST", "path": "/echo"}))] {
            assert_eq!(err(ask(3, t)), ("denied".to_string(), hub::TERMINAL_ENDED.to_string()));
        }
        assert_eq!(f.server.requests().len(), 0, "nothing was sent");
        // an agent's chat is not touched
        let Ok(Outcome::Hub(r)) = f.run(Fx::call(HubWindow::Editor, 3, index(&[]))) else { panic!("an answer") };
        ok(r);
        // one line, which says no key
        let log = own_log(&mut f);
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].contains("secret_in_request") && log[0].contains("Vault terminal"), "{log:?}");
        assert!(!log[0].contains(NAME) && !log[0].contains(KEY), "{log:?}");
    }
    for s in [hub::TERMINAL_KEY_SENT, hub::TERMINAL_ENDED] {
        let body = of_rpc(&hub::tool_error(&json!(1), "secret_in_request", s), false).body;
        assert!(String::from_utf8_lossy(&body).contains(s), "the address passes it on as it is");
    }
    assert!(hub::TERMINAL_KEY_SENT.contains(".env") && hub::TERMINAL_KEY_SENT.contains("new Vault terminal"));
}

/// A request that is only looked at names no connection: it is never sent and ends nothing.
#[test]
fn a_checked_request_without_a_key_ends_nothing() {
    let mut f = Fx::on();
    let check = ferrum_vault::endpoint::translate::to_check("/orders/echo".into(), vec![("a".into(), "b".into())], Some("text".into()));
    for t in [check, tool("fetch", get("/echo"))].into_iter().enumerate() {
        let Ok(Outcome::Hub(r)) = f.run(Fx::call(HubWindow::Terminal, 1 + t.0 as u64, t.1)) else { panic!("an answer") };
        if t.0 == 0 { assert_eq!(err(r).0, "unknown_connection") } else { ok(r); }
    }
    assert_eq!(f.server.requests().len(), 1);
}

/// The fake key a Vault terminal gives programs is no stored one: it ends nothing.
#[test]
fn a_fake_key_in_a_request_ends_nothing() {
    let mut f = Fx::on();
    for _ in 0..3 {
        let t = at_address(Some("/echo"), &[("authorization", "Bearer not-a-real-key-ferrum-vault-adds-it".into())]);
        let Ok(Outcome::Hub(r)) = f.run(Fx::call(HubWindow::Terminal, 1, t)) else { panic!("an answer") };
        ok(r);
    }
}

/// No key is on for the terminal: a guess at one still ends it, and leaves a line.
#[test]
fn a_guess_at_a_key_that_is_not_on_ends_the_terminal_and_is_logged() {
    let mut f = Fx::new(|_| {}, false, false);
    let mut list = |turn, v: String| match f.run(Fx::call(HubWindow::Terminal, turn, index(&[("x-g", v)]))) {
        Ok(Outcome::Hub(r)) => r,
        other => panic!("{other:?}"),
    };
    ok(list(1, "guess-0001 guess-0002".into()));
    assert_eq!(err(list(2, KEY.into())).0, "secret_in_request");
    assert_eq!(err(list(3, "guess-0003".into())), ("denied".to_string(), hub::TERMINAL_ENDED.to_string()));
    assert_eq!(err(list(4, KEY.into())), ("denied".to_string(), hub::TERMINAL_ENDED.to_string()));
    assert_eq!(own_log(&mut f).len(), 1);
    assert!(f.log().is_empty(), "no key is named");
}

/// Many guesses at once, some of them right, and slow requests under way: one hit is learned, and
/// after it no answer depends on what a request held.
#[test]
fn many_guesses_at_once_teach_one_hit() {
    let mut f = Fx::on();
    let running = slow(&f, HubWindow::Terminal, 4);
    let guesses: Vec<(u64, bool)> = (0..400u64)
        .map(|i| {
            let right = i % 7 == 3;
            let v = if right { format!("guess {KEY}") } else { format!("guess-{i:06}-guess") };
            let t = if i % 2 == 0 { index(&[("x-g", v)]) } else { tool("fetch", json!({"connection": NAME, "method": "GET", "path": "/no", "query": {"g": v}})) };
            (f.s.send(Fx::call(HubWindow::Terminal, i, t)), right)
        })
        .collect();
    let mut answers = std::collections::BTreeMap::new();
    while guesses.iter().any(|(id, _)| !answers.contains_key(id)) || running.iter().any(|id| !answers.contains_key(id)) {
        if let Event::Finished { id, result: Ok(Outcome::Hub(r)) } = f.rx.recv_timeout(Duration::from_secs(30)).expect("an answer") {
            answers.insert(id, r);
        }
    }
    let hits = guesses.iter().filter(|(id, _)| matches!(&answers[id], HubReply::Error { code, .. } if code == "secret_in_request")).count();
    assert_eq!(hits, 1);
    let first = guesses.iter().position(|(_, right)| *right).unwrap();
    for (id, _) in &guesses[first + 1..] {
        assert_eq!(err(answers.remove(id).unwrap()), ("denied".to_string(), hub::TERMINAL_ENDED.to_string()));
    }
    for id in running {
        assert_eq!(err(answers.remove(&id).unwrap()).0, "cancelled");
    }
    // the terminal closes: another one is not held to it
    f.run(Command::HubChatClosed { chat: "vault-terminal:1".into() }).unwrap();
    ok(f.terminal(get("/echo")));
}

#[test]
fn the_names_a_terminal_can_list_are_its_own() {
    let mut f = Fx::new(|_| {}, false, true);
    let mut list = |w| match f.run(Fx::call(w, 900, tool("list_connections", json!({})))) {
        Ok(Outcome::Hub(HubReply::Result(v))) => v.to_string(),
        other => panic!("{other:?}"),
    };
    assert!(list(HubWindow::Editor).contains(NAME));
    assert!(!list(HubWindow::Terminal).contains(NAME));
}

// ------------------------------------------------------------------ room for each side

/// `n` slow reads of `window` sent without waiting.
fn slow(f: &Fx, window: HubWindow, n: u64) -> Vec<u64> {
    (0..n).map(|i| f.s.send(Fx::call(window, 5000 + i, tool("fetch", json!({"connection": NAME, "method": "GET", "path": "/slow", "query": {"ms": "1500"}}))))).collect()
}

fn answered_first(f: &mut Fx, id: u64) -> usize {
    let mut before = 0;
    loop {
        match f.rx.recv_timeout(Duration::from_secs(30)).expect("an answer") {
            Event::Finished { id: got, result } if got == id => {
                assert!(matches!(result, Ok(Outcome::Hub(HubReply::Result(_)))), "{result:?}");
                return before;
            }
            Event::Finished { result: Ok(Outcome::Hub(HubReply::Result(_))), .. } => before += 1,
            _ => {}
        }
    }
}

#[test]
fn a_busy_terminal_leaves_the_agents_room_and_the_other_way_round() {
    let mut f = Fx::new(|_| {}, true, true);
    slow(&f, HubWindow::Terminal, 16);
    std::thread::sleep(Duration::from_millis(300));
    // one more of the terminals' is refused at once; the agents' runs beside them
    assert_eq!(err(f.terminal(get("/echo"))).0, "rate_limited");
    let id = f.s.send(Fx::call(HubWindow::Editor, 1, tool("fetch", get("/echo"))));
    assert_eq!(answered_first(&mut f, id), 0, "the agent's read waited for a terminal's");

    drop(f);
    let mut f = Fx::new(|_| {}, true, true);
    let mut other = f.template.clone();
    other["name"] = json!("other");
    f.add(other);
    f.switch("other", true).unwrap();
    slow(&f, HubWindow::Editor, 16);
    std::thread::sleep(Duration::from_millis(300));
    let id = f.s.send(Fx::call(HubWindow::Terminal, 1, tool("fetch", json!({"connection": "other", "method": "GET", "path": "/echo"}))));
    assert_eq!(answered_first(&mut f, id), 0, "the terminal's read waited for an agent's");
}

#[test]
fn a_closed_terminal_ends_its_running_requests() {
    let f = Fx::on();
    let ids = slow(&f, HubWindow::Terminal, 1);
    std::thread::sleep(Duration::from_millis(200));
    f.s.send(Command::HubChatClosed { chat: "vault-terminal:1".into() });
    loop {
        if let Event::Finished { id, result: Ok(Outcome::Hub(r)) } = f.rx.recv_timeout(Duration::from_secs(5)).unwrap()
            && id == ids[0]
        {
            assert_eq!(err(r).0, "cancelled");
            break;
        }
    }
}
