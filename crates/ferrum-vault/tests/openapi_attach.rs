//! Attaching an OpenAPI document. A file is
//! read once on the service thread (a regular file, at most 16 MiB); a URL is fetched once on an
//! engine worker (no redirect, 16 MiB, text only, 30 s, a cancel flag), with a connection's keys
//! only when the user names one of the template's sealed instances and the URL is under that
//! instance's sealed base URL. The body is masked, then reduced on a worker; the reduced
//! document is stored as `openapi/<template>.json` and its digest sealed in the copy. Only the
//! user's commands attach, remove or fetch a document: never an agent's call, never by itself.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use base64::Engine as _;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub::{self, Route, ToolCall};
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore};
use ferrum_vault::model::{Connections, Instance, Reference, Template};
use ferrum_vault::openapi::{self, sha256_hex};
use ferrum_vault::seal::Sealed;
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::*;
use ferrum_vault::vault_file::{KdfParams, Unlock, VaultFile};
use serde_json::{Value, json};

const PASS: &str = "correct horse battery staple";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
const ENVS: [&str; 3] = ["stage", "tst", "prod"];
const STAGE: &str = "catalogs/catalog/stage";
const NOT_UNDER: &str = "the document URL is not under this connection's base URL";
const TOO_LARGE: &str = "The OpenAPI document is larger than 16 MiB.";
const NOT_JSON: &str = "Ferrum reads OpenAPI documents in JSON. Convert this one to JSON first.";
const CHANGED: &str = "The vault's files were changed outside Ferrum. Review them first: confirm the changes or restore the confirmed settings."; // (the refusal offers both answers)
const USERINFO: &str = "the document URL may not contain a user name or password";
const PLAIN_HTTP: &str = "plain http is allowed only for localhost or a loopback address, unless the template allows it";
const SECRET_IN_URL: &str = "the document URL contains a stored secret";
const NOT_REGULAR: &str = "the OpenAPI document must be a regular file";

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

/// The keys of environment `n` (1 stage, 2 tst, 3 prod), each holding the leak oracle, with
/// characters that percent-encoding and JSON escaping change.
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
                assert!(!text.contains(&needle), "{what} holds a form of a key ({needle})");
            }
        }
    }
    assert!(!text.contains("zq7canary"), "{what} holds the leak oracle");
}

