//! The `catalogs` fixture through the engine: the 150 key pairs,
//! one Basic pair per project and environment, every one with "canary" in its secret.

use std::sync::{Arc, Mutex};

use ferrum_vault::engine::{AgentRequest, AllowAll, Auth, BasicUser, CallContext, Engine, EngineConfig, RateSpec, SystemClock, Target};
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::model::Reference;
use ferrum_vault::secret::{MemorySecrets, SecretId};

const CSV: &str = include_str!("fixtures/catalogs-keys.csv");

#[test]
fn every_instance_authenticates_and_no_canary_comes_back() {
    let (script, keys) = Script::catalogs(CSV);
    assert_eq!(keys.len(), 150);
    let server = FakeServer::start(script).unwrap();
    let mut m = MemorySecrets::default();
    for k in &keys {
        let r = Reference::parse(&format!("catalogs/{}/{}", k.project, k.env)).unwrap();
        m.insert(SecretId::conn(&r, "public_key"), &k.public_key);
        m.insert(SecretId::conn(&r, "secret_key"), &k.secret_key);
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::new(
        Arc::new(Mutex::new(m)),
        Arc::new(SystemClock::new()),
        EngineConfig { os_roots: false, log_dir: Some(dir.path().join("log")), ..EngineConfig::default() },
    );
    let auth = Auth::Basic { user: BasicUser::Secret("public_key".into()), password_field: "secret_key".into() };
    let ctx = CallContext { who: "test".into(), ..CallContext::default() };
    for k in &keys {
        let reference = format!("catalogs/{}/{}", k.project, k.env);
        let mut t = Target::new(&reference, &format!("{}/p/{}/{}", server.origin(), k.project, k.env), auth.clone());
        t.limits = RateSpec { per_second: 1000, concurrent: 8 };
        let resp = engine.call(&t, &AgentRequest::get("/echo"), &ctx, &AllowAll).unwrap();
        assert_eq!(resp.status, 200, "{reference}");
        let body = resp.body.unwrap();
        assert!(!body.contains("canary"), "{reference}: {body}");
        assert!(resp.masked > 0);
    }
    // Another instance's keys get 401: a reference names one instance and nothing else.
    let k = &keys[0];
    let other = &keys[1];
    let t = Target::new(
        &format!("catalogs/{}/{}", other.project, other.env),
        &format!("{}/p/{}/{}", server.origin(), k.project, k.env),
        auth,
    );
    assert_eq!(engine.call(&t, &AgentRequest::get("/echo"), &ctx, &AllowAll).unwrap().status, 401);
    let log: String = std::fs::read_dir(dir.path().join("log"))
        .unwrap()
        .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
        .collect();
    assert_eq!(log.lines().count(), 151);
    assert!(!log.contains("canary"));
}
