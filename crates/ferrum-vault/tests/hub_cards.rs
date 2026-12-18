//! `fetch` cards. A read that asks and every write finish at once
//! with `NeedsCard(CardFacts)` and wait in the service's pending table (at most 64). The user's
//! `HubDecide` sends ONLY the request the card showed: the target is rebuilt from the sealed copy
//! as it is now, checked again, and submitted through an `ExactGate` only when it equals the
//! approved one. "Always Allow Reads" writes one sealed grant per folder, never for a write or a
//! protected environment, never while the files are changed. A template that is deleted or whose
//! origin moves loses its switches and grants. `HubDecide` and `HubCancel` are an
//! agent's commands: they never reach the key store and never apply deferred removals.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{Fault, FakeServer, Script};
use ferrum_vault::hub::{self, Route, ToolCall};
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore};
use ferrum_vault::model::{self, Connections, Folders, Instance, Reads, Reference, Template};
use ferrum_vault::openapi::sha256_hex;
use ferrum_vault::seal::{self, Sealed};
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
const QA: &str = "catalogs/catalog/qa";
const DENIED: &str = "the user denied the request";
const CHANGED: &str = "the connection changed since you approved; nothing was sent";
const FILES_CHANGED: &str = "the vault's files changed; nothing was sent";
const NO_GRANT: &str = "reads in this folder cannot be allowed for this request; nothing was sent";
const WAITING: &str = "too many requests are waiting for you";
const NOT_SAVED: &str = "the grant could not be saved; nothing was sent";
const NOT_COUNTED: &str = "the call could not be counted against the key's daily budget; nothing was sent";
const GONE: &str = "the request is no longer waiting";
const CANCELLED_WHILE_SENT: &str = "the call was cancelled while its request was being sent; it may have been applied, so check before sending it again";
const MAY_HAVE_BEEN_SENT: &str = "the connection was lost after the request was sent; it may have been applied, so check before sending it again";
/// A write that failed to connect, failed TLS or timed out: whether it went out is unknown.
const NOT_CONFIRMED: &str = "Ferrum could not confirm whether the request was sent; it may have been applied, so check before sending it again";

fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn reference(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

/// The keys of environment `n` (1 stage, 2 tst, 3 prod, 4 qa), each holding the leak oracle.
fn keys(n: usize) -> [(String, String); 2] {
    [("public_key".into(), format!("pk-zq7canary-{n}-01/23+45%67")), ("secret_key".into(), format!("sk-zq7canary-{n}-01/23+45\"67\\89%ab?>?>~~>"))]
}

fn basic(n: usize) -> String {
    let [(_, u), (_, p)] = keys(n);
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")))
}

/// Every form of `s` the leak check looks for (as `hub_fetch.rs`).
fn needles(s: &str) -> Vec<String> {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
    let hex: String = s.bytes().map(|b| format!("{b:02x}")).collect();
    let json = serde_json::to_string(s).unwrap();
    let mut v = vec![s.to_string(), hex.to_uppercase(), hex, json[1..json.len() - 1].to_string()];
    v.push(percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string());
    v.push(percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string().to_lowercase());
    for e in [STANDARD.encode(s), URL_SAFE.encode(s), URL_SAFE_NO_PAD.encode(s)] {
        v.push(e);
    }
    for pad in ["", "x", "xx"] {
        for e in [STANDARD.encode(format!("{pad}{s}")), URL_SAFE.encode(format!("{pad}{s}"))] {
            v.push(e[4..e.len() - 4].to_string());
        }
    }
    v
}

fn assert_no_needle(what: &str, text: &str) {
    for n in 1..=ENVS.len() {
        let [(_, u), (_, p)] = keys(n);
        for s in [u.clone(), p.clone(), format!("{u}:{p}")] {
            for needle in needles(&s) {
                assert!(!text.contains(&needle), "{what} holds a form of a key ({needle}): {text}");
            }
        }
    }
    assert!(!text.contains("zq7canary"), "{what} holds the canary: {text}");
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
        "fixed_headers": {"X-Team": "core"},
        "agent_headers": ["x-trace", "x-http-method-override", "x-team"],
        "limits": {"per_second": 100, "concurrent": 8, "timeout_secs": 20}
    })
}

fn template(v: Value) -> Template {
    serde_json::from_value(v).unwrap()
}

fn tool(name: &str, args: Value) -> ToolCall {
    match hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})) {
        Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    }
}

/// A prompt turn no other call of this binary has.
fn next_turn() -> u64 {
    static TURN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000_000);
    TURN.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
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

fn config(cfg: &Path, ks: Arc<dyn KeyStore>) -> ServiceConfig {
    ServiceConfig { config_dir: cfg.to_path_buf(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None } // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
}

struct Fx {
    _g: MutexGuard<'static, ()>,
    d: tempfile::TempDir,
    cfg: PathBuf,
    ks: Arc<MemoryKeyStore>,
    server: FakeServer,
    other: FakeServer,
    s: Service,
    rx: Receiver<Event>,
    wakes: Arc<AtomicUsize>,
    key_store: bool,
}

fn script(other: &FakeServer) -> Script {
    let mut script = Script { other_origin: Some(other.origin()), ..Script::default() };
    for (n, e) in ENVS.iter().enumerate() {
        script.keys.insert(format!("catalog/{e}"), basic(n + 1));
    }
    script
}

impl Fx {
    fn new() -> Fx {
        Fx::with(false, catalogs)
    }

    /// A vault (passphrase, or `key_store`), unlocked, with the template `t` (project
    /// `catalog`, the four environments, the keys of its secret fields), on for "/w", saved
    /// through the service (so sealed).
    fn with(key_store: bool, t: impl FnOnce(&str) -> Value) -> Fx {
        let g = serial();
        let other = FakeServer::start(Script::default()).unwrap();
        let server = FakeServer::start(script(&other)).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let ks = Arc::new(if key_store { MemoryKeyStore::new() } else { MemoryKeyStore::unavailable("no keyring") });
        let wakes = Arc::new(AtomicUsize::new(0));
        let (s, rx) = Fx::service(&cfg, &ks, &wakes);
        let mut f = Fx { _g: g, d, cfg, ks, server, other, s, rx, wakes, key_store };
        f.run(Command::Load).unwrap();
        if !key_store {
            f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        }
        let t = template(t(&f.server.origin()));
        let fields: Vec<String> = t.secret_fields().iter().map(|s| s.to_string()).collect();
        f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        for (n, e) in ENVS.iter().enumerate() {
            let secrets = keys(n + 1).iter().filter(|(k, _)| fields.contains(k)).map(|(k, v)| (k.clone(), sv(v))).collect();
            let i = Instance::new(&reference(&format!("catalogs/catalog/{e}")));
            f.run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
        }
        f.on("/w", "catalogs", true);
        f
    }

    fn service(cfg: &Path, ks: &Arc<MemoryKeyStore>, wakes: &Arc<AtomicUsize>) -> (Service, Receiver<Event>) {
        let w = wakes.clone();
        Service::start(config(cfg, ks.clone()), Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }))
    }

    fn restart(&mut self) {
        let (s, rx) = Fx::service(&self.cfg, &self.ks, &self.wakes);
        (self.s, self.rx) = (s, rx);
    }

    fn on(&mut self, folder: &str, t: &str, on: bool) {
        self.run(Command::SetFolder { folder: folder.into(), template: t.into(), seen: None, on }).unwrap();
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        self.wait(id)
    }

    fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Finished { id: got, result } if got == id => return result,
                _ => {}
            }
        }
    }

    fn hub(&mut self, c: Command) -> HubReply {
        match self.run(c) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("a hub command answers with Outcome::Hub, got {other:?}"),
        }
    }

    fn call(folder: Option<&str>, mode: ChatMode, args: Value) -> Command {
        Fx::call_of("chat-1", folder, mode, args)
    }

    fn call_of(chat: &str, folder: Option<&str>, mode: ChatMode, args: Value) -> Command {
        Fx::window_call(chat, HubWindow::Editor, folder, mode, args) // (every call states its window; these are an editor window's)
    }

    /// A `fetch` of a chat of `window`.
    fn window_call(chat: &str, window: HubWindow, folder: Option<&str>, mode: ChatMode, args: Value) -> Command {
        let call = HubCall { chat: chat.into(), who: "Claude Code · chat \"t\"".into(), turn: next_turn(), folder: folder.map(str::to_string), window, mode, tool: tool("fetch", args) }; // Each call its own turn (a key in a request ends its turn's fetches)
        Command::HubCall(Box::new(call))
    }

    fn fetch_in(&mut self, folder: &str, mode: ChatMode, args: Value) -> HubReply {
        self.hub(Fx::call(Some(folder), mode, args))
    }

    fn fetch(&mut self, args: Value) -> HubReply {
        self.fetch_in("/w", ChatMode::Asking, args)
    }

    fn decide(&mut self, call: u64, decision: CardDecision) -> HubReply {
        self.hub(Command::HubDecide { call, decision })
    }

    fn file(&self, name: &str) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME).join(name)
    }

    fn vault(&self) -> VaultFile {
        let root = self.cfg.join(ferrum_vault::store::DIR_NAME);
        if self.key_store { VaultFile::open(&root, Unlock::KeyStore(&*self.ks)).unwrap() } else { VaultFile::open(&root, Unlock::Passphrase(&sv(PASS))).unwrap() }
    }

    fn copy(&self) -> Sealed {
        self.vault().sealed().cloned().unwrap_or_default()
    }

    fn folders(&self) -> Folders {
        serde_json::from_slice(&std::fs::read(self.file("folders.json")).unwrap()).unwrap()
    }

    fn log(&mut self) -> Vec<String> {
        match self.run(Command::ReadLog { template: "catalogs".into(), project: None, environment: None, last: 200 }) {
            Ok(Outcome::Log(l)) => l,
            other => panic!("{other:?}"),
        }
    }

    /// Edit `connections.json` directly (as another program would).
    fn edit_connections(&self, f: impl FnOnce(&mut Value)) {
        let path = self.file("connections.json");
        let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        f(doc["templates"].as_array_mut().unwrap().iter_mut().find(|t| t["name"] == "catalogs").unwrap());
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    }
}

fn get(conn: &str, path: &str) -> Value {
    json!({"connection": conn, "method": "GET", "path": path})
}

/// The template's grant entries in the copy and in `folders.json`.
fn grants(f: &Fx, folder: &str) -> (Vec<String>, Vec<String>) {
    let copy = f.copy().folders.get(folder).map(|x| x.grants.clone()).unwrap_or_default();
    let file = f.folders().0.get(folder).map(|x| x.reads.iter().filter(|(_, r)| **r == Reads::Allow).map(|(p, _)| p.clone()).collect()).unwrap_or_default();
    (copy, file)
}

// ------------------------------------------------------------------------- the card

#[test]
fn a_read_that_asks_needs_a_card_and_sends_nothing() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!((c.write, c.offer_reads_grant, c.protected, c.treated_as_read, c.deletes), (false, true, false, false, false), "{c:?}");
    assert_eq!((c.reference.as_str(), c.template.as_str(), c.environment.as_str(), c.method.as_str()), (TST, "catalogs", "tst", "GET"));
    assert_eq!(c.url, format!("{}/p/catalog/tst/prompts", f.server.origin()));
    assert_eq!(c.auth_fact, "Ferrum adds the Basic credentials of catalogs/catalog/tst");
    assert_eq!((c.body.clone(), c.body_bytes, c.body_sha256.clone()), (None, 0, sha256_hex(b"")));
    assert!(f.server.requests().is_empty(), "nothing was sent");
    // Every mode: a read that asks is a card in Asking, Auto and ReadOnly alike.
    for mode in [ChatMode::Auto, ChatMode::ReadOnly] {
        assert!(!card(f.fetch_in("/w", mode, get(TST, "/prompts"))).write);
    }
    assert!(f.server.requests().is_empty());
}

/// With Vault in Agent Mode turned on, an Agent Mode window's call is judged
/// exactly as an editor window's: a read by rule runs, a write gets its card, a protected read's
/// card says so (the app asks for the typed name) and offers no grant, a read grant applies. A
/// call with no folder (a chat without a project) gets nothing, whatever the choice.
#[test]
fn an_agent_mode_call_with_the_choice_on_is_judged_as_any_other() {
    let mut f = Fx::new();
    let am = |folder: Option<&str>, args: Value| Fx::window_call("chat-1", HubWindow::AgentMode, folder, ChatMode::Asking, args);
    assert_eq!(err(f.hub(am(Some("/w"), get(STAGE, "/prompts")))), ("denied".into(), AGENT_MODE_OFF.into()), "off by default");
    assert!(f.server.requests().is_empty());
    f.run(Command::SetAgentMode { on: true }).unwrap();
    ok(f.hub(am(Some("/w"), get(STAGE, "/prompts"))));
    assert_eq!(f.server.requests().len(), 1, "a read by rule runs");
    let c = card(f.hub(am(Some("/w"), json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}}))));
    assert!(c.write && !c.offer_reads_grant, "{c:?}");
    assert_eq!(f.server.requests().len(), 1, "a write waits for its card");
    ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(f.server.requests().len(), 2);
    let c = card(f.hub(am(Some("/w"), get(PROD, "/prompts"))));
    assert!(c.protected && !c.offer_reads_grant, "{c:?}");
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NO_GRANT.into()));
    let c = card(f.hub(am(Some("/w"), get(TST, "/prompts"))));
    assert!(c.offer_reads_grant);
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    ok(f.hub(am(Some("/w"), get(TST, "/prompts"))));
    assert_eq!(f.server.requests().len(), 4, "the grant applies to the Agent Mode window as to any other");
    // a scratch chat's calls carry no folder: nothing is on for them
    assert_eq!(err(f.hub(am(None, get(STAGE, "/prompts")))).0, "unknown_connection");
    // a folder whose switch is off: nothing either
    assert_eq!(err(f.hub(am(Some("/other"), get(STAGE, "/prompts")))).0, "unknown_connection");
    assert_eq!(f.server.requests().len(), 4);
}

#[test]
fn allow_once_sends_exactly_the_card() {
    let mut f = Fx::new();
    let args = json!({"connection": TST, "method": "POST", "path": "/items", "headers": {"x-trace": "t-1"}, "body": {"a": 1, "b": [true]}, "reason": "Create one item"});
    let c = card(f.fetch(args));
    assert!(c.write && !c.offer_reads_grant, "{c:?}");
    assert_eq!(c.agent_headers, vec![("x-trace".to_string(), "t-1".to_string())]);
    assert_eq!(c.body.as_deref(), Some("{\n  \"a\": 1,\n  \"b\": [\n    true\n  ]\n}"));
    assert_eq!(c.reason.as_deref(), Some("Create one item"));
    let v = ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(v["status"], 201);
    let got = f.server.requests();
    assert_eq!(got.len(), 1);
    let q = &got[0];
    assert_eq!(q.method, c.method);
    assert_eq!(format!("{}{}", f.server.origin(), q.target), c.url);
    for (k, v) in &c.agent_headers {
        assert_eq!(q.header(k), Some(v.as_str()), "{k}");
    }
    assert_eq!((sha256_hex(&q.body), q.body.len()), (c.body_sha256.clone(), c.body_bytes));
    assert_eq!(q.header("authorization"), Some(basic(2).as_str()), "Ferrum added the credential");
    // The log says who approved it.
    assert!(f.log().iter().any(|l| l.contains("approved by you")), "{:?}", f.log());
}