fn catalogs(origin: &str) -> Value {
    json!({
        "name": "catalogs",
        "description": "Catalog services",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "fixed_headers": {"X-Team": "core"},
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

fn ok(r: HubReply) -> Value {
    match r {
        HubReply::Result(v) => v,
        HubReply::NeedsCard(c) => panic!("expected a result, got a card: {c:?}"),
        HubReply::Error { code, message } => panic!("expected a result, got {code}: {message}"),
    }
}

fn config(cfg: &Path, ks: Arc<dyn KeyStore>) -> ServiceConfig {
    ServiceConfig { config_dir: cfg.to_path_buf(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None } // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
}

/// The answer of an attach: the operations and the cut note, or the failure's message.
fn attached(r: Result<Outcome, Failure>) -> (usize, Option<String>) {
    match r {
        Ok(Outcome::OpenApi { operations, cut }) => (operations, cut),
        other => panic!("expected an attached document, got {other:?}"),
    }
}

fn refused(r: Result<Outcome, Failure>) -> String {
    match r {
        Err(f) => f.message,
        Ok(o) => panic!("expected a refusal, got {o:?}"),
    }
}

struct Fx {
    _g: MutexGuard<'static, ()>,
    d: tempfile::TempDir,
    cfg: PathBuf,
    server: FakeServer,
    other: FakeServer,
    s: Service,
    rx: Receiver<Event>,
    /// `Finished` events of other commands seen while waiting for one.
    done: HashMap<u64, Result<Outcome, Failure>>,
}

impl Fx {
    /// A passphrase vault, unlocked, with `catalogs` (project `catalog`, three environments,
    /// keys for each) on for "/w", saved through the service (so sealed).
    fn new() -> Fx {
        Fx::with(catalogs)
    }

    fn with(t: impl FnOnce(&str) -> Value) -> Fx {
        let g = serial();
        let other = FakeServer::start(Script::default()).unwrap();
        let mut script = Script { other_origin: Some(other.origin()), ..Script::default() };
        for (n, e) in ENVS.iter().enumerate() {
            script.keys.insert(format!("catalog/{e}"), basic(n + 1));
        }
        let server = FakeServer::start(script).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let ks = Arc::new(MemoryKeyStore::unavailable("no keyring"));
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let (s, rx) = Service::start(config(&cfg, ks), Arc::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        }));
        let mut f = Fx { _g: g, d, cfg, server, other, s, rx, done: HashMap::new() };
        f.run(Command::Load).unwrap();
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        f.run(Command::SaveTemplate { based_on: None, template: template(t(&f.server.origin())), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        for (n, e) in ENVS.iter().enumerate() {
            let secrets = keys(n + 1).iter().map(|(f, v)| (f.clone(), sv(v))).collect();
            let i = Instance::new(&reference(&format!("catalogs/catalog/{e}")));
            f.run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
        }
        f.run(Command::SetFolder { folder: "/w".into(), template: "catalogs".into(), seen: None, on: true }).unwrap();
        f
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        self.wait(id)
    }

    fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
        if let Some(r) = self.done.remove(&id) {
            return r;
        }
        loop {
            match self.rx.recv_timeout(Duration::from_secs(60)).expect("no event within 60 s") {
                Event::Finished { id: got, result } if got == id => return result,
                Event::Finished { id: got, result } => {
                    self.done.insert(got, result);
                }
                _ => {}
            }
        }
    }

    fn attach(&mut self, source: OpenApiSource) -> Result<Outcome, Failure> {
        self.run(Command::AttachOpenApi { template: "catalogs".into(), source })
    }

    fn attach_url(&mut self, url: &str, keys_of: Option<&str>) -> Result<Outcome, Failure> {
        self.attach(OpenApiSource::Url { url: url.to_string(), keys_of: keys_of.map(reference) })
    }

    fn attach_file(&mut self, p: &Path) -> Result<Outcome, Failure> {
        self.attach(OpenApiSource::File(p.to_path_buf()))
    }

    fn hub(&mut self, name: &str, args: Value) -> HubReply {
        let call = HubCall { chat: "chat-1".into(), who: "Claude Code".into(), turn: 1, folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool: tool(name, args) }; // The new turn member (every call states its window; an editor window here)
        match self.run(Command::HubCall(Box::new(call))) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("a hub call answers with Outcome::Hub, got {other:?}"),
        }
    }

    fn describe(&mut self) -> Value {
        ok(self.hub("describe_connection", json!({"template": "catalogs"})))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME).join(name)
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }

    fn doc_path(&self, t: &str) -> PathBuf {
        openapi::path(&self.root(), t).unwrap()
    }

    fn conns(&self) -> Connections {
        serde_json::from_slice(&std::fs::read(self.file("connections.json")).unwrap()).unwrap()
    }

    fn copy(&self) -> Sealed {
        VaultFile::open(&self.root(), Unlock::Passphrase(&sv(PASS))).unwrap().sealed().cloned().unwrap_or_default()
    }

    /// A document file in the test's directory.
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.d.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    /// Every request either fake server received, as "METHOD target".
    fn sent(&self) -> Vec<String> {
        self.server.requests().iter().chain(self.other.requests().iter()).map(|r| format!("{} {}", r.method, r.target)).collect()
    }
}

fn fixture() -> Vec<u8> {
    std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/openapi-prompts.json")).unwrap()
}

fn two_ops() -> Vec<u8> {
    serde_json::to_vec(&json!({"openapi": "3.0.0", "info": {"title": "t", "version": "1"}, "paths": {
        "/a": {"get": {"summary": "read a", "responses": {"200": {"description": "ok"}}}},
        "/b": {"post": {"summary": "write b", "responses": {"201": {"description": "ok"}}}}
    }}))
    .unwrap()
}

/// `describe_connection` gives no document: `"openapi": null` and nothing of one.
fn no_document(v: &Value) {
    assert_eq!(v.get("openapi"), Some(&Value::Null), "{v}");
    assert!(v.get("operations").is_none() && v.get("operation").is_none(), "{v}");
}

/// The operations `describe_connection` lists.
fn ops(v: &Value) -> Vec<String> {
    v["operations"].as_array().unwrap_or_else(|| panic!("no operations: {v}")).iter().map(|o| o["op"].as_str().unwrap().to_string()).collect()
}

// ----------------------------------------------------------------------------- files

#[test]
fn a_file_is_reduced_and_attached() {
    let mut f = Fx::new();
    let bytes = fixture();
    let want = openapi::reduce(&bytes).unwrap();
    let p = f.write("prompts.json", &bytes);
    let (n, cut) = attached(f.attach_file(&p));
    assert_eq!((n, cut), (want.operations.len(), want.cut_note()));
    let v = f.describe();
    assert_eq!(ops(&v).len(), want.operations.len().min(openapi::OPS_PER_PAGE));
    let t = f.conns().templates.into_iter().find(|t| t.name == "catalogs").unwrap();
    let o = t.openapi.expect("connections.json names the document");
    assert_eq!(o.source, p.display().to_string());
    assert_eq!(o.operations, Some(want.operations.len() as u64));
    assert!(o.fetched.is_some());
    // An invalid template name is refused before anything is read.
    let r = f.run(Command::AttachOpenApi { template: "Not A Name".into(), source: OpenApiSource::File(p) });
    assert_eq!(refused(r), "Not A Name is not a valid template name");
    assert!(f.sent().is_empty(), "a file attach sends nothing");
}

#[cfg(unix)]
#[test]
fn a_fifo_or_device_is_refused() {
    let mut f = Fx::new();
    let fifo = f.d.path().join("doc.fifo");
    let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let at = Instant::now();
    assert_eq!(refused(f.attach_file(&fifo)), NOT_REGULAR);
    assert!(at.elapsed() < Duration::from_secs(5), "the service waited on the FIFO");
    assert_eq!(refused(f.attach_file(Path::new("/dev/zero"))), NOT_REGULAR);
    // The service thread is not blocked: a second command answers.
    no_document(&f.describe());
    assert!(!f.doc_path("catalogs").exists());
}

#[test]
fn yaml_is_refused_with_the_reason() {
    let mut f = Fx::new();
    let p = f.write("doc.yaml", b"openapi: 3.0.3\ninfo:\n  title: t\n  version: '1'\npaths: {}\n");
    assert_eq!(refused(f.attach_file(&p)), NOT_JSON);
    let url = format!("{}/openapi.yaml", f.server.origin());
    assert_eq!(refused(f.attach_url(&url, None)), NOT_JSON);
    assert!(!f.doc_path("catalogs").exists());
    assert!(f.conns().templates[0].openapi.is_none());
}

// ----------------------------------------------------------------------------- URLs

#[test]
fn a_url_without_keys_sends_no_credential() {
    let mut f = Fx::new();
    let url = format!("{}/openapi.json", f.server.origin());
    assert_eq!(attached(f.attach_url(&url, None)), (2, None));
    let got = f.server.requests();
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].method.as_str(), got[0].target.as_str()), ("GET", "/openapi.json"));
    assert_eq!(got[0].header("authorization"), None, "no key without the user's choice");
    assert_eq!(got[0].header("x-team"), None, "no template header either");
    assert_eq!(ops(&f.describe()), ["POST /items", "GET /prompts"]);
    // Under the base URL but without the keys choice: still no key (the fake answers 401).
    let under = format!("{}/p/catalog/stage/openapi.json", f.server.origin());
    assert_eq!(refused(f.attach_url(&under, None)), "the document URL answered with status 401");
    assert_eq!(f.server.requests()[1].header("authorization"), None);
    // The stored source is the URL, for Refresh; the keys choice is not stored.
    let o = f.conns().templates[0].openapi.clone().unwrap();
    assert_eq!(o.source, url);
}

