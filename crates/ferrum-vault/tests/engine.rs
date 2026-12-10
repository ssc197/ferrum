//! The request engine against the fake server: auth
//! as received, the header allow-list, redirects, TLS, masking of responses and errors,
//! `secret_in_request`, encodings, size and time limits, faults, the gate, the log, the pool.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ferrum_vault::engine::mask::{MaskItem, Masker};
use ferrum_vault::engine::request::classify;
use ferrum_vault::engine::{
    Access, AgentRequest, AllowAll, Auth, BasicUser, CallContext, CallError, Code, Decision, Engine, EngineConfig, ExactGate,
    FakeClock, Gate, Prepared, RateSpec, ReadPolicy, Response, SystemClock, Target, needs_approval,
};
use ferrum_vault::fake_http::{Fault, FakeServer, Script};
use ferrum_vault::secret::{Bound, MemorySecrets, SecretId, SecretSource, SecretValue};
use serde_json::json;

const TOKEN: &str = "tok-0123456789abcdef/+=";
const USER: &str = "pk-ex-1111222233334444";
const PASS: &str = "sk-ex-5555666677778888\"x";
const OTHER: &str = "other-instance-secret-0042";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

struct Rig {
    server: FakeServer,
    secrets: Arc<Mutex<MemorySecrets>>,
    engine: Arc<Engine>,
    target: Target,
    _dir: tempfile::TempDir,
    log_dir: PathBuf,
}

fn set(s: &Mutex<MemorySecrets>, id: &str, value: &str) {
    s.lock().unwrap().insert(SecretId::parse(id).unwrap(), value);
}

fn secrets() -> Arc<Mutex<MemorySecrets>> {
    let s = Arc::new(Mutex::new(MemorySecrets::default()));
    set(&s, "conn:svc/app/stage#token", TOKEN);
    set(&s, "conn:svc/app/stage#public_key", USER);
    set(&s, "conn:svc/app/stage#secret_key", PASS);
    set(&s, "conn:svc/app/stage#value", TOKEN);
    set(&s, "conn:other/x/prod#token", OTHER);
    s
}

fn rig_with(script: Script, auth: Auth, clock: Arc<dyn ferrum_vault::engine::Clock>) -> Rig {
    let server = FakeServer::start(script).unwrap();
    let dir = tempfile::tempdir().unwrap();
    // The vault folder exists (the service made it); the log makes only `log/` in it.
    ferrum_platform::private::ensure_private_dir(&dir.path().join(ferrum_vault::store::DIR_NAME)).unwrap();
    let log_dir = dir.path().join(ferrum_vault::store::DIR_NAME).join("log");
    let secrets = secrets();
    let engine = Engine::new(
        secrets.clone(),
        clock,
        EngineConfig { os_roots: false, log_dir: Some(log_dir.clone()), version: "9.9.9".into(), workers: 8 },
    );
    let mut target = Target::new("svc/app/stage", &format!("{}/api", server.origin()), auth);
    target.limits = RateSpec { per_second: 1000, concurrent: 8 };
    Rig { server, secrets, engine, target, _dir: dir, log_dir }
}

fn rig(auth: Auth) -> Rig {
    rig_with(Script::default(), auth, Arc::new(SystemClock::new()))
}

fn bearer() -> Auth {
    Auth::Bearer { field: "token".into() }
}

fn ctx() -> CallContext {
    CallContext { who: "test".into(), why: "unit".into(), ..CallContext::default() }
}

impl Rig {
    fn call(&self, req: &AgentRequest) -> Result<Response, CallError> {
        self.engine.call(&self.target, req, &ctx(), &AllowAll)
    }
    fn get(&self, path: &str) -> Result<Response, CallError> {
        self.call(&AgentRequest::get(path))
    }
    fn err(&self, req: &AgentRequest) -> CallError {
        match self.call(req) {
            Ok(r) => panic!("expected an error, got {r:?}"),
            Err(e) => e,
        }
    }
    /// Every byte the log holds.
    fn log_bytes(&self) -> Vec<u8> {
        let mut all = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.log_dir) {
            for f in rd {
                all.extend(std::fs::read(f.unwrap().path()).unwrap());
            }
        }
        all
    }
}

/// A masker over every secret of the rig: what must never appear anywhere.
fn canary() -> Masker {
    Masker::new(vec![
        MaskItem::new("token", TOKEN.as_bytes()),
        MaskItem::new("user", USER.as_bytes()),
        MaskItem::new("pass", PASS.as_bytes()),
        MaskItem::new("pair", format!("{USER}:{PASS}").as_bytes()),
        MaskItem::new("other", OTHER.as_bytes()),
    ])
}

/// Every string of `v` (member names too).
fn every_string(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| every_string(x, out)),
        serde_json::Value::Object(o) => o.iter().for_each(|(k, x)| {
            out.push(k.clone());
            every_string(x, out);
        }),
        _ => {}
    }
}

fn assert_clean(what: &str, text: &str) {
    if let Some(l) = canary().find(text.as_bytes()) {
        panic!("{what} holds a form of {l}: {text}");
    }
}

// ----------------------------------------------------------------------------- auth

#[test]
fn auth_bearer_and_the_added_headers() {
    let mut r = rig(bearer());
    r.target.fixed_headers = vec![("X-Team".into(), "core".into())];
    let resp = r.get("/v1/items").unwrap();
    assert_eq!(resp.status, 200);
    let got = r.server.requests();
    assert_eq!(got.len(), 1);
    let q = &got[0];
    assert_eq!(q.method, "GET");
    assert_eq!(q.target, "/api/v1/items");
    assert_eq!(q.header("authorization"), Some(format!("Bearer {TOKEN}").as_str()));
    assert_eq!(q.header("user-agent"), Some("Ferrum/9.9.9"));
    assert_eq!(q.header("accept-encoding"), Some("identity"));
    assert_eq!(q.header("x-team"), Some("core"));
    assert_eq!(q.header("host"), Some(format!("127.0.0.1:{}", r.server.port()).as_str()));
}

#[test]
fn auth_basic_secret_and_plain_user() {
    let r = rig(Auth::Basic { user: BasicUser::Secret("public_key".into()), password_field: "secret_key".into() });
    r.get("/x").unwrap();
    let want = format!("Basic {}", STANDARD.encode(format!("{USER}:{PASS}")));
    assert_eq!(r.server.requests()[0].header("authorization"), Some(want.as_str()));

    let r = rig(Auth::Basic { user: BasicUser::Plain("alice".into()), password_field: "secret_key".into() });
    r.get("/x").unwrap();
    let want = format!("Basic {}", STANDARD.encode(format!("alice:{PASS}")));
    assert_eq!(r.server.requests()[0].header("authorization"), Some(want.as_str()));
}

#[test]
fn auth_header_query_none_and_extra_headers() {
    let mut r = rig(Auth::Header { header: "X-Api-Key".into(), prefix: "Key ".into(), field: "value".into() });
    r.target.extra_secret_headers = vec![("X-Org-Key".into(), "secret_key".into())];
    r.get("/x").unwrap();
    let q = &r.server.requests()[0];
    assert_eq!(q.header("x-api-key"), Some(format!("Key {TOKEN}").as_str()));
    assert_eq!(q.header("x-org-key"), Some(PASS));
    assert_eq!(q.header("authorization"), None);

    let r = rig(Auth::Query { param: "api_key".into(), field: "value".into() });
    let mut req = AgentRequest::get("/x");
    req.query = Some(json!({"limit": 5}).as_object().unwrap().clone());
    r.call(&req).unwrap();
    let q = &r.server.requests()[0];
    let enc = ferrum_vault::engine::url::encode_component(TOKEN);
    assert_eq!(q.target, format!("/api/x?limit=5&api_key={enc}"));
    // The agent cannot set that parameter itself.
    let mut req = AgentRequest::get("/x");
    req.query = Some(json!({"API_KEY": "mine"}).as_object().unwrap().clone());
    assert_eq!(r.err(&req).code, Code::BadRequest);

    let r = rig(Auth::None);
    r.get("/x").unwrap();
    assert_eq!(r.server.requests()[0].header("authorization"), None);
}

#[test]
fn missing_keys() {
    let mut r = rig(Auth::Bearer { field: "nope".into() });
    assert_eq!(r.get("/x").unwrap_err().code, Code::NoKeys);
    r.target.reference = "Not A Reference".into();
    r.target.auth = bearer();
    assert_eq!(r.get("/x").unwrap_err().code, Code::BadRequest);
    assert!(r.server.requests().is_empty());
}

/// A source with a previous value, as the vault keeps one after Replace Keys.
struct WithPrevious(MemorySecrets, SecretId, SecretValue);

impl SecretSource for WithPrevious {
    fn generation(&self) -> u64 {
        self.0.generation()
    }
    fn secret(&self, id: &SecretId) -> Option<SecretValue> {
        self.0.secret(id)
    }
    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue)) {
        self.0.for_each_secret(f);
        f(&self.1, &self.2);
    }
    fn bound(&self, reference: &str) -> ferrum_vault::secret::Bound {
        self.0.bound(reference)
    }
}

#[test]
fn previous_values_are_masked_and_refused_too() {
    let server = FakeServer::start(Script::default()).unwrap();
    let mut m = MemorySecrets::default();
    m.insert(SecretId::parse("conn:svc/app/stage#token").unwrap(), TOKEN);
    let prev = "previous-token-still-valid-77";
    let id = SecretId::parse("conn:svc/app/stage#token").unwrap();
    let src = WithPrevious(m, id, SecretValue::from_str_copy(prev));
    let engine = Engine::new(Arc::new(src), Arc::new(SystemClock::new()), EngineConfig { os_roots: false, ..EngineConfig::default() });
    let target = Target::new("svc/app/stage", &format!("{}/api", server.origin()), bearer());
    let (a, b) = prev.split_at(10);
    let mut req = AgentRequest::get("/concat");
    req.query = Some(json!({"a": a, "b": b}).as_object().unwrap().clone());
    let resp = engine.call(&target, &req, &ctx(), &AllowAll).unwrap();
    assert_eq!(resp.body.as_deref(), Some("[masked:svc/app/stage#token]"));
    let mut req = AgentRequest::get("/x");
    req.query = Some(json!({"k": prev}).as_object().unwrap().clone());
    assert_eq!(engine.call(&target, &req, &ctx(), &AllowAll).unwrap_err().code, Code::SecretInRequest);
}