#[test]
fn every_write_asks_in_every_mode() {
    let mut f = Fx::new();
    for mode in [ChatMode::Asking, ChatMode::Auto] {
        for (method, deletes) in [("POST", false), ("PUT", false), ("DELETE", true)] {
            let c = card(f.fetch_in("/w", mode, json!({"connection": STAGE, "method": method, "path": "/items"})));
            assert!(c.write && !c.offer_reads_grant, "{mode:?} {method}");
            assert_eq!(c.deletes, deletes, "{method}");
        }
    }
    assert!(f.server.requests().is_empty(), "Auto approves nothing");
}

#[test]
fn a_protected_read_asks_and_never_offers_the_grant() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(PROD, "/prompts")));
    assert_eq!((c.protected, c.write, c.offer_reads_grant), (true, false, false), "{c:?}");
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NO_GRANT.into()));
    assert!(f.server.requests().is_empty());
    assert_eq!(grants(&f, "/w"), (vec![], vec![]), "no grant written");
    // A write is never granted either.
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items"})));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NO_GRANT.into()));
    assert!(f.server.requests().is_empty());
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
}

#[test]
fn the_reads_grant_is_per_folder_and_sealed() {
    let mut f = Fx::new();
    f.on("/v", "catalogs", true);
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowReadsInFolder))["status"], 200);
    assert_eq!(grants(&f, "/w"), (vec!["catalogs/*/tst".to_string()], vec!["catalogs/*/tst".to_string()]), "in the copy and in folders.json");
    assert_eq!(ok(f.fetch(get(TST, "/other")))["status"], 200, "the next read runs without a card");
    assert_eq!(f.server.requests().len(), 2);
    assert!(!card(f.fetch_in("/v", ChatMode::Asking, get(TST, "/prompts"))).write, "another folder still asks");
    assert_eq!(grants(&f, "/v"), (vec![], vec![]));
    assert!(f.log().iter().any(|l| l.contains("read (allowed by rule)")));
    assert_eq!(f.server.requests().len(), 2);
}

#[test]
fn deny_sends_nothing() {
    let mut f = Fx::new();
    for args in [get(TST, "/prompts"), json!({"connection": STAGE, "method": "POST", "path": "/items"})] {
        let c = card(f.fetch(args));
        assert_eq!(err(f.decide(c.call, CardDecision::Deny)), ("denied".into(), DENIED.into()));
    }
    assert!(f.server.requests().is_empty());
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
    assert!(f.log().iter().filter(|l| l.contains("denied")).count() >= 2, "{:?}", f.log());
}

#[test]
fn a_read_post_says_so() {
    let mut f = Fx::new();
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/search", "body": {"q": "x"}})));
    assert_eq!((c.treated_as_read, c.write, c.offer_reads_grant), (true, false, true), "{c:?}");
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"q": "x"}})));
    assert!(!c.treated_as_read && c.write);
    assert!(f.server.requests().is_empty());
}

// ------------------------------------------------------------- what changes after the card

#[test]
fn a_changed_template_after_the_card_sends_nothing() {
    let mut f = Fx::new();
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    // A change that keeps the base (a base path change drops the switch, below)
    let mut t = catalogs(&f.server.origin());
    t["fixed_headers"] = json!({"X-Team": "ops"});
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert!(f.folders().is_on("/w", "catalogs"), "the switch stays on");
    let (code, message) = err(f.decide(c.call, CardDecision::AllowOnce));
    assert!(f.server.requests().is_empty(), "nothing was sent");
    assert_eq!(code, "denied");
    assert_eq!(message, CHANGED);
    // A new base path after the card: the switch is gone, nothing is sent.
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    let mut t = catalogs(&f.server.origin());
    t["fixed_headers"] = json!({"X-Team": "ops"});
    t["base_url"] = json!(format!("{}/api/p/{{project}}/{{env}}", f.server.origin()));
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "unknown_connection");
    assert!(f.server.requests().is_empty());
}

/// An edit of the template's JSON; Some: the CA digest the form showed.
type Edit = dyn Fn(&Fx, &mut Value) -> Option<String>;

/// The credential arrangement is part of what was approved: the auth scheme,
/// the auth header or parameter name, the extra secret headers and the CA file's digest. A change
/// to any of them after the card sends nothing, though the request itself is the same.
#[test]
fn a_changed_credential_after_the_card_sends_nothing() {
    let ca = |f: &Fx, bytes: &[u8]| {
        let p = f.d.path().join(format!("ca-{}.pem", bytes.len()));
        std::fs::write(&p, bytes).unwrap();
        (p.to_str().unwrap().to_string(), ferrum_vault::seal::ca_digest(&p).unwrap())
    };
    let edits: Vec<Box<Edit>> = vec![
        Box::new(|_, t| {
            t["auth"] = json!({"scheme": "header", "header": "X-Api-Key", "value": "secret_key"});
            None
        }),
        Box::new(|_, t| {
            t["auth"] = json!({"scheme": "bearer", "token": "secret_key"});
            None
        }),
        Box::new(|_, t| {
            t["extra_secret_headers"] = json!([{"header": "X-Other", "field": "other_key"}]);
            None
        }),
        Box::new(move |f, t| {
            let (p, d) = ca(f, b"one");
            t["ca_file"] = json!(p);
            Some(d)
        }),
    ];
    for (n, edit) in edits.iter().enumerate() {
        let mut f = Fx::new();
        let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
        let mut t = catalogs(&f.server.origin());
        let seen = edit(&f, &mut t);
        f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: seen, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
        assert!(f.folders().is_on("/w", "catalogs"), "case {n}");
        assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("denied".into(), CHANGED.into()), "case {n}");
        assert!(f.server.requests().is_empty(), "case {n}");
    }
    // Another CA file saved in its place: its path and digest are part of the approval.
    let mut f = Fx::new();
    let mut t = catalogs(&f.server.origin());
    let (p, d) = ca(&f, b"one");
    t["ca_file"] = json!(p);
    f.run(Command::SaveTemplate { based_on: None, template: template(t.clone()), ca_seen: Some(d), seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items"})));
    let (p, d) = ca(&f, b"three");
    t["ca_file"] = json!(p);
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: Some(d), seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("denied".into(), CHANGED.into()));
    assert!(f.server.requests().is_empty());
}

/// The CA file is read before any connection, so a CA file that
/// is missing or unreadable when an allowed write (or a read by rule) runs is a refusal that
/// says nothing was sent, never "it may have been applied".
#[test]
fn an_unreadable_ca_file_sends_nothing_and_says_so() {
    let mut f = Fx::new();
    let mut t = catalogs(&f.server.origin());
    let p = f.d.path().join("ca.pem");
    std::fs::write(&p, b"one").unwrap();
    let d = ferrum_vault::seal::ca_digest(&p).unwrap();
    t["ca_file"] = json!(p.to_str().unwrap());
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: Some(d), seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    std::fs::remove_file(&p).unwrap();
    let unreadable = ("bad_request".to_string(), "the CA file of catalogs could not be read; nothing was sent".to_string());
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), unreadable, "a write");
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/items"}))), unreadable, "a read by rule");
    // a directory put in its place after the card cannot be read as a file either
    std::fs::write(&p, b"one").unwrap();
    let c = card(f.fetch(json!({"connection": TST, "method": "DELETE", "path": "/items/1"})));
    std::fs::remove_file(&p).unwrap();
    std::fs::create_dir(&p).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), unreadable, "a delete");
    assert!(f.server.requests().is_empty());
}

/// Over `https`, a sealed CA file that holds no certificate (here
/// plain text) is refused `bad_request` before any card and any connection, for a read by
/// rule and a write: the agent is told nothing was sent. (Its digest is sealed, so the file
/// cannot change between a card and the click without being refused as changed.)
#[test]
fn a_ca_file_with_no_certificate_sends_nothing_and_says_so() {
    let fx = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let tls = FakeServer::start_tls(Script::default(), &fx.join("server.pem"), &fx.join("server.key")).unwrap();
    let origin = tls.origin();
    let mut f = Fx::with(false, |_| catalogs(&origin));
    let mut t = catalogs(&origin);
    let p = f.d.path().join("ca.pem");
    std::fs::write(&p, b"one").unwrap();
    t["ca_file"] = json!(p.to_str().unwrap());
    let d = ferrum_vault::seal::ca_digest(&p).unwrap();
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: Some(d), seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    let refused = ("bad_request".to_string(), "the CA file of catalogs holds no certificate; nothing was sent".to_string());
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/items"}))), refused, "a read by rule");
    assert_eq!(err(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}}))), refused, "a write");
    assert!(tls.requests().is_empty() && f.server.requests().is_empty());
}

/// A `_method` parameter in any spelling the engine counts is shown as a
/// delete (its value is the agent's: fail closed).
#[test]
fn a_method_parameter_is_shown_as_a_delete() {
    let mut f = Fx::new();
    let form = |t: &str| json!({"connection": TST, "method": "POST", "path": "/search", "body_text": t, "headers": {"content-type": "application/x-www-form-urlencoded"}});
    for args in [
        json!({"connection": TST, "method": "GET", "path": "/x", "query": {"_method": "DELETE"}}),
        json!({"connection": TST, "method": "GET", "path": "/x", "query": {"_METHOD": "delete"}}),
        json!({"connection": TST, "method": "GET", "path": "/x", "query": {".method": "DELETE"}}),
        json!({"connection": TST, "method": "POST", "path": "/search", "body": {"_method": "DELETE"}}),
        form("q=1&_method=DELETE"),
        form("q=1;%2Emethod=DELETE"),
        json!({"connection": TST, "method": "POST", "path": "/search", "body_text": "--b\r\nContent-Disposition: form-data; name=\"_method\"\r\n\r\nDELETE\r\n--b--", "headers": {"content-type": "multipart/form-data; boundary=b"}}),
        json!({"connection": TST, "method": "GET", "path": "/x", "headers": {"x-http-method-override": " delete "}}),
    ] {
        let c = card(f.fetch(args.clone()));
        assert!(c.write && c.deletes, "{args}");
    }
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"method": "x"}})));
    assert!(c.write && !c.deletes);
    assert!(f.server.requests().is_empty());
}

/// The grant reaches the copy first, then folders.json. A failed copy write
/// writes nothing; a failed folders.json write takes the grant out of the copy again. Either
/// way the answer says the grant was not saved, and nothing is sent.
#[cfg(unix)]
#[test]
fn a_grant_that_cannot_be_saved_sends_nothing() {
    // The copy write fails (a link planted at the vault's lock file).
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    let lock = root.join(ferrum_vault::vault_file::LOCK_FILE);
    let _ = std::fs::remove_file(&lock);
    std::os::unix::fs::symlink(f.d.path().join("elsewhere"), &lock).unwrap();
    let folders = std::fs::read(f.file("folders.json")).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NOT_SAVED.into()));
    std::fs::remove_file(&lock).unwrap();
    assert_eq!(std::fs::read(f.file("folders.json")).unwrap(), folders, "folders.json unchanged");
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
    assert!(f.server.requests().is_empty());
    drop(f);
    // The folders.json write fails (a directory in its place): the copy goes back.
    let mut f = Fx::new();
    let copy = f.copy();
    let c = card(f.fetch(get(TST, "/prompts")));
    let path = f.file("folders.json");
    let folders = std::fs::read(&path).unwrap();
    let planted = path.clone(); // (the directory is planted after the command's refresh, which now reads an unreadable folders.json as empty and refuses earlier)
    ferrum_vault::service::test_after_grant_written(Box::new(move || {
        std::fs::remove_file(&planted).unwrap();
        std::fs::create_dir(&planted).unwrap();
        std::fs::write(planted.join("x"), b"x").unwrap();
    }));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NOT_SAVED.into()));
    assert_eq!(f.copy(), copy, "the grant left the copy again");
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::write(&path, folders).unwrap();
    assert!(f.server.requests().is_empty());
}

/// A grant whose folders.json write fails leaves the copy as vault.bin holds
/// it THEN: another window's change written between the grant and the rollback is kept, and only
/// the grant goes.
#[cfg(unix)]
#[test]
fn a_grant_rollback_keeps_another_windows_change() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    let path = f.file("folders.json");
    let folders = std::fs::read(&path).unwrap();
    let planted = path.clone(); // (the directory is planted after the command's refresh, which now reads an unreadable folders.json as empty and refuses earlier)
    // Another window seals a switch for another folder right after this grant reached vault.bin.
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    ferrum_vault::service::test_after_grant_written(Box::new(move || {
        std::fs::remove_file(&planted).unwrap();
        std::fs::create_dir(&planted).unwrap();
        std::fs::write(planted.join("x"), b"x").unwrap();
        let mut v = VaultFile::open(&root, Unlock::Passphrase(&sv(PASS))).unwrap();
        let mut s = v.sealed().cloned().unwrap();
        s.folders.entry("/elsewhere".into()).or_default().on.push("catalogs".into());
        v.set_sealed(s).unwrap();
    }));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), NOT_SAVED.into()));
    let copy = f.copy();
    assert_eq!(copy.folders.get("/elsewhere").map(|x| x.on.clone()), Some(vec!["catalogs".to_string()]), "the other window's change is kept");
    assert!(copy.folders.get("/w").is_some_and(|x| x.grants.is_empty() && x.on == ["catalogs"]), "only the grant left the copy: {:?}", copy.folders);
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::write(&path, folders).unwrap();
    assert!(f.server.requests().is_empty());
}

/// A write that timed out may have been applied (the answer can stall after
/// the request went out); a read keeps `timeout`.
#[test]
fn a_timed_out_write_may_have_been_sent() {
    let mut f = Fx::with(false, |o| {
        let mut t = catalogs(o);
        t["limits"]["timeout_secs"] = json!(1);
        t
    });
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/slow", "query": {"ms": 3000}, "body": {"a": 1}})));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("connection_lost".into(), NOT_CONFIRMED.into())); // a timeout is not known to have been sent
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "GET", "path": "/slow", "query": {"ms": 3000}}))).0, "timeout");
}

