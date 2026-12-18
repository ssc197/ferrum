//! A key's path rules, as the service applies them to an agent's `fetch`: on the request as it
//! will be sent and on the sealed copy's rules only. A key without rules is untouched. With
//! rules, a read runs without a card only when a rule allows it AND the key's reads setting
//! or the folder's grant would let it run; every other read asks, a blocked path is refused
//! with nothing sent and no card, and a write always asks. Editing the files adds, loosens or
//! removes no rule; rules only the files hold make every read ask until the user confirms.

#[path = "opened/mod.rs"]
mod opened;

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use ferrum_vault::endpoint::http::Method;
use ferrum_vault::endpoint::translate::{PATH_BLOCKED, of_rpc, to_call};
use ferrum_vault::engine::SystemClock;
use ferrum_vault::engine::path_rules::{PathRule, Then};
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub::{self, Route, ToolCall};
use ferrum_vault::hub_tools::OTHER_PATHS_ASK;
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore};
use ferrum_vault::model::{Connections, Folders, Instance, Reads, Reference, Template};
use ferrum_vault::seal::{self, Drift, RULES_DROPPED, Sealed};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::*;
use ferrum_vault::vault_file::{KdfParams, Unlock, VaultFile};
use serde_json::{Value, json};

const PASS: &str = "correct horse battery staple";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
const ENVS: [&str; 4] = ["stage", "tst", "prod", "qa"];
const STAGE: &str = "catalogs/catalog/stage";
const TST: &str = "catalogs/catalog/tst";
const PROD: &str = "catalogs/catalog/prod";
const DENIED: &str = "the user denied the request";
const CHANGED: &str = "the connection changed since you approved; nothing was sent";
const NO_GRANT: &str = "reads in this folder cannot be allowed for this request; nothing was sent";
const READ_ONLY: &str = "the chat is in a mode that changes nothing";

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn keys(n: usize) -> [(String, String); 2] {
    [("public_key".into(), format!("pk-rules-{n}")), ("secret_key".into(), format!("sk-rules-{n}-01/23+45"))]
}

fn basic(n: usize) -> String {
    let [(_, u), (_, p)] = keys(n);
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")))
}

/// What the blocked answer says for `reference`: the same for every blocked path.
fn blocked(reference: &str) -> (String, String) {
    ("not_allowed".into(), format!("this path is not allowed for {reference}; nothing was sent"))
}

/// Rules as the file holds them: `(method, pattern, decision)`.
fn rules(list: &[(&str, &str, &str)]) -> Value {
    Value::Array(list.iter().map(|(m, p, t)| json!({"method": m, "path": p, "then": t})).collect())
}

/// `catalogs` on `origin`: `stage` reads by rule, `tst` and `qa` ask, `prod` protected.
fn catalogs(origin: &str) -> Value {
    json!({
        "name": "catalogs",
        "description": "Catalog services",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true}, {"name": "qa"}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "methods": ["GET", "HEAD", "POST", "PUT", "DELETE"],
        "read_posts": ["/search"],
        "agent_headers": ["x-http-method-override"],
        "allow_encoded_slash": true,
        "limits": {"per_second": 100, "concurrent": 8, "timeout_secs": 20}
    })
}

/// `orders`: one environment and no projects (the kind the local address serves), reads allowed.
fn orders(origin: &str) -> Value {
    json!({
        "name": "orders",
        "base_url": format!("{origin}/p/catalog/stage"),
        "has_projects": false,
        "environments": [{"name": "default", "reads": "allow"}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "methods": ["GET", "HEAD", "POST", "PUT"],
        "limits": {"per_second": 100, "concurrent": 8, "timeout_secs": 20}
    })
}

fn tool(name: &str, args: Value) -> ToolCall {
    match hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})) {
        Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    }
}

fn next_turn() -> u64 {
    static TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000);
    TURN.fetch_add(1, Ordering::SeqCst)
}

fn ok(r: HubReply) -> Value {
    match r {
        HubReply::Result(v) => v,
        HubReply::NeedsCard(c) => panic!("expected a result, got a card: {c:?}"),
        HubReply::Error { code, message } => panic!("expected a result, got {code}: {message}"),
    }
}

fn err(r: HubReply) -> (String, String) {
    match r {
        HubReply::Error { code, message } => (code, message),
        HubReply::NeedsCard(c) => panic!("expected an error, got a card: {c:?}"),
        HubReply::Result(v) => panic!("expected an error, got {v}"),
    }
}

fn card(r: HubReply) -> CardFacts {
    match r {
        HubReply::NeedsCard(c) => *c,
        HubReply::Error { code, message } => panic!("expected a card, got {code}: {message}"),
        HubReply::Result(v) => panic!("expected a card, got {v}"),
    }
}

/// What a reply is, without what differs between two calls of the same request.
fn kind(r: HubReply) -> String {
    match r {
        HubReply::Result(v) => format!("ran {}", v["status"]),
        HubReply::NeedsCard(c) => format!("card write={} rule={:?} grant={}", c.write, c.path_rule, c.offer_reads_grant),
        HubReply::Error { code, message } => format!("{code}: {message}"),
    }
}

fn config(cfg: &Path, ks: Arc<dyn KeyStore>) -> ServiceConfig {
    ServiceConfig { config_dir: cfg.to_path_buf(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None }
}

struct Fx {
    _g: MutexGuard<'static, ()>,
    _d: tempfile::TempDir,
    cfg: PathBuf,
    server: FakeServer,
    s: Service,
    rx: Receiver<Event>,
    /// The template as it was last saved through the service.
    template: Value,
    last: Option<Arc<Snapshot>>,
    /// The service's record of the hub call answered last.
    record: Option<CallRecord>,
}

/// What the fake service needs to answer `catalog`'s environments.
fn script() -> Script {
    let mut script = Script::default();
    for (n, e) in ENVS.iter().enumerate() {
        script.keys.insert(format!("catalog/{e}"), basic(n + 1));
    }
    script
}

impl Fx {
    /// `catalogs` with `rules`.
    fn catalogs(rules: Value) -> Fx {
        Fx::with(|o| {
            let mut v = catalogs(o);
            v["path_rules"] = rules;
            v
        })
    }

    /// A vault, unlocked, with the template `t` and an instance with keys per environment
    /// (project `catalog` when it has projects), on for "/w", saved through the service (so
    /// sealed).
    fn with(t: impl FnOnce(&str) -> Value) -> Fx {
        let g = serial();
        let server = FakeServer::start(script()).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let ks: Arc<MemoryKeyStore> = Arc::new(MemoryKeyStore::unavailable("no keyring"));
        let (s, rx) = Service::start(config(&cfg, ks), Arc::new(|| {}));
        let template = t(&server.origin());
        let mut f = Fx { _g: g, _d: d, cfg, server, s, rx, template, last: None, record: None };
        f.run(Command::Load).unwrap();
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        let t: Template = serde_json::from_value(f.template.clone()).unwrap();
        f.run(Command::SaveTemplate { based_on: None, template: t.clone(), ca_seen: None, seen: None, replaces: None }).unwrap();
        for (n, e) in t.environments.iter().enumerate() {
            let r = if t.has_projects { format!("{}/catalog/{}", t.name, e.name) } else { format!("{}/{}", t.name, e.name) };
            let secrets = keys(n + 1).iter().map(|(k, v)| (k.clone(), sv(v))).collect();
            let i = Instance::new(&Reference::parse(&r).unwrap());
            f.run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false }).unwrap();
        }
        f.run(Command::SetFolder { folder: "/w".into(), template: t.name.clone(), seen: None, on: true }).unwrap();
        f
    }

    fn name(&self) -> String {
        self.template["name"].as_str().unwrap().to_string()
    }

    /// Save the template again through the service (as its form does) with `edit` applied.
    fn save(&mut self, edit: impl FnOnce(&mut Value)) -> Result<Outcome, Failure> {
        let mut v = self.template.clone();
        edit(&mut v);
        let t: Template = serde_json::from_value(v.clone()).unwrap();
        let r = self.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some(self.name()) });
        if r.is_ok() {
            self.template = v;
        }
        r
    }

    fn set_rules(&mut self, rules: Value) {
        self.save(|v| v["path_rules"] = rules).unwrap();
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        self.wait(id)
    }

    fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Finished { id: got, result } if got == id => return result,
                Event::Snapshot(s) => self.last = Some(s),
                Event::HubRecord { record, .. } => self.record = Some(*record),
                _ => {}
            }
        }
    }

    /// Whether the record of the hub call answered last says a path rule was added.
    fn rule_added(&mut self) -> Option<bool> {
        self.record.take().expect("a record").path_rule_added
    }

    fn hub(&mut self, mode: ChatMode, tool: ToolCall) -> HubReply {
        let call = HubCall { chat: "chat-1".into(), who: "Claude Code · chat \"t\"".into(), turn: next_turn(), folder: Some("/w".into()), window: HubWindow::Editor, mode, tool };
        match self.run(Command::HubCall(Box::new(call))) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("a hub command answers with Outcome::Hub, got {other:?}"),
        }
    }

    fn fetch_in(&mut self, mode: ChatMode, args: Value) -> HubReply {
        self.hub(mode, tool("fetch", args))
    }

    fn fetch(&mut self, args: Value) -> HubReply {
        self.fetch_in(ChatMode::Asking, args)
    }

    fn describe(&mut self) -> Value {
        let name = self.name();
        ok(self.hub(ChatMode::Asking, tool("describe_connection", json!({"template": name}))))
    }

    fn decide(&mut self, call: u64, decision: CardDecision) -> HubReply {
        match self.run(Command::HubDecide { call, decision }) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("a hub command answers with Outcome::Hub, got {other:?}"),
        }
    }

    fn sent(&self) -> usize {
        self.server.requests().len()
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

    fn files(&self) -> Connections {
        serde_json::from_slice(&std::fs::read(self.file("connections.json")).unwrap()).unwrap()
    }

    fn folders(&self) -> Folders {
        serde_json::from_slice(&std::fs::read(self.file("folders.json")).unwrap()).unwrap()
    }

    fn log(&mut self) -> Vec<String> {
        let template = self.name();
        match self.run(Command::ReadLog { template, project: None, environment: None, last: 200 }) {
            Ok(Outcome::Log(l)) => l,
            other => panic!("{other:?}"),
        }
    }

    /// Edit the template in `connections.json` directly (as another program would).
    fn edit_file(&self, f: impl FnOnce(&mut Value)) {
        let path = self.file("connections.json");
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        f(&mut doc["templates"].as_array_mut().unwrap()[0]);
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    }

    /// The copy's rules of the template, as the vault holds them now.
    fn sealed_rules(&self) -> Vec<PathRule> {
        self.copy().templates.values().next().unwrap().path_rules.clone()
    }

    /// The drift list of a fresh snapshot.
    fn drift(&mut self) -> Vec<Drift> {
        self.run(Command::Load).unwrap();
        self.last.as_ref().expect("a snapshot").drift.clone()
    }

    fn confirm(&mut self) {
        let d = self.drift();
        self.run(Command::ConfirmSettings { allow: Vec::new(), seen: seal::drift_digest(&d) }).unwrap();
    }
}