#[test]
fn keys_only_under_the_base_url() {
    let mut f = Fx::new();
    let origin = f.server.origin();
    // Under the instance's sealed base: the stage keys go, to that URL only.
    let under = format!("{origin}/p/catalog/stage/openapi.json");
    assert_eq!(attached(f.attach_url(&under, Some(STAGE))).0, 2);
    let got = f.server.requests();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].target, "/p/catalog/stage/openapi.json");
    assert_eq!(got[0].header("authorization"), Some(basic(1).as_str()));
    assert_eq!(got[0].header("x-team"), Some("core"));
    let port = f.server.port();
    let other_port = f.other.port();
    let refusals = [
        // another port (another server)
        (format!("http://127.0.0.1:{other_port}/p/catalog/stage/openapi.json"), NOT_UNDER),
        // another host spelling for the same address is another host
        (format!("http://localhost:{port}/p/catalog/stage/openapi.json"), NOT_UNDER),
        // dot segments, plain and percent-encoded
        (format!("{origin}/p/catalog/stage/../../admin"), NOT_UNDER),
        (format!("{origin}/p/catalog/stage/%2e%2e/%2E%2E/admin"), NOT_UNDER),
        (format!("{origin}/p/catalog/stage/%2fadmin"), NOT_UNDER),
        // the base path is a boundary: a sibling, the base itself, the origin's root
        (format!("{origin}/p/catalog/stagex/openapi.json"), NOT_UNDER),
        (format!("{origin}/p/catalog/stage"), NOT_UNDER),
        (format!("{origin}/openapi.json"), NOT_UNDER),
        // another environment's base with stage's keys
        (format!("{origin}/p/catalog/tst/openapi.json"), NOT_UNDER),
        // user info and a fragment, whatever the keys
        (format!("http://user@127.0.0.1:{port}/p/catalog/stage/openapi.json"), USERINFO),
        (format!("http://user:pw@127.0.0.1:{port}/p/catalog/stage/openapi.json"), USERINFO),
        (format!("http://@127.0.0.1:{port}/p/catalog/stage/openapi.json"), USERINFO),
    ];
    for (url, why) in &refusals {
        assert_eq!(refused(f.attach_url(url, Some(STAGE))), *why, "{url}");
    }
    assert_eq!(refused(f.attach_url(&format!("{under}#x"), Some(STAGE))), "the document URL may not have a fragment");
    // The keys of an instance that is not sealed, or of another template.
    assert!(refused(f.attach_url(&under, Some("catalogs/catalog/qa"))).contains("catalogs/catalog/qa"));
    assert_eq!(refused(f.attach_url(&under, Some("other/stage"))), "keys can come only from an instance of catalogs");
    assert_eq!(f.server.requests().len(), 1, "nothing more was sent: {:?}", f.sent());
    assert!(f.other.requests().is_empty(), "nothing went to the other server");
}

#[test]
fn a_secret_in_the_document_url_is_refused() {
    let mut f = Fx::new();
    let origin = f.server.origin();
    for n in 1..=3 {
        for (_, k) in keys(n) {
            let enc = ferrum_vault::engine::url::encode_component(&k);
            for url in [format!("{origin}/openapi.json?k={enc}"), format!("{origin}/openapi.json?k={}", enc.to_lowercase())] {
                let why = refused(f.attach_url(&url, None));
                assert_eq!(why, SECRET_IN_URL);
                assert_no_needle("the refusal", &why);
                let why = refused(f.attach_url(&url.replace("/openapi.json", "/p/catalog/stage/openapi.json"), Some(STAGE)));
                assert!(why == SECRET_IN_URL || why == NOT_UNDER, "{why}");
            }
        }
    }
    assert!(f.sent().is_empty(), "nothing was sent: {:?}", f.sent());
    assert!(!f.doc_path("catalogs").exists());
}