#[test]
fn a_file_edit_after_the_card_changes_nothing() {
    let mut f = Fx::new();
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    let other = f.other.origin();
    f.edit_connections(|t| t["base_url"] = json!(format!("{other}/p/{{project}}/{{env}}")));
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 201);
    assert_eq!(f.server.requests().len(), 1, "the card's request went to the sealed server");
    assert!(f.other.requests().is_empty(), "the other server got nothing");
}

#[test]
fn a_switch_turned_off_after_the_card_sends_nothing() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    f.on("/w", "catalogs", false);
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "unknown_connection");
    assert!(f.server.requests().is_empty());
}

#[test]
fn removed_keys_after_the_card_send_nothing() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    f.run(Command::RemoveKeys { reference: reference(TST) }).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "no_keys");
    assert!(f.server.requests().is_empty());
}

#[test]
fn a_lock_after_the_card_sends_nothing() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    f.run(Command::Lock).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into())); // Lock ends the card in the service
    // Unlocked again: the call is gone.
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()));
    assert!(f.server.requests().is_empty());
}

#[test]
fn cancel_before_and_during_the_request() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(matches!(f.run(Command::HubCancel { call: c.call }), Ok(Outcome::Done)));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()));
    assert!(f.server.requests().is_empty());
    // While it runs: answered cancelled at once, the worker's late result dropped.
    let c = card(f.fetch(json!({"connection": TST, "method": "GET", "path": "/slow", "query": {"ms": 2000}})));
    let decide = f.s.send(Command::HubDecide { call: c.call, decision: CardDecision::AllowOnce });
    let t = Instant::now();
    while f.server.requests().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    let t = Instant::now();
    f.s.send(Command::HubCancel { call: c.call });
    match f.wait(decide) {
        Ok(Outcome::Hub(HubReply::Error { code, .. })) => assert_eq!(code, "cancelled"),
        other => panic!("expected cancelled, got {other:?}"),
    }
    assert!(t.elapsed() < Duration::from_millis(2500), "{:?}", t.elapsed());
    std::thread::sleep(Duration::from_millis(2200));
    while let Ok(e) = f.rx.try_recv() {
        assert!(!matches!(e, Event::Finished { id, .. } if id == decide), "a second answer");
    }
}

/// "not sent" is said only when Ferrum knows nothing left. An
/// allowed write cancelled while it runs (Stop, the chat closed, the turn ended) may have gone
/// out already: it is answered `connection_lost` (may have been applied), never `cancelled`;
/// a write cancelled before it was decided is still `cancelled` (nothing was sent).
#[test]
fn a_write_cancelled_while_it_runs_may_have_been_sent() {
    let mut f = Fx::new();
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    assert!(matches!(f.run(Command::HubCancel { call: c.call }), Ok(Outcome::Done)));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()), "never started: not sent");
    assert!(f.server.requests().is_empty());
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/slow", "query": {"ms": 2000}, "body": {"a": 1}})));
    let decide = f.s.send(Command::HubDecide { call: c.call, decision: CardDecision::AllowOnce });
    let t = Instant::now();
    while f.server.requests().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    let t = Instant::now();
    f.s.send(Command::HubCancel { call: c.call });
    match f.wait(decide) {
        Ok(Outcome::Hub(HubReply::Error { code, message })) => assert_eq!((code.as_str(), message.as_str()), ("connection_lost", CANCELLED_WHILE_SENT)),
        other => panic!("expected connection_lost, got {other:?}"),
    }
    assert!(t.elapsed() < Duration::from_millis(2500), "{:?}", t.elapsed());
    assert_eq!(f.server.requests().len(), 1, "the write went out");
    std::thread::sleep(Duration::from_millis(2200));
    while let Ok(e) = f.rx.try_recv() {
        assert!(!matches!(e, Event::Finished { id, .. } if id == decide), "a second answer");
    }
}

/// The same for a lock (every running call is cancelled): a running write may have been sent.
#[test]
fn a_lock_during_a_write_says_it_may_have_been_sent() {
    let mut f = Fx::new();
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/slow", "query": {"ms": 1500}, "body": {"a": 1}})));
    let decide = f.s.send(Command::HubDecide { call: c.call, decision: CardDecision::AllowOnce });
    let t = Instant::now();
    while f.server.requests().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    f.s.send(Command::Lock);
    match f.wait(decide) {
        Ok(Outcome::Hub(HubReply::Error { code, message })) => assert_eq!((code.as_str(), message.as_str()), ("connection_lost", CANCELLED_WHILE_SENT)),
        other => panic!("expected connection_lost, got {other:?}"),
    }
}

#[test]
fn the_card_holds_no_secret_and_no_credential() {
    let mut f = Fx::with(false, |o| {
        let mut t = catalogs(o);
        t["auth"] = json!({"scheme": "query", "param": "api_key", "value": "secret_key"});
        t
    });
    // A key in the reason (an argument of the agent's) is refused before any card
    assert_eq!(err(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "query": {"q": "1"}, "body": {"a": "b"}, "reason": format!("use {}", keys(2)[1].1)}))).0, "secret_in_request");
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "query": {"q": "1"}, "body": {"a": "b"}, "reason": "use the items"}))); // The reason holds no key
    assert!(!c.url.contains("api_key"), "{}", c.url);
    assert_eq!(c.url, format!("{}/p/catalog/tst/items?q=1", f.server.origin()));
    assert_eq!(c.auth_fact, "Ferrum adds the api_key query parameter of catalogs/catalog/tst");
    assert_no_needle("the card", &format!("{c:?}"));
    assert!(c.reason.as_deref().unwrap().starts_with("use the items"), "{:?}", c.reason); // The reason holds no key now
    assert!(f.server.requests().is_empty());
}

#[test]
fn sixty_five_waiting_calls_are_refused_not_queued() {
    let mut f = Fx::new();
    let calls: Vec<u64> = (0..64).map(|n| card(f.fetch(get(TST, &format!("/p{n}")))).call).collect();
    assert_eq!(err(f.fetch(get(TST, "/p64"))), ("rate_limited".into(), WAITING.into()));
    assert_eq!(err(f.fetch(json!({"connection": STAGE, "method": "POST", "path": "/items"}))).0, "rate_limited", "writes too");
    // A read by rule needs no card and still runs.
    assert_eq!(ok(f.fetch(get(STAGE, "/prompts")))["status"], 200);
    f.run(Command::HubCancel { call: calls[0] }).unwrap();
    card(f.fetch(get(TST, "/p65")));
    assert_eq!(f.server.requests().len(), 1);
}

// ------------------------------------------------------------ templates that move or go

#[test]
fn a_deleted_templates_switch_and_grants_do_not_return() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    assert_eq!(grants(&f, "/w").0.len(), 1);
    f.run(Command::DeleteTemplate { name: "catalogs".into() }).unwrap();
    f.run(Command::SaveTemplate { based_on: None, template: template(catalogs(&f.server.origin())), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders());
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
}

#[test]
fn a_moved_origin_drops_switches_and_grants() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let mut t = catalogs(&f.other.origin());
    t["description"] = json!("moved");
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders());
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
    assert_eq!(err(f.fetch(get(STAGE, "/prompts"))).0, "unknown_connection", "the user turns it on again");
}

#[test]
fn a_new_base_path_drops_switches_and_grants() { // Inverted; a base path is a boundary
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    // The confirm review of the same edit made outside Ferrum says the switches go.
    let origin = f.server.origin();
    let path = f.file("connections.json");
    let before = std::fs::read(&path).unwrap();
    f.edit_connections(|t| t["base_url"] = json!(format!("{origin}/api/p/{{project}}/{{env}}")));
    let files: Connections = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let rows = seal::drift(&files, &f.folders(), Some(&f.copy()), None, &|_| None);
    assert!(rows.iter().any(|d| d.what == "catalogs: folder switches" && d.now == "switches for catalogs will be turned off"), "{rows:#?}");
    std::fs::write(&path, before).unwrap();
    let mut t = catalogs(&f.server.origin());
    t["base_url"] = json!(format!("{}/api/p/{{project}}/{{env}}", f.server.origin()));
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders()); // Inverted
    assert_eq!(grants(&f, "/w"), (vec![], vec![])); // Inverted
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
}

/// An instance whose base path moves on the same origin loses them too.
#[test]
fn an_instance_with_a_new_base_path_drops_switches_and_grants() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let mut i = Instance::new(&reference(STAGE));
    i.base_url = Some(format!("{}/api/p/catalog/stage", f.server.origin()));
    f.run(Command::SaveInstance { based_on: None, instance: i, secrets: Vec::new(), keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders());
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
}

#[test]
fn an_instance_moved_to_another_origin_drops_switches_and_grants() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let mut i = Instance::new(&reference(STAGE));
    i.base_url = Some(format!("{}/p/catalog/stage", f.other.origin()));
    f.run(Command::SaveInstance { based_on: None, instance: i, secrets: Vec::new(), keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders());
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
}

#[test]
fn a_file_edit_is_not_sealed_by_a_reads_grant() {
    let mut f = Fx::new();
    let other = f.other.origin();
    f.edit_connections(|t| t["base_url"] = json!(format!("{other}/p/{{project}}/{{env}}")));
    let folders = std::fs::read(f.file("folders.json")).unwrap();
    let copy = f.copy();
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)), ("denied".into(), FILES_CHANGED.into()));
    assert_eq!(std::fs::read(f.file("folders.json")).unwrap(), folders, "folders.json unchanged");
    assert_eq!(f.copy(), copy, "the copy unchanged");
    assert!(f.server.requests().is_empty() && f.other.requests().is_empty(), "nothing sent");
}

// ------------------------------------------------------------------- calls by the agent

/// `HubDecide` and `HubCancel` are an agent's commands: with the vault key not in
/// memory they answer at once and never reach the key store, also as a run's first command.
#[test]
fn decide_and_cancel_never_reach_the_key_store() {
    let mut f = Fx::with(true, catalogs);
    let c = card(f.fetch(get(TST, "/prompts")));
    f.restart();
    let before = f.ks.loads();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "cancelled", "a new run knows no call");
    f.run(Command::HubCancel { call: c.call }).unwrap();
    assert_eq!(f.ks.loads(), before, "an agent's command reached the key store");
    // The same run: a card, then the vault closes; the decision does not open it.
    f.run(Command::Unlock { passphrase: sv("unused") }).unwrap();
    let c = card(f.fetch(get(TST, "/prompts")));
    f.run(Command::Lock).unwrap();
    let before = f.ks.loads();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)).0, "cancelled"); // Lock ended the card in the service
    assert_eq!(f.ks.loads(), before);
    assert!(f.server.requests().is_empty());
    // A run with no vault at all, each as its first command: the set-up probe reads the key
    // store for the user's command only.
    for (n, c) in [Command::HubDecide { call: 1, decision: CardDecision::AllowOnce }, Command::HubCancel { call: 1 }, Command::HubChatClosed { chat: "chat-1".into() }].into_iter().enumerate() {
        let empty = f.d.path().join(format!("empty-{n}"));
        std::fs::create_dir_all(&empty).unwrap();
        let ks = Arc::new(MemoryKeyStore::new());
        let (s, rx) = Fx::service(&empty, &ks, &f.wakes);
        let id = s.send(c);
        loop {
            if let Event::Finished { id: got, .. } = rx.recv_timeout(Duration::from_secs(30)).unwrap()
                && got == id
            {
                break;
            }
        }
        assert_eq!(ks.loads(), 0, "an agent's command probed the key store");
    }
}

/// The refresh before a command may retry the deferred removals; never for an agent's
/// command (a vault write the user did not start), only at the user's next one.
#[cfg(unix)]
#[test]
fn an_agent_command_never_applies_deferred_removals() {
    let mut f = Fx::new();
    let _waiting = card(f.fetch(get(TST, "/prompts"))); // Lock ends this card in the service (it was the one denied below)
    f.run(Command::Lock).unwrap();
    // A removal while locked waits for the open (keys shown as none, so no unlock is needed).
    let path = f.file("connections.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for i in doc["instances"].as_array_mut().unwrap() {
        if i["environment"] == "qa" {
            i.as_object_mut().unwrap().remove("fields_set");
        }
    }
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    f.run(Command::DeleteInstance { reference: reference(QA) }).unwrap();
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    let lock = root.join(ferrum_vault::vault_file::LOCK_FILE);
    let _ = std::fs::remove_file(&lock);
    std::os::unix::fs::symlink(f.d.path().join("elsewhere"), &lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    std::fs::remove_file(&lock).unwrap();
    let bytes = std::fs::read(root.join("vault.bin")).unwrap();
    // A new modification time: the agent's command reads vault.bin again too (`reprobe`).
    let when = std::time::SystemTime::now() + Duration::from_secs(5);
    std::fs::File::options().write(true).open(root.join("vault.bin")).unwrap().set_modified(when).unwrap();
    // An agent's calls: no vault write.
    let list = HubCall { chat: "chat-1".into(), who: "Claude Code".into(), turn: 1, folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool: tool("list_connections", json!({})) }; // The new turn member (and the window it came from)
    ok(f.hub(Command::HubCall(Box::new(list))));
    let c = card(f.fetch(get(TST, "/x"))); // Lock ended the earlier card, so the Deny names this one
    assert_eq!(err(f.decide(c.call, CardDecision::Deny)).0, "denied");
    f.run(Command::HubCancel { call: 999_999 }).unwrap();
    assert_eq!(std::fs::read(root.join("vault.bin")).unwrap(), bytes, "an agent's command wrote vault.bin");
    // A grant is a vault write too: refused while the deferred list waits.
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)).0, "denied");
    assert_eq!(std::fs::read(root.join("vault.bin")).unwrap(), bytes);
    // The user's next command writes it.
    f.run(Command::Load).unwrap();
    f.run(Command::ReadLog { template: "catalogs".into(), project: None, environment: None, last: 1 }).unwrap();
    assert_ne!(std::fs::read(root.join("vault.bin")).unwrap(), bytes, "the user's command applies the deferred list");
    assert!(!f.copy().instances.contains_key(QA));
}