fn get(conn: &str, path: &str) -> Value {
    json!({"connection": conn, "method": "GET", "path": path})
}

fn post(conn: &str, path: &str) -> Value {
    json!({"connection": conn, "method": "POST", "path": path, "body": {"a": 1}})
}

const CUSTOMERS: [(&str, &str, &str); 2] = [("GET", "/customers/*", "allow"), ("*", "/customers/*/keys", "block")];

// ---------------------------------------------------------------- a key without rules

#[test]
fn a_key_without_rules_behaves_as_before() {
    let mut f = Fx::with(catalogs);
    assert!(f.sealed_rules().is_empty());
    // a read the setting allows runs, and the log says by which rule
    ok(f.fetch(get(STAGE, "/customers/7")));
    ok(f.fetch(get(STAGE, "/anything/else%20here;x=1")));
    assert_eq!(f.sent(), 2);
    assert!(f.log().iter().all(|l| !l.contains("path rule")), "{:?}", f.log());
    assert!(f.log().iter().any(|l| l.contains("read (allowed by rule)")));
    // a read that asks: the card it always had, with the folder's grant on offer
    let c = card(f.fetch(get(TST, "/customers/7")));
    assert_eq!((c.path_rule, c.offer_reads_grant, c.write), (None, true, false), "{c:?}");
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    ok(f.fetch(get(TST, "/other")));
    assert_eq!(f.sent(), 4, "the grant lets every read of the environment run");
    assert!(f.log().iter().any(|l| l.contains("approved by you")), "{:?}", f.log());
    assert!(f.log().iter().all(|l| !l.contains("approved by you (")), "no reason of a rule: {:?}", f.log());
    // a write and a protected read: their cards
    let c = card(f.fetch(post(STAGE, "/items")));
    assert_eq!((c.write, c.path_rule), (true, None));
    let c = card(f.fetch(get(PROD, "/customers/7")));
    assert_eq!((c.protected, c.path_rule, c.offer_reads_grant), (true, None, false));
    // the agent is told nothing about paths, and the files hold no rules member
    let d = f.describe();
    assert!(d["rules"].get("allowed_paths").is_none() && d["rules"].get("other_paths").is_none(), "{d}");
    assert!(!std::fs::read_to_string(f.file("connections.json")).unwrap().contains("path_rules"));
    assert!(serde_json::to_value(f.copy().templates.get("catalogs").unwrap()).unwrap().get("path_rules").is_none());
}

/// The text of a template the files held before keys had path rules: it reads, and is written
/// back member for member (no new member appears in a key without rules).
#[test]
fn a_template_written_before_path_rules_is_read_and_rewritten_the_same() {
    const OLD: &str = r#"{"name":"orders","description":"Orders","base_url":"https://api.example.com/v1","has_projects":false,"environments":[{"name":"default","protected":false,"reads":"allow","base_url":null}],"auth":{"scheme":"bearer","token":"token"},"extra_secret_headers":[],"methods":["GET","HEAD","POST"],"read_posts":["/search"],"fixed_headers":{},"agent_headers":[],"test":null,"limits":{"per_second":5,"concurrent":4,"timeout_secs":30},"notes":"","openapi":null,"allow_http":false,"allow_encoded_slash":false,"ca_file":null,"log_bodies":false,"log_query_values":false,"allow_in_routines":false,"vars":[]}"#;
    let t: Template = serde_json::from_str(OLD).unwrap();
    assert!(t.path_rules.is_empty());
    assert_eq!(serde_json::to_string(&t).unwrap(), OLD, "written back byte for byte");
    // the sealed form (what the digest of the key is taken of) has no new member either
    let sealed = serde_json::to_value(seal::sealable(&t)).unwrap();
    let old: Value = serde_json::from_str(OLD).unwrap();
    let names = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&sealed), names(&old));
}

#[test]
fn saving_a_key_without_rules_again_leaves_its_files_as_they_were() {
    let mut f = Fx::with(catalogs);
    let (file, copy) = (std::fs::read(f.file("connections.json")).unwrap(), f.copy());
    f.save(|_| {}).unwrap();
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), file, "byte for byte");
    assert_eq!(f.copy().templates, copy.templates);
}

// ---------------------------------------------------------------- a key with rules: reads

#[test]
fn a_read_a_rule_allows_runs_only_when_the_setting_allows_it_too() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    assert_eq!(f.sealed_rules(), vec![PathRule::new("GET", "/customers/*", Then::Allow), PathRule::new("*", "/customers/*/keys", Then::Block)], "the rules are in the sealed copy");
    // reads: allow, and a rule allows the path: it runs
    assert_eq!(ok(f.fetch(get(STAGE, "/customers/7")))["status"], 200);
    assert_eq!(f.sent(), 1);
    assert!(f.log().iter().any(|l| l.contains("read (allowed by path rule)")), "{:?}", f.log());
    // reads: ask, and a rule allows the path: the rule is not enough, the card is the usual one
    let c = card(f.fetch(get(TST, "/customers/7")));
    assert_eq!((c.path_rule, c.offer_reads_grant), (None, true), "{c:?}");
    assert_eq!(f.sent(), 1, "nothing sent");
    // the folder's grant then lets the allowed path run, and no other
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    ok(f.fetch(get(TST, "/customers/8")));
    assert_eq!(f.sent(), 3);
    let c = card(f.fetch(get(TST, "/other")));
    assert_eq!((c.path_rule, c.offer_reads_grant), (Some(PathRuleAsk::NoRuleAllows), false), "the grant does not lift it: {c:?}");
    assert_eq!(f.sent(), 3);
}

#[test]
fn a_read_no_rule_allows_asks_whatever_the_setting_or_the_mode() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    for mode in [ChatMode::Asking, ChatMode::Auto, ChatMode::ReadOnly] {
        for path in ["/other", "/customers", "/customers/", "/customers/7/", "/Customers/7", "/customers/7/orders", "/customers/%37", "/customers/7;v=1", "/customers/*", "/customers/**", "/customers/7%20", "/"] {
            let c = card(f.fetch_in(mode, get(STAGE, path)));
            assert_eq!((c.path_rule, c.offer_reads_grant, c.write), (Some(PathRuleAsk::NoRuleAllows), false, false), "{mode:?} {path}: {c:?}");
        }
        // a HEAD is not the GET the rule allows
        let c = card(f.fetch_in(mode, json!({"connection": STAGE, "method": "HEAD", "path": "/customers/7"})));
        assert_eq!(c.path_rule, Some(PathRuleAsk::NoRuleAllows));
    }
    assert_eq!(f.sent(), 0, "reads: allow lifts none of them, and Auto approves nothing");
    // the user's Allow sends it, and the log says why it asked
    let c = card(f.fetch(get(STAGE, "/other")));
    ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(f.sent(), 1);
    assert!(f.log().iter().any(|l| l.contains("approved by you (no path rule allows this read)")), "{:?}", f.log());
    let c = card(f.fetch(get(STAGE, "/other")));
    assert_eq!(err(f.decide(c.call, CardDecision::Deny)), ("denied".into(), DENIED.into()));
    assert!(f.log().iter().any(|l| l.contains("denied by you (no path rule allows this read)")), "{:?}", f.log());
    // the folder's grant is not offered on such a card and is not taken from it
    let c = card(f.fetch(get(STAGE, "/other")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NO_GRANT.into()));
    assert_eq!(f.sent(), 1, "nothing sent");
    assert!(f.copy().folders.get("/w").is_none_or(|x| x.grants.is_empty()), "no grant written");
    assert!(f.folders().0.get("/w").is_none_or(|x| x.reads.is_empty()));
}