#[test]
fn no_redirect_and_no_second_host() {
    let mut f = Fx::new();
    let origin = f.server.origin();
    for path in ["/redirect/other", "/redirect/307", "/redirect/same"] {
        let why = refused(f.attach_url(&format!("{origin}{path}"), None));
        assert!(why.starts_with("the document URL answered with a redirect (status 3"), "{why}");
        assert!(!why.contains("127.0.0.1"), "the target is not repeated: {why}");
        let why = refused(f.attach_url(&format!("{origin}/p/catalog/stage{path}"), Some(STAGE)));
        assert!(why.starts_with("the document URL answered with a redirect"), "{why}");
    }
    assert!(f.other.requests().is_empty(), "nothing reached the second host");
    assert!(f.server.requests().iter().all(|r| !r.target.ends_with("/echo")), "no redirect was followed: {:?}", f.sent());
    assert_eq!(f.server.requests().len(), 6);
}

#[test]
fn an_over_large_document_is_refused() {
    let mut f = Fx::new();
    let p = f.write("big.json", &vec![b' '; openapi::MAX_DOCUMENT_BYTES + 1]);
    assert_eq!(refused(f.attach_file(&p)), TOO_LARGE);
    let url = format!("{}/big?bytes={}", f.server.origin(), openapi::MAX_DOCUMENT_BYTES + 1);
    assert_eq!(refused(f.attach_url(&url, None)), TOO_LARGE);
    assert!(!f.doc_path("catalogs").exists());
}

#[test]
fn a_slow_document_does_not_block_the_service() {
    let mut f = Fx::new();
    let slow = f.s.send(Command::AttachOpenApi { template: "catalogs".into(), source: OpenApiSource::Url { url: format!("{}/slow?ms=5000", f.server.origin()), keys_of: None } });
    let at = Instant::now();
    let v = ok(f.hub("list_connections", json!({})));
    assert!(at.elapsed() < Duration::from_millis(500), "the list waited {:?} for the document", at.elapsed());
    assert_eq!(v["templates"][0]["name"], "catalogs");
    // A second attach while one runs is refused, not queued.
    let busy = refused(f.attach_file(Path::new("/nonexistent.json")));
    assert_eq!(busy, "An OpenAPI document is being attached already; wait for it to finish.");
    // "slow" is not JSON.
    assert_eq!(refused(f.wait(slow)), NOT_JSON);
}

#[test]
fn a_lock_cancels_a_running_fetch() {
    let mut f = Fx::new();
    let slow = f.s.send(Command::AttachOpenApi { template: "catalogs".into(), source: OpenApiSource::Url { url: format!("{}/slow?ms=3000", f.server.origin()), keys_of: None } });
    let at = Instant::now();
    f.run(Command::Lock).unwrap();
    let r = f.wait(slow);
    assert!(matches!(&r, Err(e) if e.code == FailureCode::VaultLocked), "{r:?}");
    assert!(at.elapsed() < Duration::from_secs(2), "answered at the Lock, not when the body came");
    // Its body, when it comes, stores nothing.
    std::thread::sleep(Duration::from_millis(3500));
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(!f.doc_path("catalogs").exists());
    no_document(&f.describe());
}

#[test]
fn an_echoed_key_in_a_document_is_masked() {
    let mut f = Fx::new();
    let url = format!("{}/p/catalog/stage/openapi.json", f.server.origin());
    attached(f.attach_url(&url, Some(STAGE)));
    let stored = std::fs::read_to_string(f.doc_path("catalogs")).unwrap();
    assert!(stored.contains("[masked:catalogs/catalog/stage#"), "the echo was kept, masked");
    assert_no_needle("the stored document", &stored);
    let describe = f.describe();
    assert_no_needle("describe_connection", &describe.to_string());
    let conns = std::fs::read_to_string(f.file("connections.json")).unwrap();
    assert_no_needle("connections.json", &conns);
    // A file is masked the same way (a document saved from a response that echoed a key).
    let [(_, u), (_, p)] = keys(2);
    let doc = json!({"openapi": "3.0.0", "info": {"title": "t", "version": "1"}, "paths": {"/a": {"get": {"summary": format!("{u} {p} {}", basic(2)), "responses": {}}}}});
    let file = f.write("echo.json", &serde_json::to_vec(&doc).unwrap());
    attached(f.attach_file(&file));
    let stored = std::fs::read_to_string(f.doc_path("catalogs")).unwrap();
    assert!(stored.contains("[masked:catalogs/catalog/tst#"), "the file's keys were masked");
    assert_no_needle("the stored document", &stored);
}