#[test]
fn a_basic_pair_is_masked_whole() {
    // The pair `user:password` of the call's own instance, with a plain user name: the
    // vault holds only the password, the engine adds the pair it sends.
    let r = rig(Auth::Basic { user: BasicUser::Plain("alice".into()), password_field: "secret_key".into() });
    let pair = STANDARD.encode(format!("alice:{PASS}"));
    let (a, b) = pair.split_at(20);
    let mut req = AgentRequest::get("/concat");
    req.query = Some(json!({"a": a, "b": b}).as_object().unwrap().clone());
    let resp = r.call(&req).unwrap();
    assert_eq!(resp.body.as_deref(), Some("[masked:svc/app/stage#user:secret_key]"));
}

// ----------------------------------------------------------------------------- the request

#[test]
fn header_allow_list() {
    let mut r = rig(Auth::Header { header: "X-Api-Key".into(), prefix: String::new(), field: "value".into() });
    r.target.agent_headers = vec!["X-Page-Hint".into(), "X-Api-Key".into(), "Host".into()];
    r.target.fixed_headers = vec![("X-Team".into(), "core".into())];
    r.target.extra_secret_headers = vec![("X-Org-Key".into(), "secret_key".into())];
    let ok = [
        ("Accept", "application/json"),
        ("content-type", "application/json"),
        ("Idempotency-Key", "k-1"),
        ("If-Match", "\"e1\""),
        ("If-None-Match", "*"),
        ("Prefer", "return=minimal"),
        ("x-page-hint", "2"),
    ];
    let mut req = AgentRequest::new("POST", "/x");
    req.headers = ok.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    req.body = Some(json!({}));
    r.call(&req).unwrap();
    let q = &r.server.requests()[0];
    assert_eq!(q.header("prefer"), Some("return=minimal"));
    assert_eq!(q.header("x-page-hint"), Some("2"));

    let bad: Vec<(String, String)> = vec![
        ("Authorization".into(), "Bearer x".into()),
        ("authorization".into(), "x".into()),
        ("Host".into(), "evil.example".into()),
        ("Cookie".into(), "a=b".into()),
        ("Content-Length".into(), "5".into()),
        ("Transfer-Encoding".into(), "chunked".into()),
        ("Connection".into(), "keep-alive".into()),
        ("Proxy-Authorization".into(), "x".into()),
        ("Proxy-Connection".into(), "x".into()),
        ("X-Forwarded-For".into(), "1.2.3.4".into()),
        ("X-Forwarded-Host".into(), "evil.example".into()),
        ("Forwarded".into(), "for=x".into()),
        ("X-Api-Key".into(), "mine".into()),
        ("X-Org-Key".into(), "mine".into()),
        ("X-Team".into(), "other".into()),
        ("X-Unknown".into(), "x".into()),
        ("Accept".into(), "a".repeat(1025)),
        ("Accept".into(), "a\r\nX-Evil: 1".into()),
        ("Accept".into(), "é".into()),
        ("Accept\n".into(), "x".into()),
        ("".into(), "x".into()),
    ];
    for h in bad {
        let mut req = AgentRequest::get("/x");
        req.headers = vec![h.clone()];
        assert_eq!(r.err(&req).code, Code::BadHeader, "{h:?}");
    }
    // Twice the same name, and more than 8 headers.
    let mut req = AgentRequest::get("/x");
    req.headers = vec![("Accept".into(), "a".into()), ("accept".into(), "b".into())];
    assert_eq!(r.err(&req).code, Code::BadHeader);
    let mut req = AgentRequest::get("/x");
    req.headers = (0..9).map(|_| ("Accept".to_string(), "a".to_string())).collect();
    assert_eq!(r.err(&req).code, Code::BadHeader);
    assert_eq!(r.server.requests().len(), 1, "nothing refused was sent");
}

#[test]
fn methods_and_bodies() {
    let r = rig(bearer());
    assert_eq!(r.err(&AgentRequest::new("DELETE", "/x")).code, Code::NotAllowed);
    assert_eq!(r.err(&AgentRequest::new("get", "/x")).code, Code::NotAllowed);
    assert_eq!(r.err(&AgentRequest::new("TRACE", "/x")).code, Code::NotAllowed);
    let mut req = AgentRequest::get("/x");
    req.body = Some(json!({"a": 1}));
    assert_eq!(r.err(&req).code, Code::BadRequest);
    let mut req = AgentRequest::new("POST", "/x");
    req.body = Some(json!({"a": 1}));
    req.body_text = Some("x".into());
    assert_eq!(r.err(&req).code, Code::BadRequest);
    let mut req = AgentRequest::new("POST", "/x");
    req.body_text = Some("a,b".into());
    assert_eq!(r.err(&req).code, Code::BadRequest, "body_text needs a Content-Type");
    let mut req = AgentRequest::new("POST", "/x");
    req.body_text = Some("x".repeat((1 << 20) + 1));
    req.headers = vec![("Content-Type".into(), "text/csv".into())];
    assert_eq!(r.err(&req).code, Code::TooLarge);
    assert!(r.server.requests().is_empty());

    let mut req = AgentRequest::new("POST", "/items");
    req.body = Some(json!({"name": "a b", "n": [1, 2]}));
    assert_eq!(r.call(&req).unwrap().status, 201);
    let mut req = AgentRequest::new("PATCH", "/items/1");
    req.body_text = Some("a,b\n1,2".into());
    req.headers = vec![("Content-Type".into(), "text/csv".into())];
    r.call(&req).unwrap();
    let got = r.server.requests();
    assert_eq!(got[0].body, br#"{"n":[1,2],"name":"a b"}"#);
    assert_eq!(got[0].header("content-type"), Some("application/json"));
    assert_eq!(got[1].method, "PATCH");
    assert_eq!(got[1].body, b"a,b\n1,2");
    assert_eq!(got[1].header("content-type"), Some("text/csv"));
}

#[test]
fn bad_paths_send_nothing() {
    let r = rig(bearer());
    for p in ["//evil.example/x", "/a/../b", "/a%2Fb", "/a?b", "/a#b", "\\x", "http://evil.example/", "x"] {
        assert_eq!(r.err(&AgentRequest::get(p)).code, Code::BadPath, "{p}");
    }
    assert!(r.server.requests().is_empty());
}

#[test]
fn bad_base_urls_are_refused_before_anything() {
    let mut r = rig(bearer());
    for b in ["http://example.invalid/api", "https://user@example.invalid", "https://example.invalid/a/../b", "ftp://x"] {
        r.target.base_url = b.into();
        assert_eq!(r.get("/x").unwrap_err().code, Code::BadBaseUrl, "{b}");
    }
}

/// Property: random paths; whatever the engine sends arrives at the base's host and port,
/// under the prefix.
#[test]
fn random_paths_reach_only_the_base() {
    let r = rig(bearer());
    let alphabet: &[&str] = &["/", "a", ".", "..", "%2F", "%41", "@", ":", "//", "evil.example", "?", "#", "\\", "~", "%"];
    let mut seed: u64 = 0xDEAD_BEEF_1234_5678;
    let mut sent = 0;
    for _ in 0..1000 {
        let mut p = String::from("/");
        for _ in 0..4 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            p.push_str(alphabet[(seed % alphabet.len() as u64) as usize]);
        }
        if r.get(&p).is_ok() {
            sent += 1;
        }
    }
    let got = r.server.requests();
    assert_eq!(got.len(), sent);
    assert!(sent >= 20, "{sent}");
    for q in got {
        assert_eq!(q.header("host"), Some(format!("127.0.0.1:{}", r.server.port()).as_str()));
        assert!(q.target.starts_with("/api/"), "{}", q.target);
    }
}

// ----------------------------------------------------------------------------- redirects

#[test]
fn redirects_are_never_followed() {
    let other = FakeServer::start(Script::default()).unwrap();
    let r = rig_with(
        Script { other_origin: Some(other.origin()), ..Script::default() },
        bearer(),
        Arc::new(SystemClock::new()),
    );
    let resp = r.get("/redirect/other").unwrap();
    assert_eq!(resp.status, 302);
    let loc = resp.headers.iter().find(|(k, _)| k == "location").map(|(_, v)| v.clone());
    assert_eq!(loc, Some(format!("{}/echo", other.origin())));
    let resp = r.get("/redirect/same").unwrap();
    assert_eq!(resp.status, 302);
    let mut req = AgentRequest::new("POST", "/redirect/307");
    req.body = Some(json!({"a": 1}));
    let resp = r.call(&req).unwrap();
    assert_eq!(resp.status, 307);
    assert_eq!(resp.body.as_deref(), Some("moved"));
    assert!(other.requests().is_empty(), "the other host received nothing");
    assert_eq!(r.server.requests().len(), 3, "the same host only got the three calls");
}

// ----------------------------------------------------------------------------- TLS

fn tls_rig(cert: &str, key: &str, ca: Option<&str>) -> (FakeServer, Arc<Engine>, Target) {
    let f = fixtures();
    let server = FakeServer::start_tls(Script::default(), &f.join(cert), &f.join(key)).unwrap();
    let engine = Engine::new(secrets(), Arc::new(SystemClock::new()), EngineConfig { os_roots: true, ..EngineConfig::default() });
    let mut target = Target::new("svc/app/stage", &server.origin(), bearer());
    // A target carries its CA file with the digest sealed for it (`Target.ca`)
    target.ca = ca.map(|c| (f.join(c), ferrum_vault::seal::ca_digest(&f.join(c)).unwrap()));
    (server, engine, target)
}

#[test]
fn tls_untrusted_fails_and_the_ca_file_makes_it_pass() {
    let (server, engine, target) = tls_rig("server.pem", "server.key", None);
    let e = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::TlsFailed, "{e:?}");
    assert!(server.requests().is_empty());

    let (server, engine, target) = tls_rig("server.pem", "server.key", Some("ca.pem"));
    let resp = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll).unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(server.requests().len(), 1);
    assert_clean("a TLS echo", resp.body.as_deref().unwrap());

    // A self-signed certificate is not trusted because some CA file is set.
    let (server, engine, target) = tls_rig("untrusted.pem", "untrusted.key", Some("ca.pem"));
    let e = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::TlsFailed, "{e:?}");
    assert!(server.requests().is_empty());

    // A CA file that cannot be read fails the call; it does not fall back.
    let (_server, engine, mut target) = tls_rig("server.pem", "server.key", None);
    // `Target.ca` replaces `ca_file` (the digest of a file that is not there is none)
    target.ca = Some((fixtures().join("missing.pem"), String::new()));
    let e = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::BadBaseUrl, "{e:?}"); // read before any connection, a not-sent refusal
}