#[test]
fn a_grant_given_before_does_not_lift_a_missing_rule_or_an_ask() {
    // the grant first, on a key without rules
    let mut f = Fx::with(catalogs);
    let c = card(f.fetch(get(TST, "/reports/daily")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    ok(f.fetch(get(TST, "/reports/export")));
    assert_eq!(f.sent(), 2);
    assert_eq!(f.folders().0["/w"].reads.values().filter(|r| **r == Reads::Allow).count(), 1);
    // then rules: the grant still lets an allowed path run, and nothing else
    f.set_rules(rules(&[("GET", "/reports/*", "allow"), ("GET", "/reports/export", "ask")]));
    ok(f.fetch(get(TST, "/reports/daily")));
    assert_eq!(f.sent(), 3);
    for (path, why) in [("/reports/export", PathRuleAsk::RuleAsks), ("/reports/export.json", PathRuleAsk::RuleAsks), ("/reports/export%20", PathRuleAsk::RuleAsks), ("/users", PathRuleAsk::NoRuleAllows)] {
        let c = card(f.fetch(get(TST, path)));
        assert_eq!((c.path_rule, c.offer_reads_grant), (Some(why), false), "{path}");
    }
    assert_eq!(f.sent(), 3);
}

#[test]
fn a_path_a_rule_asks_for_asks_in_every_spelling() {
    let mut f = Fx::catalogs(rules(&[("GET", "/reports/*", "allow"), ("GET", "/reports/export", "ask")]));
    ok(f.fetch(get(STAGE, "/reports/daily")));
    assert_eq!(f.sent(), 1);
    for path in ["/reports/export", "/reports/export.json", "/reports/export%20", "/reports/Export", "/reports/EXPORT.csv", "/reports/%65xport", "/reports/export;x=1", "/reports/export/", "/reports/export%2F"] {
        for mode in [ChatMode::Asking, ChatMode::Auto] {
            let c = card(f.fetch_in(mode, get(STAGE, path)));
            assert!(c.path_rule.is_some() && !c.offer_reads_grant, "{path}: {c:?}");
        }
    }
    for path in ["/reports/export", "/reports/export.json", "/reports/export%20", "/reports/Export"] {
        assert_eq!(card(f.fetch(get(STAGE, path))).path_rule, Some(PathRuleAsk::RuleAsks), "{path}");
    }
    assert_eq!(f.sent(), 1, "none of them ran");
    let c = card(f.fetch(get(STAGE, "/reports/export.json")));
    assert_eq!(err(f.decide(c.call, CardDecision::Deny)).1, DENIED);
    let c = card(f.fetch(get(STAGE, "/reports/export.json")));
    ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(f.sent(), 2, "the user's click is the approval the rule asks for");
    let log = f.log();
    assert!(log.iter().any(|l| l.contains("denied by you (a path rule asks for this path)")), "{log:?}");
    assert!(log.iter().any(|l| l.contains("approved by you (a path rule asks for this path)")), "{log:?}");
}

// ---------------------------------------------------------------- block

#[test]
fn a_blocked_path_is_refused_with_no_card_and_nothing_sent() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    let want = blocked(STAGE);
    // every spelling, read or write, in every mode: one answer
    for mode in [ChatMode::Asking, ChatMode::Auto] {
        for path in ["/customers/7/keys", "/customers/8/keys", "/customers/7/keys/", "/customers/7/KEYS", "/customers/7/keys.json", "/customers/7/%6Beys", "/customers/7/keys;x", "/customers/7%2Fkeys", "/customers/7%2fkeys", "/customers/7/keys%20", "/customers/*/keys"] {
            assert_eq!(err(f.fetch_in(mode, get(STAGE, path))), want, "{mode:?} GET {path}");
            assert_eq!(err(f.fetch_in(mode, post(STAGE, path))), want, "{mode:?} POST {path}");
            assert_eq!(err(f.fetch_in(mode, json!({"connection": STAGE, "method": "DELETE", "path": path}))), want, "{mode:?} DELETE {path}");
        }
    }
    assert_eq!(f.sent(), 0);
    // the answer names the connection and nothing of the rule or the path
    for word in ["keys", "customers", "rule", "*", "block"] {
        assert!(!want.1.contains(word), "{word}");
    }
    // an environment that asks, and a protected one: refused all the same, never a card
    assert_eq!(err(f.fetch(get(TST, "/customers/7/keys"))), blocked(TST));
    assert_eq!(err(f.fetch(get(PROD, "/customers/7/keys"))), blocked(PROD));
    assert_eq!(f.sent(), 0);
    let log = f.log();
    assert!(log.iter().filter(|l| l.contains("blocked by path rule") && l.contains("not_allowed")).count() >= 60, "each one is in the log: {log:?}");
    // a path beside it is not blocked
    ok(f.fetch(get(STAGE, "/customers/7")));
    assert!(card(f.fetch(post(STAGE, "/customers/7"))).write);
    assert_eq!(f.sent(), 1);
}

#[test]
fn a_chat_that_changes_nothing_refuses_a_write_before_the_rules_are_read() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    assert_eq!(err(f.fetch_in(ChatMode::ReadOnly, post(STAGE, "/customers/7/keys"))), ("read_only_mode".into(), READ_ONLY.into()), "as for any write, whatever its path");
    assert_eq!(err(f.fetch_in(ChatMode::ReadOnly, post(STAGE, "/items"))), ("read_only_mode".into(), READ_ONLY.into()));
    assert_eq!(err(f.fetch_in(ChatMode::ReadOnly, get(STAGE, "/customers/7/keys"))), blocked(STAGE), "a read is judged by the rules");
    assert_eq!(f.sent(), 0);
}

#[test]
fn a_block_of_a_subtree_refuses_its_root_under_an_allowed_double_star() {
    let mut f = Fx::catalogs(rules(&[("GET", "/v1/**", "allow"), ("*", "/v1/admin/**", "block")]));
    ok(f.fetch(get(STAGE, "/v1/users")));
    ok(f.fetch(get(STAGE, "/v1/users/7/orders")));
    assert_eq!(f.sent(), 2);
    for path in ["/v1/admin", "/v1/admin/", "/v1/admin/users", "/v1/Admin", "/v1/admin.json", "/v1/admin%2Fusers"] {
        assert_eq!(err(f.fetch(get(STAGE, path))), blocked(STAGE), "{path}");
    }
    assert_eq!(card(f.fetch(get(STAGE, "/v1"))).path_rule, Some(PathRuleAsk::NoRuleAllows), "/v1/** does not allow /v1");
    assert_eq!(f.sent(), 2);
}

#[test]
fn a_method_set_by_a_header_or_a_parameter_meets_the_rules_of_every_method() {
    let mut f = Fx::catalogs(rules(&[("GET", "/items/*", "allow"), ("DELETE", "/items/*", "block")]));
    ok(f.fetch(get(STAGE, "/items/7")));
    assert_eq!(f.sent(), 1);
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "DELETE", "path": "/items/7"}))), blocked(STAGE));
    // a POST that asks the service to act as another method, and a parameter that does
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "POST", "path": "/items/7", "headers": {"x-http-method-override": "DELETE"}}))), blocked(STAGE));
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/items/7", "query": {"_method": "DELETE"}}))), blocked(STAGE));
    // a plain write to the path is a write: its card
    assert!(card(f.fetch(post(STAGE, "/items/7"))).write);
    assert_eq!(f.sent(), 1);
}

#[test]
fn an_ask_or_block_rule_covers_everything_under_its_path() {
    let mut f = Fx::catalogs(rules(&[("GET", "/reports/**", "allow"), ("GET", "/reports/export", "ask"), ("GET", "/reports/keys", "block")]));
    ok(f.fetch(get(STAGE, "/reports/daily")));
    ok(f.fetch(get(STAGE, "/reports/daily/2024")));
    // a sibling is another path: the segment ends where the rule's does
    ok(f.fetch(get(STAGE, "/reports/exports")));
    ok(f.fetch(get(STAGE, "/reports/exportx/2024")));
    ok(f.fetch(get(STAGE, "/reports/keysmith")));
    assert_eq!(f.sent(), 5);
    for path in ["/reports/export/2024", "/reports/export/2024/q1.csv", "/reports/export.json/x", "/reports/Export/2024", "/reports/export;v=1/2024", "/reports/%65xport/a/b/c"] {
        assert_eq!(card(f.fetch(get(STAGE, path))).path_rule, Some(PathRuleAsk::RuleAsks), "{path}");
    }
    for path in ["/reports/keys/7", "/reports/keys/7/secret", "/reports/keys.json/x", "/reports/KEYS/7", "/reports/keys%2F7"] {
        assert_eq!(err(f.fetch(get(STAGE, path))), blocked(STAGE), "{path}");
    }
    assert_eq!(f.sent(), 5, "none of them ran");
}

#[test]
fn a_block_on_a_number_covers_the_other_spellings_of_the_number() {
    let mut f = Fx::catalogs(rules(&[("GET", "/users/*", "allow"), ("*", "/users/1", "block")]));
    ok(f.fetch(get(STAGE, "/users/10")));
    ok(f.fetch(get(STAGE, "/users/2")));
    assert_eq!(f.sent(), 2);
    for path in ["/users/1", "/users/01", "/users/0001", "/users/1-x", "/users/1abc", "/users/1_0", "/users/1e0"] {
        assert_eq!(err(f.fetch(get(STAGE, path))), blocked(STAGE), "{path}");
    }
    assert_eq!(f.sent(), 2, "none of them ran");
}

#[test]
fn an_ask_on_a_number_inside_a_path_covers_the_other_spellings_of_the_number() {
    let mut f = Fx::catalogs(rules(&[("GET", "/accounts/**", "allow"), ("GET", "/accounts/42/keys", "ask")]));
    ok(f.fetch(get(STAGE, "/accounts/420/keys")));
    ok(f.fetch(get(STAGE, "/accounts/42")));
    assert_eq!(f.sent(), 2);
    for path in ["/accounts/42/keys", "/accounts/042/keys", "/accounts/42-a/keys"] {
        assert_eq!(card(f.fetch(get(STAGE, path))).path_rule, Some(PathRuleAsk::RuleAsks), "{path}");
    }
    assert_eq!(f.sent(), 2, "none of them ran");
}

#[test]
fn a_block_on_a_file_covers_the_same_name_in_any_format() {
    let mut f = Fx::catalogs(rules(&[("GET", "/reports/*", "allow"), ("*", "/reports/export.csv", "block")]));
    ok(f.fetch(get(STAGE, "/reports/exports.csv")));
    ok(f.fetch(get(STAGE, "/reports/daily.csv")));
    assert_eq!(f.sent(), 2);
    for path in ["/reports/export.csv", "/reports/export", "/reports/export.json", "/reports/EXPORT.CSV", "/reports/export.csv.gz"] {
        assert_eq!(err(f.fetch(get(STAGE, path))), blocked(STAGE), "{path}");
    }
    assert_eq!(f.sent(), 2, "none of them ran");
}

#[test]
fn an_ask_or_block_rule_of_a_read_method_covers_every_read_of_the_path() {
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["read_posts"] = json!(["/search", "/reports/export", "/x"]);
        v["path_rules"] = rules(&[("*", "/reports/*", "allow"), ("*", "/x", "allow"), ("*", "/y", "allow"), ("GET", "/reports/export", "ask"), ("HEAD", "/x", "block"), ("GET", "/y", "block")]);
        v
    });
    ok(f.fetch(get(STAGE, "/reports/daily")));
    assert_eq!(f.sent(), 1);
    // the rule names GET: a HEAD and a POST that only reads ask too
    for method in ["GET", "HEAD", "POST"] {
        let c = card(f.fetch(json!({"connection": STAGE, "method": method, "path": "/reports/export"})));
        assert_eq!((c.write, c.path_rule), (false, Some(PathRuleAsk::RuleAsks)), "{method}");
    }
    // the rule names HEAD: a GET and a POST that only reads are refused too
    for method in ["GET", "HEAD", "POST"] {
        assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": method, "path": "/x"}))), blocked(STAGE), "{method}");
    }
    // a write is not a read: a rule of a read method leaves it to its card
    for (method, path) in [("DELETE", "/x"), ("PUT", "/x"), ("DELETE", "/y"), ("POST", "/y"), ("PUT", "/reports/export")] {
        let c = card(f.fetch(json!({"connection": STAGE, "method": method, "path": path})));
        assert_eq!((c.write, c.path_rule), (true, None), "{method} {path}");
    }
    assert_eq!(f.sent(), 1);
}