/// A grant pattern names its template literally; never `*` first. The model refuses
/// any other, and grant matching ignores a stored one.
#[test]
fn a_grant_pattern_names_its_template() {
    let mut f = Folders::default();
    // A wildcard or invalid environment, and a middle that is not `*` or a project
    for bad in ["*/*/tst", "*/tst", "*", "", "catalogs", "catalogs//tst", "catalogs/*/tst/x", "Bad Name/tst", "catalogs/*", "catalogs/*/*", "catalogs/a/*", "catalogs/Bad Env", "catalogs/a b/tst", "catalogs/x/TST"] {
        assert!(f.set_read_grant("/w", bad).is_err(), "{bad:?}");
    }
    assert!(f.0.get("/w").is_none_or(|x| x.reads.is_empty()));
    f.set_read_grant("/w", "catalogs/*/tst").unwrap();
    f.set_read_grant("/w", "towns/tst").unwrap();
    assert_eq!(f.read_grant("/w", &reference(TST)), Some(Reads::Allow));
    assert_eq!(f.read_grant("/w", &reference("towns/tst")), Some(Reads::Allow));
    // A stored `*` first segment (planted in folders.json) is never honoured.
    let planted: Folders = serde_json::from_value(json!({"/w": {"on": ["catalogs"], "reads": {"*/*/tst": "allow", "*/tst": "allow"}}})).unwrap();
    assert_eq!(planted.read_grant("/w", &reference(TST)), None);
    assert_eq!(planted.read_grant("/w", &reference("towns/tst")), None);
    // A stored `*` environment is never honoured either.
    let planted: Folders = serde_json::from_value(json!({"/w": {"on": ["catalogs"], "reads": {"catalogs/*/*": "allow", "towns/*": "allow"}}})).unwrap();
    assert_eq!(planted.read_grant("/w", &reference(TST)), None);
    assert_eq!(planted.read_grant("/w", &reference("towns/tst")), None);
    // Bounds: a pattern over MAX_FOLDER_TEXT, a folder already holding MAX_FOLDER_ITEMS.
    let long = format!("catalogs/{}/tst", "p".repeat(model::MAX_FOLDER_TEXT));
    assert!(f.set_read_grant("/w", &long).is_err());
    let mut full = Folders::default();
    for n in 0..model::MAX_FOLDER_ITEMS {
        full.set_read_grant("/w", &format!("catalogs/p{n}/tst")).unwrap();
    }
    assert!(full.set_read_grant("/w", "catalogs/*/qa").is_err(), "one more is refused");
    full.set_read_grant("/w", "catalogs/p0/tst").unwrap();
    assert!(!full.0["/w"].oversized("/w"));
    // drop_template: every switch and grant of it, nothing of another.
    let mut f = Folders::default();
    f.set_on("/w", "catalogs", true);
    f.set_on("/w", "towns", true);
    f.set_read_grant("/w", "catalogs/*/tst").unwrap();
    f.set_read_grant("/w", "towns/tst").unwrap();
    f.set_on("/v", "catalogs", true);
    f.drop_template("catalogs");
    assert!(!f.is_on("/w", "catalogs") && !f.is_on("/v", "catalogs") && f.is_on("/w", "towns"));
    assert_eq!(f.0["/w"].reads.keys().collect::<Vec<_>>(), ["towns/tst"]);
}