/// A key written with `\uXXXX` escapes is in no byte form the masker lists;
/// the reducer's parse decodes it. The decoded strings are masked before anything is stored:
/// in a description, a summary, a member name and an example.
#[test]
fn a_key_in_json_escapes_is_masked_once_decoded() {
    let mut f = Fx::new();
    let [(_, u), (_, p)] = keys(1);
    let (eu, ep) = (ferrum_vault::fake_http::escape_all(&u), ferrum_vault::fake_http::escape_all(&p));
    let doc = format!(
        r#"{{"openapi":"3.0.0","info":{{"title":"t","version":"1"}},"paths":{{"/a":{{"get":{{"summary":"s {ep}","responses":{{"200":{{"description":"d","content":{{"application/json":{{"example":"{eu}"}}}}}}}}}}}}}},"components":{{"schemas":{{"S":{{"type":"object","description":"x {ep}","properties":{{"{eu}":{{"type":"string","example":"{ep}"}}}}}}}}}}}}"#
    );
    assert!(serde_json::from_str::<Value>(&doc).is_ok(), "the fixture is JSON");
    let file = f.write("escaped.json", doc.as_bytes());
    attached(f.attach_file(&file));
    let stored = std::fs::read_to_string(f.doc_path("catalogs")).unwrap();
    assert!(stored.contains("[masked:catalogs/catalog/stage#"), "the decoded keys were masked");
    assert_no_needle("the stored document", &stored);
    let parsed: Value = serde_json::from_str(&stored).unwrap();
    assert_no_needle("the stored document, parsed", &format!("{parsed:#}"));
    let index = f.describe();
    assert_no_needle("describe_connection", &index.to_string());
    let one = ok(f.hub("describe_connection", json!({"template": "catalogs", "operation": "GET /a"})));
    assert_no_needle("describe_connection's operation", &one.to_string());
    // A failure quotes nothing of the document.
    let bad = f.write("bad.json", format!(r#"{{"openapi":"2.0","info":{{"title":"{ep}"}}}}"#).as_bytes());
    assert_no_needle("the refusal", &refused(f.attach_file(&bad)));
}

/// A fetch that sends a connection's keys leaves one call-log line (who
/// `you`, why `OpenAPI document`, the path as the log masks it); a keyless one leaves none.
#[test]
fn a_keyed_document_fetch_is_logged() {
    let mut f = Fx::new();
    let log = |f: &mut Fx| match f.run(Command::ReadLog { template: "catalogs".into(), project: None, environment: None, last: 100 }) {
        Ok(Outcome::Log(l)) => l,
        other => panic!("{other:?}"),
    };
    let before = log(&mut f).len();
    attached(f.attach_url(&format!("{}/openapi.json", f.server.origin()), None));
    assert_eq!(log(&mut f).len(), before, "a keyless fetch is not logged");
    attached(f.attach_url(&format!("{}/p/catalog/stage/openapi.json?v=1", f.server.origin()), Some(STAGE)));
    let lines = log(&mut f);
    assert_eq!(lines.len(), before + 1, "{lines:?}");
    let line = lines.last().unwrap();
    for part in [STAGE, "GET", "/openapi.json?v=", "200", "you", "OpenAPI document"] {
        assert!(line.contains(part), "{part} missing from {line}");
    }
    assert!(!line.contains("v=1"), "query values are not kept: {line}");
    assert_no_needle("the call log", &lines.join("\n"));
}

#[test]
fn a_binary_document_is_refused() {
    let mut f = Fx::new();
    let url = format!("{}/binary", f.server.origin());
    assert_eq!(refused(f.attach_url(&url, None)), "the document is not text (image/png)");
    assert!(!f.doc_path("catalogs").exists());
}

#[test]
fn a_locked_vault_or_plain_http_is_refused_before_anything_is_sent() {
    let mut f = Fx::new();
    // plain http to a host that is not loopback, the template without allow_http
    assert_eq!(refused(f.attach_url("http://docs.example.invalid/openapi.json", None)), PLAIN_HTTP);
    assert_eq!(refused(f.attach_url("ftp://docs.example.invalid/openapi.json", None)), "the document URL must start with https://");
    f.run(Command::Lock).unwrap();
    let url = format!("{}/openapi.json", f.server.origin());
    let r = f.attach_url(&url, None);
    assert!(matches!(&r, Err(e) if e.code == FailureCode::VaultLocked && e.message == UNLOCK_TO_CHANGE), "{r:?}");
    let p = f.write("doc.json", &two_ops());
    let r = f.attach_file(&p);
    assert!(matches!(&r, Err(e) if e.code == FailureCode::VaultLocked), "{r:?}");
    assert!(matches!(f.run(Command::RemoveOpenApi { template: "catalogs".into() }), Err(e) if e.code == FailureCode::VaultLocked));
    assert!(f.sent().is_empty(), "nothing was sent: {:?}", f.sent());
    assert!(!f.doc_path("catalogs").exists());
}

// ----------------------------------------------------------------------------- the template

#[test]
fn remove_and_rename_follow_the_template() {
    let mut f = Fx::new();
    let p = f.write("doc.json", &two_ops());
    attached(f.attach_file(&p));
    // Remove: the file, the field and the copy's digest go; describe has no document.
    f.run(Command::RemoveOpenApi { template: "catalogs".into() }).unwrap();
    assert!(!f.doc_path("catalogs").exists());
    assert!(f.conns().templates[0].openapi.is_none());
    assert!(f.copy().templates["catalogs"].openapi.is_none());
    no_document(&f.describe());
    // Rename: the document moves with the template, still matching the copy.
    attached(f.attach_file(&p));
    let sha = f.copy().templates["catalogs"].openapi.clone().unwrap().sha256.unwrap();
    f.run(Command::RenameTemplate { from: "catalogs".into(), seen: None, to: "boroughs".into() }).unwrap();
    assert!(!f.doc_path("catalogs").exists());
    assert_eq!(sha256_hex(&std::fs::read(f.doc_path("boroughs")).unwrap()), sha);
    assert_eq!(f.copy().templates["boroughs"].openapi.clone().unwrap().sha256.as_deref(), Some(sha.as_str()));
    let v = ok(f.hub("describe_connection", json!({"template": "boroughs"})));
    assert_eq!(ops(&v), ["GET /a", "POST /b"]);
    // Duplicate: the copy gets its own document (the same bytes).
    f.run(Command::DuplicateTemplate { from: "boroughs".into(), seen: None, to: "wards".into() }).unwrap();
    assert_eq!(sha256_hex(&std::fs::read(f.doc_path("wards")).unwrap()), sha);
    // Delete: the document goes with the template; one saved later under the name has none.
    f.run(Command::DeleteTemplate { name: "boroughs".into() }).unwrap();
    assert!(!f.doc_path("boroughs").exists());
    assert!(f.doc_path("wards").exists(), "the duplicate keeps its own");
    let mut t = catalogs(&f.server.origin());
    t["name"] = json!("boroughs");
    f.run(Command::SaveTemplate { based_on: None, template: template(t), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    f.run(Command::SetFolder { folder: "/w".into(), template: "boroughs".into(), seen: None, on: true }).unwrap();
    no_document(&ok(f.hub("describe_connection", json!({"template": "boroughs"}))));
}

#[test]
fn attach_is_refused_while_files_were_changed_outside() {
    let mut f = Fx::new();
    let mut c = f.conns();
    c.templates[0].base_url = format!("{}/q/{{project}}/{{env}}", f.other.origin());
    std::fs::write(f.file("connections.json"), serde_json::to_vec_pretty(&c).unwrap()).unwrap();
    let before = std::fs::read(f.file("connections.json")).unwrap();
    let url = format!("{}/openapi.json", f.server.origin());
    assert_eq!(refused(f.attach_url(&url, None)), CHANGED);
    let p = f.write("doc.json", &two_ops());
    assert_eq!(refused(f.attach_file(&p)), CHANGED);
    assert_eq!(refused(f.run(Command::RemoveOpenApi { template: "catalogs".into() })), CHANGED);
    assert!(f.sent().is_empty(), "nothing fetched");
    assert!(!f.doc_path("catalogs").exists(), "nothing written");
    assert_eq!(std::fs::read(f.file("connections.json")).unwrap(), before);
}

#[test]
fn a_keyed_fetch_uses_the_sealed_copy() {
    let mut f = Fx::new();
    let origin = f.server.origin();
    // The file says another (plain http) base and allow_http; saves are let through (test
    // hook) to show the fetch is judged by the copy all the same.
    f.run(Command::TestSkipChangedCheck { on: true }).unwrap();
    let mut c = f.conns();
    c.templates[0].base_url = "http://docs.example.invalid/p/{project}/{env}".into();
    c.templates[0].allow_http = true;
    std::fs::write(f.file("connections.json"), serde_json::to_vec_pretty(&c).unwrap()).unwrap();
    // The file's base: not the sealed one, so no keys; and plain http is not allowed by the copy.
    assert_eq!(refused(f.attach_url("http://docs.example.invalid/p/catalog/stage/openapi.json", Some(STAGE))), NOT_UNDER);
    assert_eq!(refused(f.attach_url("http://docs.example.invalid/openapi.json", None)), PLAIN_HTTP);
    assert!(f.sent().is_empty());
    // The sealed base still takes the keys.
    attached(f.attach_url(&format!("{origin}/p/catalog/stage/openapi.json"), Some(STAGE)));
    let got = f.server.requests();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].header("authorization"), Some(basic(1).as_str()));
    assert!(f.other.requests().is_empty());
}

#[test]
fn the_document_is_reduced_on_a_worker() {
    let mut f = Fx::new();
    // About 15 MiB: many small schemas, each walked by the reducer.
    let mut schemas = serde_json::Map::new();
    let mut i = 0;
    let mut size = 0;
    while size < 15 << 20 {
        let s = json!({"type": "object", "description": "a thing", "properties": {"a": {"type": "string"}, "b": {"type": "integer"}, "c": {"type": "array", "items": {"type": "string"}}}});
        size += s.to_string().len() + 16;
        schemas.insert(format!("S{i}"), s);
        i += 1;
    }
    let doc = json!({"openapi": "3.0.0", "info": {"title": "big", "version": "1"}, "paths": {"/a": {"get": {"summary": "a", "responses": {}}}}, "components": {"schemas": schemas}});
    let bytes = serde_json::to_vec(&doc).unwrap();
    assert!(bytes.len() < openapi::MAX_DOCUMENT_BYTES && bytes.len() > 14 << 20, "{}", bytes.len());
    let p = f.write("big.json", &bytes);
    let id = f.s.send(Command::AttachOpenApi { template: "catalogs".into(), source: OpenApiSource::File(p) });
    let at = Instant::now();
    ok(f.hub("list_connections", json!({})));
    assert!(at.elapsed() < Duration::from_millis(500), "the list waited {:?} for the reducer", at.elapsed());
    assert_eq!(attached(f.wait(id)).0, 1);
}

#[test]
fn the_copy_holds_the_documents_digest() {
    let mut f = Fx::new();
    let p = f.write("doc.json", &two_ops());
    attached(f.attach_file(&p));
    let file = std::fs::read(f.doc_path("catalogs")).unwrap();
    let sealed = f.copy().templates["catalogs"].openapi.clone().unwrap();
    let named = f.conns().templates[0].openapi.clone().unwrap();
    assert_eq!(sealed.sha256.as_deref(), Some(sha256_hex(&file).as_str()));
    assert_eq!(named.sha256, sealed.sha256);
    // The copy keeps the digest and the source (the source is sealed, was "").
    assert_eq!((sealed.source.as_str(), sealed.fetched.clone(), sealed.operations), (p.display().to_string().as_str(), None, None)); // Was ""
    assert_eq!(named.operations, Some(2));
    f.run(Command::RemoveOpenApi { template: "catalogs".into() }).unwrap();
    assert!(f.copy().templates["catalogs"].openapi.is_none());
    assert!(f.conns().templates[0].openapi.is_none());
    // The stored file rewritten afterwards is no document.
    attached(f.attach_file(&p));
    let planted = openapi::reduce(&fixture()).unwrap();
    openapi::save(&f.root(), "catalogs", &planted).unwrap();
    no_document(&f.describe());
}

/// The drift list as the service builds it now (no instance rows differ in these tests).
fn drift_now(f: &Fx) -> Vec<ferrum_vault::seal::Drift> {
    let dir = ferrum_vault::store::VaultDir::open(&f.cfg, &MemoryKeyStore::new()).unwrap();
    ferrum_vault::seal::drift(&dir.load_connections().unwrap(), &dir.load_folders().unwrap(), Some(&f.copy()), None, &|_| None)
}

#[test]
fn a_source_edited_outside_is_drift_until_reviewed() {
    let mut f = Fx::new();
    let p = f.write("doc.json", &two_ops());
    attached(f.attach_file(&p));
    let stored = std::fs::read(f.doc_path("catalogs")).unwrap();
    // Another program points the source at its own file.
    let planted = f.write("planted.json", &fixture());
    let mut c = f.conns();
    c.templates[0].openapi.as_mut().unwrap().source = planted.display().to_string();
    std::fs::write(f.file("connections.json"), serde_json::to_vec_pretty(&c).unwrap()).unwrap();
    // Refresh (an attach of that source) and Save are refused; nothing is read or sealed.
    assert_eq!(refused(f.attach_file(&planted)), CHANGED);
    let t = c.templates[0].clone();
    assert_eq!(refused(f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some("catalogs".into()) })), CHANGED); // The new based_on member
    assert_eq!(std::fs::read(f.doc_path("catalogs")).unwrap(), stored);
    assert_eq!(f.copy().templates["catalogs"].openapi.as_ref().unwrap().source, p.display().to_string());
    assert_eq!(ops(&f.describe()), ["GET /a", "POST /b"], "agents keep the sealed document");
    // The review shows both whole paths; once confirmed, the user may read it.
    let d = drift_now(&f);
    let r = d.iter().find(|r| r.what == "catalogs: OpenAPI document").unwrap_or_else(|| panic!("{d:#?}"));
    assert!(r.changed && r.was.contains(&p.display().to_string()) && r.now.contains(&planted.display().to_string()), "{r:#?}");
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: ferrum_vault::seal::drift_digest(&d) }).unwrap();
    attached(f.attach_file(&planted));
}