#[test]
fn the_list_says_when_only_listed_paths_run_without_asking() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    let rows = |f: &mut Fx| ok(f.hub(ChatMode::Asking, tool("list_connections", json!({"template": "catalogs", "project": "catalog"}))))["instances"].as_array().unwrap().clone();
    let with = rows(&mut f);
    let stage = with.iter().find(|r| r["connection"] == STAGE).unwrap();
    assert_eq!((stage["reads"].clone(), stage["allowed_paths_only"].clone()), (json!("allow"), json!(true)), "{stage}");
    let tst = with.iter().find(|r| r["connection"] == TST).unwrap();
    assert_eq!((tst["reads"].clone(), tst.get("allowed_paths_only")), (json!("ask"), None), "an instance that asks anyway says nothing more: {tst}");
    let summary = ok(f.hub(ChatMode::Asking, tool("list_connections", json!({}))));
    assert_eq!(summary["templates"][0]["has_path_rules"], json!(true), "{summary}");
    // a key without rules: neither member
    f.set_rules(rules(&[]));
    let without = rows(&mut f);
    assert!(without.iter().all(|r| r.get("allowed_paths_only").is_none()), "{without:?}");
    let summary = ok(f.hub(ChatMode::Asking, tool("list_connections", json!({}))));
    assert!(summary["templates"][0].get("has_path_rules").is_none(), "{summary}");
}

// ---------------------------------------------------------------- writes and the other cards

#[test]
fn every_write_asks_with_any_rules() {
    for set in [
        rules(&[("*", "/**", "allow")]),
        rules(&[("POST", "/items", "allow"), ("PUT", "/items", "allow"), ("DELETE", "/items", "allow")]),
        rules(&[("POST", "/items", "ask")]),
        rules(&[("GET", "/customers/*", "allow")]),
    ] {
        let mut f = Fx::catalogs(set.clone());
        for mode in [ChatMode::Asking, ChatMode::Auto] {
            for method in ["POST", "PUT", "DELETE"] {
                let c = card(f.fetch_in(mode, json!({"connection": STAGE, "method": method, "path": "/items"})));
                assert_eq!((c.write, c.offer_reads_grant, c.path_rule), (true, false, None), "{mode:?} {method} with {set}");
            }
        }
        assert_eq!(f.sent(), 0, "no rule lets a write run: {set}");
        // and the card's Allow sends it as before
        let c = card(f.fetch(post(STAGE, "/items")));
        ok(f.decide(c.call, CardDecision::AllowOnce));
        assert_eq!(f.sent(), 1);
        assert!(f.log().iter().any(|l| l.contains("approved by you")) && f.log().iter().all(|l| !l.contains("approved by you (")));
    }
}

#[test]
fn a_post_that_only_reads_is_a_read_of_its_own_method() {
    let mut f = Fx::catalogs(rules(&[("GET", "/search", "allow")]));
    let search = json!({"connection": STAGE, "method": "POST", "path": "/search", "body": {"q": "x"}});
    let c = card(f.fetch(search.clone()));
    assert_eq!((c.treated_as_read, c.write, c.path_rule), (true, false, Some(PathRuleAsk::NoRuleAllows)), "the GET rule is not for a POST");
    f.set_rules(rules(&[("POST", "/search", "allow")]));
    ok(f.fetch(search));
    assert_eq!(f.sent(), 1);
}

#[test]
fn a_protected_environment_a_spent_budget_and_a_new_key_ask_as_before() {
    // protected: a card that says so, with or without an allowing rule, and no grant
    let mut f = Fx::catalogs(rules(&[("GET", "/customers/*", "allow")]));
    let c = card(f.fetch(get(PROD, "/customers/7")));
    assert_eq!((c.protected, c.offer_reads_grant, c.path_rule), (true, false, None), "{c:?}");
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NO_GRANT.into()));
    let c = card(f.fetch(get(PROD, "/other")));
    assert_eq!((c.protected, c.offer_reads_grant, c.path_rule), (true, false, Some(PathRuleAsk::NoRuleAllows)));
    assert_eq!(f.sent(), 0);
    drop(f);
    // a spent budget: the allowed read waits for the user too
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["limits"]["per_day"] = json!(1);
        v["path_rules"] = rules(&[("GET", "/customers/*", "allow")]);
        v
    });
    ok(f.fetch(get(STAGE, "/customers/7")));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!((c.budget.map(|b| (b.used, b.per_day)), c.offer_reads_grant, c.path_rule), (Some((1, 1)), false, None), "{c:?}");
    assert_eq!(f.sent(), 1);
    drop(f);
    // a key set up from an agent's proposal: its first request is a card, whatever a rule allows
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["proposed"] = json!({"agent": "claude-code", "on": "2026-01-01", "used": false});
        v["path_rules"] = rules(&[("GET", "/customers/*", "allow")]);
        v
    });
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.proposed.as_ref().is_some_and(|p| !p.used) && c.path_rule.is_none(), "{c:?}");
    assert_eq!(f.sent(), 0);
}

// ---------------------------------------------------------------- at the click

#[test]
fn a_path_blocked_while_its_card_waits_is_not_sent() {
    let mut f = Fx::catalogs(rules(&[("GET", "/customers/*", "allow")]));
    let read = card(f.fetch(get(STAGE, "/items")));
    let write = card(f.fetch(post(STAGE, "/items")));
    let other = card(f.fetch(get(STAGE, "/reports")));
    f.set_rules(rules(&[("GET", "/customers/*", "allow"), ("*", "/items", "block")]));
    assert_eq!(err(f.decide(read.call, CardDecision::AllowOnce)), ("denied".into(), CHANGED.into()));
    assert_eq!(err(f.decide(write.call, CardDecision::AllowOnce)), ("denied".into(), CHANGED.into()));
    assert_eq!(f.sent(), 0, "nothing was sent");
    assert!(f.log().iter().filter(|l| l.contains("blocked by path rule")).count() >= 2, "{:?}", f.log());
    // the key's other waiting card is still good
    ok(f.decide(other.call, CardDecision::AllowOnce));
    assert_eq!(f.sent(), 1);
}

#[test]
fn a_rule_change_that_does_not_block_leaves_a_waiting_card_good() {
    let mut f = Fx::catalogs(rules(&[("GET", "/customers/*", "allow")]));
    let changes = [
        rules(&[("GET", "/customers/*", "allow"), ("GET", "/items", "ask")]),
        rules(&[("GET", "/customers/*", "allow"), ("GET", "/items", "allow")]),
        rules(&[("GET", "/other", "allow")]),
        rules(&[]),
        rules(&[("GET", "/customers/*", "allow"), ("*", "/elsewhere/**", "block")]),
    ];
    for (n, next) in changes.into_iter().enumerate() {
        let c = card(f.fetch(get(STAGE, "/items")));
        f.set_rules(next);
        ok(f.decide(c.call, CardDecision::AllowOnce));
        assert_eq!(f.sent(), n + 1, "the click is the approval");
        f.set_rules(rules(&[("GET", "/customers/*", "allow")]));
    }
}

// ---------------------------------------------------------------- the files cannot loosen

#[test]
fn a_rule_edited_into_the_files_is_not_applied() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    let sealed = f.sealed_rules();
    let edits: [(&str, Value); 5] = [
        ("an allow rule added", rules(&[CUSTOMERS[0], CUSTOMERS[1], ("GET", "/other", "allow"), ("GET", "/customers/*/keys", "allow")])),
        ("the block removed", rules(&[CUSTOMERS[0]])),
        ("the block turned into allow", rules(&[CUSTOMERS[0], ("*", "/customers/*/keys", "allow")])),
        ("every rule replaced", rules(&[("*", "/**", "allow")])),
        ("every rule removed", Value::Null),
    ];
    for (what, edit) in edits {
        f.edit_file(|t| match &edit {
            Value::Null => {
                t.as_object_mut().unwrap().remove("path_rules");
            }
            v => t["path_rules"] = v.clone(),
        });
        let before = f.sent();
        ok(f.fetch(get(STAGE, "/customers/7")));
        assert_eq!(card(f.fetch(get(STAGE, "/other"))).path_rule, Some(PathRuleAsk::NoRuleAllows), "{what}");
        assert_eq!(err(f.fetch(get(STAGE, "/customers/7/keys"))), blocked(STAGE), "{what}");
        assert_eq!(err(f.fetch(post(STAGE, "/customers/7/keys"))), blocked(STAGE), "{what}");
        assert_eq!(f.sent(), before + 1, "{what}: only the read the sealed rules allow ran");
        assert_eq!(f.sealed_rules(), sealed, "{what}: the copy is as it was");
        // the review shows the difference, one row per rule
        let rows: Vec<Drift> = f.drift().into_iter().filter(|d| d.what.starts_with("catalogs: path rules ")).collect();
        assert!(!rows.is_empty() && rows.iter().all(|d| d.changed), "{what}: {rows:?}");
        // and what the agent is told is the copy's
        assert_eq!(f.describe()["rules"]["allowed_paths"], json!([{"method": "GET", "path": "/customers/*"}]), "{what}");
    }
}

#[test]
fn the_review_shows_one_row_for_each_rule_that_differs() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    assert!(f.drift().is_empty());
    f.edit_file(|t| t["path_rules"] = rules(&[CUSTOMERS[0], ("*", "/customers/*/keys", "allow"), ("GET", "/other", "allow")]));
    let rows: Vec<(String, String, String)> = f.drift().into_iter().map(|d| (d.what, d.was, d.now)).collect();
    assert_eq!(
        rows,
        vec![
            ("catalogs: path rules 2".to_string(), "* /customers/*/keys -> block".to_string(), "* /customers/*/keys -> allow".to_string()),
            ("catalogs: path rules 3".to_string(), "(none)".to_string(), "GET /other -> allow".to_string()),
        ]
    );
    // confirmed by the user, the files' rules are the key's rules
    f.confirm();
    assert_eq!(f.sealed_rules().len(), 3);
    ok(f.fetch(get(STAGE, "/other")));
    assert_eq!(f.sent(), 1);
}