/// A CA file that holds no certificate (empty, plain text, a PEM
/// with only a private key) is refused before any connection, for a read and a write alike,
/// with a sentence that says nothing was sent and names no path; it never falls back to the
/// OS trust store alone.
#[test]
fn a_ca_file_with_no_certificate_is_refused_before_sending() {
    let d = tempfile::tempdir().unwrap();
    let key = std::fs::read(fixtures().join("server.key")).unwrap();
    for (n, bytes) in [&b"one"[..], b"", &key[..]].into_iter().enumerate() {
        let p = d.path().join(format!("ca-{n}.pem"));
        std::fs::write(&p, bytes).unwrap();
        for method in ["GET", "POST"] {
            let (server, engine, mut target) = tls_rig("server.pem", "server.key", None);
            target.ca = Some((p.clone(), ferrum_vault::seal::ca_digest(&p).unwrap()));
            let e = engine.call(&target, &AgentRequest::new(method, "/echo"), &ctx(), &AllowAll).unwrap_err();
            assert_eq!(e.code, Code::BadBaseUrl, "case {n} {method}: {e:?}");
            assert_eq!(e.message, "the CA file of svc holds no certificate; nothing was sent", "case {n} {method}");
            assert!(server.requests().is_empty(), "case {n} {method}");
        }
    }
}

/// The CA bytes whose digest was checked are the bytes rustls gets: the file replaced right
/// after the engine's one read (a test hook) changes nothing for this call, and the next
/// call is refused on the digest; the replaced bytes are never used.
#[test]
fn the_ca_bytes_checked_are_the_bytes_used() {
    let f = fixtures();
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::copy(f.join("ca.pem"), &ca).unwrap();
    let (server, engine, mut target) = tls_rig("server.pem", "server.key", None);
    target.ca = Some((ca.clone(), ferrum_vault::seal::ca_digest(&ca).unwrap()));
    // after the read, the file holds a CA that does not trust the server
    ferrum_vault::engine::http::replace_after_read(&ca, std::fs::read(f.join("untrusted.pem")).unwrap());
    let resp = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll).unwrap();
    assert_eq!(resp.status, 200, "the checked bytes were used");
    assert_eq!(std::fs::read(&ca).unwrap(), std::fs::read(f.join("untrusted.pem")).unwrap(), "the hook replaced the file");
    let e = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::BadBaseUrl, "{e:?}");
    assert_eq!(e.message, "the CA file of svc changed since you confirmed it");
    assert_eq!(server.requests().len(), 1, "the replaced bytes were never used");
}

// ----------------------------------------------------------------------------- the sealed binding

/// A source that binds its keys as told and counts every read of a secret.
struct Counting {
    inner: MemorySecrets,
    bound: Bound,
    reads: AtomicUsize,
}

impl SecretSource for Counting {
    fn generation(&self) -> u64 {
        self.inner.generation()
    }
    fn secret(&self, id: &SecretId) -> Option<SecretValue> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.secret(id)
    }
    fn for_each_secret(&self, f: &mut dyn FnMut(&SecretId, &SecretValue)) {
        self.inner.for_each_secret(f)
    }
    fn bound(&self, _reference: &str) -> Bound {
        self.bound.clone()
    }
}

#[test]
fn credentials_refuse_an_unsealed_or_moved_base() {
    let server = FakeServer::start(Script::default()).unwrap();
    let base = format!("{}/api", server.origin());
    let basic = Auth::Basic { user: BasicUser::Secret("public_key".into()), password_field: "secret_key".into() };
    let run = |bound: Bound| {
        let src = Arc::new(Counting { inner: secrets().lock().unwrap().clone(), bound, reads: AtomicUsize::new(0) });
        let engine = Engine::new(src.clone(), Arc::new(SystemClock::new()), EngineConfig { os_roots: false, ..EngineConfig::default() });
        let target = Target::new("svc/app/stage", &base, basic.clone());
        let r = engine.call(&target, &AgentRequest::get("/echo"), &ctx(), &AllowAll);
        (r, src.reads.load(Ordering::SeqCst))
    };
    let moved = format!("{}/other/", server.origin());
    for bound in [Bound::Unsealed, Bound::Sealed { base: moved }, Bound::Sealed { base: "http://127.0.0.2:1/api".into() }] {
        let (r, reads) = run(bound.clone());
        let e = r.unwrap_err();
        assert_eq!(e.code, Code::BadBaseUrl, "{bound:?}: {e:?}");
        assert_eq!(e.message, "svc/app/stage changed since you last confirmed it; open Vault to review it");
        assert_eq!(reads, 0, "{bound:?}: no secret was read");
    }
    assert!(server.requests().is_empty(), "nothing was sent");
    // the sealed base itself (normalised) is accepted
    let sealed = ferrum_vault::seal::normalise_base(&base).unwrap();
    let (r, reads) = run(Bound::Sealed { base: sealed });
    assert_eq!(r.unwrap().status, 200);
    assert!(reads > 0);
    let (r, _) = run(Bound::NotBound);
    assert_eq!(r.unwrap().status, 200, "a test source binds nothing");
    assert_eq!(server.requests().len(), 2);
}

// ----------------------------------------------------------------------------- masking

#[test]
fn every_form_echoed_is_masked() {
    for auth in [
        bearer(),
        Auth::Basic { user: BasicUser::Secret("public_key".into()), password_field: "secret_key".into() },
        Auth::Header { header: "X-Api-Key".into(), prefix: String::new(), field: "value".into() },
        Auth::Query { param: "api_key".into(), field: "value".into() },
    ] {
        let r = rig(auth.clone());
        for path in ["/echo", "/echo-json"] {
            let resp = r.get(path).unwrap();
            let body = resp.body.clone().unwrap();
            assert!(resp.masked >= if path == "/echo" { 6 } else { 1 }, "{auth:?} {path}: {} masked\n{body}", resp.masked);
            assert_clean(&format!("{auth:?} {path}"), &body);
            assert!(body.contains("[masked:svc/app/stage#"), "{body}");
        }
    }
}

/// One encoding step of the whole credential header value as sent is masked: `/echo` shows
/// the base64, hex and percent forms of the `Authorization` value, and for Basic that value
/// is `Basic <base64(pair)>`, two steps from the keys.
#[test]
fn the_sent_header_value_is_masked_one_encoding_step_away() {
    for auth in [
        bearer(),
        Auth::Basic { user: BasicUser::Secret("public_key".into()), password_field: "secret_key".into() },
        Auth::Basic { user: BasicUser::Plain("alice-the-user".into()), password_field: "secret_key".into() },
        Auth::Header { header: "X-Api-Key".into(), prefix: "Key-v1 ".into(), field: "value".into() },
    ] {
        let r = rig(auth.clone());
        // Also the answers whose whole-value forms go through `mask_json` and
        // `mask_decoded` (a JSON string, and `\uXXXX` escapes of every character)
        for path in ["/echo", "/echo-json", "/echo-escaped"] {
            let resp = r.get(path).unwrap();
            let body = resp.body.clone().unwrap();
            let sent = r.server.requests().last().and_then(|q| q.header("Authorization").or_else(|| q.header("X-Api-Key")).map(str::to_string)).expect("the credential header");
            let items = || {
                let mut items = vec![MaskItem::new("sent", sent.as_bytes())];
                if let Some((_, t)) = sent.split_once(' ') {
                    items.push(MaskItem::new("sent-credential", t.as_bytes()));
                }
                items
            };
            if let Some(l) = Masker::new(items()).find(body.as_bytes()) {
                panic!("{auth:?}: the {path} answer holds a form of {l} (a {}-byte sent value)", sent.len());
            }
            // and once parsed (what the agent's JSON reader gives back)
            if path != "/echo" {
                let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_else(|_| panic!("{auth:?}: the {path} answer is still JSON"));
                let mut strings = Vec::new();
                every_string(&parsed, &mut strings);
                for s in strings {
                    if let Some(l) = Masker::new(items()).find(s.as_bytes()) {
                        panic!("{auth:?}: a string of the parsed {path} answer holds a form of {l} (a {}-byte sent value)", sent.len());
                    }
                }
            }
            assert_clean(&format!("{auth:?} {path}"), &body);
        }
    }
}

#[test]
fn response_headers_are_filtered_and_masked() {
    let r = rig(bearer());
    let resp = r.get("/headers").unwrap();
    let names: Vec<&str> = resp.headers.iter().map(|(k, _)| k.as_str()).collect();
    for n in ["set-cookie", "www-authenticate", "x-custom", "authorization", "connection"] {
        assert!(!names.contains(&n), "{n} returned: {names:?}");
    }
    for n in ["content-type", "x-request-id", "location", "x-ratelimit-remaining", "etag", "content-length"] {
        assert!(names.contains(&n), "{n} missing: {names:?}");
    }
    for (k, v) in &resp.headers {
        assert_clean(k, v);
    }
    assert!(resp.masked >= 2);
}

#[test]
fn another_instances_secret_and_a_split_one_are_masked() {
    let r = rig(bearer());
    // The agent can split a value over two fields (a stated residual risk for requests);
    // the response that joins it is masked anyway.
    let (a, b) = OTHER.split_at(9);
    let mut req = AgentRequest::get("/concat");
    req.query = Some(json!({"a": a, "b": b}).as_object().unwrap().clone());
    let resp = r.call(&req).unwrap();
    assert_eq!(resp.body.as_deref(), Some("[masked:other/x/prod#token]"));
    // Split across two chunks sent 30 ms apart.
    let resp = r.get("/split").unwrap();
    assert_eq!(resp.body.as_deref(), Some("before [masked:svc/app/stage#token] after"));
}