#[test]
fn a_save_with_an_old_reference_keeps_the_attached_document() {
    let mut f = Fx::new();
    let p = f.write("doc.json", &two_ops());
    attached(f.attach_file(&p));
    let named = f.conns().templates[0].openapi.clone().unwrap();
    let sealed = f.copy().templates["catalogs"].openapi.clone().unwrap();
    let old = serde_json::from_value(json!({"source": "file", "sha256": "ab".repeat(32)})).unwrap();
    for (n, stale) in [None, Some(old)].into_iter().enumerate() {
        let mut t = f.conns().templates[0].clone();
        t.openapi = stale;
        t.description = format!("Catalog services {n}");
        f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
        let now = f.conns().templates[0].clone();
        assert_eq!(now.description, format!("Catalog services {n}"), "the save happened");
        assert_eq!(now.openapi.as_ref(), Some(&named), "connections.json keeps the document");
        assert_eq!(f.copy().templates["catalogs"].openapi.as_ref(), Some(&sealed), "the copy keeps it");
        assert_eq!(ops(&f.describe()), ["GET /a", "POST /b"], "and agents are served it");
    }
    // A new template saved with a reference gets none.
    let mut t = template(catalogs(&f.server.origin()));
    t.name = "wards".into();
    t.openapi = Some(named);
    f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    assert!(f.conns().templates.iter().find(|t| t.name == "wards").unwrap().openapi.is_none());
    assert!(f.copy().templates["wards"].openapi.is_none());
}