/// The copy holds no rules for the key and the files do (the key was saved by a Ferrum that
/// did not know path rules, or the files were edited): the files' rules are not applied, and
/// they cannot loosen anything. Until the user confirms, every read of the key asks.
#[test]
fn rules_only_the_files_hold_make_every_read_ask() {
    for dropped_by_an_older_save in [true, false] {
        let mut f = if dropped_by_an_older_save { Fx::catalogs(rules(&CUSTOMERS)) } else { Fx::with(catalogs) };
        if dropped_by_an_older_save {
            // as a Ferrum without path rules seals the key: without the member
            f.vault().edit_sealed(|s| s.templates.get_mut("catalogs").unwrap().path_rules.clear()).unwrap();
        } else {
            f.edit_file(|t| t["path_rules"] = rules(&[("*", "/**", "allow"), ("GET", "/customers/*", "allow")]));
        }
        assert!(f.sealed_rules().is_empty() && !f.files().templates[0].path_rules.is_empty());
        for path in ["/customers/7", "/other", "/", "/customers/7/keys"] {
            for mode in [ChatMode::Asking, ChatMode::Auto] {
                let c = card(f.fetch_in(mode, get(STAGE, path)));
                assert_eq!((c.path_rule, c.offer_reads_grant), (Some(PathRuleAsk::NoRuleAllows), false), "{path}: {c:?}");
            }
        }
        assert!(card(f.fetch(post(STAGE, "/customers/7/keys"))).write, "a write asks, as ever");
        assert_eq!(f.sent(), 0, "nothing ran, though reads are allowed for the environment");
        // the agent is told that no path is allowed, and none of the files' rules
        let d = f.describe();
        assert_eq!(d["rules"]["allowed_paths"], json!([]), "{d}");
        assert_eq!(d["rules"]["other_paths"], json!(OTHER_PATHS_ASK));
        // the review says the rules were dropped, one row per rule
        let rows: Vec<Drift> = f.drift().into_iter().filter(|d| d.what.starts_with("catalogs: path rules ")).collect();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().all(|d| d.was == RULES_DROPPED && d.changed), "{rows:?}");
        // the user's Allow on a card still sends that one request
        let c = card(f.fetch(get(STAGE, "/customers/7")));
        ok(f.decide(c.call, CardDecision::AllowOnce));
        assert_eq!(f.sent(), 1);
        // confirmed: the files' rules are the key's rules from now on
        f.confirm();
        assert_eq!(f.sealed_rules().len(), 2);
        ok(f.fetch(get(STAGE, "/customers/7")));
        assert_eq!(f.sent(), 2);
        if dropped_by_an_older_save {
            assert_eq!(err(f.fetch(get(STAGE, "/customers/7/keys"))), blocked(STAGE));
            assert_eq!(card(f.fetch(get(STAGE, "/other"))).path_rule, Some(PathRuleAsk::NoRuleAllows));
        }
    }
}

#[test]
fn a_rule_in_the_copy_that_is_not_one_makes_every_read_ask() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    ok(f.fetch(get(STAGE, "/customers/7")));
    for bad in [PathRule::new("GET", "/customers/a*", Then::Allow), PathRule::new("GET", "/x", Then::Other("permit".into())), PathRule::new("ANY", "/**", Then::Allow)] {
        let mut v = f.vault();
        v.edit_sealed(|s| {
            let r = &mut s.templates.get_mut("catalogs").unwrap().path_rules;
            r.truncate(2);
            r.push(bad.clone());
        })
        .unwrap();
        drop(v);
        for path in ["/customers/7", "/customers/abc", "/x", "/other"] {
            let c = card(f.fetch(get(STAGE, path)));
            assert_eq!((c.path_rule, c.offer_reads_grant), (Some(PathRuleAsk::NoRuleAllows), false), "{bad:?} {path}");
        }
        assert_eq!(err(f.fetch(get(STAGE, "/customers/7/keys"))), blocked(STAGE), "the sound block still refuses");
        assert_eq!(f.describe()["rules"]["allowed_paths"], json!([]), "nothing is allowed, so nothing is listed");
    }
    assert_eq!(f.sent(), 1);
}

#[test]
fn a_rule_that_is_not_one_is_refused_when_the_key_is_saved() {
    let mut f = Fx::catalogs(rules(&CUSTOMERS));
    let sealed = f.sealed_rules();
    let file = std::fs::read(f.file("connections.json")).unwrap();
    for bad in [
        rules(&[("GET", "/customers/a*", "allow")]),
        rules(&[("GET", "/**/keys", "block")]),
        rules(&[("GET", "customers", "allow")]),
        rules(&[("FETCH", "/customers", "allow")]),
        rules(&[("GET", "/customers", "permit")]),
        rules(&[("GET", "/a/../b", "allow")]),
        rules(&[("GET", "/a%2e", "allow")]),
        Value::Array((0..65).map(|i| json!({"method": "GET", "path": format!("/r{i}"), "then": "allow"})).collect()),
        rules(&[("GET", &format!("/{}", "a".repeat(512)), "allow")]),
    ] {
        let e = f.save(|v| v["path_rules"] = bad.clone()).unwrap_err();
        assert_eq!(e.code, FailureCode::Invalid, "{bad}: {e:?}");
        assert!(e.message.contains("path rule"), "{}", e.message);
    }
    assert_eq!(f.sealed_rules(), sealed);
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), file, "nothing written");
}

// ---------------------------------------------------------------- what the agent is told

#[test]
fn the_agent_is_told_the_allowed_paths_and_never_an_ask_or_a_block() {
    let mut f = Fx::catalogs(rules(&[("GET", "/customers/*", "allow"), ("HEAD", "/status", "allow"), ("GET", "/reports/zqexport", "ask"), ("*", "/customers/*/zqkeys", "block"), ("DELETE", "/zqadmin/**", "block")]));
    let d = f.describe();
    assert_eq!(d["rules"]["allowed_paths"], json!([{"method": "GET", "path": "/customers/*"}, {"method": "HEAD", "path": "/status"}]));
    assert_eq!(d["rules"]["other_paths"], json!(OTHER_PATHS_ASK));
    // nothing of an ask or block rule in any answer the agent can get without a card
    let list = ok(f.hub(ChatMode::Asking, tool("list_connections", json!({}))));
    let instances = ok(f.hub(ChatMode::Asking, tool("list_connections", json!({"template": "catalogs", "environment": "stage"}))));
    let refused = err(f.fetch(get(STAGE, "/customers/7/zqkeys")));
    let asked = card(f.fetch(get(STAGE, "/reports/zqexport")));
    for text in [d.to_string(), list.to_string(), instances.to_string(), format!("{refused:?}")] {
        for word in ["zqexport", "zqkeys", "zqadmin", "block", "then"] {
            assert!(!text.contains(word), "{word} in {text}");
        }
    }
    assert_eq!(asked.path_rule, Some(PathRuleAsk::RuleAsks));
}

// ---------------------------------------------------------------- both doors

/// The same request through the tool and through the local address gets the same decision.
#[test]
fn the_tool_and_the_local_address_decide_alike() {
    let mut f = Fx::with(|o| {
        let mut v = orders(o);
        v["path_rules"] = rules(&[("GET", "/customers/*", "allow"), ("GET", "/reports/*", "allow"), ("GET", "/reports/export", "ask"), ("*", "/admin/**", "block")]);
        v
    });
    let json_type = [("content-type".to_string(), "application/json".to_string())];
    let cases: [(Method, &str, &str); 14] = [
        (Method::Get, "/customers/7", "ran 200"),
        (Method::Get, "/reports/daily", "ran 200"),
        (Method::Get, "/other", "card write=false rule=Some(NoRuleAllows) grant=false"),
        (Method::Get, "/customers/7/", "card write=false rule=Some(NoRuleAllows) grant=false"),
        (Method::Get, "/customers/%37", "card write=false rule=Some(NoRuleAllows) grant=false"),
        (Method::Head, "/customers/7", "card write=false rule=Some(NoRuleAllows) grant=false"),
        (Method::Get, "/reports/export", "card write=false rule=Some(RuleAsks) grant=false"),
        (Method::Get, "/reports/export.json", "card write=false rule=Some(RuleAsks) grant=false"),
        (Method::Get, "/reports/export%20", "card write=false rule=Some(RuleAsks) grant=false"),
        (Method::Get, "/admin", "not_allowed: this path is not allowed for orders/default; nothing was sent"),
        (Method::Get, "/admin/users", "not_allowed: this path is not allowed for orders/default; nothing was sent"),
        (Method::Post, "/admin/users", "not_allowed: this path is not allowed for orders/default; nothing was sent"),
        (Method::Post, "/items", "card write=true rule=None grant=false"),
        (Method::Put, "/customers/7", "card write=true rule=None grant=false"),
    ];
    for (method, path, want) in cases {
        let body = matches!(method, Method::Post | Method::Put);
        let mut args = json!({"connection": "orders", "method": method.as_str(), "path": path});
        if body {
            args["headers"] = json!({"content-type": "application/json"});
            args["body_text"] = json!("{\"a\":1}");
        }
        let by_tool = kind(f.fetch(args));
        let call = to_call(method, Some("orders"), Some(path), None, if body { &json_type } else { &[] }, body.then(|| "{\"a\":1}".to_string())).unwrap_or_else(|r| panic!("{path}: {r:?}"));
        let by_address = kind(f.hub(ChatMode::Asking, call));
        assert_eq!(by_tool, want, "{method:?} {path} by the tool");
        assert_eq!(by_address, want, "{method:?} {path} by the local address");
    }
    assert_eq!(f.sent(), 4, "the two allowed reads, once by each door");
    // the local address answers a blocked path with a sentence of its own, without the name:
    // the same for every blocked path of every key, and not the one of a refused method
    let answer = |message: &str| -> Value { serde_json::from_slice(&of_rpc(&hub::tool_error(&json!(1), "not_allowed", message), false).body).unwrap() };
    for name in ["orders/default", "catalogs/catalog/stage"] {
        assert_eq!(answer(&blocked(name).1), json!({"ferrum_error": {"code": "not_allowed", "message": PATH_BLOCKED}}));
    }
    assert_ne!(answer("the method DELETE is not allowed for orders/default")["ferrum_error"]["message"], json!(PATH_BLOCKED));
    assert_ne!(answer("this path is not allowed for ; nothing was sent")["ferrum_error"]["message"], json!(PATH_BLOCKED), "only the service's own answer");
    // and both doors describe the key alike
    let by_tool = f.describe();
    let by_address = ok(f.hub(ChatMode::Asking, to_call(Method::Get, Some("orders"), None, None, &[], None).unwrap()));
    assert_eq!(by_tool["rules"], by_address["rules"]);
    assert_eq!(by_tool["rules"]["allowed_paths"], json!([{"method": "GET", "path": "/customers/*"}, {"method": "GET", "path": "/reports/*"}]));
}

// ---------------------------------------------------------------- the rule a card offers to add

const BASE: [(&str, &str, &str); 1] = [("GET", "/base", "allow")];
const NOT_OFFERED: &str = "a path rule cannot be added for this request; nothing was sent";