#[test]
fn a_new_secret_is_masked_after_the_vault_changes() {
    let r = rig(bearer());
    let fresh = "fresh-secret-added-later";
    let (a, b) = fresh.split_at(8);
    let mut req = AgentRequest::get("/concat");
    req.query = Some(json!({"a": a, "b": b}).as_object().unwrap().clone());
    assert_eq!(r.call(&req).unwrap().body.as_deref(), Some(fresh));
    set(&r.secrets, "mcp:github", fresh);
    assert_eq!(r.call(&req).unwrap().body.as_deref(), Some("[masked:mcp:github]"));
}

#[test]
fn errors_are_masked() {
    // A closed port: the error text may quote the URL with the query secret.
    let mut r = rig(Auth::Query { param: "api_key".into(), field: "value".into() });
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    r.target.base_url = format!("http://127.0.0.1:{port}/api");
    let e = r.get("/x").unwrap_err();
    assert_eq!(e.code, Code::ConnectFailed, "{e:?}");
    assert_clean("an error", &e.message);
    assert_clean("the log", &String::from_utf8_lossy(&r.log_bytes()));
}

#[test]
fn a_request_carrying_a_secret_is_refused() {
    let r = rig(bearer());
    let hexed: String = OTHER.bytes().map(|b| format!("{b:02x}")).collect();
    let cases: Vec<AgentRequest> = vec![
        AgentRequest::get(&format!("/x/{}", "tok-0123456789abcdef")).clone(),
        {
            let mut q = AgentRequest::get("/x");
            q.query = Some(json!({"k": TOKEN}).as_object().unwrap().clone());
            q
        },
        {
            let mut q = AgentRequest::get("/x");
            q.headers = vec![("Accept".into(), STANDARD.encode(OTHER))];
            q
        },
        {
            let mut q = AgentRequest::new("POST", "/x");
            q.body = Some(json!({"note": format!("key is {PASS}")}));
            q
        },
        {
            let mut q = AgentRequest::new("POST", "/x");
            q.body_text = Some(hexed);
            q.headers = vec![("Content-Type".into(), "text/plain".into())];
            q
        },
        {
            let mut q = AgentRequest::new("POST", "/x");
            q.body = Some(json!({"pair": STANDARD.encode(format!("{USER}:{PASS}"))}));
            q
        },
    ];
    // The first case is a prefix of the token, not the token: it is allowed.
    r.call(&cases[0]).unwrap();
    for (i, c) in cases.iter().enumerate().skip(1) {
        let e = r.err(c);
        assert_eq!(e.code, Code::SecretInRequest, "case {i}");
        assert_clean("the error", &e.message);
    }
    assert_eq!(r.server.requests().len(), 1, "no refused request was sent");
    let log = String::from_utf8_lossy(&r.log_bytes()).into_owned();
    assert_eq!(log.matches("secret_in_request").count(), 5, "{log}");
    assert_clean("the log", &log);
}

// ----------------------------------------------------------------------------- bodies and limits

#[test]
fn gzip_and_binary() {
    let r = rig(bearer());
    let e = r.get("/gzip").unwrap_err();
    assert_eq!(e.code, Code::UnsupportedEncoding);
    assert_eq!(e.status, Some(200));
    let resp = r.get("/binary").unwrap();
    assert_eq!(resp.body, None);
    assert_eq!(resp.note.as_deref(), Some("binary response (image/png, 4 096 bytes) not shown"));
    assert_eq!(resp.bytes, 4096);
    let resp = r.call(&AgentRequest::new("HEAD", "/echo")).unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, None);
}

/// The binary answer's note carries the service's `Content-Type`, and
/// a hostile service can write the key there: the type is masked as every returned header is.
#[test]
fn a_key_in_a_binary_answer_s_content_type_is_masked_in_the_note() {
    let r = rig(bearer());
    let resp = r.get("/binary-type").unwrap();
    assert_eq!(resp.body, None);
    let note = resp.note.clone().expect("the binary note");
    assert!(note.starts_with("binary response (image/x-"), "{note}");
    assert_clean("the note", &note);
    assert!(!note.contains(&TOKEN.to_ascii_lowercase()) && !note.contains(&TOKEN.to_ascii_uppercase()), "{note}");
    for (k, v) in &resp.headers {
        assert_clean(k, v);
    }
    assert!(resp.masked >= 2, "the header and the note: {}", resp.masked);
    let log = String::from_utf8_lossy(&r.log_bytes()).into_owned();
    assert_clean("the log", &log);
}

#[test]
fn size_limits() {
    let r = rig(bearer());
    let e = r.get("/big").unwrap_err();
    assert_eq!(e.code, Code::TooLarge);
    assert_eq!(e.status, Some(200));
    assert!(e.headers.iter().any(|(k, _)| k == "content-type"));
    let mut req = AgentRequest::get("/big");
    req.query = Some(json!({"bytes": 300_000}).as_object().unwrap().clone());
    let resp = r.call(&req).unwrap();
    assert!(resp.truncated);
    assert_eq!(resp.bytes, 300_000);
    assert_eq!(resp.body.as_ref().unwrap().len(), 256 << 10);
    // Cut on a character boundary.
    let mut req = AgentRequest::get("/concat");
    req.query = Some(json!({"a": "a", "b": "é".repeat(600)}).as_object().unwrap().clone());
    req.max_response_bytes = 1024;
    let resp = r.call(&req).unwrap();
    assert!(resp.truncated);
    assert_eq!(resp.body.as_ref().unwrap().len(), 1023);
    // Out of bounds.
    req.max_response_bytes = 100;
    assert_eq!(r.err(&req).code, Code::BadRequest);
    req.max_response_bytes = (1 << 20) + 1;
    assert_eq!(r.err(&req).code, Code::BadRequest);
}

#[test]
fn time_limits() {
    let mut r = rig(bearer());
    r.target.timeout_secs = 1;
    for path in ["/slow?ms=3000", "/slow-body?ms=3000"] {
        let (p, q) = path.split_once('?').unwrap();
        let mut req = AgentRequest::get(p);
        req.query = Some(json!({"ms": q[3..].parse::<u64>().unwrap()}).as_object().unwrap().clone());
        let t = Instant::now();
        let e = r.err(&req);
        assert_eq!(e.code, Code::Timeout, "{path}: {e:?}");
        assert!(t.elapsed() < Duration::from_millis(2500), "{path}: {:?}", t.elapsed());
    }
}

#[test]
fn a_single_fetch_gives_up_on_the_rate_limit() {
    let mut r = rig_with(Script::default(), bearer(), Arc::new(FakeClock::frozen()));
    r.target.limits = RateSpec { per_second: 1, concurrent: 4 };
    let single = CallContext { single_fetch: true, ..ctx() };
    for _ in 0..11 {
        r.engine.call(&r.target, &AgentRequest::get("/x"), &single, &AllowAll).unwrap();
    }
    let e = r.engine.call(&r.target, &AgentRequest::get("/x"), &single, &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::RateLimited);
    assert_eq!(r.server.requests().len(), 11);
}

// ----------------------------------------------------------------------------- faults

fn faults() -> Script {
    let mut s = Script::default();
    s.faults.insert("legal".into(), Fault { status: Some(409), ..Fault::default() });
    s.faults.insert("ops".into(), Fault { drop_after_send: true, ..Fault::default() });
    s.faults.insert("hr".into(), Fault { status: Some(429), retry_after: Some(1), times: Some(2), ..Fault::default() });
    s.faults.insert("pay".into(), Fault { status: Some(500), ..Fault::default() });
    s.faults.insert("busy".into(), Fault { status: Some(503), retry_after: Some(2), ..Fault::default() });
    s.faults.insert("later".into(), Fault { status: Some(429), retry_after: Some(120), ..Fault::default() });
    s
}

#[test]
fn faults_as_the_agent_sees_them() {
    let clock = Arc::new(FakeClock::new());
    let r = rig_with(faults(), bearer(), clock.clone());
    assert_eq!(r.get("/p/legal/x").unwrap().status, 409);
    assert_eq!(r.get("/p/pay/x").unwrap().status, 500);
    let mut req = AgentRequest::new("POST", "/p/ops/x");
    req.body = Some(json!({}));
    assert_eq!(r.err(&req).code, Code::ConnectionLost);
    // A single fetch gets the 429 as it is.
    let resp = r.get("/p/hr/x").unwrap();
    assert_eq!(resp.status, 429);
    assert!(resp.headers.contains(&("retry-after".into(), "1".into())));
    // Nothing waited for Retry-After; only the 1000 a second spacing of the fake clock (no burst).
    assert!(clock.slept().iter().all(|d| *d < Duration::from_millis(10)), "{:?}", clock.slept());
}

#[test]
fn plans_wait_for_retry_after() {
    let clock = Arc::new(FakeClock::new());
    let r = rig_with(faults(), bearer(), clock.clone());
    let plan = CallContext { retry_rate_limited: true, ..ctx() };
    let resp = r.engine.call(&r.target, &AgentRequest::get("/p/hr/x"), &plan, &AllowAll).unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(clock.slept(), vec![Duration::from_secs(1), Duration::from_secs(1)]);
    assert_eq!(r.server.requests().len(), 3);
    // Always 503: three retries, then the item fails.
    let e = r.engine.call(&r.target, &AgentRequest::get("/p/busy/x"), &plan, &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::RateLimited);
    assert_eq!(e.status, Some(503));
    assert_eq!(r.server.requests().len(), 3 + 4);
    // More than 60 s: no wait at all.
    let before = clock.slept().len();
    let e = r.engine.call(&r.target, &AgentRequest::get("/p/later/x"), &plan, &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::RateLimited);
    assert_eq!(clock.slept().len(), before);
}

// ----------------------------------------------------------------------------- the gate

struct Recording {
    seen: Mutex<Vec<Prepared>>,
    answer: Decision,
}

impl Gate for Recording {
    fn decide(&self, call: &Prepared) -> Decision {
        self.seen.lock().unwrap().push(call.clone());
        self.answer
    }
}