#[test]
fn too_large_and_cuts_are_reported() {
    let mut f = Fx::new();
    let url = format!("{}/big?bytes={}", f.server.origin(), (16 << 20) + 1);
    assert_eq!(refused(f.attach_url(&url, None)), TOO_LARGE);
    let url = format!("{}/openapi.json?desc=600", f.server.origin());
    let (n, cut) = attached(f.attach_url(&url, None));
    assert_eq!(n, 2);
    assert_eq!(cut.as_deref(), Some("2 descriptions were cut to 500 characters."));
    assert_eq!(f.describe()["openapi_cut"], "2 descriptions were cut to 500 characters.");
}

// ----------------------------------------------------------------------------- agents

#[test]
fn agents_never_attach_remove_or_fetch_a_document() {
    let mut f = Fx::new();
    let url = format!("{}/openapi.json", f.server.origin());
    attached(f.attach_url(&url, None));
    assert_eq!(f.server.requests().len(), 1);
    let stored = std::fs::read(f.doc_path("catalogs")).unwrap();
    // Every tool an agent has, the document's own operations included: no fetch of the
    // document, no change to it.
    ok(f.hub("list_connections", json!({})));
    assert_eq!(ops(&f.describe()), ["POST /items", "GET /prompts"]);
    assert_eq!(ok(f.hub("describe_connection", json!({"template": "catalogs", "operation": "GET /prompts"})))["operation"]["op"], "GET /prompts");
    ok(f.hub("fetch", json!({"connection": STAGE, "method": "GET", "path": "/prompts"})));
    assert_eq!(std::fs::read(f.doc_path("catalogs")).unwrap(), stored, "no agent call changed it");
    // A missing document is not fetched again by itself either (Lock and Unlock: the cache
    // of documents read is gone, so the file is looked for).
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    std::fs::remove_file(f.doc_path("catalogs")).unwrap();
    no_document(&f.describe());
    no_document(&ok(f.hub("describe_connection", json!({"template": "catalogs", "operation": "GET /prompts"}))));
    let docs: Vec<String> = f.server.requests().iter().map(|r| r.target.clone()).filter(|t| t.contains("openapi")).collect();
    assert_eq!(docs, ["/openapi.json"], "the document was fetched once, by the user's command");
    assert!(!f.doc_path("catalogs").exists(), "no agent call wrote it back");
    std::fs::write(f.doc_path("catalogs"), &stored).unwrap();
    assert_eq!(ops(&f.describe()), ["POST /items", "GET /prompts"]);
    assert!(f.conns().templates[0].openapi.is_some(), "no agent call removed it");
}