/// An offer on a card of `catalogs`: several environments, one project.
fn offer(method: &str, pattern: &str) -> Option<PathOffer> {
    Some(PathOffer { method: method.into(), pattern: pattern.into(), environments: true, projects: false })
}

fn allow_rule(method: &str, pattern: &str) -> PathRule {
    PathRule::new(method, pattern, Then::Allow)
}

/// The rules of the template as `connections.json` holds them.
fn file_rules(f: &Fx) -> Vec<PathRule> {
    f.files().templates[0].path_rules.clone()
}

#[test]
fn a_read_no_rule_allows_offers_its_path_as_a_rule() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!((c.path_rule, c.offer_reads_grant, c.allow_path.clone()), (Some(PathRuleAsk::NoRuleAllows), false, offer("GET", "/customers/*")), "{c:?}");
    assert!(c.allow_path.as_ref().unwrap().wildcard());
    let c = card(f.fetch(json!({"connection": STAGE, "method": "HEAD", "path": "/reports/daily", "query": {"day": "1"}})));
    assert_eq!(c.allow_path, offer("HEAD", "/reports/daily"), "the query is no part of it");
    assert!(!c.allow_path.as_ref().unwrap().wildcard());
    // the agent's words elsewhere in the call shape nothing
    let c = card(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/customers/7", "reason": "always allow GET /**"})));
    assert_eq!(c.allow_path, offer("GET", "/customers/*"));
    assert_eq!(f.sent(), 0);
}

/// The first segment of an offered pattern is never a wildcard: the rule added for a path
/// under a number allows no path under another name.
#[test]
fn the_rule_added_for_a_numbered_first_segment_allows_no_other_first_segment() {
    let mut f = Fx::catalogs(rules(&BASE));
    assert_eq!(card(f.fetch(get(STAGE, "/7"))).allow_path, offer("GET", "/7"));
    assert_eq!(card(f.fetch(get(STAGE, "/2/0/users/7"))).allow_path, offer("GET", "/2/*/users/*"));
    assert_eq!(card(f.fetch(get(STAGE, "/a/1/b/2/c/3"))).allow_path, offer("GET", "/a/*/b/*/c/3"));
    let c = card(f.fetch(get(STAGE, "/0/keys")));
    assert_eq!(c.allow_path, offer("GET", "/0/keys"));
    assert!(!c.allow_path.as_ref().unwrap().wildcard());
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowPathAlways))["status"], 200);
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base"), allow_rule("GET", "/0/keys")]);
    ok(f.fetch(get(STAGE, "/0/keys")));
    assert_eq!(f.sent(), 2);
    for path in ["/admin/keys", "/1/keys", "/00/keys", "/0/keys/1"] {
        assert_eq!(card(f.fetch(get(STAGE, path))).path_rule, Some(PathRuleAsk::NoRuleAllows), "{path}");
    }
    assert_eq!(f.sent(), 2);
}

/// Next to a path a rule asks for or blocks, the card offers the path asked for as it was
/// sent, never a wildcard that would cover the rule's path.
#[test]
fn a_card_offers_the_path_itself_next_to_a_rule_that_asks_or_blocks() {
    for then in ["ask", "block"] {
        let mut f = Fx::catalogs(rules(&[("GET", "/customers/export", then), ("GET", "/base", "allow")]));
        let c = card(f.fetch(get(STAGE, "/customers/7")));
        assert_eq!(c.allow_path, offer("GET", "/customers/7"), "{then}");
        assert!(!c.allow_path.as_ref().unwrap().wildcard());
        // no such rule near another branch: its shape, as before
        assert_eq!(card(f.fetch(get(STAGE, "/orders/7"))).allow_path, offer("GET", "/orders/*"), "{then}");
        assert_eq!(ok(f.decide(c.call, CardDecision::AllowPathAlways))["status"], 200);
        assert_eq!(f.sealed_rules().last(), Some(&allow_rule("GET", "/customers/7")), "{then}");
        ok(f.fetch(get(STAGE, "/customers/7")));
        assert_eq!(f.sent(), 2);
        // the next customer asks again, and the rule's own path does what it did
        assert_eq!(card(f.fetch(get(STAGE, "/customers/8"))).allow_path, offer("GET", "/customers/8"), "{then}");
        match then {
            "ask" => {
                let c = card(f.fetch(get(STAGE, "/customers/export")));
                assert_eq!((c.path_rule, c.allow_path), (Some(PathRuleAsk::RuleAsks), None));
            }
            _ => assert_eq!(err(f.fetch(get(STAGE, "/customers/export"))), blocked(STAGE)),
        }
        assert_eq!(f.sent(), 2);
    }
}

/// A key's rules are for all of it: the offer says when the key has more than one
/// environment or more than one project, and the rule added from one environment's card lets
/// the same read run in every other environment where reads run, and nowhere else.
#[test]
fn an_added_rule_reaches_every_environment_and_project_of_the_key() {
    // one environment, no projects: the rule is for that one
    let mut f = Fx::with(|o| {
        let mut v = orders(o);
        v["path_rules"] = rules(&BASE);
        v
    });
    let c = card(f.fetch(get("orders/default", "/customers/7")));
    assert_eq!(c.allow_path, Some(PathOffer { method: "GET".into(), pattern: "/customers/*".into(), environments: false, projects: false }));
    drop(f);
    // stage and qa let reads run, tst asks, prod is protected
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["environments"] = json!([{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true}, {"name": "qa", "reads": "allow"}]);
        v["path_rules"] = rules(&BASE);
        v
    });
    const QA: &str = "catalogs/catalog/qa";
    assert_eq!(card(f.fetch(get(QA, "/customers/8"))).allow_path, offer("GET", "/customers/*"));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!(c.allow_path, offer("GET", "/customers/*"), "more than one environment, one project");
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowPathAlways))["status"], 200);
    assert_eq!(f.sent(), 1);
    // the other environment where reads run: no card now
    assert_eq!(ok(f.fetch(get(QA, "/customers/8")))["status"], 200);
    assert_eq!(f.sent(), 2);
    assert!(f.server.requests()[1].target.ends_with("/catalog/qa/customers/8"), "{:?}", f.server.requests()[1].target);
    // an environment that asks for reads, and a protected one, ask as before
    let c = card(f.fetch(get(TST, "/customers/8")));
    assert_eq!((c.path_rule, c.protected, c.allow_path), (None, false, None), "the rule allows it, the reads setting asks");
    let c = card(f.fetch(get(PROD, "/customers/8")));
    assert_eq!((c.protected, c.allow_path), (true, None));
    assert_eq!(f.sent(), 2);
    // a second project: the offer names that too, and the rule reaches it
    let i = Instance::new(&Reference::parse("catalogs/other/stage").unwrap());
    let secrets = keys(1).iter().map(|(k, v)| (k.clone(), sv(v))).collect();
    f.run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false }).unwrap();
    let c = card(f.fetch(get(STAGE, "/orders/7")));
    assert_eq!(c.allow_path, Some(PathOffer { method: "GET".into(), pattern: "/orders/*".into(), environments: true, projects: true }));
    assert_eq!(kind(f.fetch(get("catalogs/other/stage", "/customers/9"))), "ran 200", "the other project's read runs without a card");
    assert!(f.server.requests().last().unwrap().target.ends_with("/other/stage/customers/9"), "{:?}", f.server.requests().last());
}

/// The reach the card named is part of what the click adds: a project added while the card
/// waits leaves the request an Allow Once.
#[test]
fn a_project_added_before_the_click_adds_no_rule() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!(c.allow_path, offer("GET", "/customers/*"));
    let i = Instance::new(&Reference::parse("catalogs/other/stage").unwrap());
    let secrets = keys(1).iter().map(|(k, v)| (k.clone(), sv(v))).collect();
    f.run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false }).unwrap();
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowPathAlways))["status"], 200);
    assert_eq!(f.sent(), 1);
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base")]);
    assert_eq!(file_rules(&f), vec![allow_rule("GET", "/base")]);
    assert!(f.log().iter().any(|l| l.contains("no path rule added")), "{:?}", f.log());
}

#[test]
fn each_other_reason_to_ask_removes_the_offer() {
    // a key without rules: its first rule is made in its form
    let mut f = Fx::catalogs(rules(&[]));
    let c = card(f.fetch(get(TST, "/customers/7")));
    assert_eq!((c.path_rule, c.allow_path), (None, None));
    drop(f);
    let mut f = Fx::catalogs(rules(&[("GET", "/base", "allow"), ("GET", "/reports/export", "ask"), ("*", "/admin/**", "block")]));
    // the setting asks anyway (no grant): the rule would not be the one reason
    let c = card(f.fetch(get(TST, "/customers/7")));
    assert_eq!((c.path_rule, c.allow_path), (Some(PathRuleAsk::NoRuleAllows), None), "reads ask in tst");
    // a protected environment
    let c = card(f.fetch(get(PROD, "/customers/7")));
    assert_eq!((c.protected, c.allow_path), (true, None));
    // a write, and a POST that only reads
    let c = card(f.fetch(post(STAGE, "/customers/7")));
    assert_eq!((c.write, c.allow_path), (true, None));
    let c = card(f.fetch(json!({"connection": STAGE, "method": "POST", "path": "/search", "body": {"q": "x"}})));
    assert_eq!((c.treated_as_read, c.path_rule, c.allow_path), (true, Some(PathRuleAsk::NoRuleAllows), None));
    // a rule that asks for the path
    let c = card(f.fetch(get(STAGE, "/reports/export")));
    assert_eq!((c.path_rule, c.allow_path), (Some(PathRuleAsk::RuleAsks), None));
    // a path that is not plain
    for path in ["/customers/7%2Fkeys", "/customers/7;v=1", "/customers/7/", "/customers/a~b"] {
        let c = card(f.fetch(get(STAGE, path)));
        assert_eq!((c.path_rule, c.allow_path), (Some(PathRuleAsk::NoRuleAllows), None), "{path}");
    }
    // a method a header may change: a write, and no offer
    let c = card(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/customers/7", "headers": {"X-HTTP-Method-Override": "DELETE"}})));
    assert_eq!(c.allow_path, None, "{c:?}");
    // a pattern longer than a button shows
    let long = format!("/customers/{}", "a".repeat(MAX_OFFERED_PATTERN));
    assert_eq!(card(f.fetch(get(STAGE, &long))).allow_path, None);
    assert_eq!(f.sent(), 0);
    drop(f);
    // the grant lets the read run in tst: then the rule is the one reason
    let mut f = Fx::catalogs(rules(&[]));
    let c = card(f.fetch(get(TST, "/items")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    f.set_rules(rules(&BASE));
    assert_eq!(card(f.fetch(get(TST, "/customers/7"))).allow_path, offer("GET", "/customers/*"));
    assert_eq!(card(f.fetch(get("catalogs/catalog/qa", "/customers/7"))).allow_path, None, "the grant is for tst");
    drop(f);
    // a spent budget
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["limits"]["per_day"] = json!(1);
        v["path_rules"] = rules(&BASE);
        v
    });
    ok(f.fetch(get(STAGE, "/base")));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.budget.is_some() && c.allow_path.is_none(), "{c:?}");
    drop(f);
    // the first request of a key an agent proposed
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["proposed"] = json!({"agent": "claude-code", "on": "2026-01-01", "used": false});
        v["path_rules"] = rules(&BASE);
        v
    });
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.proposed.is_some() && c.allow_path.is_none(), "{c:?}");
    drop(f);
    // a full list
    let full: Vec<(String, String)> = (0..64).map(|i| ("GET".to_string(), format!("/r{i}"))).collect();
    let full: Vec<(&str, &str, &str)> = full.iter().map(|(m, p)| (m.as_str(), p.as_str(), "allow")).collect();
    let mut f = Fx::catalogs(rules(&full));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!((c.path_rule, c.allow_path), (Some(PathRuleAsk::NoRuleAllows), None));
    // the same method and pattern in the list already (as a HEAD rule here: the GET asks)
    f.set_rules(rules(&[("GET", "/base", "allow"), ("HEAD", "/customers/*", "allow")]));
    assert_eq!(card(f.fetch(get(STAGE, "/customers/7"))).allow_path, offer("GET", "/customers/*"));
    assert_eq!(card(f.fetch(json!({"connection": STAGE, "method": "HEAD", "path": "/base"}))).allow_path, offer("HEAD", "/base"));
}

#[test]
fn always_allow_adds_the_rule_shown_and_sends_the_request_once() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    let shown = c.allow_path.clone().unwrap();
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowPathAlways))["status"], 200);
    assert_eq!(f.sent(), 1, "sent once");
    assert!(f.server.requests()[0].target.ends_with("/customers/7"), "the request the card showed: {:?}", f.server.requests()[0].target);
    let want = vec![allow_rule("GET", "/base"), allow_rule(&shown.method, &shown.pattern)];
    assert_eq!(f.sealed_rules(), want, "the copy holds the rule the button named");
    assert_eq!(file_rules(&f), want, "and so does connections.json");
    assert!(f.drift().is_empty(), "nothing to review: {:?}", f.drift());
    assert!(f.log().iter().any(|l| l.contains("approved by you (no path rule allows this read; path rule added)")), "{:?}", f.log());
    // the same shape runs without a card now; a sibling shape still asks
    ok(f.fetch(get(STAGE, "/customers/7")));
    ok(f.fetch(get(STAGE, "/customers/8")));
    assert_eq!(f.sent(), 3);
    for path in ["/customers/7/keys", "/customers", "/customer/7", "/customers/abc%20", "/Customers/7"] {
        assert_eq!(card(f.fetch(get(STAGE, path))).path_rule, Some(PathRuleAsk::NoRuleAllows), "{path}");
    }
    assert_eq!(card(f.fetch(json!({"connection": STAGE, "method": "HEAD", "path": "/customers/7"}))).allow_path, offer("HEAD", "/customers/*"), "a HEAD is another rule");
    assert_eq!(f.sent(), 3);
    // the rule lifts nothing else: a write, a protected environment and an environment that asks
    assert!(card(f.fetch(post(STAGE, "/customers/7"))).write);
    assert!(card(f.fetch(get(PROD, "/customers/7"))).protected);
    card(f.fetch(get(TST, "/customers/7")));
    assert_eq!(f.sent(), 3);
    // the agent is told the allowed paths as before, and nothing of the click
    let d = f.describe();
    assert_eq!(d["rules"]["allowed_paths"], json!([{"method": "GET", "path": "/base"}, {"method": "GET", "path": "/customers/*"}]), "{d}");
}

#[test]
fn the_answer_of_always_allow_is_the_answer_of_allow_once() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    let once = ok(f.decide(c.call, CardDecision::AllowOnce));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    let always = ok(f.decide(c.call, CardDecision::AllowPathAlways));
    let strip = |mut v: Value| {
        if let Some(o) = v.as_object_mut() {
            // the service's own id and time of each request
            o.remove("request_id");
            o.remove("elapsed_ms");
        }
        v
    };
    assert_eq!(strip(once), strip(always), "the agent learns the request's result and nothing more");
}

#[test]
fn always_allow_on_a_card_that_did_not_offer_it_sends_nothing() {
    let mut f = Fx::catalogs(rules(&[("GET", "/base", "allow"), ("GET", "/reports/export", "ask")]));
    let before = (f.sealed_rules(), std::fs::read(f.file("connections.json")).unwrap());
    let cards = [
        card(f.fetch(post(STAGE, "/customers/7"))),
        card(f.fetch(get(PROD, "/customers/7"))),
        card(f.fetch(get(TST, "/customers/7"))),
        card(f.fetch(get(STAGE, "/reports/export"))),
        card(f.fetch(get(STAGE, "/customers/7%2Fkeys"))),
        card(f.fetch(json!({"connection": STAGE, "method": "POST", "path": "/search", "body": {"q": "x"}}))),
    ];
    for c in cards {
        assert_eq!(c.allow_path, None, "{c:?}");
        assert_eq!(err(f.decide(c.call, CardDecision::AllowPathAlways)), ("denied".into(), NOT_OFFERED.into()), "{}", c.url);
    }
    assert_eq!(f.sent(), 0);
    assert_eq!((f.sealed_rules(), std::fs::read(f.file("connections.json")).unwrap()), before, "no rule anywhere");
    drop(f);
    // a key without rules never gets its first one from a card
    let mut f = Fx::catalogs(rules(&[]));
    let c = card(f.fetch(get(TST, "/customers/7")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowPathAlways)), ("denied".into(), NOT_OFFERED.into()));
    assert!(f.sealed_rules().is_empty() && file_rules(&f).is_empty() && f.sent() == 0);
}

#[test]
fn a_path_blocked_before_the_click_adds_no_rule_and_sends_nothing() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.allow_path.is_some());
    f.set_rules(rules(&[("GET", "/base", "allow"), ("*", "/customers/**", "block")]));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowPathAlways)), ("denied".into(), CHANGED.into()));
    assert_eq!(f.sent(), 0);
    assert_eq!(f.sealed_rules().len(), 2, "{:?}", f.sealed_rules());
    assert_eq!(file_rules(&f), f.sealed_rules());
}

#[test]
fn what_changed_before_the_click_leaves_always_allow_an_allow_once() {
    type Change = fn(&mut Fx);
    let changes: [(&str, Change); 6] = [
        ("the key's rules were removed", |f| f.set_rules(rules(&[]))),
        ("a rule asks for the path now", |f| f.set_rules(rules(&[("GET", "/base", "allow"), ("GET", "/customers/*", "ask")]))),
        ("a rule allows it already", |f| f.set_rules(rules(&[("GET", "/base", "allow"), ("GET", "/customers/*", "allow")]))),
        ("the environment asks for reads now", |f| {
            f.save(|v| v["environments"][0] = json!({"name": "stage"})).unwrap();
        }),
        ("the environment is protected now", |f| {
            f.save(|v| v["environments"][0] = json!({"name": "stage", "reads": "allow", "protected": true})).unwrap();
        }),
        ("the list is full now", |f| {
            let full: Vec<Value> = (0..64).map(|i| json!({"method": "GET", "path": format!("/r{i}"), "then": "allow"})).collect();
            f.set_rules(Value::Array(full));
        }),
    ];
    for (what, change) in changes {
        let mut f = Fx::catalogs(rules(&BASE));
        let c = card(f.fetch(get(STAGE, "/customers/7")));
        assert_eq!(c.allow_path, offer("GET", "/customers/*"), "{what}");
        change(&mut f);
        let rules_then = f.sealed_rules();
        let r = f.decide(c.call, CardDecision::AllowPathAlways);
        if what.contains("environment") {
            // another request than the one the card showed: nothing is sent
            assert_eq!(err(r), ("denied".into(), CHANGED.into()), "{what}");
            assert_eq!(f.sent(), 0, "{what}");
        } else {
            assert_eq!(ok(r)["status"], 200, "{what}");
            assert_eq!(f.sent(), 1, "{what}: sent once");
            assert!(f.log().iter().any(|l| l.contains("approved by you (no path rule allows this read; no path rule added)")), "{what}: {:?}", f.log());
        }
        assert_eq!(f.sealed_rules(), rules_then, "{what}: no rule was added");
        assert_eq!(file_rules(&f), rules_then, "{what}");
    }
}

#[test]
fn a_spent_budget_at_the_click_adds_no_rule() {
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["limits"]["per_day"] = json!(1);
        v["path_rules"] = rules(&BASE);
        v
    });
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.allow_path.is_some() && c.budget.is_none());
    ok(f.fetch(get(STAGE, "/base")));
    ok(f.decide(c.call, CardDecision::AllowPathAlways));
    assert_eq!(f.sent(), 2);
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base")]);
    assert_eq!(file_rules(&f), f.sealed_rules());
}

#[test]
fn a_spent_budget_withholds_the_offer_whatever_the_file_says_of_the_budget() {
    let mut f = Fx::with(|o| {
        let mut v = catalogs(o);
        v["limits"]["per_day"] = json!(1);
        v["path_rules"] = rules(&BASE);
        v
    });
    ok(f.fetch(get(STAGE, "/base")));
    f.edit_file(|t| {
        t["limits"].as_object_mut().unwrap().remove("per_day");
    });
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.budget.is_some() && c.allow_path.is_none(), "{c:?}");
    f.edit_file(|t| t["limits"]["per_day"] = json!(500));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert!(c.budget.is_some() && c.allow_path.is_none(), "{c:?}");
    assert_eq!(f.sent(), 1);
}

#[test]
fn the_other_cards_of_the_key_survive_an_added_rule() {
    let mut f = Fx::catalogs(rules(&BASE));
    let first = card(f.fetch(get(STAGE, "/customers/7")));
    let same = card(f.fetch(get(STAGE, "/customers/8")));
    let other = card(f.fetch(get(STAGE, "/reports/daily")));
    let write = card(f.fetch(post(STAGE, "/items")));
    let tst = card(f.fetch(get(TST, "/customers/9")));
    ok(f.decide(first.call, CardDecision::AllowPathAlways));
    assert_eq!(f.sealed_rules().len(), 2);
    // a card whose rule is in the list by now: sent once, nothing added twice
    ok(f.decide(same.call, CardDecision::AllowPathAlways));
    assert_eq!(f.sealed_rules().len(), 2, "{:?}", f.sealed_rules());
    // another shape adds its own rule
    ok(f.decide(other.call, CardDecision::AllowPathAlways));
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base"), allow_rule("GET", "/customers/*"), allow_rule("GET", "/reports/daily")]);
    assert_eq!(file_rules(&f), f.sealed_rules());
    ok(f.decide(write.call, CardDecision::AllowOnce));
    ok(f.decide(tst.call, CardDecision::AllowOnce));
    assert_eq!(f.sent(), 5, "each card sent its own request once");
    assert!(f.drift().is_empty());
}

#[test]
fn an_edited_file_gets_no_offer_and_changes_no_pattern() {
    // rules written into the file of a key that has none: every read asks, and no card offers a rule
    let mut f = Fx::catalogs(rules(&[]));
    f.edit_file(|t| t["path_rules"] = rules(&[("GET", "/**", "allow")]));
    for conn in [STAGE, TST] {
        let c = card(f.fetch(get(conn, "/customers/7")));
        assert_eq!((c.path_rule, c.allow_path.clone()), (Some(PathRuleAsk::NoRuleAllows), None), "{conn}");
        assert_eq!(err(f.decide(c.call, CardDecision::AllowPathAlways)), ("denied".into(), NOT_OFFERED.into()));
    }
    assert_eq!(f.sent(), 0);
    assert!(f.sealed_rules().is_empty());
    drop(f);
    // rules edited in the file of a key that has rules: the offer is made from the copy's
    // list; the click adds nothing while the file differs, and the file's rules stay unapplied
    let mut f = Fx::catalogs(rules(&BASE));
    f.edit_file(|t| t["path_rules"] = rules(&[("GET", "/base", "allow"), ("GET", "/customers/*", "allow"), ("GET", "/**", "allow")]));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!(c.allow_path, offer("GET", "/customers/*"), "the file's rule of the same pattern hides nothing");
    let file = std::fs::read(f.file("connections.json")).unwrap();
    ok(f.decide(c.call, CardDecision::AllowPathAlways));
    assert_eq!(f.sent(), 1, "sent once, as an allow once");
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base")], "the copy got no rule");
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), file, "the file was not written");
    assert!(f.log().iter().any(|l| l.contains("no path rule added")), "{:?}", f.log());
    assert_eq!(card(f.fetch(get(STAGE, "/customers/7"))).path_rule, Some(PathRuleAsk::NoRuleAllows), "the read still asks");
    // an edit between the card and the click
    drop(f);
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    f.edit_file(|t| t["path_rules"] = rules(&[("GET", "/base", "allow"), ("GET", "/**", "allow")]));
    ok(f.decide(c.call, CardDecision::AllowPathAlways));
    assert_eq!((f.sent(), f.sealed_rules()), (1, vec![allow_rule("GET", "/base")]));
}

#[test]
fn a_form_opened_before_the_rule_was_added_cannot_save_over_it() {
    let mut f = Fx::catalogs(rules(&BASE));
    let opened_on = seal::template_digest(&f.files().templates[0]);
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    ok(f.decide(c.call, CardDecision::AllowPathAlways));
    assert_ne!(seal::template_digest(&f.files().templates[0]), opened_on, "the key's digest changed with the rule");
    // the form still holds the list without the rule
    let t: Template = serde_json::from_value(f.template.clone()).unwrap();
    let r = f.run(Command::SaveTemplate { based_on: Some(opened_on), template: t, ca_seen: None, seen: None, replaces: Some("catalogs".into()) });
    assert_eq!(r.unwrap_err().message, FORM_STALE);
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base"), allow_rule("GET", "/customers/*")], "the rule stays");
    assert_eq!(file_rules(&f), f.sealed_rules());
    ok(f.fetch(get(STAGE, "/customers/8")));
}

#[test]
fn a_rule_that_cannot_be_written_is_kept_nowhere_and_the_request_is_sent_once() {
    let root = |f: &Fx| f.cfg.join(ferrum_vault::store::DIR_NAME);
    // the copy's write fails: the file's write is taken back
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    let file = std::fs::read(f.file("connections.json")).unwrap();
    test_fail_vault_writes(&root(&f), true);
    let r = f.decide(c.call, CardDecision::AllowPathAlways);
    test_fail_vault_writes(&root(&f), false);
    assert_eq!(ok(r)["status"], 200);
    assert_eq!(f.sent(), 1);
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), file, "connections.json is as it was");
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base")]);
    assert!(f.log().iter().any(|l| l.contains("no path rule added")), "{:?}", f.log());
    assert_eq!(card(f.fetch(get(STAGE, "/customers/7"))).allow_path, offer("GET", "/customers/*"), "the read still asks, and offers the rule again");
    drop(f);
    // the file's write fails: the copy is not written
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    let file = std::fs::read(f.file("connections.json")).unwrap();
    test_fail_connections_write(&root(&f), true);
    let r = f.decide(c.call, CardDecision::AllowPathAlways);
    test_fail_connections_write(&root(&f), false);
    assert_eq!(ok(r)["status"], 200);
    assert_eq!(f.sent(), 1);
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), file);
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base")]);
}

// ---------------------------------------------------------------- what the app is told of the rule

/// The record of a decision says whether "Always allow" of a path added its rule: the
/// service's own word, for the card's last line.
#[test]
fn the_record_of_a_decision_says_whether_the_rule_was_added() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    ok(f.decide(c.call, CardDecision::AllowPathAlways));
    assert_eq!(f.rule_added(), Some(true));
    // no rule was asked for: the record says nothing of one
    let c = card(f.fetch(get(STAGE, "/orders/7")));
    ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(f.rule_added(), None);
    let c = card(f.fetch(get(STAGE, "/orders/7")));
    err(f.decide(c.call, CardDecision::Deny));
    assert_eq!(f.rule_added(), None);
    ok(f.fetch(get(STAGE, "/base")));
    assert_eq!(f.rule_added(), None);
    // asked for on a card that did not offer it: refused, and not added
    let c = card(f.fetch(get(STAGE, "/orders/a~b")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowPathAlways)), ("denied".into(), NOT_OFFERED.into()));
    assert_eq!(f.rule_added(), Some(false));
    // what changed before the click: sent once, and not added
    let c = card(f.fetch(get(STAGE, "/orders/7")));
    f.set_rules(rules(&[("GET", "/base", "allow"), ("GET", "/customers/*", "allow"), ("GET", "/orders/*", "ask")]));
    ok(f.decide(c.call, CardDecision::AllowPathAlways));
    assert_eq!(f.rule_added(), Some(false));
    // a path blocked before the click: nothing sent, and not added
    let c = card(f.fetch(get(STAGE, "/items/7")));
    f.set_rules(rules(&[("GET", "/base", "allow"), ("GET", "/items", "block")]));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowPathAlways)).0, "denied");
    assert_eq!(f.rule_added(), Some(false));
    // the next call's record starts clean
    ok(f.fetch(get(STAGE, "/base")));
    assert_eq!(f.rule_added(), None);
}

/// The rule is stored before the request goes out: a request that then fails leaves the rule
/// in place, and its record says the rule was added.
#[test]
fn a_rule_added_before_the_request_failed_stays_and_is_reported() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    let mut failing = script();
    failing.faults.insert("catalog".into(), ferrum_vault::fake_http::Fault { drop_after_send: true, ..Default::default() });
    f.server.set_script(failing);
    let (code, _) = err(f.decide(c.call, CardDecision::AllowPathAlways));
    assert!(matches!(code.as_str(), "connection_lost" | "connect_failed" | "timeout"), "{code}");
    let record = f.record.take().expect("a record");
    assert_eq!((record.path_rule_added, record.outcome.as_str()), (Some(true), code.as_str()));
    let want = vec![allow_rule("GET", "/base"), allow_rule("GET", "/customers/*")];
    assert_eq!(f.sealed_rules(), want, "the rule is in the sealed copy");
    assert_eq!(file_rules(&f), want);
    assert!(f.log().iter().any(|l| l.contains("path rule added")), "{:?}", f.log());
}

/// A request cancelled while it runs: the rule was stored at the click, and the record of the
/// cancelled call says so.
#[test]
fn a_rule_added_before_the_request_was_cancelled_is_reported() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/slow", "query": {"ms": 2000}})));
    assert_eq!(c.allow_path, offer("GET", "/slow"));
    let decide = f.s.send(opened::opened(&f.cfg, Command::HubDecide { call: c.call, decision: CardDecision::AllowPathAlways }));
    let t = std::time::Instant::now();
    while f.server.requests().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    f.s.send(opened::opened(&f.cfg, Command::HubCancel { call: c.call }));
    match f.wait(decide) {
        Ok(Outcome::Hub(HubReply::Error { code, .. })) => assert_eq!(code, "cancelled"),
        other => panic!("expected cancelled, got {other:?}"),
    }
    assert_eq!(f.rule_added(), Some(true));
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base"), allow_rule("GET", "/slow")]);
}

/// A rule written into `connections.json` by another program while the card waits is not one
/// the service added: the click adds nothing, and the record does not say it did.
#[test]
fn a_rule_planted_in_the_file_is_not_reported_as_added() {
    let mut f = Fx::catalogs(rules(&BASE));
    let c = card(f.fetch(get(STAGE, "/customers/7")));
    assert_eq!(c.allow_path, offer("GET", "/customers/*"));
    f.edit_file(|t| t["path_rules"] = rules(&[("GET", "/base", "allow"), ("GET", "/customers/*", "allow")]));
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowPathAlways))["status"], 200);
    assert_eq!(f.rule_added(), Some(false), "the file holds the rule, the service added none");
    assert_eq!(f.sent(), 1);
    assert_eq!(f.sealed_rules(), vec![allow_rule("GET", "/base")], "the sealed copy has no such rule");
    assert!(f.log().iter().any(|l| l.contains("no path rule added")), "{:?}", f.log());
    assert_eq!(card(f.fetch(get(STAGE, "/customers/8"))).path_rule, Some(PathRuleAsk::NoRuleAllows), "the planted rule allows nothing");
}