#[test]
fn the_gate_sees_the_exact_request_and_decides() {
    let r = rig(bearer());
    for (answer, code) in [(Decision::Deny, Code::Denied), (Decision::ReadOnly, Code::ReadOnlyMode), (Decision::Cancelled, Code::Cancelled)] {
        let g = Recording { seen: Mutex::new(Vec::new()), answer };
        let mut req = AgentRequest::new("POST", "/items");
        req.body = Some(json!({"a": 1}));
        let e = r.engine.call(&r.target, &req, &ctx(), &g).unwrap_err();
        assert_eq!(e.code, code);
        let seen = g.seen.lock().unwrap();
        let p = &seen[0];
        assert_eq!(p.url, format!("{}/api/items", r.server.origin()));
        assert_eq!(p.access, Access::Write);
        assert_eq!(p.reads, ReadPolicy::Ask);
        assert_eq!(p.body.as_deref(), Some(&br#"{"a":1}"#[..]));
        assert!(p.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
        assert!(p.headers.iter().any(|(k, v)| k == "Content-Type" && v == "application/json"));
    }
    assert!(r.server.requests().is_empty());
    // Not asked for a request that fails its checks.
    let g = Recording { seen: Mutex::new(Vec::new()), answer: Decision::Allow };
    let _ = r.engine.call(&r.target, &AgentRequest::get("//x"), &ctx(), &g);
    assert!(g.seen.lock().unwrap().is_empty());
}

/// The gate of a decided request allows only that request,
/// byte for byte; any difference (method, path, query, one header, body, the response bound,
/// a changed template) is `denied` and nothing is sent.
#[test]
fn exact_gate_denies_any_difference() {
    let mut r = rig(bearer());
    r.target.agent_headers = vec!["x-trace".into()];
    let mut base = AgentRequest::new("POST", "/items");
    base.body = Some(json!({"a": 1}));
    base.headers = vec![("x-trace".into(), "1".into())];
    let gate = ExactGate { approved: r.engine.check(&r.target, &base).unwrap() };
    let mut variants: Vec<(&str, AgentRequest)> = Vec::new();
    let mut v = base.clone();
    v.method = "PUT".into();
    variants.push(("method", v));
    let mut v = base.clone();
    v.path = "/items/".into();
    variants.push(("path", v));
    let mut v = base.clone();
    v.query = Some(json!({"a": 1}).as_object().unwrap().clone());
    variants.push(("query", v));
    let mut v = base.clone();
    v.headers = vec![("x-trace".into(), "2".into())];
    variants.push(("header value", v));
    let mut v = base.clone();
    v.headers = vec![("X-Trace".into(), "1".into())];
    variants.push(("header name", v));
    let mut v = base.clone();
    v.headers.push(("Accept".into(), "*/*".into()));
    variants.push(("one more header", v));
    let mut v = base.clone();
    v.body = Some(json!({"a": 2}));
    variants.push(("body", v));
    let mut v = base.clone();
    v.max_response_bytes = 4096;
    variants.push(("response bound", v));
    for (what, v) in &variants {
        let e = r.engine.call(&r.target, v, &ctx(), &gate).unwrap_err();
        assert_eq!(e.code, Code::Denied, "{what}");
    }
    // The same request to a target that changed after the decision.
    let mut moved = r.target.clone();
    moved.fixed_headers = vec![("X-Team".into(), "core".into())];
    assert_eq!(r.engine.call(&moved, &base, &ctx(), &gate).unwrap_err().code, Code::Denied, "fixed header");
    let mut moved = r.target.clone();
    moved.protected = true;
    assert_eq!(r.engine.call(&moved, &base, &ctx(), &gate).unwrap_err().code, Code::Denied, "protected");
    assert!(r.server.requests().is_empty(), "nothing was sent");
    // The identical request is sent.
    assert_eq!(r.engine.call(&r.target, &base, &ctx(), &gate).unwrap().status, 201);
    let got = r.server.requests();
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].method.as_str(), got[0].target.as_str(), got[0].body.as_slice()), ("POST", "/api/items", &br#"{"a":1}"#[..]));
}

/// `Engine::check` is the call's own grammar, without the network: the same refusals as
/// `call`, nothing sent, nothing logged, messages masked; a method-override header makes the
/// prepared request a write.
#[test]
fn check_refuses_what_call_refuses_and_sends_nothing() {
    let mut r = rig(bearer());
    r.target.agent_headers = vec!["x-http-method-override".into(), "x-trace".into()];
    let mut q = AgentRequest::get("/x");
    q.query = Some(json!({"k": TOKEN}).as_object().unwrap().clone());
    let mut d = AgentRequest::new("DELETE", "/x");
    d.headers = vec![("x-trace".into(), "1".into())];
    let cases: Vec<(AgentRequest, Code)> = vec![
        (AgentRequest::get("//evil.example/x"), Code::BadPath),
        (q, Code::SecretInRequest),
        (d, Code::NotAllowed),
        ({
            let mut h = AgentRequest::get("/x");
            h.headers = vec![("Authorization".into(), "x".into())];
            h
        }, Code::BadHeader),
    ];
    for (req, code) in &cases {
        let e = r.engine.check(&r.target, req).unwrap_err();
        assert_eq!(e.code, *code, "{req:?}");
        assert_eq!(r.engine.call(&r.target, req, &ctx(), &AllowAll).unwrap_err().code, *code, "call agrees: {req:?}");
        assert_clean("the error", &e.message);
    }
    let mut none = r.target.clone();
    none.reference = "svc/app/tst".into();
    assert_eq!(r.engine.check(&none, &AgentRequest::get("/x")).unwrap_err().code, Code::NoKeys);
    let mut base = r.target.clone();
    base.base_url = "https://user@example.invalid".into();
    assert_eq!(r.engine.check(&base, &AgentRequest::get("/x")).unwrap_err().code, Code::BadBaseUrl);
    assert!(r.server.requests().is_empty());
    let calls = String::from_utf8_lossy(&r.log_bytes()).matches('\n').count();
    assert_eq!(calls, cases.len(), "only the calls were logged, not the checks");
    // A read with an override header is a write; without it a read.
    let mut o = AgentRequest::get("/x");
    o.headers = vec![("X-HTTP-Method-Override".into(), "DELETE".into())];
    assert_eq!(r.engine.check(&r.target, &o).unwrap().access, Access::Write);
    assert_eq!(r.engine.check(&r.target, &AgentRequest::get("/x")).unwrap().access, Access::Read);
    // check takes no network and no limit token; the checked request is then sent as is.
    let p = r.engine.check(&r.target, &AgentRequest::get("/x")).unwrap();
    assert_eq!(p.url, format!("{}/api/x", r.server.origin()));
    assert!(p.headers.iter().all(|(k, _)| !k.eq_ignore_ascii_case("authorization")));
    assert!(r.server.requests().is_empty());
}

/// A call refused for carrying a key logs no path and no
/// query. Ferrum's encoding of the agent's query (base64's `+` and `/` as `%2B`, `%2F`) would
/// hide the key from the log's mask.
#[test]
fn a_refused_key_never_reaches_the_log() {
    let mut r = rig(bearer());
    r.target.log_query_values = true;
    let key = "zq7canary-key-?>?>~~>-0123";
    set(&r.secrets, "conn:svc/app/stage#extra", key);
    let b64 = STANDARD.encode(key);
    assert!(b64.contains('+') && b64.contains('/'), "{b64}");
    let mut by_name = AgentRequest::get("/x");
    by_name.query = Some(json!({b64.clone(): "1"}).as_object().unwrap().clone());
    let mut by_value = AgentRequest::get("/x");
    by_value.query = Some(json!({"q": b64.clone()}).as_object().unwrap().clone());
    let by_path = AgentRequest::get(&format!("/x/{}", b64.replace('+', "%2B")));
    for req in [&by_name, &by_value, &by_path] {
        assert_eq!(r.err(req).code, Code::SecretInRequest, "{req:?}");
        let e = r.engine.check(&r.target, req).unwrap_err();
        r.engine.log_refused(&r.target, req, &ctx(), &e);
    }
    assert!(r.server.requests().is_empty());
    let log = String::from_utf8_lossy(&r.log_bytes()).into_owned();
    assert_eq!(log.matches("secret_in_request").count(), 6, "{log}");
    let encoded = ferrum_vault::engine::url::encode_component(&b64);
    for needle in [key.to_string(), b64.clone(), b64[4..b64.len() - 4].to_string(), encoded.clone(), encoded.to_lowercase(), b64.replace('+', "%2B")] {
        assert!(!log.contains(&needle), "the log holds {needle}: {log}");
    }
    assert!(!log.contains("zq7canary") && !log.contains("%2B") && !log.contains("%2F"), "{log}");
}

#[test]
fn policy_hooks() {
    let posts = vec!["/rest/api/3/search".to_string(), "/api/*/query".to_string()];
    assert_eq!(classify("GET", "/x", &posts), Access::Read);
    assert_eq!(classify("HEAD", "/x", &posts), Access::Read);
    assert_eq!(classify("POST", "/x", &posts), Access::Write);
    assert_eq!(classify("POST", "/rest/api/3/search", &posts), Access::Read);
    assert_eq!(classify("POST", "/api/v1/query", &posts), Access::Read);
    assert_eq!(classify("POST", "/api/v1/x/query", &posts), Access::Write);
    assert_eq!(classify("POST", "/api//query", &posts), Access::Write);
    assert_eq!(classify("PUT", "/rest/api/3/search", &posts), Access::Write);
    assert_eq!(classify("DELETE", "/x", &posts), Access::Write);
    // 10.2.
    assert!(needs_approval(Access::Read, ReadPolicy::Ask, false, false));
    assert!(!needs_approval(Access::Read, ReadPolicy::Allow, false, false));
    assert!(!needs_approval(Access::Read, ReadPolicy::Ask, false, true));
    assert!(needs_approval(Access::Read, ReadPolicy::Ask, true, true));
    assert!(needs_approval(Access::Write, ReadPolicy::Allow, false, true));
    assert_eq!(ReadPolicy::default(), ReadPolicy::Ask);
    assert_eq!(Target::new("a/b", "https://x", Auth::None).reads, ReadPolicy::Ask);
}

/// A clock that sets a cancel flag at its first sleep: a Stop (or Vault turned off) that arrives
/// while a worker waits for Retry-After.
struct CancelAtSleep {
    inner: FakeClock,
    flag: Arc<AtomicBool>,
}

impl ferrum_vault::engine::Clock for CancelAtSleep {
    fn now(&self) -> Duration {
        self.inner.now()
    }
    fn sleep(&self, d: Duration) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.sleep(d);
    }
}

#[test]
fn a_cancel_ends_the_retry_after_wait_at_the_next_second() {
    let flag = Arc::new(AtomicBool::new(false));
    let clock = Arc::new(CancelAtSleep { inner: FakeClock::new(), flag: flag.clone() });
    let r = rig_with(faults(), bearer(), clock.clone());
    let plan = CallContext { retry_rate_limited: true, cancel: Some(flag), ..ctx() };
    // "busy" answers 503 with Retry-After: 2 for ever: the wait is cut after one second, and the
    // call ends as cancelled instead of sleeping the whole wait and retrying.
    let e = r.engine.call(&r.target, &AgentRequest::get("/p/busy/x"), &plan, &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::Cancelled);
    assert_eq!(clock.inner.slept(), vec![Duration::from_secs(1)]);
    assert_eq!(r.server.requests().len(), 1, "no second request");
}

#[test]
fn cancel_before_sending() {
    let r = rig(bearer());
    let flag = Arc::new(AtomicBool::new(true));
    let c = CallContext { cancel: Some(flag), ..ctx() };
    let e = r.engine.call(&r.target, &AgentRequest::get("/x"), &c, &AllowAll).unwrap_err();
    assert_eq!(e.code, Code::Cancelled);
    assert!(r.server.requests().is_empty());
}

// ----------------------------------------------------------------------------- the log and the pool

#[test]
fn the_log_has_every_call_and_no_secret() {
    let r = rig(bearer());
    let mut req = AgentRequest::get("/echo");
    req.query = Some(json!({"page": 2, "filter": "name"}).as_object().unwrap().clone());
    r.call(&req).unwrap();
    r.get("/headers").unwrap();
    r.get("/split").unwrap();
    let _ = r.get("//bad");
    let entries = r.engine.log().unwrap().read("svc").unwrap();
    assert_eq!(entries.len(), 4);
    let e = &entries[0];
    assert_eq!(e.connection, "svc/app/stage");
    assert_eq!(e.method, "GET");
    assert_eq!(e.path, "/echo?filter=…&page=…");
    assert_eq!(e.status, Some(200));
    assert_eq!(e.outcome, "ok");
    assert!(e.ms.is_some() && e.bytes.is_some() && e.masked > 0);
    assert_eq!(e.who, "test");
    assert_eq!(entries[3].outcome, "bad_path");
    assert_clean("the log", &String::from_utf8_lossy(&r.log_bytes()));
}

/// Agents' `fetch` calls never take every worker. With the pool
/// full of slow agent calls (more than the workers), the user's own call (a Test of a
/// connection) starts at once instead of waiting behind them; the agents' calls all finish.
#[test]
fn agent_fetches_leave_room_for_the_users_own_calls() {
    let mut r = rig(bearer());
    r.target.limits = RateSpec { per_second: 1000, concurrent: 16 };
    let (tx, rx) = std::sync::mpsc::channel();
    let agent = CallContext { single_fetch: true, ..ctx() };
    let mut slow = AgentRequest::get("/slow");
    slow.query = Some(json!({"ms": 3000}).as_object().unwrap().clone());
    for _ in 0..12 {
        let tx = tx.clone();
        r.engine.submit(r.target.clone(), slow.clone(), agent.clone(), Arc::new(AllowAll), move |res| {
            let _ = tx.send(("agent", res.map(|x| x.status)));
        });
    }
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    let user = tx.clone();
    r.engine.submit(r.target.clone(), AgentRequest::get("/x"), ctx(), Arc::new(AllowAll), move |res| {
        let _ = user.send(("user", res.map(|x| x.status)));
    });
    let (who, res) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!((who, res), ("user", Ok(200)), "the user's call came first");
    assert!(t.elapsed() < Duration::from_millis(1500), "it did not wait for an agent's call: {:?}", t.elapsed());
    for _ in 0..12 {
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)).unwrap(), ("agent", Ok(200)));
    }
    assert!(r.engine.workers() <= 8);
}