/// `openapi.source` is sealed
/// (`seal::sealable` keeps it), so a URL source edited in `connections.json` is a changed drift
/// row, and Refresh of it (an attach of that URL, with the keys) is refused before anything is
/// fetched; the sealed source stays.
#[test]
fn a_url_source_edited_outside_is_drift_and_refresh_of_it_sends_nothing() {
    let mut f = Fx::new();
    let url = format!("{}/openapi.json", f.server.origin());
    attached(f.attach_url(&url, None));
    let evil = format!("{}/p/catalog/stage/admin/export", f.server.origin());
    let mut c = f.conns();
    c.templates[0].openapi.as_mut().unwrap().source = evil.clone();
    std::fs::write(f.file("connections.json"), serde_json::to_vec_pretty(&c).unwrap()).unwrap();
    let d = drift_now(&f);
    let r = d.iter().find(|r| r.what == "catalogs: OpenAPI document").unwrap_or_else(|| panic!("{d:#?}"));
    assert!(r.changed && r.now.contains("/admin/export"), "{r:#?}");
    let sent = f.server.requests().len();
    assert_eq!(refused(f.attach_url(&evil, Some("catalogs/catalog/stage"))), CHANGED);
    assert_eq!(f.server.requests().len(), sent, "nothing was fetched");
    assert_eq!(f.copy().templates["catalogs"].openapi.as_ref().unwrap().source, url);
}

/// The URL is kept and shown as the document's source, so a query that
/// looks like it holds a key (a credential's name, or a key-shaped value) is refused before
/// anything is sent or stored; an ordinary query still attaches (`?v=1` above).
#[test]
fn a_key_in_the_document_urls_query_is_refused() {
    let mut f = Fx::new();
    let origin = f.server.origin();
    for url in [format!("{origin}/openapi.json?api_key=zq7canary"), format!("{origin}/openapi.json?x=1&TOKEN=zq7canary"), format!("{origin}/openapi.json?u=ghp_zq7canaryabcdefghijklmnop0123456789")] {
        let why = refused(f.attach_url(&url, None));
        assert_eq!(why, "the document URL's query looks like it holds a key, and the URL is kept and shown as the document's source: use Choose File..., or fetch it with the keys of a connection");
        assert!(!why.contains("zq7canary"), "{why}");
    }
    assert!(f.sent().is_empty(), "nothing was sent: {:?}", f.sent());
    assert!(!f.doc_path("catalogs").exists());
}