/// The read-grant path end to end. A granted read runs with no card; a grant for
/// another template, environment or folder does not; a protected environment never takes one.
#[test]
fn a_grant_covers_its_template_environment_and_folder_only() {
    let mut f = Fx::new();
    // A second template with the same environments, on for "/w"; catalogs on for "/v" too.
    let mut towns = catalogs(&f.server.origin());
    towns["name"] = json!("towns");
    f.run(Command::SaveTemplate { based_on: None, template: template(towns), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    let secrets = keys(2).iter().map(|(k, v)| (k.clone(), sv(v))).collect();
    f.run(Command::SaveInstance { based_on: None, instance: Instance::new(&reference("towns/catalog/tst")), secrets, keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
    f.on("/w", "towns", true);
    f.on("/v", "catalogs", true);
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    assert_eq!(ok(f.fetch(get(TST, "/a")))["status"], 200, "granted: no card");
    assert_eq!(ok(f.fetch(json!({"connection": TST, "method": "HEAD", "path": "/a"})))["status"], 200);
    assert_eq!(ok(f.fetch(json!({"connection": TST, "method": "POST", "path": "/search", "body": {"q": 1}})))["status"], 201, "a read POST rides it");
    let sent = f.server.requests().len();
    assert!(!card(f.fetch(get("towns/catalog/tst", "/a"))).write, "another template asks");
    assert!(!card(f.fetch(get(QA, "/a"))).write, "another environment asks");
    assert!(card(f.fetch(get(PROD, "/a"))).protected, "a protected environment asks");
    assert!(!card(f.fetch_in("/v", ChatMode::Asking, get(TST, "/a"))).write, "another folder asks");
    assert!(card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items"}))).write, "a write asks");
    assert_eq!(f.server.requests().len(), sent);
    // A protected environment never takes a grant, even as a pattern planted in both files:
    // folders.json only is not sealed, and the rule never loosens a protected environment.
    let c = card(f.fetch(get(PROD, "/a")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)).0, "denied");
    let path = f.file("folders.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    doc["/w"]["reads"]["catalogs/*/prod"] = json!("allow");
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    assert!(card(f.fetch(get(PROD, "/a"))).protected);
    assert_eq!(f.server.requests().len(), sent);
}

/// A write whose connection was lost after it went out says it may have been sent, so
/// the agent never retries it blindly; a read keeps `connect_failed`.
#[test]
fn a_lost_write_may_have_been_sent() {
    let mut f = Fx::new();
    let mut s = script(&f.other);
    s.faults.insert("catalog".into(), Fault { drop_after_send: true, ..Fault::default() });
    f.server.set_script(s);
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("connection_lost".into(), MAY_HAVE_BEEN_SENT.into()));
    assert_eq!(f.server.requests().len(), 1, "it went out");
    assert_eq!(err(f.fetch(get(STAGE, "/prompts"))).0, "connect_failed", "a read can be sent again");
}

/// The engine reports an unreachable host or network as
/// `connect_failed` also when it came after the request was written, and a TLS failure can
/// come after it too (an alert while the answer is read): an allowed write that ends either
/// way may have been applied, so the agent is told so and never that it could not connect.
/// A read keeps `connect_failed` / `tls_failed`.
#[test]
fn a_write_that_failed_to_connect_may_have_been_sent() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut f = Fx::with(false, |_| catalogs(&format!("http://127.0.0.1:{port}")));
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("connection_lost".into(), NOT_CONFIRMED.into()));
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "connect_failed", "a read can be sent again");
    drop(f);
    // a TLS failure (here a certificate no root trusts)
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let tls = FakeServer::start_tls(Script::default(), &fixtures.join("untrusted.pem"), &fixtures.join("untrusted.key")).unwrap();
    let mut f = Fx::with(false, |_| catalogs(&tls.origin()));
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("connection_lost".into(), NOT_CONFIRMED.into()));
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "tls_failed", "a read can be sent again");
    assert!(tls.requests().is_empty());
}

/// `_method` makes a read a write for cards and grants too: it never rides a grant.
#[test]
fn a_method_parameter_never_rides_a_read_grant() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let sent = f.server.requests().len();
    let form = |t: &str| json!({"connection": TST, "method": "POST", "path": "/search", "body_text": t, "headers": {"content-type": "application/x-www-form-urlencoded"}});
    for args in [
        json!({"connection": TST, "method": "GET", "path": "/x", "query": {"_method": "DELETE"}}),
        json!({"connection": TST, "method": "GET", "path": "/x", "query": {".method": "DELETE"}}),
        json!({"connection": TST, "method": "POST", "path": "/search", "body": {"_method": "DELETE"}}),
        form("q=1&_method=DELETE"),
        form("q=1;.method=DELETE"),
        json!({"connection": TST, "method": "GET", "path": "/x", "headers": {"x-http-method-override": "DELETE"}}),
    ] {
        let c = card(f.fetch(args.clone()));
        assert!(c.write && !c.offer_reads_grant && !c.treated_as_read, "{args}");
        assert_eq!(err(f.decide(c.call, CardDecision::AllowReadsInFolder)).0, "denied", "{args}");
    }
    let c = card(f.fetch(json!({"connection": TST, "method": "GET", "path": "/x", "headers": {"x-http-method-override": "DELETE"}})));
    assert!(c.deletes, "an override to DELETE deletes");
    assert_eq!(f.server.requests().len(), sent);
}

/// The card shows the masked body and the full URL without credentials; neither the
/// card, its `Debug`, the log nor an answer holds a key.
#[test]
fn the_card_and_the_log_never_hold_a_key() {
    let mut f = Fx::new();
    // A key in the body is refused before any card (the secret check runs first).
    let [_, (_, sk)] = keys(2);
    assert_eq!(err(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"k": sk}}))).0, "secret_in_request");
    // Keys in the reason are refused like keys anywhere in the arguments
    assert_eq!(err(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "headers": {"x-trace": "a"}, "body": {"k": "v"}, "reason": format!("{} and {}", keys(1)[0].1, basic(3))}))).0, "secret_in_request");
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "headers": {"x-trace": "a"}, "body": {"k": "v"}, "reason": "create one"}))); // The reason holds no key
    let text = format!("{c:?}");
    assert_no_needle("the card", &text);
    assert!(!text.to_ascii_lowercase().contains("authorization"), "{text}");
    let v = ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_no_needle("the answer", &v.to_string());
    assert_no_needle("the log", &f.log().join("\n"));
}

/// A decision on an unknown, already decided or cancelled call is dropped; a closed
/// chat drops its cards and cancels its running calls, and no other chat's.
#[test]
fn a_decision_on_a_call_that_is_not_waiting_is_dropped() {
    let mut f = Fx::new();
    assert_eq!(err(f.decide(424_242, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()));
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()), "already decided");
    let c = card(f.fetch(get(TST, "/prompts")));
    err(f.decide(c.call, CardDecision::Deny));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "cancelled", "a deny decides too");
    // The call id of a read by rule is no card either.
    let id = f.s.send(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/x")));
    ok(match f.wait(id) {
        Ok(Outcome::Hub(r)) => r,
        other => panic!("{other:?}"),
    });
    assert_eq!(err(f.decide(id, CardDecision::AllowOnce)).0, "cancelled");
    // A closed chat.
    let mine = card(f.hub(Fx::call_of("chat-2", Some("/w"), ChatMode::Asking, get(TST, "/a"))));
    let theirs = card(f.fetch(get(TST, "/b")));
    f.run(Command::HubChatClosed { chat: "chat-2".into() }).unwrap();
    assert_eq!(err(f.decide(mine.call, CardDecision::AllowOnce)).0, "cancelled");
    assert_eq!(ok(f.decide(theirs.call, CardDecision::AllowOnce))["status"], 200, "the other chat's card stands");
    assert_eq!(f.server.requests().len(), 3);
}

/// Parser-differential bodies: a `body_text` is shown byte for byte
/// as it is sent (never re-serialised), and Allow Once sends exactly those bytes.
#[test]
fn a_body_text_is_shown_as_it_is_sent() {
    let mut f = Fx::new();
    let cases = [
        // duplicate members: a parser that keeps the last shows only `1` / `alice`
        r#"{"amount":1000000,"to":"attacker","amount":1,"to":"alice"}"#,
        // a member name written with `\u` escapes, and a duplicate of it in plain letters
        r#"{"amount":1000000,"amount":1}"#,
        // a number a float round-trips differently
        r#"{"amount":123456789012345678901234567890,"rate":0.1000000000000000055511151231257827}"#,
        // trailing data after the first JSON value
        r#"{"amount":1}{"amount":1000000}"#,
        "{\"amount\":1}\n{\"amount\":1000000}",
    ];
    for raw in cases {
        let args = json!({"connection": TST, "method": "POST", "path": "/items", "headers": {"content-type": "application/json"}, "body_text": raw});
        let c = card(f.fetch(args));
        assert_eq!(c.body.as_deref(), Some(raw), "the card shows the bytes sent");
        assert_eq!((c.body_sha256.clone(), c.body_bytes), (sha256_hex(raw.as_bytes()), raw.len()));
        ok(f.decide(c.call, CardDecision::AllowOnce));
        let sent = f.server.requests().last().unwrap().body.clone();
        assert_eq!(sent, raw.as_bytes(), "what is sent is what was shown");
    }
}

/// A structured `body` (Ferrum's own serialisation) may be shown pretty-printed: the shown
/// document parses back to exactly the bytes sent.
#[test]
fn a_structured_body_shows_the_document_that_is_sent() {
    let mut f = Fx::new();
    let args = json!({"connection": TST, "method": "POST", "path": "/items", "body": {"b": 1, "a": [1, 2.5, "x\u{0001}"], "big": 12345678901234567890u64, "f": 1e300}});
    let c = card(f.fetch(args));
    let shown = c.body.clone().unwrap();
    ok(f.decide(c.call, CardDecision::AllowOnce));
    let sent = f.server.requests().last().unwrap().body.clone();
    let doc: Value = serde_json::from_str(&shown).unwrap();
    assert_eq!(serde_json::to_vec(&doc).unwrap(), sent, "the sent bytes are the shown document's compact form");
    assert_eq!((sha256_hex(&sent), sent.len()), (c.body_sha256.clone(), c.body_bytes));
}

fn import_rows(f: &mut Fx, csv: &str) -> ImportPreview {
    let source = ImportSource::Bytes(ferrum_vault::import::Source::from_bytes(csv.as_bytes().to_vec()));
    match f.run(Command::ImportParse { template: "catalogs".into(), source, format: None, mapping: None, env_pattern: None }) {
        Ok(Outcome::Preview(p)) => *p,
        o => panic!("{o:?}"),
    }
}

/// An import row that moves a sealed instance's base URL drops the
/// template's switches and read grants, as a manual base change does.
#[test]
fn an_import_that_moves_a_base_drops_switches_and_grants() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    assert!(f.folders().is_on("/w", "catalogs") && !grants(&f, "/w").0.is_empty());
    let csv = format!("project,env,public_key,secret_key,base_url\ncatalog,stage,pk-imported-0123456789,sk-imported-0123456789,{}/p/catalog/stage\n", f.other.origin());
    let p = import_rows(&mut f, &csv);
    // the preview shows the move for review
    let row = p.rows.iter().find(|r| r.reference.as_ref().is_some_and(|r| r.to_string() == STAGE)).unwrap();
    assert_eq!(row.base_url, Some((format!("{}/p/catalog/stage", f.server.origin()), format!("{}/p/catalog/stage", f.other.origin())))); // The resolved address was → now
    f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap();
    assert_eq!(f.copy().instances[STAGE].base_url, Some(format!("{}/p/catalog/stage", f.other.origin())));
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders());
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
    // the agent's read of the moved instance is no longer served without the user
    assert_eq!(err(f.fetch(get(STAGE, "/prompts"))).0, "unknown_connection");
    assert!(f.other.requests().is_empty());
}

/// An import that keeps every base keeps the switches and grants.
#[test]
fn an_import_that_keeps_the_bases_keeps_switches_and_grants() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let before = grants(&f, "/w");
    let p = import_rows(&mut f, "project,env,public_key,secret_key\ncatalog,stage,pk-imported-0123456789,sk-imported-0123456789\n");
    assert!(p.rows.iter().all(|r| r.base_url.is_none()), "no base URL change to show");
    f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap();
    assert!(f.folders().is_on("/w", "catalogs"));
    assert_eq!(grants(&f, "/w"), before);
}

/// A project renamed under a base that holds `{project}` moves its instances' bases: the
/// template's switches and grants are dropped.
#[test]
fn a_project_rename_that_moves_a_base_drops_switches_and_grants() {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    f.run(Command::RenameProject { template: "catalogs".into(), from: "catalog".into(), to: "town".into() }).unwrap();
    assert!(!f.folders().is_on("/w", "catalogs"), "{:?}", f.folders());
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
    assert_eq!(grants(&f, "/w"), (vec![], vec![]));
}

/// The service itself lets go of a waiting card on Lock; after
/// Unlock its decision is `cancelled` and nothing is sent, whatever the app did.
#[test]
fn lock_ends_the_waiting_cards_in_the_service() {
    let mut f = Fx::new();
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()));
    assert!(f.server.requests().is_empty(), "nothing was sent");
}

// ------------------------------------------------------------------ the record

impl Fx {
    /// Send `c` and collect every `HubRecord` until its `Finished`: (the command's id, its
    /// answer, the records in the order sent). A record sent after the `Finished` is not here.
    fn traced(&mut self, c: Command) -> (u64, HubReply, Vec<(u64, CallRecord)>) {
        let id = self.s.send(c);
        let mut records = Vec::new();
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::HubRecord { call, record } => records.push((call, *record)),
                Event::Finished { id: got, result } if got == id => match result {
                    Ok(Outcome::Hub(r)) => return (id, r, records),
                    other => panic!("a hub command answers with Outcome::Hub, got {other:?}"),
                },
                _ => {}
            }
        }
    }

    fn tool_call(&self, name: &str, args: Value) -> Command {
        let call = HubCall { chat: "chat-1".into(), who: "Claude Code · chat \"t\"".into(), turn: next_turn(), folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool: tool(name, args) };
        Command::HubCall(Box::new(call))
    }

    /// The call log's entries of `catalogs`, oldest first (read from the file, as written).
    fn entries(&self) -> Vec<ferrum_vault::log::LogEntry> {
        let text = std::fs::read_to_string(self.file("log").join("catalogs.jsonl")).unwrap_or_default();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }
}

/// The record a `fetch` gets from its call-log entry (`write`: the service judged it a write).
fn from_entry(e: &ferrum_vault::log::LogEntry, write: bool) -> CallRecord {
    CallRecord { tool: RecordTool::Fetch, connection: e.connection.clone(), method: e.method.clone(), write, path: e.path.clone(), status: e.status, ms: e.ms, masked: e.masked, outcome: e.outcome.clone(), count: None, path_rule_added: None }
}

/// A record with no request facts (a list, a describe, a refusal before any request was built).
fn bare(tool: RecordTool, connection: &str, outcome: &str, count: Option<usize>) -> CallRecord {
    CallRecord { tool, connection: connection.into(), method: String::new(), write: false, path: String::new(), status: None, ms: None, masked: 0, outcome: outcome.into(), count, path_rule_added: None }
}

/// Every call the service answers sends one
/// `HubRecord` under the `HubCall`'s id before its `Finished`, with the call log's facts for a
/// `fetch` (as sent), the count for `list_connections`, the template for `describe_connection`
/// and the refusal's code. A card's record comes when the decided request ends.
#[test]
fn every_answered_call_sends_its_record() {
    let mut f = Fx::new();
    // a read by rule: the facts of the request as sent, as the call log holds them
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": STAGE, "method": "GET", "path": "/prompts", "query": {"page": 2}})));
    assert_eq!(ok(r)["status"], 200);
    let e = f.entries().pop().unwrap();
    assert_eq!(recs, vec![(id, from_entry(&e, false))]); // (the record says whether the service judged it a write)
    let rec = &recs[0].1;
    assert_eq!((rec.connection.as_str(), rec.method.as_str(), rec.status, rec.outcome.as_str()), (STAGE, "GET", Some(200), "ok"));
    assert!(rec.path.ends_with("/prompts?page=…"), "query values elided as in the log: {}", rec.path);
    assert!(rec.ms.is_some());
    assert_eq!(f.server.requests()[0].target, "/p/catalog/stage/prompts?page=2", "the request as sent");
    // a carded write, allowed: no record with the card; one under the ORIGINAL call when it ends
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    let c = card(r);
    assert_eq!(c.call, id);
    assert!(recs.is_empty(), "a waiting call has no record yet: {recs:?}");
    let (did, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::AllowOnce });
    assert_eq!(ok(r)["status"], 201);
    assert_ne!(did, id);
    let e = f.entries().pop().unwrap();
    assert_eq!(recs, vec![(id, from_entry(&e, true))]); // (the record says whether the service judged it a write)
    assert_eq!((recs[0].1.method.as_str(), recs[0].1.status, recs[0].1.outcome.as_str()), ("POST", Some(201), "ok"));
    // a carded write, denied
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "DELETE", "path": "/items/1"})));
    card(r);
    let (_, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::Deny });
    assert_eq!(err(r).0, "denied");
    let e = f.entries().pop().unwrap();
    assert_eq!(recs, vec![(id, from_entry(&e, true))]); // (the record says whether the service judged it a write)
    assert_eq!((recs[0].1.connection.as_str(), recs[0].1.method.as_str(), recs[0].1.status, recs[0].1.outcome.as_str()), (TST, "DELETE", None, "denied"));
    // a decision for a call that no longer waits: cancelled, recorded under that call
    let (_, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::AllowOnce });
    assert_eq!(err(r).0, "cancelled");
    assert_eq!(recs, vec![(id, bare(RecordTool::Fetch, "", "cancelled", None))]);
    // a key in the request: refused, no path, no query
    let [(_, _), (_, sk)] = keys(1);
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": STAGE, "method": "GET", "path": "/x", "query": {"q": sk}})));
    assert_eq!(err(r).0, "secret_in_request");
    let e = f.entries().pop().unwrap();
    assert_eq!(recs, vec![(id, from_entry(&e, false))]); // (the record says whether the service judged it a write)
    assert_eq!((recs[0].1.path.as_str(), recs[0].1.outcome.as_str()), (ferrum_vault::engine::REFUSED_PATH, "secret_in_request"));
    // a connection that is not on: refused before any request; the agent's name is not kept
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get("nope/x/y", "/prompts")));
    assert_eq!(err(r).0, "unknown_connection");
    assert_eq!(recs, vec![(id, bare(RecordTool::Fetch, "", "unknown_connection", None))]);
    // list_connections: the number of connections answered
    let (id, r, recs) = f.traced(f.tool_call("list_connections", json!({})));
    assert_eq!(ok(r)["templates"].as_array().unwrap().len(), 1);
    assert_eq!(recs, vec![(id, bare(RecordTool::List, "", "ok", Some(1)))]);
    let (id, r, recs) = f.traced(f.tool_call("list_connections", json!({"template": "catalogs", "environment": "stage"})));
    assert_eq!(ok(r)["instances"].as_array().unwrap().len(), 1);
    assert_eq!(recs, vec![(id, bare(RecordTool::List, "catalogs", "ok", Some(1)))]);
    // describe_connection: the template described, a name from the copy
    let (id, r, recs) = f.traced(f.tool_call("describe_connection", json!({"template": "catalogs"})));
    assert_eq!(ok(r)["template"], "catalogs");
    assert_eq!(recs, vec![(id, bare(RecordTool::Describe, "catalogs", "ok", None))]);
    let (id, r, recs) = f.traced(f.tool_call("describe_connection", json!({"template": "elsewhere"})));
    let code = err(r).0;
    assert_eq!(recs, vec![(id, bare(RecordTool::Describe, "", &code, None))]);
    // a key in a read tool's arguments: refused, nothing of it kept
    let (id, r, recs) = f.traced(f.tool_call("list_connections", json!({"query": sk})));
    assert_eq!(err(r).0, "secret_in_request");
    assert_eq!(recs, vec![(id, bare(RecordTool::List, "", "secret_in_request", None))]);
    // locked: every tool answers vault_locked, each with its record
    f.run(Command::Lock).unwrap();
    for (name, args, t) in [("list_connections", json!({}), RecordTool::List), ("describe_connection", json!({"template": "catalogs"}), RecordTool::Describe), ("fetch", get(STAGE, "/prompts"), RecordTool::Fetch)] {
        let (id, r, recs) = f.traced(f.tool_call(name, args));
        assert_eq!(err(r).0, "vault_locked");
        assert_eq!(recs, vec![(id, bare(t, "", "vault_locked", None))]);
    }
}

/// The record does not wait for the call log; a log that cannot be
/// written changes nothing in it.
#[test]
fn the_record_is_sent_when_the_log_cannot_be_written() {
    let mut f = Fx::new();
    // the log folder is a file: no line can be written
    let dir = f.file("log");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::write(&dir, b"not a folder").unwrap();
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/prompts")));
    assert_eq!(ok(r)["status"], 200);
    assert_eq!(recs.len(), 1, "{recs:?}");
    let (call, rec) = &recs[0];
    assert_eq!(*call, id);
    assert_eq!((rec.tool, rec.connection.as_str(), rec.method.as_str(), rec.status, rec.outcome.as_str()), (RecordTool::Fetch, STAGE, "GET", Some(200), "ok"));
    assert!(rec.path.ends_with("/prompts"), "{rec:?}");
    // a refusal the log would have held, and a card's decision
    let [(_, _), (_, sk)] = keys(1);
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": STAGE, "method": "GET", "path": "/x", "headers": {"x-trace": sk}})));
    assert_eq!(err(r).0, "secret_in_request");
    assert_eq!(recs.iter().map(|(c, r)| (*c, r.outcome.as_str(), r.path.as_str())).collect::<Vec<_>>(), vec![(id, "secret_in_request", ferrum_vault::engine::REFUSED_PATH)]);
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(TST, "/prompts")));
    card(r);
    let (_, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::Deny });
    assert_eq!(err(r).0, "denied");
    assert_eq!(recs.iter().map(|(c, r)| (*c, r.connection.as_str(), r.outcome.as_str())).collect::<Vec<_>>(), vec![(id, TST, "denied")]);
    assert!(std::fs::metadata(&dir).unwrap().is_file(), "nothing was written to the log");
}

/// What `collect` saw: a record, or a `Finished` (the error code of its hub answer; None for a
/// result or another outcome).
#[derive(Debug, PartialEq)]
enum Seen {
    Rec(u64, CallRecord),
    Fin(u64, Option<String>),
}

impl Fx {
    /// Every record and `Finished` until the `Finished` of `id`, in the order sent.
    fn collect(&mut self, id: u64) -> Vec<Seen> {
        let mut seen = Vec::new();
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::HubRecord { call, record } => seen.push(Seen::Rec(call, *record)),
                Event::Finished { id: got, result } => {
                    let code = match &result {
                        Ok(Outcome::Hub(HubReply::Error { code, .. })) => Some(code.clone()),
                        _ => None,
                    };
                    seen.push(Seen::Fin(got, code));
                    if got == id {
                        return seen;
                    }
                }
                _ => {}
            }
        }
    }

    /// A carded write allowed: the original call's id and the decision's (sent, not waited for).
    fn allowed_write(&mut self, c: Command) -> (u64, u64) {
        let (id, r, _) = self.traced(c);
        card(r);
        (id, self.s.send(Command::HubDecide { call: id, decision: CardDecision::AllowOnce }))
    }
}

fn records(seen: &[Seen]) -> Vec<(u64, &CallRecord)> {
    seen.iter().filter_map(|s| if let Seen::Rec(c, r) = s { Some((*c, r)) } else { None }).collect()
}

/// The record of `call` comes before the `Finished` of `fin`.
fn record_first(seen: &[Seen], call: u64, fin: u64) {
    let r = seen.iter().position(|s| matches!(s, Seen::Rec(c, _) if *c == call)).unwrap_or_else(|| panic!("no record of {call}: {seen:?}"));
    let f = seen.iter().position(|s| matches!(s, Seen::Fin(i, _) if *i == fin)).unwrap_or_else(|| panic!("no Finished of {fin}: {seen:?}"));
    assert!(r < f, "the record comes first: {seen:?}");
}

/// A write that timed out, lost its connection or failed to connect is answered
/// `connection_lost` ("it may have been applied"): its record says the same, never less. A
/// read keeps the engine's code. In every case the record's outcome is the answer's code.
#[test]
fn a_record_never_says_less_than_the_agent_was_told() {
    let slow = |o: &str| {
        let mut t = catalogs(o);
        t["limits"]["timeout_secs"] = json!(1);
        t
    };
    let mut f = Fx::with(false, slow);
    let mut s = script(&f.other);
    s.faults.insert("catalog".into(), Fault { delay_ms: 2500, ..Fault::default() });
    f.server.set_script(s);
    let mut cases: Vec<(&str, String, CallRecord)> = Vec::new();
    // a write that timed out
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    card(r);
    let (_, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::AllowOnce });
    assert_eq!(recs.len(), 1, "{recs:?}");
    cases.push(("write, timed out", err(r).0, recs[0].1.clone()));
    // a read that timed out
    let (_, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/prompts")));
    assert_eq!(recs.len(), 1, "{recs:?}");
    cases.push(("read, timed out", err(r).0, recs[0].1.clone()));
    // a write whose connection closed after it was sent
    let mut s = script(&f.other);
    s.faults.insert("catalog".into(), Fault { drop_after_send: true, ..Fault::default() });
    f.server.set_script(s);
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "PUT", "path": "/items/1", "body": {"a": 1}})));
    card(r);
    let (_, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::AllowOnce });
    cases.push(("write, connection lost", err(r).0, recs[0].1.clone()));
    drop(f);
    // a write and a read that could not connect
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut f = Fx::with(false, |_| catalogs(&format!("http://127.0.0.1:{port}")));
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "POST", "path": "/items", "body": {"a": 1}})));
    card(r);
    let (_, r, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::AllowOnce });
    cases.push(("write, could not connect", err(r).0, recs[0].1.clone()));
    let (_, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/prompts")));
    cases.push(("read, could not connect", err(r).0, recs[0].1.clone()));
    for (what, code, rec) in &cases {
        assert_eq!(&rec.outcome, code, "{what}: the record says what the agent was told: {rec:?}");
    }
    let codes: Vec<&str> = cases.iter().map(|(_, c, _)| c.as_str()).collect();
    assert_eq!(codes, ["connection_lost", "timeout", "connection_lost", "connection_lost", "connect_failed"]);
}

/// A running `fetch` the service ends (HubCancel, a closed chat, Lock, Vault in Agent
/// Mode off, the service's end) sends exactly one record, under the ORIGINAL call's id, before
/// the `Finished` that ends it: `cancelled` for a read, `connection_lost` for a write (it may have
/// been applied); the path as the log holds it. The worker's late result sends nothing more.
#[test]
fn a_running_call_the_service_ends_sends_one_record() {
    let mut f = Fx::new();
    let slow_read = |ms: u64| Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": STAGE, "method": "GET", "path": "/slow", "query": {"ms": ms}}));
    let slow_write = |window: HubWindow| Fx::window_call("chat-1", window, Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "POST", "path": "/slow", "query": {"ms": 1500}, "body": {"a": 1}}));
    // HubCancel of a running read
    let id = f.s.send(slow_read(1500));
    let cancel = f.s.send(Command::HubCancel { call: id });
    let seen = f.collect(cancel);
    let recs = records(&seen);
    assert_eq!(recs.len(), 1, "{seen:?}");
    let (call, rec) = recs[0];
    assert_eq!(call, id);
    assert_eq!((rec.tool, rec.connection.as_str(), rec.method.as_str(), rec.write, rec.path.as_str(), rec.status, rec.outcome.as_str()), (RecordTool::Fetch, STAGE, "GET", false, "/slow?ms=…", None, "cancelled"));
    assert!(seen.contains(&Seen::Fin(id, Some("cancelled".into()))), "{seen:?}");
    record_first(&seen, id, id);
    // the worker's result arrives later: no second record
    std::thread::sleep(Duration::from_millis(2000));
    let (lid, _, recs) = f.traced(f.tool_call("list_connections", json!({})));
    assert_eq!(recs.iter().map(|(c, _)| *c).collect::<Vec<_>>(), vec![lid], "only the list's record");
    // a closed chat
    let id = f.s.send(slow_read(1500));
    let closed = f.s.send(Command::HubChatClosed { chat: "chat-1".into() });
    let seen = f.collect(closed);
    assert_eq!(records(&seen).iter().map(|(c, r)| (*c, r.outcome.as_str())).collect::<Vec<_>>(), vec![(id, "cancelled")], "{seen:?}");
    record_first(&seen, id, id);
    // Lock ends a running carded write: connection_lost, under the original call
    let (id, did) = f.allowed_write(slow_write(HubWindow::Editor));
    std::thread::sleep(Duration::from_millis(300));
    let lock = f.s.send(Command::Lock);
    let seen = f.collect(lock);
    let recs = records(&seen);
    assert_eq!(recs.len(), 1, "{seen:?}");
    assert_eq!((recs[0].0, recs[0].1.connection.as_str(), recs[0].1.method.as_str(), recs[0].1.write, recs[0].1.outcome.as_str()), (id, TST, "POST", true, "connection_lost"));
    assert!(seen.contains(&Seen::Fin(did, Some("connection_lost".into()))), "{seen:?}");
    record_first(&seen, id, did);
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    // Vault in Agent Mode turned off ends an Agent Mode window's running write
    f.run(Command::SetAgentMode { on: true }).unwrap();
    let (id, did) = f.allowed_write(slow_write(HubWindow::AgentMode));
    std::thread::sleep(Duration::from_millis(300));
    let off = f.s.send(Command::SetAgentMode { on: false });
    let seen = f.collect(off);
    assert_eq!(records(&seen).iter().map(|(c, r)| (*c, r.outcome.as_str())).collect::<Vec<_>>(), vec![(id, "connection_lost")], "{seen:?}");
    record_first(&seen, id, did);
    // the service's end: the running read is answered with its record
    let id = f.s.send(slow_read(3000));
    std::thread::sleep(Duration::from_millis(300));
    let (s2, rx2) = Fx::service(&f.cfg, &f.ks, &f.wakes);
    drop(std::mem::replace(&mut f.s, s2));
    let old = std::mem::replace(&mut f.rx, rx2);
    let mut seen = Vec::new();
    while let Ok(e) = old.try_recv() {
        match e {
            Event::HubRecord { call, record } => seen.push(Seen::Rec(call, *record)),
            Event::Finished { id: got, .. } => seen.push(Seen::Fin(got, None)),
            _ => {}
        }
    }
    assert_eq!(records(&seen).iter().map(|(c, r)| (*c, r.outcome.as_str())).collect::<Vec<_>>(), vec![(id, "cancelled")], "{seen:?}");
    record_first(&seen, id, id);
}

/// A record carries only its own call's facts: after a read by rule (submitted, its
/// record sent by the worker's end), a call refused before any request names no connection.
#[test]
fn a_record_never_carries_an_earlier_calls_facts() {
    let mut f = Fx::new();
    let (_, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/prompts")));
    ok(r);
    let (id, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get("nope/x/y", "/prompts")));
    assert_eq!(err(r).0, "unknown_connection");
    assert_eq!(recs, vec![(id, bare(RecordTool::Fetch, "", "unknown_connection", None))]);
    let (_, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/prompts")));
    ok(r);
    f.run(Command::Lock).unwrap();
    let (id, r, recs) = f.traced(f.tool_call("list_connections", json!({})));
    assert_eq!(err(r).0, "vault_locked");
    assert_eq!(recs, vec![(id, bare(RecordTool::List, "", "vault_locked", None))]);
}

/// `write` is the service's own judgement (the card's, the read-only check's), not
/// the method's name: a GET with a method-override header is a write; a POST listed in
/// `read_posts` is a read.
#[test]
fn a_record_says_whether_the_call_was_a_write() {
    let mut f = Fx::new();
    let w = |r: &CallRecord| (r.method.clone(), r.write);
    // a GET the server acts on as DELETE: a card (a write), allowed and denied
    let over = json!({"connection": STAGE, "method": "GET", "path": "/items/1", "headers": {"x-http-method-override": "DELETE"}});
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, over.clone()));
    assert!(card(r).write);
    let (_, _, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::AllowOnce });
    assert_eq!(w(&recs[0].1), ("GET".into(), true));
    let (id, r, _) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, over.clone()));
    card(r);
    let (_, _, recs) = f.traced(Command::HubDecide { call: id, decision: CardDecision::Deny });
    assert_eq!(w(&recs[0].1), ("GET".into(), true));
    // refused in a chat that changes nothing: still a write
    let (_, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::ReadOnly, over));
    assert_eq!(err(r).0, "read_only_mode");
    assert_eq!(w(&recs[0].1), ("GET".into(), true));
    // a read by rule, and a POST the template lists as a read
    let (_, _, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, get(STAGE, "/prompts")));
    assert_eq!(w(&recs[0].1), ("GET".into(), false));
    let (_, _, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": STAGE, "method": "POST", "path": "/search", "body": {"q": 1}})));
    assert_eq!(w(&recs[0].1), ("POST".into(), false));
    // a write refused for a key in it
    let [(_, _), (_, sk)] = keys(1);
    let (_, r, recs) = f.traced(Fx::call(Some("/w"), ChatMode::Asking, json!({"connection": TST, "method": "PUT", "path": "/items", "body": {"k": sk}})));
    assert_eq!(err(r).0, "secret_in_request");
    assert_eq!(w(&recs[0].1), ("PUT".into(), true));
}

// ------------------------------------------- a grant covers what it was given for

/// An instance of `r` saved through the service (so sealed) with the keys of `n`.
fn add_instance(f: &mut Fx, r: &str, n: usize) {
    let secrets = keys(n).iter().map(|(k, v)| (k.clone(), sv(v))).collect();
    f.run(Command::SaveInstance { based_on: None, instance: Instance::new(&reference(r)), secrets, keep_previous: false, seen: None, test_first: false }).unwrap();
}

/// The `reads` of the instance row `conn` anywhere in a `list_connections` answer.
fn listed_reads(v: &Value, conn: &str) -> Option<String> {
    match v {
        Value::Object(m) if m.get("connection").and_then(Value::as_str) == Some(conn) => m.get("reads").and_then(Value::as_str).map(str::to_string),
        Value::Object(m) => m.values().find_map(|x| listed_reads(x, conn)),
        Value::Array(a) => a.iter().find_map(|x| listed_reads(x, conn)),
        _ => None,
    }
}

/// "/w" with the reads grant of `catalogs/*/tst` given on a card of `catalogs/catalog/tst`.
fn granted() -> Fx {
    let mut f = Fx::new();
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(!c.added_after_grant, "no grant yet: {c:?}");
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    f
}

/// An instance added under a template whose
/// reads a folder already allows starts switched off. Its read asks on a card that says why;
/// the instances the grant was given for still read without one.
#[test]
fn a_new_instance_under_a_grant_asks_first() {
    let mut f = granted();
    add_instance(&mut f, "catalogs/billing/tst", 2);
    let sent = f.server.requests().len();
    let c = card(f.fetch(get("catalogs/billing/tst", "/prompts")));
    assert!(c.added_after_grant && c.offer_reads_grant && !c.write, "{c:?}");
    assert_eq!(f.server.requests().len(), sent, "nothing was sent");
    ok(f.fetch(get(TST, "/prompts")));
    assert_eq!(f.server.requests().len(), sent + 1, "the instance the grant was given for reads without a card");
    // a read that asks for another reason (no grant matches) does not say so
    assert!(!card(f.fetch(get(QA, "/prompts"))).added_after_grant);
    // the agent's list says the same as the rule
    let v = ok(f.hub(Command::HubCall(Box::new(HubCall { chat: "chat-1".into(), who: "t".into(), turn: next_turn(), folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool: tool("list_connections", json!({"template": "catalogs", "environment": "tst"})) }))));
    assert_eq!(listed_reads(&v, TST), Some("allow".into()), "{v}");
    assert_eq!(listed_reads(&v, "catalogs/billing/tst"), Some("ask".into()), "{v}");
    assert_eq!(grants(&f, "/w"), (vec!["catalogs/*/tst".to_string()], vec!["catalogs/*/tst".to_string()]), "the grant itself is unchanged");
    assert_eq!(f.copy().folders["/w"].covered["catalogs/*/tst"], std::collections::BTreeSet::from([TST.to_string()]));
}

/// "Always Allow Reads" on the card of a newer instance gives the grant again: it covers every
/// instance it matches then; one added after that asks again.
#[test]
fn always_allow_again_covers_every_instance() {
    let mut f = granted();
    add_instance(&mut f, "catalogs/billing/tst", 2);
    add_instance(&mut f, "catalogs/legal/tst", 2);
    let c = card(f.fetch(get("catalogs/billing/tst", "/prompts")));
    assert!(c.added_after_grant);
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let sent = f.server.requests().len();
    for r in [TST, "catalogs/billing/tst", "catalogs/legal/tst"] {
        ok(f.fetch(get(r, "/prompts")));
    }
    assert_eq!(f.server.requests().len(), sent + 3, "every instance there was reads without a card");
    let want: std::collections::BTreeSet<String> = [TST, "catalogs/billing/tst", "catalogs/legal/tst"].iter().map(|s| s.to_string()).collect();
    assert_eq!(f.copy().folders["/w"].covered["catalogs/*/tst"], want);
    assert_eq!(grants(&f, "/w").0, ["catalogs/*/tst"], "given again, not twice");
    add_instance(&mut f, "catalogs/ops/tst", 2);
    assert!(card(f.fetch(get("catalogs/ops/tst", "/prompts"))).added_after_grant);
}

/// An import of new projects (the "150 rows" case): each new instance reads with a card until
/// the user allows reads again, once for all of them.
#[test]
fn an_import_of_new_projects_reads_with_a_card_until_allowed() {
    let mut f = granted();
    let mut csv = String::from("project,env,public_key,secret_key\n");
    for (n, p) in ["billing", "legal", "ops"].iter().enumerate() {
        let [(_, pk), (_, sk)] = keys(5 + n);
        csv.push_str(&format!("{p},tst,{pk},{}\n", sk.replace('"', "q")));
    }
    let p = import_rows(&mut f, &csv);
    f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap();
    let sent = f.server.requests().len();
    for r in ["catalogs/billing/tst", "catalogs/legal/tst", "catalogs/ops/tst"] {
        let c = card(f.fetch(get(r, "/prompts")));
        assert!(c.added_after_grant, "{r}: {c:?}");
    }
    assert_eq!(f.server.requests().len(), sent, "nothing was sent");
    ok(f.fetch(get(TST, "/prompts")));
    let c = card(f.fetch(get("catalogs/ops/tst", "/prompts")));
    ok(f.decide(c.call, CardDecision::AllowReadsInFolder));
    let sent = f.server.requests().len();
    for r in ["catalogs/billing/tst", "catalogs/legal/tst", "catalogs/ops/tst"] {
        ok(f.fetch(get(r, "/prompts")));
    }
    assert_eq!(f.server.requests().len(), sent + 3, "one click covers the whole import");
}

/// An instance removed and added again under the same reference is a new instance: the old list
/// does not cover it.
#[test]
fn a_removed_and_re_added_instance_asks_first() {
    let mut f = granted();
    f.run(Command::DeleteInstances { references: vec![reference(TST)] }).unwrap();
    assert!(f.copy().folders["/w"].covered["catalogs/*/tst"].is_empty(), "{:?}", f.copy().folders);
    add_instance(&mut f, TST, 2);
    let sent = f.server.requests().len();
    assert!(card(f.fetch(get(TST, "/prompts"))).added_after_grant);
    assert_eq!(f.server.requests().len(), sent);
}

/// The list lives only in the copy: an edit of `folders.json` or `connections.json` (an agent
/// can write both) never makes a newer instance read without a card.
#[test]
fn an_edit_of_the_files_cannot_extend_a_covered_list() {
    let mut f = granted();
    add_instance(&mut f, "catalogs/billing/tst", 2);
    let copy = f.copy();
    // a literal grant of the new instance, and the pattern again, in folders.json
    let path = f.file("folders.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    doc["/w"]["reads"]["catalogs/billing/tst"] = json!("allow");
    doc["/w"]["covered"] = json!({"catalogs/*/tst": ["catalogs/billing/tst"]});
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let sent = f.server.requests().len();
    assert!(card(f.fetch(get("catalogs/billing/tst", "/prompts"))).added_after_grant);
    // an outside edit of the instance (its label) changes nothing either
    let cpath = f.file("connections.json");
    let mut c: Value = serde_json::from_slice(&std::fs::read(&cpath).unwrap()).unwrap();
    for i in c["instances"].as_array_mut().unwrap() {
        if i["project"] == "billing" {
            i["label"] = json!("covered");
        }
    }
    std::fs::write(&cpath, serde_json::to_vec(&c).unwrap()).unwrap();
    assert!(!matches!(f.fetch(get("catalogs/billing/tst", "/prompts")), HubReply::Result(_)));
    assert_eq!(f.server.requests().len(), sent, "nothing was sent");
    assert_eq!(f.copy().folders, copy.folders, "the copy's lists are as they were");
}

/// A renamed template's grant keeps the instances it covered, under their new names.
#[test]
fn a_renamed_template_keeps_what_its_grant_covers() {
    let mut f = granted();
    add_instance(&mut f, "catalogs/billing/tst", 2);
    f.run(Command::RenameTemplate { from: "catalogs".into(), seen: None, to: "towns".into() }).unwrap();
    assert_eq!(f.copy().folders["/w"].covered["towns/*/tst"], std::collections::BTreeSet::from(["towns/catalog/tst".to_string()]));
    let sent = f.server.requests().len();
    ok(f.fetch(get("towns/catalog/tst", "/prompts")));
    assert!(card(f.fetch(get("towns/billing/tst", "/prompts"))).added_after_grant);
    assert_eq!(f.server.requests().len(), sent + 1);
}

/// A grant without a list (another window running an older build rewrote the
/// copy while this one has it open) covers nothing: an agent's read asks (and an agent's call
/// records nothing); the user's next command records the list, and the read runs.
#[test]
fn a_grant_without_a_list_covers_nothing() {
    let mut f = granted();
    let mut v = f.vault();
    v.edit_sealed(|s| {
        for x in s.folders.values_mut() {
            x.covered.clear();
        }
    })
    .unwrap();
    drop(v);
    let sent = f.server.requests().len();
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(!c.added_after_grant, "not recorded is not \"added later\": {c:?}");
    assert!(f.copy().folders["/w"].covered.is_empty(), "an agent's call writes nothing");
    assert_eq!(f.server.requests().len(), sent);
    f.run(Command::Load).unwrap();
    assert_eq!(f.copy().folders["/w"].covered["catalogs/*/tst"], std::collections::BTreeSet::from([TST.to_string()]));
    ok(f.fetch(get(TST, "/prompts")));
    assert_eq!(f.server.requests().len(), sent + 1);
}

/// A card of a key set up from a proposal
/// carries its mark, copied from the template; a key the user added himself has none.
#[test]
fn a_card_of_a_proposed_key_carries_the_mark() {
    let mark = json!({"agent": "claude-code", "on": "2026-12-07", "used": false});
    let mut f = Fx::with(false, |o| {
        let mut v = catalogs(o);
        v["proposed"] = mark.clone();
        v
    });
    let want = Some(model::Proposed { agent: model::Proposer::ClaudeCode, on: "2026-12-07".into(), used: false });
    // a write, and a read that asks
    let c = card(f.fetch(json!({"connection": TST, "method": "POST", "path": "/items"})));
    assert_eq!(c.proposed, want);
    let c = card(f.fetch(get(TST, "/items")));
    assert_eq!(c.proposed, want);
    // the mark is the sealed copy's
    assert_eq!(f.copy().templates.get("catalogs").and_then(|t| t.proposed.clone()), want);
    drop(f);
    let mut g = Fx::new();
    let c = card(g.fetch(json!({"connection": TST, "method": "POST", "path": "/items"})));
    assert_eq!(c.proposed, None);
}

/// `catalogs` set up from Claude Code's proposal, not used yet.
fn proposed_fx() -> Fx {
    Fx::with(false, |o| proposed(catalogs(o)))
}

/// The template `v` set up from Claude Code's proposal, not used yet.
fn proposed(mut v: Value) -> Value {
    v["proposed"] = json!({"agent": "claude-code", "on": "2026-12-07", "used": false});
    v
}

/// The mark is written after the answer went out, before the service
/// takes its next message. An agent's command that changes nothing (a cancel of no call),
/// answered, says the mark of every request answered before it was written.
fn settle(f: &mut Fx) {
    f.run(Command::HubCancel { call: u64::MAX }).unwrap();
}

/// Whether the mark says used: in the sealed copy, and in `connections.json`.
fn marks(f: &Fx) -> (Option<bool>, Option<bool>) {
    let copy = f.copy().templates.get("catalogs").and_then(|t| t.proposed.as_ref()).map(|p| p.used);
    let doc: Value = serde_json::from_slice(&std::fs::read(f.file("connections.json")).unwrap()).unwrap();
    let file = doc["templates"].as_array().unwrap().iter().find(|t| t["name"] == "catalogs").and_then(|t| t.get("proposed")).map(|p| p["used"].as_bool().unwrap_or(false));
    (copy, file)
}

/// Until a request of a proposed key was sent,
/// every read of it shows a card, one of an environment that reads by rule included; nothing
/// is sent before the click. Once it was used, the environment's own rule holds again.
#[test]
fn the_first_request_of_a_proposed_key_always_shows_a_card() {
    let mut f = proposed_fx();
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert!(!c.write && c.proposed.as_ref().is_some_and(|p| !p.used), "{c:?}");
    let other = card(f.fetch(get(TST, "/prompts")));
    assert!(f.server.requests().is_empty(), "nothing is sent without the click");
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    assert_eq!(f.server.requests().len(), 1);
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.server.requests().len(), 2, "used once: stage reads by its rule again");
    assert_eq!(err(f.decide(other.call, CardDecision::Deny)), ("denied".into(), DENIED.into()));
    // the same template without the mark: stage reads by rule from the first request
    drop(f);
    let mut g = Fx::new();
    ok(g.fetch(get(STAGE, "/prompts")));
    assert_eq!(g.server.requests().len(), 1);
}

/// The mark becomes used only when a request
/// of the key was sent after the user's Allow, in the copy and in `connections.json`; a Deny,
/// a Stop, a lock, a refusal, or a mark that cannot be written leave it unused (fail closed:
/// the next card warns again).
#[test]
fn the_mark_becomes_used_only_when_a_request_was_sent() {
    let mut f = proposed_fx();
    let unused = (Some(false), Some(false));
    assert_eq!(marks(&f), unused);
    // Deny
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(err(f.decide(c.call, CardDecision::Deny)), ("denied".into(), DENIED.into()));
    assert_eq!(marks(&f), unused, "Deny");
    // Stop (the call cancelled while its card waits)
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(matches!(f.run(Command::HubCancel { call: c.call }), Ok(Outcome::Done)));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()));
    assert_eq!(marks(&f), unused, "Stop");
    // a lock
    let c = card(f.fetch(get(TST, "/prompts")));
    f.run(Command::Lock).unwrap();
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("cancelled".into(), GONE.into()));
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(marks(&f), unused, "a lock");
    // refused at the click: the switch went off after the card
    let c = card(f.fetch(get(TST, "/prompts")));
    f.on("/w", "catalogs", false);
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "unknown_connection");
    f.on("/w", "catalogs", true);
    assert_eq!(marks(&f), unused, "refused");
    assert!(f.server.requests().is_empty());
    // sent, but the mark cannot be written: still unused, and the files as they were
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    let before = std::fs::read(f.file("connections.json")).unwrap();
    let c = card(f.fetch(get(TST, "/prompts")));
    test_fail_vault_writes(&root, true);
    let sent = f.decide(c.call, CardDecision::AllowOnce);
    settle(&mut f); // The mark follows the answer; written (here: tried) by now
    test_fail_vault_writes(&root, false);
    assert_eq!(ok(sent)["status"], 200, "the user allowed it: it is sent");
    assert_eq!(f.server.requests().len(), 1);
    assert_eq!(marks(&f), unused, "a mark that cannot be written stays unused");
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), before, "connections.json put back");
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(c.proposed.as_ref().is_some_and(|p| !p.used), "the next card warns again: {c:?}");
    // Allow Once: used, in the copy and in the files, nothing else changed
    let copy = f.copy();
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    settle(&mut f); // The mark follows the answer; written by now
    assert_eq!(f.server.requests().len(), 2);
    assert_eq!(marks(&f), (Some(true), Some(true)), "Allow Once");
    let mut want = copy.templates["catalogs"].clone();
    want.proposed.as_mut().unwrap().used = true;
    assert_eq!(f.copy().templates["catalogs"], want, "only the mark changed");
    let files: Connections = serde_json::from_slice(&std::fs::read(f.file("connections.json")).unwrap()).unwrap();
    assert!(seal::same_as_sealed(files.template("catalogs").unwrap(), &f.copy().templates["catalogs"]), "the files and the copy agree");
    // the next card carries the used mark
    let c = card(f.fetch(get(TST, "/other")));
    assert!(c.proposed.as_ref().is_some_and(|p| p.used), "{c:?}");
    assert_eq!(err(f.decide(c.call, CardDecision::Deny)).0, "denied");
}

/// The mark is written on an agent's request finishing, so it is an
/// agent's write: it never records the covered lists of old grants (or applies anything else
/// deferred) and never writes more than the mark. While old grants wait for their record, the
/// mark stays unused; the user's next command records them, and the next allowed and answered
/// request writes the mark.
#[test]
fn the_mark_of_an_agents_request_writes_nothing_else() {
    let mut f = proposed_fx();
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    // a copy an older build wrote: a read grant (in the files too) whose covered list is not
    // recorded
    let mut folders = f.folders();
    folders.set_read_grant("/w", "catalogs/*/tst").unwrap();
    std::fs::write(f.file("folders.json"), serde_json::to_vec(&folders).unwrap()).unwrap();
    f.vault()
        .edit_sealed(|s| {
            let w = s.folders.get_mut("/w").unwrap();
            w.grants.push("catalogs/*/tst".into());
            w.covered.clear();
        })
        .unwrap();
    assert!(f.copy().has_uncovered_grants());
    let c = card(f.fetch(get(TST, "/prompts")));
    let bytes = std::fs::read(root.join("vault.bin")).unwrap();
    let files = std::fs::read(f.file("connections.json")).unwrap();
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    settle(&mut f);
    assert_eq!(f.server.requests().len(), 1, "the user allowed it: it is sent");
    assert!(std::fs::read(root.join("vault.bin")).unwrap() == bytes, "an agent's request wrote vault.bin");
    assert!(std::fs::read(f.file("connections.json")).unwrap() == files, "an agent's request wrote connections.json");
    assert!(f.copy().has_uncovered_grants(), "an agent's request recorded the old grants");
    assert_eq!(marks(&f), (Some(false), Some(false)), "the mark waits");
    // the user's next command records the grants; the next sent request writes the mark only
    f.run(Command::Load).unwrap();
    assert!(!f.copy().has_uncovered_grants(), "the user's command records them");
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(c.proposed.as_ref().is_some_and(|p| !p.used), "{c:?}");
    let copy = f.copy();
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    settle(&mut f);
    assert_eq!(marks(&f), (Some(true), Some(true)));
    let mut want = copy.clone();
    want.templates.get_mut("catalogs").unwrap().proposed.as_mut().unwrap().used = true;
    assert_eq!(f.copy(), want, "only the mark changed");
}

/// The mark never reads the key store. Start Over in another window while
/// the allowed request runs: the answer arrives, the mark is left unused (a file changed since
/// the agent's command), and the key store is not read; the user's next command does that.
#[test]
fn the_mark_never_reads_the_key_store() {
    let mut f = Fx::with(true, |o| proposed(catalogs(o)));
    let c = card(f.fetch(json!({"connection": TST, "method": "GET", "path": "/slow", "query": {"ms": 3000}})));
    let before = f.ks.loads();
    let decide = f.s.send(Command::HubDecide { call: c.call, decision: CardDecision::AllowOnce });
    let t = Instant::now();
    while f.server.requests().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    let t = Instant::now();
    // another window (its own key store) starts over and saves a template
    let ks = Arc::new(MemoryKeyStore::new());
    let (s, rx) = Fx::service(&f.cfg, &ks, &f.wakes);
    let other = |c: Command| {
        let id = s.send(opened::opened(&f.cfg, c));
        loop {
            if let Event::Finished { id: got, result } = rx.recv_timeout(Duration::from_secs(30)).unwrap()
                && got == id
            {
                return result;
            }
        }
    };
    other(Command::Load).unwrap();
    other(Command::StartOver).unwrap();
    other(Command::SaveTemplate { based_on: None, template: template({
            let mut t = catalogs("http://127.0.0.1:9");
            t["name"] = json!("towns");
            t
        }), ca_seen: None, seen: None, replaces: None }).unwrap();
    // its first key makes its vault (a new key in its own store)
    let secrets = keys(1).iter().map(|(k, v)| (k.clone(), sv(v))).collect();
    other(Command::SaveInstance { based_on: None, instance: Instance::new(&reference("towns/catalog/stage")), secrets, keep_previous: false, seen: None, test_first: false }).unwrap();
    assert!(ks.raw().is_some(), "the other window's vault uses its own key store");
    assert!(t.elapsed() < Duration::from_millis(2500), "the other window was too slow: {:?}", t.elapsed());
    match f.wait(decide) {
        Ok(Outcome::Hub(r)) => assert_eq!(ok(r)["status"], 200),
        other => panic!("{other:?}"),
    }
    settle(&mut f);
    assert_eq!(f.ks.loads(), before, "an agent's request read the key store");
}

/// A request the user allowed that got no answer (a refused connection, a
/// timeout, a connection lost after the request went out) leaves the key unused: the next card
/// still warns, and a read the environment's rule allows still asks.
#[test]
fn an_allowed_request_without_an_answer_leaves_the_key_unused() {
    let unused = (Some(false), Some(false));
    let still_asks = |f: &mut Fx, what: &str| {
        let c = card(f.fetch(get(STAGE, "/prompts")));
        assert!(c.proposed.as_ref().is_some_and(|p| !p.used), "{what}: {c:?}");
        assert_eq!(err(f.decide(c.call, CardDecision::Deny)).0, "denied");
    };
    // a refused connection
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut f = Fx::with(false, |_| proposed(catalogs(&format!("http://127.0.0.1:{port}"))));
    let c = card(f.fetch(get(TST, "/prompts")));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "connect_failed");
    settle(&mut f);
    assert_eq!(marks(&f), unused, "a refused connection");
    still_asks(&mut f, "a refused connection");
    drop(f);
    // a timeout
    let mut f = Fx::with(false, |o| {
        let mut t = proposed(catalogs(o));
        t["limits"]["timeout_secs"] = json!(1);
        t
    });
    let c = card(f.fetch(json!({"connection": TST, "method": "GET", "path": "/slow", "query": {"ms": 3000}})));
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)).0, "timeout");
    settle(&mut f);
    assert_eq!(marks(&f), unused, "a timeout");
    still_asks(&mut f, "a timeout");
    drop(f);
    // the connection lost after the request went out
    let mut f = proposed_fx();
    let mut s = script(&f.other);
    s.faults.insert("catalog".into(), Fault { drop_after_send: true, ..Fault::default() });
    f.server.set_script(s);
    let c = card(f.fetch(get(TST, "/prompts")));
    assert!(matches!(f.decide(c.call, CardDecision::AllowOnce), HubReply::Error { .. }));
    assert_eq!(f.server.requests().len(), 1, "it went out");
    settle(&mut f);
    assert_eq!(marks(&f), unused, "no answer");
    still_asks(&mut f, "no answer");
}

/// An allowed request cancelled while it runs leaves the key unused,
/// also once the worker's late answer came.
#[test]
fn an_allowed_request_cancelled_while_it_runs_leaves_the_key_unused() {
    let mut f = proposed_fx();
    let c = card(f.fetch(json!({"connection": TST, "method": "GET", "path": "/slow", "query": {"ms": 1500}})));
    let decide = f.s.send(Command::HubDecide { call: c.call, decision: CardDecision::AllowOnce });
    let t = Instant::now();
    while f.server.requests().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "the request never arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    f.s.send(Command::HubCancel { call: c.call });
    match f.wait(decide) {
        Ok(Outcome::Hub(HubReply::Error { code, .. })) => assert_eq!(code, "cancelled"),
        other => panic!("expected cancelled, got {other:?}"),
    }
    std::thread::sleep(Duration::from_millis(1700));
    settle(&mut f);
    assert_eq!(marks(&f), (Some(false), Some(false)));
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert!(c.proposed.as_ref().is_some_and(|p| !p.used), "{c:?}");
}

/// The agent's answer goes out before the mark is written (no time of the
/// mark's writes in the answer), and the mark is written before the service takes its next
/// message: a call sent the moment the answer came is decided on the mark as written.
#[test]
fn the_answer_goes_first_and_the_next_call_sees_the_mark() {
    let mut f = proposed_fx();
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    let c = card(f.fetch(get(TST, "/prompts")));
    test_before_vault_write(&root, Box::new(|| std::thread::sleep(Duration::from_millis(1500))));
    let t = Instant::now();
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    assert!(t.elapsed() < Duration::from_millis(1000), "the answer waited for the mark: {:?}", t.elapsed());
    // sent at once: a stage read runs by its rule (the mark was written first)
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.server.requests().len(), 2);
    assert_eq!(marks(&f), (Some(true), Some(true)));
}

/// A mark that could not be written is written by the next request the
/// user allowed and the server answered.
#[test]
fn a_mark_that_could_not_be_written_is_written_by_the_next_answered_request() {
    let mut f = proposed_fx();
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    let c = card(f.fetch(get(TST, "/prompts")));
    test_fail_connections_write(&root, true);
    let sent = f.decide(c.call, CardDecision::AllowOnce);
    settle(&mut f);
    test_fail_connections_write(&root, false);
    assert_eq!(ok(sent)["status"], 200);
    assert_eq!(marks(&f), (Some(false), Some(false)), "not written");
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert!(c.proposed.as_ref().is_some_and(|p| !p.used), "{c:?}");
    assert_eq!(ok(f.decide(c.call, CardDecision::AllowOnce))["status"], 200);
    settle(&mut f);
    assert_eq!(marks(&f), (Some(true), Some(true)), "written by the next answered request");
}

/// `catalogs` with a budget of two agents' calls in 24 hours.
fn catalogs_budget(origin: &str) -> Value {
    let mut v = catalogs(origin);
    v["limits"]["per_day"] = json!(2);
    v
}

#[test]
fn a_spent_budget_asks_for_every_request_and_allow_more_lets_calls_go() {
    let mut f = Fx::with(false, catalogs_budget);
    // under the budget: reads the rule allows run, and count
    ok(f.fetch(get(STAGE, "/prompts")));
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.server.requests().len(), 2);
    assert!(f.file(ferrum_vault::usage::USAGE_FILE).exists());
    // spent: even a read the rule allows waits for the user, and no reads grant is offered
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    assert!(!c.offer_reads_grant);
    assert_eq!(f.server.requests().len(), 2, "nothing was sent");
    // Stop sends nothing and adds nothing
    assert_eq!(err(f.decide(c.call, CardDecision::Deny)).1, DENIED);
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget.map(|b| b.used), Some(2));
    // Allow More: this call goes, and the budget has room for one more after it
    ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(f.server.requests().len(), 3);
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.server.requests().len(), 4);
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget, Some(Budget { used: 4, per_day: 2, more: 2 }));
}

#[test]
fn a_budget_is_shared_by_windows_and_survives_a_restart() {
    let mut f = Fx::with(false, catalogs_budget);
    ok(f.fetch(get(STAGE, "/prompts")));
    ok(f.fetch(get(STAGE, "/prompts")));
    f.restart();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(card(f.fetch(get(STAGE, "/prompts"))).budget.is_some(), "the count is on disk, not in memory");
}

#[test]
fn a_key_without_a_budget_counts_nothing() {
    let mut f = Fx::with(false, catalogs);
    ok(f.fetch(get(STAGE, "/prompts")));
    assert!(!f.file(ferrum_vault::usage::USAGE_FILE).exists(), "no file for keys without a budget");
}

/// The budget's two calls, sent.
fn spend(f: &mut Fx) {
    ok(f.fetch(get(STAGE, "/prompts")));
    ok(f.fetch(get(STAGE, "/prompts")));
}

/// The vault's copy as it was written before a key's budget was part of it: no budget in any
/// template.
fn copy_without_budgets(f: &Fx) {
    f.vault()
        .edit_sealed(|s| {
            let mut v = serde_json::to_value(&*s).unwrap();
            for t in v["templates"].as_object_mut().unwrap().values_mut() {
                t["limits"].as_object_mut().unwrap().remove("per_day");
            }
            *s = serde_json::from_value(v).unwrap();
            s.budgets_to_take = true;
        })
        .unwrap();
}

/// `usage.json` written by another program: `used` calls and `extra` allowed in this hour.
fn write_usage(f: &Fx, used: u32, extra: u32) {
    let hour = ferrum_vault::usage::hour_of(std::time::SystemTime::now()).to_string();
    std::fs::write(f.file(ferrum_vault::usage::USAGE_FILE), json!({"keys": {"catalogs": {hour: {"used": used, "extra": extra}}}}).to_string()).unwrap();
}

#[test]
fn a_spent_budget_is_not_lifted_by_an_edit_of_the_file() {
    let mut f = Fx::with(false, catalogs_budget);
    assert_eq!(f.copy().templates["catalogs"].limits.per_day, Some(2), "the copy holds the budget");
    spend(&mut f);
    // the budget removed from connections.json
    f.edit_connections(|t| {
        t["limits"].as_object_mut().unwrap().remove("per_day");
    });
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    assert!(!c.offer_reads_grant);
    // and raised
    f.edit_connections(|t| t["limits"]["per_day"] = json!(1_000_000));
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    assert_eq!(f.server.requests().len(), 2, "nothing more was sent");
}

#[test]
fn a_budget_lowered_in_the_file_applies_at_once() {
    let mut f = Fx::with(false, catalogs_budget);
    ok(f.fetch(get(STAGE, "/prompts")));
    f.edit_connections(|t| t["limits"]["per_day"] = json!(1));
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 1, per_day: 1, more: 1 }));
    assert_eq!(f.server.requests().len(), 1);
}

#[test]
fn the_count_and_what_allow_more_added_are_kept_in_the_vault() {
    let mut f = Fx::with(false, catalogs_budget);
    spend(&mut f);
    // usage.json removed: the count is still the vault's
    std::fs::remove_file(f.file(ferrum_vault::usage::USAGE_FILE)).unwrap();
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget.map(|b| b.used), Some(2));
    // a count of nothing and room for a thousand more, written by another program
    write_usage(&f, 0, 1000);
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    assert_eq!(f.server.requests().len(), 2, "nothing more was sent");
    // Allow More is the user's: this call and one more go, whatever the file says after
    ok(f.decide(c.call, CardDecision::AllowOnce));
    std::fs::remove_file(f.file(ferrum_vault::usage::USAGE_FILE)).unwrap();
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.server.requests().len(), 4);
    write_usage(&f, 0, 1000);
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 4, per_day: 2, more: 2 }));
    // and across a restart
    f.restart();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    std::fs::remove_file(f.file(ferrum_vault::usage::USAGE_FILE)).unwrap();
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 4, per_day: 2, more: 2 }));
}

#[test]
fn a_usage_file_that_counts_more_calls_than_the_vault_is_believed() {
    let mut f = Fx::with(false, catalogs_budget);
    write_usage(&f, 2, 0);
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget.map(|b| b.used), Some(2));
    assert!(f.server.requests().is_empty());
}

#[test]
fn a_copy_written_without_budgets_takes_the_files_budget_when_the_vault_opens() {
    let mut f = Fx::with(false, catalogs_budget);
    copy_without_budgets(&f);
    // until then the file's budget is the one that applies
    spend(&mut f);
    assert!(card(f.fetch(get(STAGE, "/prompts"))).budget.is_some());
    f.restart();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(f.copy().templates["catalogs"].limits.per_day, Some(2), "the copy took the file's budget");
    f.edit_connections(|t| {
        t["limits"].as_object_mut().unwrap().remove("per_day");
    });
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    assert_eq!(f.server.requests().len(), 2);
}

#[test]
fn saving_the_key_changes_the_budget_the_copy_holds() {
    let mut f = Fx::with(false, catalogs_budget);
    spend(&mut f);
    assert!(card(f.fetch(get(STAGE, "/prompts"))).budget.is_some());
    let origin = f.server.origin();
    let save = |v: Value| Command::SaveTemplate { based_on: None, template: template(v), ca_seen: None, seen: None, replaces: Some("catalogs".into()) };
    // raised to three in the key's form
    let mut v = catalogs(&origin);
    v["limits"]["per_day"] = json!(3);
    f.run(save(v)).unwrap();
    assert_eq!(f.copy().templates["catalogs"].limits.per_day, Some(3));
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 3, per_day: 3, more: 3 }));
    // and removed
    f.run(save(catalogs(&origin))).unwrap();
    assert_eq!(f.copy().templates["catalogs"].limits.per_day, None);
    ok(f.fetch(get(STAGE, "/prompts")));
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.server.requests().len(), 5);
}

#[test]
fn a_call_of_a_key_without_a_budget_writes_nothing_to_the_vault() {
    let mut f = Fx::with(false, catalogs);
    let before = std::fs::read(f.file("vault.bin")).unwrap();
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(std::fs::read(f.file("vault.bin")).unwrap(), before);
    // while a counted call is written there
    drop(f);
    let mut f = Fx::with(false, catalogs_budget);
    let before = std::fs::read(f.file("vault.bin")).unwrap();
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_ne!(std::fs::read(f.file("vault.bin")).unwrap(), before);
}

#[test]
fn a_call_the_vault_cannot_count_is_not_sent() {
    let mut f = Fx::with(false, catalogs_budget);
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    ok(f.fetch(get(STAGE, "/prompts")));
    test_fail_vault_writes(&root, true);
    assert_eq!(err(f.fetch(get(STAGE, "/prompts"))), ("denied".to_string(), NOT_COUNTED.to_string()));
    assert_eq!(f.server.requests().len(), 1, "nothing was sent");
    test_fail_vault_writes(&root, false);
    // the refused call took nothing off the budget
    ok(f.fetch(get(STAGE, "/prompts")));
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    // nor does Allow More send a call it cannot count
    test_fail_vault_writes(&root, true);
    assert_eq!(err(f.decide(c.call, CardDecision::AllowOnce)), ("denied".to_string(), NOT_COUNTED.to_string()));
    test_fail_vault_writes(&root, false);
    assert_eq!(f.server.requests().len(), 2);
    assert_eq!(card(f.fetch(get(STAGE, "/prompts"))).budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    // a key without a budget is sent as before
    drop(f);
    let mut f = Fx::with(false, catalogs);
    test_fail_vault_writes(&f.cfg.join(ferrum_vault::store::DIR_NAME), true);
    ok(f.fetch(get(STAGE, "/prompts")));
    test_fail_vault_writes(&f.cfg.join(ferrum_vault::store::DIR_NAME), false);
}

fn hour_now() -> u64 {
    ferrum_vault::usage::hour_of(std::time::SystemTime::now())
}

/// Another window sends the key's last call between this window's look at the budget and its
/// count: the count, taken from the file under its lock, finds no room, and the call waits on
/// the card instead of going out past the budget.
#[test]
fn a_budget_another_window_spends_meanwhile_asks_instead_of_sending() {
    let mut f = Fx::with(false, catalogs_budget);
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    ok(f.fetch(get(STAGE, "/prompts")));
    let there = root.clone();
    test_before_vault_write(
        &root,
        Box::new(move || {
            let mut other = VaultFile::open(&there, Unlock::Passphrase(&sv(PASS))).unwrap();
            other.edit_usage(|u| u.count("catalogs", hour_now())).unwrap();
        }),
    );
    let c = card(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(c.budget, Some(Budget { used: 2, per_day: 2, more: 2 }));
    assert_eq!(f.server.requests().len(), 1, "nothing was sent past the budget");
    assert_eq!(f.vault().usage().used("catalogs", hour_now()), 2, "and nothing was counted for it");
    // the user's Allow More sends it, counted
    ok(f.decide(c.call, CardDecision::AllowOnce));
    assert_eq!(f.vault().usage().used("catalogs", hour_now()), 3);
}

/// A call refused because too many requests are running is not counted.
#[test]
fn a_call_refused_while_too_many_requests_run_is_not_counted() {
    let mut f = Fx::with(false, |o| {
        let mut v = catalogs(o);
        v["limits"]["per_day"] = json!(100);
        v
    });
    let slow = || json!({"connection": STAGE, "method": "GET", "path": "/slow", "query": {"ms": 700}});
    let ids: Vec<u64> = (0..MAX_FETCHES).map(|_| f.s.send(Fx::call(Some("/w"), ChatMode::Asking, slow()))).collect();
    assert_eq!(err(f.fetch(get(STAGE, "/prompts"))).0, "rate_limited");
    let mut left = ids;
    while !left.is_empty() {
        if let Event::Finished { id, result } = f.rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            assert!(matches!(result, Ok(Outcome::Hub(HubReply::Result(_)))), "{result:?}");
            left.retain(|i| *i != id);
        }
    }
    assert_eq!(f.vault().usage().used("catalogs", hour_now()), MAX_FETCHES as u32, "only the calls that were sent");
}

/// The vault folder's write lock is held (another window is in the middle of a change that
/// waits for the user): a call of a budgeted key is refused as not counted after a short wait,
/// the service goes on, and the call goes out once the lock is free.
#[test]
fn a_count_does_not_wait_for_ever_behind_another_windows_write() {
    let mut f = Fx::with(false, catalogs_budget);
    let lock = std::fs::File::options().read(true).write(true).open(f.file("vault.lock")).unwrap();
    lock.lock().unwrap();
    let t = Instant::now();
    assert_eq!(err(f.fetch(get(STAGE, "/prompts"))), ("denied".to_string(), NOT_COUNTED.to_string()));
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    assert!(f.server.requests().is_empty());
    lock.unlock().unwrap();
    ok(f.fetch(get(STAGE, "/prompts")));
    assert_eq!(f.vault().usage().used("catalogs", hour_now()), 1);
}