/// An engine configured with fewer than 3 workers still
/// keeps the user's reserve: with every agent worker busy on a slow call, the user's own call
/// (a Test) starts at once, for 1 and 2 configured workers alike.
#[test]
fn the_users_reserve_holds_with_fewer_than_three_workers() {
    for workers in [1, 2] {
        let server = FakeServer::start(Script::default()).unwrap();
        let engine = Engine::new(secrets(), Arc::new(SystemClock::new()), EngineConfig { os_roots: false, log_dir: None, version: "9.9.9".into(), workers });
        let mut target = Target::new("svc/app/stage", &format!("{}/api", server.origin()), bearer());
        target.limits = RateSpec { per_second: 1000, concurrent: 16 };
        let (tx, rx) = std::sync::mpsc::channel();
        let agent = CallContext { single_fetch: true, ..ctx() };
        let mut slow = AgentRequest::get("/slow");
        slow.query = Some(json!({"ms": 3000}).as_object().unwrap().clone());
        for _ in 0..4 {
            let tx = tx.clone();
            engine.submit(target.clone(), slow.clone(), agent.clone(), Arc::new(AllowAll), move |res| {
                let _ = tx.send(("agent", res.map(|x| x.status)));
            });
        }
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        let user = tx.clone();
        engine.submit(target.clone(), AgentRequest::get("/x"), ctx(), Arc::new(AllowAll), move |res| {
            let _ = user.send(("user", res.map(|x| x.status)));
        });
        let (who, res) = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!((who, res), ("user", Ok(200)), "{workers} workers: the user's call came first");
        assert!(t.elapsed() < Duration::from_millis(1500), "{workers} workers: it did not wait for an agent's call: {:?}", t.elapsed());
        for _ in 0..4 {
            assert_eq!(rx.recv_timeout(Duration::from_secs(30)).unwrap(), ("agent", Ok(200)), "{workers} workers");
        }
    }
}

#[test]
fn the_pool_runs_calls_and_ends_when_idle() {
    let r = rig(bearer());
    let (tx, rx) = std::sync::mpsc::channel();
    for i in 0..20 {
        let tx = tx.clone();
        r.engine.submit(r.target.clone(), AgentRequest::get(&format!("/n/{i}")), ctx(), Arc::new(AllowAll), move |res| {
            let _ = tx.send(res.map(|x| x.status));
        });
    }
    for _ in 0..20 {
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), Ok(200));
    }
    assert!(r.engine.workers() <= 8);
    let t = Instant::now();
    while r.engine.workers() > 0 && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(r.engine.workers(), 0, "no worker thread left when idle");
    assert_eq!(r.server.requests().len(), 20);
}

// ------------------------------------------------------------------------------------------
// the local endpoint's lenient headers. The MCP door stays strict.

/// `req` as the local endpoint's door sends it.
fn lenient(mut req: AgentRequest) -> AgentRequest {
    req.lenient_headers = true;
    req
}

fn with_headers(mut req: AgentRequest, h: &[(&str, &str)]) -> AgentRequest {
    req.headers = h.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    req
}

/// The values of header `name` (any case) the server received, in order.
fn received(q: &ferrum_vault::fake_http::Recorded, name: &str) -> Vec<String> {
    q.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).collect()
}

/// What strict mode refuses as `bad_header` and lenient mode leaves out, among them an
/// agent's own `Authorization` in every case: it never reaches the server, and Ferrum's is the
/// only one sent. The names come back lower case, each once, never a value.
#[test]
fn lenient_headers_drops_what_strict_refuses_and_reports_the_names() {
    let r = rig(bearer());
    let dropped: [(&str, &str); 14] = [
        ("Authorization", "Bearer agent-own-token"),
        ("cookie", "a=b"),
        ("X-Forwarded-For", "1.2.3.4"),
        ("Forwarded", "for=x"),
        ("Proxy-Authorization", "x"),
        ("User-Agent", "curl/8.5"),
        ("Accept-Encoding", "gzip"),
        ("Connection", "keep-alive"),
        ("Host", "evil.example"),
        ("TE", "trailers"),
        ("X-Unknown", "x"),
        ("x-stainless-lang", "js"),
        ("Content-Length", "5"),
        ("Expect", "100-continue"),
    ];
    for (k, v) in dropped {
        let strict = with_headers(AgentRequest::get("/x"), &[(k, v)]);
        assert_eq!(r.err(&strict).code, Code::BadHeader, "strict refuses {k}");
    }
    assert!(r.server.requests().is_empty(), "strict sent nothing");
    for auth in ["Authorization", "authorization", "AUTHORIZATION", "aUtHoRiZaTiOn"] {
        for value in [String::from("Bearer agent-own-token"), String::from("Bearer sk-not-a-stored-key-0000"), String::new(), "Basic eDp5".into()] {
            let req = lenient(with_headers(AgentRequest::get("/x"), &[(auth, &value), ("Accept", "application/json")]));
            assert_eq!(r.call(&req).unwrap().status, 200, "{auth}: {value}");
            let q = r.server.requests().pop().unwrap();
            assert_eq!(received(&q, "authorization"), vec![format!("Bearer {TOKEN}")], "{auth}: Ferrum's own and only Ferrum's");
            assert_eq!(q.header("accept"), Some("application/json"));
            let p = r.engine.check(&r.target, &req).unwrap();
            assert_eq!(p.dropped, vec!["authorization".to_string()]);
        }
    }
    let all: Vec<(&str, &str)> = dropped.to_vec();
    let req = lenient(with_headers(AgentRequest::get("/x"), &all));
    let p = r.engine.check(&r.target, &req).unwrap();
    let names: Vec<String> = dropped.iter().map(|(k, _)| k.to_ascii_lowercase()).collect();
    assert_eq!(p.dropped, names, "every name once, lower case, in order");
    for (_, v) in dropped {
        assert!(p.dropped.iter().all(|n| n != v), "no value among the names");
    }
    assert!(p.headers.iter().all(|(k, _)| dropped.iter().all(|(d, _)| !k.eq_ignore_ascii_case(d)) || k == "User-Agent" || k == "Accept-Encoding"), "{:?}", p.headers);
    r.call(&req).unwrap();
    let q = r.server.requests().pop().unwrap();
    assert_eq!(received(&q, "authorization"), vec![format!("Bearer {TOKEN}")]);
    assert_eq!(received(&q, "user-agent"), vec!["Ferrum/9.9.9".to_string()]);
    assert_eq!(received(&q, "accept-encoding"), vec!["identity".to_string()]);
    assert_eq!(q.header("host"), Some(format!("127.0.0.1:{}", r.server.port()).as_str()));
    for h in ["cookie", "x-forwarded-for", "forwarded", "proxy-authorization", "te", "x-unknown", "x-stainless-lang", "expect"] {
        assert!(q.header(h).is_none(), "{h} was not sent");
    }
    // At most 16 names; the rest counted.
    let many: Vec<(String, String)> = (0..20).map(|i| (format!("X-Sdk-{i}"), "1".to_string())).collect();
    let mut req = lenient(AgentRequest::get("/x"));
    req.headers = many;
    let p = r.engine.check(&r.target, &req).unwrap();
    assert_eq!(p.dropped.len(), 17, "{:?}", p.dropped);
    assert_eq!(p.dropped[..16].to_vec(), (0..16).map(|i| format!("x-sdk-{i}")).collect::<Vec<_>>());
    assert_eq!(p.dropped[16], "and 4 more");
    // The MCP door's request is strict, and drops nothing.
    let p = r.engine.check(&r.target, &AgentRequest::get("/x")).unwrap();
    assert!(p.dropped.is_empty());
}

/// Leaving these out would change what a write does: refused in lenient mode too, nothing sent.
#[test]
fn a_precondition_or_range_header_on_a_write_is_refused_not_dropped() {
    let mut r = rig(bearer());
    for (k, v) in [("Content-Range", "bytes 0-9/100"), ("If-Unmodified-Since", "Sat, 01 Nov 2025 00:00:00 GMT"), ("If-Range", "\"e1\""), ("Content-Encoding", "gzip")] {
        for method in ["PUT", "PATCH", "POST"] {
            let mut req = lenient(with_headers(AgentRequest::new(method, "/items/1"), &[(k, v), ("x-unknown", "1")]));
            req.body = Some(json!({"a": 1}));
            let e = r.err(&req);
            assert_eq!(e.code, Code::BadHeader, "{method} {k}");
            assert!(e.message.contains(&k.to_ascii_lowercase()), "{}", e.message);
            assert!(!e.message.contains(v), "no value in the answer: {}", e.message);
        }
        let get = lenient(with_headers(AgentRequest::get("/x"), &[(k, v)]));
        assert_eq!(r.err(&get).code, Code::BadHeader, "GET {k}");
    }
    assert!(r.server.requests().is_empty(), "nothing was sent");
    // Listed by the connection: kept and sent.
    r.target.agent_headers = vec!["If-Unmodified-Since".into()];
    let mut req = lenient(with_headers(AgentRequest::new("PUT", "/items/1"), &[("if-unmodified-since", "Sat, 01 Nov 2025 00:00:00 GMT")]));
    req.body = Some(json!({"a": 1}));
    r.call(&req).unwrap();
    assert_eq!(r.server.requests()[0].header("if-unmodified-since"), Some("Sat, 01 Nov 2025 00:00:00 GMT"));
}

/// An SDK sends ten or more headers: the limit of 8 counts the kept ones only.
#[test]
fn twelve_headers_of_an_sdk_pass_when_at_most_eight_are_kept() {
    let r = rig(bearer());
    let mut h: Vec<(String, String)> = (0..8).map(|i| (format!("X-Stainless-Header-{i}"), "v".to_string())).collect();
    h.push(("Authorization".into(), "Bearer sdk-placeholder".into()));
    h.push(("Accept".into(), "application/json".into()));
    h.push(("Content-Type".into(), "application/json".into()));
    h.push(("User-Agent".into(), "OpenAI/Python 1.0".into()));
    let mut req = lenient(AgentRequest::new("POST", "/items"));
    req.headers = h.clone();
    req.body_text = Some("{}".into());
    assert_eq!(r.call(&req).unwrap().status, 201);
    let q = r.server.requests().pop().unwrap();
    assert_eq!(received(&q, "authorization"), vec![format!("Bearer {TOKEN}")]);
    assert_eq!((q.header("accept"), q.header("content-type")), (Some("application/json"), Some("application/json")));
    let p = r.engine.check(&r.target, &req).unwrap();
    assert_eq!(p.dropped.len(), 10, "{:?}", p.dropped);
    // Strict: more than 8 headers are refused before they are looked at (unchanged).
    let mut strict = req.clone();
    strict.lenient_headers = false;
    assert_eq!(r.err(&strict).code, Code::BadHeader);
    // Lenient: nine KEPT headers are still too many.
    r.server.requests();
    let mut nine = lenient(AgentRequest::get("/x"));
    nine.headers = vec![("Accept".into(), "a".into()), ("Prefer".into(), "p".into()), ("If-Match".into(), "m".into()), ("If-None-Match".into(), "n".into()), ("Idempotency-Key".into(), "k".into())];
    let mut r2 = rig(bearer());
    r2.target.agent_headers = vec!["x-a".into(), "x-b".into(), "x-c".into(), "x-d".into()];
    nine.headers.extend(["x-a", "x-b", "x-c", "x-d"].iter().map(|k| (k.to_string(), "1".to_string())));
    let e = r2.err(&nine);
    assert_eq!((e.code, e.message.as_str()), (Code::BadHeader, "at most 8 headers"));
    assert!(r2.server.requests().is_empty());
}

#[test]
fn a_dropped_name_sent_twice_is_dropped_once_and_a_kept_one_twice_is_refused() {
    let r = rig(bearer());
    let req = lenient(with_headers(AgentRequest::get("/x"), &[("X-Unknown", "1"), ("x-unknown", "2"), ("Cookie", "a"), ("X-UNKNOWN", "3")]));
    let p = r.engine.check(&r.target, &req).unwrap();
    assert_eq!(p.dropped, vec!["x-unknown".to_string(), "cookie".to_string()]);
    r.call(&req).unwrap();
    let twice = lenient(with_headers(AgentRequest::get("/x"), &[("Accept", "a"), ("x-unknown", "1"), ("accept", "b")]));
    let e = r.err(&twice);
    assert_eq!(e.code, Code::BadHeader);
    assert!(e.message.contains("set twice"), "{}", e.message);
    assert_eq!(r.server.requests().len(), 1, "only the first was sent");
}

/// `Keep-Alive` is hop-by-hop: never from the agent, even when a template lists it in
/// `agent_headers` (such a template still loads; the name is then listed but never sent, as a
/// listed `User-Agent` is). Lenient mode drops it and names it; strict mode refuses it as it
/// refuses the other names Ferrum sets.
#[test]
fn keep_alive_is_never_from_the_agent_even_when_listed() {
    let mut r = rig(bearer());
    r.target.agent_headers = vec!["Keep-Alive".into(), "User-Agent".into()];
    for k in ["Keep-Alive", "keep-alive", "KEEP-ALIVE"] {
        let req = lenient(with_headers(AgentRequest::get("/x"), &[(k, "timeout=5, max=1000"), ("Accept", "application/json")]));
        assert_eq!(r.call(&req).unwrap().status, 200, "{k}");
        let q = r.server.requests().pop().unwrap();
        assert!(received(&q, "keep-alive").is_empty(), "{k} was not sent");
        assert_eq!(q.header("accept"), Some("application/json"));
        let p = r.engine.check(&r.target, &req).unwrap();
        assert_eq!(p.dropped, vec!["keep-alive".to_string()], "{k}");
        assert!(p.headers.iter().all(|(n, _)| !n.eq_ignore_ascii_case("keep-alive")), "{k}");
        // strict (the MCP door): refused like the other names Ferrum sets, nothing sent
        let sent = r.server.requests().len();
        let strict = with_headers(AgentRequest::get("/x"), &[(k, "timeout=5")]);
        let e = r.err(&strict);
        assert_eq!(e.code, Code::BadHeader, "{k}");
        assert!(e.message.contains("set by Ferrum"), "{}", e.message);
        assert_eq!(r.server.requests().len(), sent, "strict sent nothing");
    }
    // unlisted, as before: strict refuses it and lenient drops it
    r.target.agent_headers.clear();
    assert_eq!(r.err(&with_headers(AgentRequest::get("/x"), &[("Keep-Alive", "timeout=5")])).code, Code::BadHeader);
    let p = r.engine.check(&r.target, &lenient(with_headers(AgentRequest::get("/x"), &[("Keep-Alive", "timeout=5")]))).unwrap();
    assert_eq!(p.dropped, vec!["keep-alive".to_string()]);
}

/// The connection's own header names (the key's header, an extra secret header, a fixed
/// header) from the agent are left out: the server gets the connection's values, once.
#[test]
fn the_connection_s_own_header_names_are_dropped() {
    let mut r = rig(Auth::Header { header: "X-Api-Key".into(), prefix: String::new(), field: "value".into() });
    r.target.fixed_headers = vec![("X-Org".into(), "core".into())];
    r.target.extra_secret_headers = vec![("X-Org-Key".into(), "secret_key".into())];
    let req = lenient(with_headers(AgentRequest::get("/x"), &[("X-Org", "evil"), ("x-api-key", "agent-own"), ("X-ORG-KEY", "agent-own"), ("x-org", "again")]));
    assert_eq!(r.call(&req).unwrap().status, 200);
    let q = r.server.requests().pop().unwrap();
    assert_eq!(received(&q, "x-org"), vec!["core".to_string()]);
    assert_eq!(received(&q, "x-api-key"), vec![TOKEN.to_string()]);
    assert_eq!(received(&q, "x-org-key"), vec![PASS.to_string()]);
    let p = r.engine.check(&r.target, &req).unwrap();
    assert_eq!(p.dropped, vec!["x-org".to_string(), "x-api-key".to_string(), "x-org-key".to_string()]);
    // Even when the template lists the fixed header for agents: the fixed value wins.
    r.target.agent_headers = vec!["X-Org".into()];
    r.call(&req).unwrap();
    assert_eq!(received(&r.server.requests().pop().unwrap(), "x-org"), vec!["core".to_string()]);
}

/// The MCP door: `lenient_headers` is false wherever a request is made, and everything it
/// refused before is refused with the same sentence.
#[test]
fn strict_requests_are_unchanged() {
    assert!(!AgentRequest::new("GET", "/x").lenient_headers);
    assert!(!AgentRequest::get("/x").lenient_headers);
    let routed = ferrum_vault::hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fetch", "arguments": {"connection": "svc/app/stage", "method": "GET", "path": "/x", "headers": {"Accept": "a"}}}}));
    match routed {
        ferrum_vault::hub::Route::Call { call: ferrum_vault::hub::ToolCall::Fetch(a), .. } => assert!(!a.request.lenient_headers),
        other => panic!("not a fetch: {other:?}"),
    }
    let mut r = rig(Auth::Header { header: "X-Api-Key".into(), prefix: String::new(), field: "value".into() });
    r.target.fixed_headers = vec![("X-Team".into(), "core".into())];
    let cases: [(&str, &str, &str); 8] = [
        ("Authorization", "x", "the header Authorization is set by Ferrum, not by the agent"),
        ("Cookie", "a=b", "the header Cookie is set by Ferrum, not by the agent"),
        ("X-Api-Key", "mine", "the header X-Api-Key is set by Ferrum, not by the agent"),
        ("X-Team", "other", "the header X-Team is set by Ferrum, not by the agent"),
        ("User-Agent", "curl", "the header User-Agent is set by Ferrum, not by the agent"),
        ("X-Unknown", "x", "the header X-Unknown is not on the connection's allow-list"),
        ("X-HTTP-Method-Override", "GET", "the header X-HTTP-Method-Override is not on the connection's allow-list"),
        ("Content-Range", "bytes 0-1/2", "the header Content-Range is not on the connection's allow-list"),
    ];
    for (k, v, sentence) in cases {
        let e = r.err(&with_headers(AgentRequest::get("/x"), &[(k, v)]));
        assert_eq!((e.code, e.message.as_str()), (Code::BadHeader, sentence));
    }
    let mut nine = AgentRequest::get("/x");
    nine.headers = (0..9).map(|i| (format!("X-Unknown-{i}"), "1".to_string())).collect();
    let e = r.err(&nine);
    assert_eq!((e.code, e.message.as_str()), (Code::BadHeader, "at most 8 headers"));
    let e = r.err(&with_headers(AgentRequest::get("/x"), &[("Accept", "a"), ("accept", "b")]));
    assert_eq!((e.code, e.message.as_str()), (Code::BadHeader, "the header accept is set twice"));
    assert!(r.server.requests().is_empty());
}

/// One access rule for both doors: for each request, the MCP door and the
/// local door agree on read or write with `Engine::access_of` (what the service refuses a Plan
/// chat's write on and records), or the local door refuses.
#[test]
fn one_access_rule_for_both_doors() {
    let mut r = rig(bearer());
    r.target.read_posts = vec!["/search".into()];
    let override_listed = {
        let mut t = r.target.clone();
        t.agent_headers = vec!["x-http-method-override".into()];
        t
    };
    let post = |path: &str, h: &[(&str, &str)]| {
        let mut q = with_headers(AgentRequest::new("POST", path), h);
        q.body = Some(json!({"q": 1}));
        q
    };
    let mut method_query = AgentRequest::get("/x");
    method_query.query = Some(json!({"_method": "DELETE"}).as_object().unwrap().clone());
    let table: Vec<(&str, AgentRequest)> = vec![
        ("GET", AgentRequest::get("/x")),
        ("HEAD", AgentRequest::new("HEAD", "/x")),
        ("GET + override", with_headers(AgentRequest::get("/x"), &[("X-HTTP-Method-Override", "DELETE")])),
        ("GET + other override", with_headers(AgentRequest::get("/x"), &[("x-method-override", "PUT")])),
        ("GET + _method", method_query),
        ("POST read", post("/search", &[])),
        ("POST read + override", post("/search", &[("X-HTTP-Method", "DELETE")])),
        ("POST write", post("/items", &[])),
        ("POST write + override GET", post("/items", &[("X-HTTP-Method-Override", "GET")])),
        ("POST read + dropped", post("/search", &[("Authorization", "x"), ("X-Unknown", "1")])),
        ("PUT", post("/items", &[]).tap_method("PUT")),
        ("GET + dropped", with_headers(AgentRequest::get("/x"), &[("Cookie", "a")])),
    ];
    // A template's fixed override header: a write for both functions.
    let override_fixed = {
        let mut t = r.target.clone();
        t.fixed_headers = vec![("X-HTTP-Method-Override".into(), "GET".into())];
        t
    };
    assert_eq!(Engine::access_of(&override_fixed, &AgentRequest::get("/x")), Access::Write);
    for target in [&r.target, &override_listed, &override_fixed] {
        for (what, req) in &table {
            let given = Engine::access_of(target, req);
            let strict = r.engine.check(target, req);
            let local = r.engine.check(target, &lenient(req.clone()));
            match &local {
                Ok(p) => {
                    assert_eq!(p.access, given, "{what}: the local door and access_of agree");
                    if let Ok(s) = &strict {
                        assert_eq!(s.access, p.access, "{what}: both doors agree");
                    }
                }
                Err(e) => assert_eq!(e.code, Code::BadHeader, "{what}: refused, not reclassified"),
            }
            if let Ok(s) = &strict {
                assert_eq!(s.access, given, "{what}: the MCP door and access_of agree");
            }
            // A request with an override the connection does not list never reaches a read.
            let has_override = req.headers.iter().any(|(k, _)| ferrum_vault::engine::METHOD_OVERRIDE_HEADERS.iter().any(|o| k.eq_ignore_ascii_case(o)));
            if has_override && target.agent_headers.is_empty() && target.fixed_headers.is_empty() {
                assert!(local.is_err(), "{what}: refused");
            }
        }
    }
    assert!(r.server.requests().is_empty());
}

trait TapMethod {
    fn tap_method(self, m: &str) -> Self;
}

impl TapMethod for AgentRequest {
    fn tap_method(mut self, m: &str) -> Self {
        self.method = m.to_string();
        self
    }
}

// ----------------------------------------------------------------------------- the key as the Basic user name

/// `curl -u <key>:` (Stripe, Mailgun, Twilio): the password field is empty, so the engine reads
/// the user name alone and sends `Basic base64("<key>:")`.
fn lone_user() -> Auth {
    Auth::Basic { user: BasicUser::Secret("public_key".into()), password_field: String::new() }
}

/// Every form of the lone key a hostile service could send back or an agent could send:
/// the key, `base64(key)`, `base64(key:)`, the header value `Basic base64(key:)` and that
/// value encoded once more.
fn lone_forms() -> Vec<String> {
    let sent = format!("Basic {}", STANDARD.encode(format!("{USER}:")));
    vec![USER.to_string(), STANDARD.encode(USER), STANDARD.encode(format!("{USER}:")), sent.clone(), STANDARD.encode(&sent)]
}

/// What must never be in an answer: the key and the pair `key:` in every listed form, and the
/// sent value and its credential (one encoding step of the header on the wire).
fn lone_canary() -> Masker {
    let sent = format!("Basic {}", STANDARD.encode(format!("{USER}:")));
    let cred = STANDARD.encode(format!("{USER}:"));
    Masker::new(vec![
        MaskItem::new("user", USER.as_bytes()),
        MaskItem::new("pair", format!("{USER}:").as_bytes()),
        MaskItem::new("sent", sent.as_bytes()),
        MaskItem::new("sent-credential", cred.as_bytes()),
    ])
}

fn assert_lone_clean(what: &str, text: &str) {
    if let Some(l) = lone_canary().find(text.as_bytes()) {
        panic!("{what} holds a form of {l}: {text}");
    }
    assert_clean(what, text);
}

#[test]
fn a_key_as_the_basic_user_name_is_sent_with_an_empty_password() {
    let r = rig(lone_user());
    r.get("/x").unwrap();
    let want = format!("Basic {}", STANDARD.encode(format!("{USER}:")));
    assert_eq!(r.server.requests()[0].header("authorization"), Some(want.as_str()));
    // a plain user name with no password is never sent (no key at all): refused, nothing sent
    let r = rig(Auth::Basic { user: BasicUser::Plain("alice-the-user".into()), password_field: String::new() });
    assert_eq!(r.err(&AgentRequest::get("/x")).code, Code::NoKeys);
    assert!(r.server.requests().is_empty());
}

#[test]
fn a_hostile_service_echoing_the_lone_key_in_any_form_is_masked() {
    let r = rig(lone_user());
    for path in ["/echo", "/echo-json", "/echo-escaped", "/echo-ndjson", "/inject", "/headers"] {
        let resp = r.get(path).unwrap();
        let body = resp.body.clone().unwrap_or_default();
        assert!(resp.masked >= 1, "{path}: {body}");
        assert_lone_clean(&format!("{path} body"), &body);
        for (k, v) in &resp.headers {
            assert_lone_clean(&format!("{path} header {k}"), v);
        }
        if path != "/echo" && path != "/headers" && path != "/echo-ndjson" {
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap_or_else(|_| panic!("{path}: still JSON: {body}"));
            let mut strings = Vec::new();
            every_string(&parsed, &mut strings);
            for s in strings {
                assert_lone_clean(&format!("a string of {path}"), &s);
            }
        }
    }
    // `base64(key:)` joined by the service from two halves is replaced whole, with no tail left
    let pair = STANDARD.encode(format!("{USER}:"));
    let (a, b) = pair.split_at(10);
    let mut req = AgentRequest::get("/concat");
    req.query = Some(json!({"a": a, "b": b}).as_object().unwrap().clone());
    assert_eq!(r.call(&req).unwrap().body.as_deref(), Some("[masked:svc/app/stage#public_key:]"));
    assert_lone_clean("the log", &String::from_utf8_lossy(&r.log_bytes()));
}

#[test]
fn an_agent_request_carrying_the_lone_key_in_any_form_is_refused() {
    let r = rig(lone_user());
    for (i, form) in lone_forms().into_iter().enumerate() {
        let mut query = AgentRequest::get("/x");
        query.query = Some(json!({"k": form}).as_object().unwrap().clone());
        let mut header = AgentRequest::get("/x");
        header.headers = vec![("Accept".into(), form.clone())];
        let mut body = AgentRequest::new("POST", "/x");
        body.body = Some(json!({"note": form}));
        for (place, req) in [("query", query), ("header", header), ("body", body)] {
            let e = r.err(&req);
            assert_eq!(e.code, Code::SecretInRequest, "form {i} in the {place}");
            assert_lone_clean("the error", &e.message);
        }
    }
    assert!(r.server.requests().is_empty(), "no refused request was sent");
    assert_lone_clean("the log", &String::from_utf8_lossy(&r.log_bytes()));
}
