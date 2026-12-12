//! `Command::QuickAdd` writes a template, its one instance, the key and the folder's
//! switch in one vault write and one seal, or nothing; a single connection answers to its
//! one-segment name; the local endpoint's door drops headers the MCP door refuses. The key is
//! the leak oracle: `zq7canary` is in no plain file, snapshot, answer, error or log line.

#[path = "opened/mod.rs"]
mod opened;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ferrum_vault::engine::{AgentRequest, SystemClock};
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::hub::{self, FetchArgs, Route, ToolCall};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{self, Auth, Connections, Folders, Instance, Reads, Reference, Template};
use ferrum_vault::seal::{self, Drift, Sealed};
use ferrum_vault::secret::{SecretId, SecretSource, SecretValue};
use ferrum_vault::service::*;
use ferrum_vault::store::VaultDir;
use ferrum_vault::engine::FakeClock;
use ferrum_vault::vault_file::{KdfParams, KeyKind, Leftover, NewKey, Switched, Unlock, VaultFile, test_hooks};
use serde_json::{Value, json};

const PASS: &str = "correct horse battery staple";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
/// The quick key: the leak oracle, a key's shape, characters encodings change.
const KEY: &str = "zq7canary-quick-0123456789/+=abc";
/// Another key, for a second connection.
const KEY2: &str = "zq7canary-other-9876543210/+=xyz";
const NAME: &str = "staging-api";
const NOT_ON: &str = "is not a connection turned on for this folder";
const SECRET_IN_REQUEST: &str = "the request contains a stored secret; the agent never needs one";

/// One test at a time: the write-failure hook is per vault folder, the turns are global.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn bearer() -> Auth {
    Auth::Bearer { token: "token".into() }
}

/// A template sent as any form could send it (the service's own checks are what is tested).
fn raw(name: &str, base: &str) -> Template {
    serde_json::from_value(json!({
        "name": name,
        "base_url": base,
        "environments": [{"name": "default", "reads": "allow"}],
        "auth": {"scheme": "bearer", "token": "token"}
    }))
    .unwrap()
}

fn quick_cmd(t: Template, key: &str, folder: Option<&str>) -> Command {
    Command::QuickAdd { template: t, secrets: vec![("token".into(), sv(key))], plain: BTreeMap::new(), folder: folder.map(str::to_string), seen: None, test_first: false }
}

/// Every form of `s` the leak check looks for: plain, hex, base64 and URL-safe base64 at the
/// three alignments, percent-encoded, JSON-escaped.
fn needles(s: &str) -> Vec<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
    let hex: String = s.bytes().map(|b| format!("{b:02x}")).collect();
    let json = serde_json::to_string(s).unwrap();
    let mut v = vec![s.to_string(), hex.to_uppercase(), hex, json[1..json.len() - 1].to_string(), "zq7canary".to_string()];
    v.push(percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string());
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

fn assert_clean(what: &str, text: &str) {
    for k in [KEY, KEY2] {
        for n in needles(k) {
            assert!(!text.contains(&n), "{what} holds a form of the key ({n}): {text}");
        }
    }
}

fn assert_bytes_clean(what: &str, b: &[u8]) {
    assert_clean(what, &String::from_utf8_lossy(b));
}

struct Fx {
    _g: MutexGuard<'static, ()>,
    d: tempfile::TempDir,
    cfg: PathBuf,
    server: FakeServer,
    s: Service,
    rx: Receiver<Event>,
    last: Option<Arc<Snapshot>>,
    /// Every error message and outcome seen, as text (the leak check reads them).
    said: Vec<String>,
}

impl Fx {
    /// A passphrase vault, set up and open; nothing saved.
    fn new() -> Fx {
        let g = serial();
        let server = FakeServer::start(Script::default()).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let ks = Arc::new(MemoryKeyStore::unavailable("no keyring"));
        let cfgc = ServiceConfig { config_dir: cfg.clone(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None }; // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
        let (s, rx) = Service::start(cfgc, Arc::new(|| {}));
        let mut f = Fx { _g: g, d, cfg, server, s, rx, last: None, said: Vec::new() };
        f.run(Command::Load).unwrap();
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        f
    }

    /// No vault yet, and a key store that answers (`ks`): the default form, a key-store vault
    /// made by the first save that has a key (the merge with the passphrase lane).
    fn with_store(ks: Arc<MemoryKeyStore>) -> Fx {
        let g = serial();
        let server = FakeServer::start(Script::default()).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let cfgc = ServiceConfig { config_dir: cfg.clone(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None }; // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
        let (s, rx) = Service::start(cfgc, Arc::new(|| {}));
        let mut f = Fx { _g: g, d, cfg, server, s, rx, last: None, said: Vec::new() };
        f.run(Command::Load).unwrap();
        f
    }

    fn base(&self) -> String {
        format!("{}/api", self.server.origin())
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(s) => self.last = Some(s),
                Event::Finished { id: got, result } if got == id => {
                    self.said.push(format!("{result:?}"));
                    if let Err(e) = &result {
                        self.said.push(e.message.clone());
                    }
                    return result;
                }
                e => self.said.push(format!("{e:?}")),
            }
        }
    }

    /// `QuickAdd` of `NAME` through `model::quick_template` (the form's way).
    fn quick(&mut self, folder: Option<&str>) -> Result<Outcome, Failure> {
        let t = model::quick_template(NAME, &self.base(), bearer(), true).expect("a quick template");
        self.run(quick_cmd(t, KEY, folder))
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }

    fn dir(&self) -> VaultDir {
        VaultDir::open(&self.cfg, &MemoryKeyStore::new()).unwrap()
    }

    fn vault(&self) -> VaultFile {
        VaultFile::open(&self.root(), Unlock::Passphrase(&sv(PASS))).unwrap()
    }

    fn copy(&self) -> Sealed {
        self.vault().sealed().cloned().unwrap_or_default()
    }

    fn files(&self) -> Connections {
        self.dir().load_connections().unwrap()
    }

    fn folders(&self) -> Folders {
        self.dir().load_folders().unwrap()
    }

    fn edit_files(&self, edit: impl FnOnce(&mut Connections)) {
        let mut c = self.files();
        edit(&mut c);
        self.dir().save_connections(&c).unwrap();
    }

    fn drift(&mut self) -> Vec<Drift> {
        self.run(Command::Load).unwrap();
        self.last.as_ref().expect("a snapshot").drift.clone()
    }

    /// The three files as bytes (None: not there).
    fn bytes(&self) -> [Option<Vec<u8>>; 3] {
        ["connections.json", "folders.json", "vault.bin"].map(|n| std::fs::read(self.root().join(n)).ok())
    }

    /// The leak oracle over everything a model could read: every file under the test's
    /// directory (vault.bin is sealed), the last snapshot, every answer and error, the log.
    fn assert_no_key_anywhere(&self) {
        fn walk(p: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() { walk(&p, out) } else { out.push(p) }
            }
        }
        let mut files = Vec::new();
        walk(self.d.path(), &mut files);
        assert!(!files.is_empty());
        for f in files {
            assert_bytes_clean(&f.display().to_string(), &std::fs::read(&f).unwrap());
        }
        if let Some(s) = &self.last {
            assert_clean("the snapshot", &format!("{s:?}"));
        }
        for s in &self.said {
            assert_clean("an answer", s);
        }
    }

    fn hub(&mut self, chat: &str, turn: u64, mode: ChatMode, tool: ToolCall) -> HubReply {
        let call = HubCall { chat: chat.into(), who: "Claude Code · chat \"t\"".into(), turn, folder: Some("/w".into()), window: HubWindow::Editor, mode, tool };
        match self.run(Command::HubCall(Box::new(call))) {
            Ok(Outcome::Hub(r)) => {
                self.said.push(format!("{r:?}"));
                r
            }
            other => panic!("a hub call answers with Outcome::Hub, got {other:?}"),
        }
    }

    /// A `fetch` through the MCP door (the hub's own argument checks).
    fn mcp(&mut self, mode: ChatMode, args: Value) -> HubReply {
        self.hub("chat-1", next_turn(), mode, mcp_fetch(args))
    }

    /// A `fetch` as the local endpoint's door sends it (`lenient_headers`).
    fn local(&mut self, mode: ChatMode, connection: &str, req: AgentRequest) -> HubReply {
        self.hub("chat-1", next_turn(), mode, local_fetch(connection, req))
    }

    fn log(&mut self, template: &str) -> Vec<String> {
        match self.run(Command::ReadLog { template: template.into(), project: None, environment: None, last: 100 }) {
            Ok(Outcome::Log(l)) => l,
            other => panic!("{other:?}"),
        }
    }

    /// `orders`: no projects, `stage` (reads allow) and `prod`, both keyed, on for "/w".
    fn orders(&mut self) {
        let t: Template = serde_json::from_value(json!({
            "name": "orders",
            "base_url": format!("{}/o/{{env}}", self.server.origin()),
            "environments": [{"name": "stage", "reads": "allow"}, {"name": "prod"}],
            "auth": {"scheme": "bearer", "token": "token"}
        }))
        .unwrap();
        self.run(Command::SaveTemplate { template: t, based_on: None, ca_seen: None, seen: None, replaces: None }).unwrap();
        for e in ["stage", "prod"] {
            let i = Instance::new(&Reference::parse(&format!("orders/{e}")).unwrap());
            self.run(Command::SaveInstance { instance: i, based_on: None, secrets: vec![("token".into(), sv(KEY2))], keep_previous: false, seen: None, test_first: false }).unwrap();
        }
        self.run(Command::SetFolder { folder: "/w".into(), template: "orders".into(), seen: None, on: true }).unwrap();
    }
}

fn next_turn() -> u64 {
    static TURN: AtomicUsize = AtomicUsize::new(1);
    TURN.fetch_add(1, Ordering::SeqCst) as u64
}

fn mcp_fetch(args: Value) -> ToolCall {
    match hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "fetch", "arguments": args}})) {
        Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    }
}

fn local_fetch(connection: &str, mut req: AgentRequest) -> ToolCall {
    req.lenient_headers = true;
    ToolCall::Fetch(Box::new(FetchArgs { connection: connection.into(), request: req, reason: None }))
}

fn get(conn: &str, path: &str) -> Value {
    json!({"connection": conn, "method": "GET", "path": path})
}

fn ok(r: HubReply) -> Value {
    match r {
        HubReply::Result(v) => v,
        other => panic!("expected a result, got {other:?}"),
    }
}

fn err(r: HubReply) -> (String, String) {
    match r {
        HubReply::Error { code, message } => (code, message),
        other => panic!("expected an error, got {other:?}"),
    }
}

fn refused(r: Result<Outcome, Failure>) -> Failure {
    match r {
        Err(f) => f,
        Ok(o) => panic!("expected a refusal, got {o:?}"),
    }
}

// ------------------------------------------------------------------------------- QuickAdd

#[test]
fn quick_add_writes_template_instance_key_and_switch_in_one_vault_write() {
    let mut f = Fx::new();
    let generation = f.vault().generation();
    assert!(matches!(f.quick(Some("/w")), Ok(Outcome::Done)));
    assert_eq!(f.vault().generation(), generation + 1, "one vault write");
    // The files.
    let c = f.files();
    let t = c.template(NAME).expect("the template");
    assert!(model::is_single(t));
    assert_eq!(t.environments.len(), 1);
    assert_eq!((t.environments[0].name.as_str(), t.environments[0].reads, t.environments[0].protected), ("default", Reads::Allow, false));
    assert_eq!(t.methods, ["GET", "HEAD", "POST", "PUT", "PATCH"]);
    assert_eq!((t.limits.per_second, t.limits.concurrent, t.limits.timeout_secs), (5, 4, 30));
    assert!(t.test.is_none() && !t.allow_http && t.fixed_headers.is_empty() && t.agent_headers.is_empty());
    let r = Reference::parse("staging-api/default").unwrap();
    let i = c.instance(&r).expect("its one instance");
    assert_eq!(i.fields_set.get("token").map(|s| s.len), Some(KEY.len()));
    assert_eq!(c.instances_of(NAME).count(), 1);
    assert!(f.folders().is_on("/w", NAME));
    // The sealed copy and the key: in the same write.
    let copy = f.copy();
    assert_eq!(copy.templates.get(NAME), Some(&seal::sealable(t)));
    assert!(copy.instances.contains_key("staging-api/default"));
    assert!(copy.folders.get("/w").is_some_and(|s| s.on.iter().any(|n| n == NAME)));
    let v = f.vault();
    assert_eq!(v.get(&SecretId::conn(&r, "token")).map(|k| k.expose().to_string()), Some(KEY.to_string()));
    // The user's own change: no Review afterwards.
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
}

#[test]
fn quick_add_refuses_an_existing_and_a_reserved_name_and_writes_nothing() {
    let mut f = Fx::new();
    f.orders();
    f.quick(Some("/w")).unwrap();
    let before = f.bytes();
    // A name a template has, and a quick key's own name again.
    for name in ["orders", NAME] {
        let e = refused(f.run(quick_cmd(raw(name, &f.base()), KEY2, Some("/w"))));
        assert_eq!(e.message, QUICK_EXISTS.replace("{name}", name));
        assert_eq!(f.bytes(), before, "{name}: nothing written");
    }
    // A name the files hold but the copy does not (an outside edit): it exists too.
    f.edit_files(|c| c.add_template(raw("planted", "https://planted.example")).unwrap());
    let before = f.bytes();
    let e = refused(f.run(quick_cmd(raw("planted", &f.base()), KEY2, None)));
    assert_eq!(e.message, QUICK_EXISTS.replace("{name}", "planted"));
    assert_eq!(f.bytes(), before);
    // Ferrum's own word.
    let e = refused(f.run(quick_cmd(raw("vault", &f.base()), KEY2, Some("/w"))));
    assert_eq!(e.message, model::QUICK_RESERVED);
    assert_eq!(model::quick_template("vault", &f.base(), bearer(), true).unwrap_err(), model::QUICK_RESERVED);
    assert_eq!(f.bytes(), before);
    f.assert_no_key_anywhere();
}

#[test]
fn quick_add_checks_the_base_url_the_name_and_the_key_as_the_forms_do() {
    let mut f = Fx::new();
    let before = f.bytes();
    let base = f.base();
    let bad_bases = [
        "http://api.example.com/v1".to_string(),
        "https://api.example.com/a/../b".to_string(),
        format!("https://user:{KEY}@api.example.com/v1"),
        format!("https://api.example.com/v1?key={KEY}"),
        format!("https://api.example.com/{KEY}/v1"),
        format!("https://api.example.com/v1;token={KEY}"),
        "https://zq7canary0123456789abcdef01.example.com/v1".to_string(),
        KEY.to_string(),
        "ftp://api.example.com".to_string(),
    ];
    for b in &bad_bases {
        let e = refused(f.run(quick_cmd(raw(NAME, b), KEY, Some("/w"))));
        assert_eq!(e.code, FailureCode::Invalid, "{b}: {e:?}");
        assert_clean("the refusal", &e.message);
        assert!(model::quick_template(NAME, b, bearer(), true).is_err(), "{b}");
        assert_eq!(f.bytes(), before, "{b}: nothing written");
    }
    // A key-shaped name, a name that is not one, a 7-byte key, no key, a second environment.
    let shaped = "sk-zq7canary-0123456789";
    let e = refused(f.run(quick_cmd(raw(shaped, &base), KEY, Some("/w"))));
    assert_eq!(e.message, model::KEY_SHAPED);
    assert_eq!(model::quick_template(shaped, &base, bearer(), true).unwrap_err(), model::KEY_SHAPED);
    let e = refused(f.run(quick_cmd(raw("Staging API", &base), KEY, Some("/w"))));
    assert_eq!(e.code, FailureCode::Invalid);
    let e = refused(f.run(quick_cmd(raw(NAME, &base), "abcdefg", Some("/w"))));
    assert_eq!(e.code, FailureCode::Invalid);
    assert!(e.message.contains("too short"), "{}", e.message);
    let e = refused(f.run(Command::QuickAdd { template: raw(NAME, &base), secrets: Vec::new(), plain: BTreeMap::new(), folder: None, seen: None, test_first: false }));
    assert_eq!(e.code, FailureCode::Invalid);
    let mut two = raw(NAME, &base);
    two.environments.push(model::Environment::new("prod"));
    assert_eq!(refused(f.run(quick_cmd(two, KEY, Some("/w")))).code, FailureCode::Invalid);
    // A folder that is not one of the app's folder keys (SetFolder's check).
    assert_eq!(refused(f.run(quick_cmd(raw(NAME, &base), KEY, Some("not a folder")))).code, FailureCode::Invalid);
    assert_eq!(f.bytes(), before, "nothing written");
    f.assert_no_key_anywhere();
}

/// `QuickAdd` never answers `NeedsReview` in practice: its template is new (a name the files
/// hold is `QUICK_EXISTS`) and a planted instance is `FORM_STALE`; with a changed entry it is
/// refused `CHANGED`, as a template save is.
#[test]
fn quick_add_with_drifted_files_is_refused_as_changed_as_save_template_is() {
    let mut f = Fx::new();
    f.orders();
    // An outside edit of a sealed template: a changed row.
    f.edit_files(|c| c.template_mut("orders").unwrap().description = "edited outside".into());
    assert!(f.drift().iter().any(|d| d.changed));
    let before = f.bytes();
    let save = refused(f.run(Command::SaveTemplate { template: raw("books", &f.base()), based_on: None, ca_seen: None, seen: None, replaces: None }));
    let quick = refused(f.quick(Some("/w")));
    assert_eq!((quick.code, quick.message.as_str()), (save.code, save.message.as_str()), "refused as a template save is");
    assert_eq!(quick.message, CHANGED);
    assert_eq!(f.bytes(), before, "nothing written");
    // Reviewed and confirmed: the quick key is saved and needs no Review of its own.
    let d = f.drift();
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: seal::drift_digest(&d) }).unwrap();
    assert!(matches!(f.quick(Some("/w")), Ok(Outcome::Done)));
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
}

#[test]
fn quick_add_without_a_folder_turns_nothing_on() {
    let mut f = Fx::new();
    let folders_before = std::fs::read(f.root().join("folders.json")).ok();
    f.quick(None).unwrap();
    assert!(!f.folders().is_on("/w", NAME));
    assert_eq!(std::fs::read(f.root().join("folders.json")).ok(), folders_before, "folders.json untouched");
    assert!(f.copy().folders.values().all(|s| s.on.iter().all(|n| n != NAME)), "no switch sealed");
    assert!(f.files().template(NAME).is_some());
    assert!(f.drift().is_empty());
    // Off for the folder: an agent cannot reach it.
    let (code, _) = err(f.mcp(ChatMode::Asking, get(NAME, "/v1/items")));
    assert_eq!(code, "unknown_connection");
    assert!(f.server.requests().is_empty());
    f.assert_no_key_anywhere();
}

/// A failure at any step leaves the files and `vault.bin` byte-identical.
#[test]
fn a_quick_add_that_fails_a_write_leaves_nothing() {
    let mut f = Fx::new();
    f.orders();
    let before = f.bytes();
    let root = f.root();
    // connections.json cannot be written (the first write).
    test_fail_connections_write(&root, true);
    assert_eq!(refused(f.quick(Some("/w"))).code, FailureCode::Io);
    test_fail_connections_write(&root, false);
    assert_eq!(f.bytes(), before, "nothing written");
    // vault.bin cannot be written (the last write): the files written before it are put back.
    test_fail_vault_writes(&root, true);
    assert!(refused(f.quick(Some("/w"))).code != FailureCode::Invalid);
    test_fail_vault_writes(&root, false);
    assert_eq!(f.bytes(), before, "the files are as they were");
    assert!(f.files().template(NAME).is_none() && !f.folders().is_on("/w", NAME));
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    // A locked vault: refused before anything.
    f.run(Command::Lock).unwrap();
    assert_eq!(refused(f.quick(Some("/w"))).message, UNLOCK_TO_CHANGE);
    assert_eq!(f.bytes(), before);
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    // And then it works.
    f.quick(Some("/w")).unwrap();
    assert!(f.drift().is_empty());
    f.assert_no_key_anywhere();
}

#[test]
fn a_quick_key_is_a_single_connection_until_it_gets_a_second_environment() {
    let mut f = Fx::new();
    let t = model::quick_template(NAME, &f.base(), bearer(), false).unwrap();
    assert!(model::is_single(&t));
    assert_eq!(t.environments[0].reads, Reads::Ask, "reads_allow is the caller's");
    assert_eq!(model::quick_name("Staging API"), NAME);
    assert_eq!(model::quick_name("staging_api"), NAME);
    assert_eq!(model::quick_name(" Stage"), "-stage", "no other change");
    let mut projects = t.clone();
    projects.has_projects = true;
    assert!(!model::is_single(&projects));
    f.quick(Some("/w")).unwrap();
    assert!(model::is_single(f.files().template(NAME).unwrap()));
    // Advanced: a second environment.
    let mut two = f.files().template(NAME).unwrap().clone();
    two.environments.push(model::Environment::new("prod"));
    let based_on = Some(seal::template_digest(f.copy().templates.get(NAME).unwrap()));
    f.run(Command::SaveTemplate { template: two, based_on, ca_seen: None, seen: None, replaces: Some(NAME.into()) }).unwrap();
    assert!(!model::is_single(f.files().template(NAME).unwrap()));
    let (code, message) = err(f.mcp(ChatMode::Asking, get(NAME, "/v1/items")));
    assert_eq!((code.as_str(), message), ("unknown_connection", ONE_ENVIRONMENT_ONLY.replace("{name}", NAME)));
    // Its full name still works.
    assert_eq!(ok(f.mcp(ChatMode::Asking, get("staging-api/default", "/v1/items")))["status"], 200);
    f.assert_no_key_anywhere();
}

// ------------------------------------------------------------------------- one-segment names

#[test]
fn a_one_segment_name_fetches_the_single_connection() {
    let mut f = Fx::new();
    f.quick(Some("/w")).unwrap();
    for conn in [NAME, "staging-api/default"] {
        let v = ok(f.mcp(ChatMode::Asking, get(conn, "/v1/items")));
        assert_eq!(v["status"], 200, "{conn}");
        assert!(v.get("dropped").is_none(), "the MCP door drops nothing");
        let q = f.server.requests().pop().unwrap();
        assert_eq!((q.method.as_str(), q.target.as_str()), ("GET", "/api/v1/items"));
        assert_eq!(q.header("authorization"), Some(format!("Bearer {KEY}").as_str()));
    }
    // The local door too; the record and the log keep the full name.
    let v = ok(f.local(ChatMode::Asking, NAME, AgentRequest::get("/v1/items")));
    assert_eq!(v["status"], 200);
    let log = f.log(NAME);
    assert!(log.iter().filter(|l| l.contains("staging-api/default")).count() >= 3, "{log:?}");
    f.assert_no_key_anywhere();
}

#[test]
fn a_one_segment_name_of_a_template_with_two_environments_is_unknown() {
    let mut f = Fx::new();
    f.orders();
    for conn in ["orders", "missing", "orders/stage/x"] {
        let (code, _) = err(f.mcp(ChatMode::Asking, get(conn, "/x")));
        assert_eq!(code, "unknown_connection", "{conn}");
        let (code, _) = err(f.local(ChatMode::Asking, conn, AgentRequest::get("/x")));
        assert_eq!(code, "unknown_connection", "{conn}");
    }
    assert!(f.server.requests().is_empty(), "nothing was sent, never to the first environment");
    // The full name works.
    assert_eq!(ok(f.mcp(ChatMode::Asking, get("orders/stage", "/x")))["status"], 200);
    f.assert_no_key_anywhere();
}

#[test]
fn a_one_segment_name_of_a_template_with_two_environments_says_why() {
    let mut f = Fx::new();
    f.orders();
    let (_, message) = err(f.mcp(ChatMode::Asking, get("orders", "/x")));
    assert_eq!(message, ONE_ENVIRONMENT_ONLY.replace("{name}", "orders"));
    // Off for the folder: as a missing one.
    f.run(Command::SetFolder { folder: "/w".into(), template: "orders".into(), seen: None, on: false }).unwrap();
    let (_, message) = err(f.mcp(ChatMode::Asking, get("orders", "/x")));
    assert_eq!(message, format!("orders {NOT_ON}."));
    let (_, missing) = err(f.mcp(ChatMode::Asking, get("missing", "/x")));
    assert_eq!(missing, format!("missing {NOT_ON}."));
    assert!(f.server.requests().is_empty());
}

/// The local address's `describe` (single-only) of a template with two
/// environments that is off for the folder answers exactly as a name that does not exist: it
/// must not say "more than one environment" (an off connection looks absent).
/// On for the folder, it says why. A single connection that is off looks absent too.
#[test]
fn a_local_describe_of_a_connection_off_for_the_folder_looks_absent() {
    let mut f = Fx::new();
    f.orders();
    f.quick(Some("/w")).unwrap();
    let describe = |name: &str| ToolCall::Describe(hub::DescribeArgs { template: name.into(), search: None, headers: Vec::new(), single_only: true, operation: None, cursor: None });
    let (code, message) = err(f.hub("chat-1", next_turn(), ChatMode::Asking, describe("orders")));
    assert_eq!((code.as_str(), message), ("unknown_connection", ONE_ENVIRONMENT_ONLY.replace("{name}", "orders")), "on for the folder: it says why");
    for name in ["orders", NAME] {
        f.run(Command::SetFolder { folder: "/w".into(), template: name.into(), seen: None, on: false }).unwrap();
        let off = err(f.hub("chat-1", next_turn(), ChatMode::Asking, describe(name)));
        let missing = err(f.hub("chat-1", next_turn(), ChatMode::Asking, describe("missing")));
        assert_eq!(off.0, "unknown_connection", "{name}");
        assert_eq!((off.0.clone(), off.1.replace(name, "{name}")), (missing.0, missing.1.replace("missing", "{name}")), "{name}: as a missing one");
        assert!(!off.1.contains("environment"), "{name}: {}", off.1);
    }
    assert!(f.server.requests().is_empty());
}

// ------------------------------------------------------------------- the local door's headers

#[test]
fn a_stored_key_in_a_dropped_header_is_still_refused_and_spends_the_turn() {
    let mut f = Fx::new();
    f.quick(Some("/w")).unwrap();
    for (k, v) in [("Authorization", format!("Bearer {KEY}")), ("X-Unknown", KEY.to_string()), ("Cookie", format!("s={KEY}")), (KEY, "1".to_string())] {
        let turn = next_turn();
        let mut req = AgentRequest::get("/v1/items");
        // with a header that is never dropped: the secret refusal still wins
        req.headers = vec![(k.to_string(), v.clone()), ("Content-Range".into(), "bytes 0-1/2".into())];
        let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, local_fetch(NAME, req)));
        assert_eq!((code.as_str(), message.as_str()), ("secret_in_request", SECRET_IN_REQUEST));
        // The rest of the turn sends nothing.
        let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, local_fetch(NAME, AgentRequest::get("/v1/items"))));
        assert_eq!((code.as_str(), message.as_str()), ("denied", TURN_SPENT));
    }
    assert!(f.server.requests().is_empty(), "nothing was sent");
    f.assert_no_key_anywhere();
}

#[test]
fn a_method_override_header_is_refused_unless_the_connection_lists_it() {
    let mut f = Fx::new();
    f.quick(Some("/w")).unwrap();
    for name in ["X-HTTP-Method-Override", "x-http-method", "X-Method-Override"] {
        let mut req = AgentRequest::get("/v1/items");
        req.headers = vec![(name.into(), "DELETE".into()), ("X-Unknown".into(), "1".into())];
        let (code, message) = err(f.local(ChatMode::Asking, NAME, req.clone()));
        assert_eq!(code, "bad_header", "{name}: {message}");
        let (code, _) = err(f.local(ChatMode::Auto, NAME, req.clone()));
        assert_eq!(code, "bad_header", "{name}");
        // Plan: a write is refused first, whatever else the request holds.
        let (code, _) = err(f.local(ChatMode::ReadOnly, NAME, req));
        assert_eq!(code, "read_only_mode", "{name}");
    }
    assert!(f.server.requests().is_empty(), "never sent as a read");
    // Listed by the connection: the request is a write (a card), never a read by rule.
    let mut t = f.files().template(NAME).unwrap().clone();
    t.agent_headers = vec!["x-http-method-override".into()];
    let based_on = Some(seal::template_digest(f.copy().templates.get(NAME).unwrap()));
    f.run(Command::SaveTemplate { template: t, based_on, ca_seen: None, seen: None, replaces: Some(NAME.into()) }).unwrap();
    let mut req = AgentRequest::get("/v1/items");
    req.headers = vec![("x-http-method-override".into(), "DELETE".into())];
    match f.local(ChatMode::Asking, NAME, req.clone()) {
        HubReply::NeedsCard(c) => assert!(c.write && c.deletes, "{c:?}"),
        other => panic!("expected a card, got {other:?}"),
    }
    assert_eq!(err(f.local(ChatMode::ReadOnly, NAME, req)).0, "read_only_mode");
    assert!(f.server.requests().is_empty());
}

/// The answer of a local fetch names the headers that were not sent; never their values.
#[test]
fn a_local_fetch_says_which_headers_were_not_sent() {
    let mut f = Fx::new();
    f.quick(Some("/w")).unwrap();
    let mut req = AgentRequest::get("/v1/items");
    req.headers = vec![("Authorization".into(), "Bearer agent-own".into()), ("User-Agent".into(), "curl/8".into()), ("Accept".into(), "application/json".into())];
    let v = ok(f.local(ChatMode::Asking, NAME, req));
    assert_eq!(v["dropped"], json!(["authorization", "user-agent"]));
    assert!(!v.to_string().contains("agent-own") && !v.to_string().contains("curl/8"));
    let q = f.server.requests().pop().unwrap();
    let auth: Vec<&str> = q.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("authorization")).map(|(_, v)| v.as_str()).collect();
    assert_eq!(auth, [format!("Bearer {KEY}").as_str()]);
    // Nothing dropped: no member.
    let v = ok(f.local(ChatMode::Asking, NAME, AgentRequest::get("/v1/items")));
    assert!(v.get("dropped").is_none(), "{v}");
}

/// Save and test (`test_first`, as `SaveInstance`'s): nothing is written before the test;
/// a pass writes the quick key with its last test, a failure keeps the values until Save
/// Anyway or discard.
#[test]
fn quick_add_with_a_test_writes_only_after_it_passes() {
    let mut f = Fx::new();
    let with_test = |f: &Fx, path: &str| {
        let mut t = model::quick_template(NAME, &f.base(), bearer(), true).unwrap();
        t.test = Some(serde_json::from_value(json!({"method": "GET", "path": path, "expect": "200-299"})).unwrap());
        Command::QuickAdd { template: t, secrets: vec![("token".into(), sv(KEY))], plain: BTreeMap::new(), folder: Some("/w".into()), seen: None, test_first: true }
    };
    let before = f.bytes();
    let pending = match f.run(with_test(&f, "/status/500")) {
        Ok(Outcome::TestFailed { pending, test }) => {
            assert_eq!(test.status, Some(500));
            pending
        }
        other => panic!("expected a failed test, got {other:?}"),
    };
    assert_eq!(f.bytes(), before, "nothing written before the answer");
    assert_eq!(f.server.requests().pop().unwrap().header("authorization"), Some(format!("Bearer {KEY}").as_str()), "the test used the new key");
    f.run(Command::ResolvePending { pending, save: false }).unwrap();
    assert_eq!(f.bytes(), before, "discarded: nothing written");
    // Save Anyway keeps the failing test.
    let pending = match f.run(with_test(&f, "/status/500")) {
        Ok(Outcome::TestFailed { pending, .. }) => pending,
        other => panic!("{other:?}"),
    };
    f.run(Command::ResolvePending { pending, save: true }).unwrap();
    let r = Reference::parse("staging-api/default").unwrap();
    assert_eq!(f.files().instance(&r).and_then(|i| i.last_test.as_ref()).map(|t| t.ok), Some(false));
    assert!(f.folders().is_on("/w", NAME) && f.drift().is_empty());
    f.assert_no_key_anywhere();
    drop(f); // (one fixture at a time: `serial`)
    // A passing test writes at once.
    let mut f = Fx::new();
    assert!(matches!(f.run(with_test(&f, "/v1/items")), Ok(Outcome::Done)));
    assert_eq!(f.files().instance(&r).and_then(|i| i.last_test.as_ref()).map(|t| t.ok), Some(true));
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
    drop(f);
    // No test: refused as SaveInstance's.
    let mut f = Fx::new();
    let before = f.bytes();
    let t = model::quick_template(NAME, &f.base(), bearer(), true).unwrap();
    let e = refused(f.run(Command::QuickAdd { template: t, secrets: vec![("token".into(), sv(KEY))], plain: BTreeMap::new(), folder: None, seen: None, test_first: true }));
    assert_eq!(e.message, "This template has no test request.");
    assert_eq!(f.bytes(), before);
}

/// Make `p` unreadable (Unix permissions); false when it stays readable (run as root).
#[cfg(unix)]
fn unreadable(p: &Path, on: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(if on { 0o000 } else { 0o600 })).unwrap();
    !on || std::fs::read(p).is_err()
}

/// A failed `QuickAdd` with no folder never touches
/// `folders.json`, even when it cannot be read.
#[cfg(unix)]
#[test]
fn a_failed_quick_add_never_touches_a_file_it_did_not_write() {
    let mut f = Fx::new();
    f.orders();
    let before = f.bytes();
    let folders = f.root().join("folders.json");
    if !unreadable(&folders, true) {
        unreadable(&folders, false);
        return; // (root reads every file: nothing to show)
    }
    let root = f.root();
    test_fail_vault_writes(&root, true);
    let e = refused(f.quick(None));
    test_fail_vault_writes(&root, false);
    unreadable(&folders, false);
    assert_eq!(e.code, FailureCode::Io, "{e:?}");
    assert!(folders.exists(), "folders.json is still there");
    assert_eq!(f.bytes(), before, "every file as it was");
    f.assert_no_key_anywhere();
}

/// A file `QuickAdd` would write (and may have to put back) that cannot
/// be read refuses it before anything is written, with a true sentence.
#[cfg(unix)]
#[test]
fn an_unreadable_file_refuses_quick_add_before_anything() {
    let mut f = Fx::new();
    f.orders();
    let before = f.bytes();
    let folders = f.root().join("folders.json");
    if !unreadable(&folders, true) {
        unreadable(&folders, false);
        return;
    }
    let e = refused(f.quick(Some("/w")));
    unreadable(&folders, false);
    assert_eq!(e.message, "folders.json cannot be read now; nothing was saved.");
    assert_eq!(f.bytes(), before, "nothing written");
    assert!(f.files().template(NAME).is_none());
}

/// A file another window wrote after this command's write
/// is left as that window wrote it (the later write wins: putting ours back would undo it);
/// a file only this command wrote is put back. The answer says which.
#[test]
fn another_window_s_write_after_ours_is_not_reverted() {
    let mut f = Fx::new();
    f.orders();
    let before = f.bytes();
    let root = f.root();
    let cfg = f.cfg.clone();
    let base = f.base();
    test_before_vault_write(&root, Box::new(move || {
        let d = VaultDir::open(&cfg, &MemoryKeyStore::new()).unwrap();
        let mut c = d.load_connections().unwrap();
        c.add_template(raw("theirs", &base)).unwrap();
        d.save_connections(&c).unwrap();
    }));
    test_fail_vault_writes(&root, true);
    let e = refused(f.quick(Some("/w")));
    test_fail_vault_writes(&root, false);
    assert!(e.message.contains("connections.json was changed by another window meanwhile and was left as it is"), "{}", e.message);
    let c = f.files();
    assert!(c.template("theirs").is_some(), "their write stands");
    assert_eq!(f.bytes()[1], before[1], "folders.json, written only by this command, is put back");
    assert_eq!(f.bytes()[2], before[2], "vault.bin unchanged");
    // What stands is unconfirmed and holds no key: no agent can use it.
    assert!(!f.copy().templates.contains_key(NAME));
    let (code, _) = err(f.mcp(ChatMode::Asking, get(NAME, "/v1/items")));
    assert_eq!(code, "unknown_connection");
    assert!(f.server.requests().is_empty());
    f.assert_no_key_anywhere();
}

fn basic_quick(f: &Fx, plain: &[(&str, &str)], secrets: &[(&str, &str)]) -> Command {
    let auth = Auth::Basic { username: "username".into(), password: "password".into(), username_is_secret: false };
    let t = model::quick_template(NAME, &f.base(), auth, true).unwrap();
    Command::QuickAdd {
        template: t,
        secrets: secrets.iter().map(|(k, v)| (k.to_string(), sv(v))).collect(),
        plain: plain.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        folder: Some("/w".into()),
        seen: None,
        test_first: false,
    }
}

/// `plain` is written unsealed (agents can read it): it holds exactly
/// the template's plain fields, so a password can never be one.
#[test]
fn a_basic_quick_key_keeps_only_the_user_name_in_plain_text() {
    let mut f = Fx::new();
    let before = f.bytes();
    type Pairs<'a> = &'a [(&'a str, &'a str)];
    let refusals: [(Pairs, Pairs, &str); 6] = [
        (&[("username", "alice"), ("password", KEY)], &[("password", KEY)], QUICK_PLAIN),
        (&[("username", "alice"), ("other", "x")], &[("password", KEY)], QUICK_PLAIN),
        (&[], &[("password", KEY)], QUICK_PLAIN),
        (&[("username", KEY)], &[("password", KEY2)], model::KEY_SHAPED),
        (&[("username", "alice")], &[], QUICK_NEEDS_KEY),
        (&[("username", "alice")], &[("password", KEY), ("username", KEY2)], "staging-api/default: the template staging-api has no such secret field"),
    ];
    for (n, (plain, secrets, sentence)) in refusals.into_iter().enumerate() {
        let e = refused(f.run(basic_quick(&f, plain, secrets)));
        assert_eq!(e.message, sentence, "case {n}");
        assert_eq!(f.bytes(), before, "case {n}: nothing written");
    }
    f.run(basic_quick(&f, &[("username", "alice")], &[("password", KEY)])).unwrap();
    let r = Reference::parse("staging-api/default").unwrap();
    assert_eq!(f.files().instance(&r).unwrap().plain, BTreeMap::from([("username".to_string(), "alice".to_string())]));
    ok(f.mcp(ChatMode::Asking, get(NAME, "/v1/items")));
    use base64::Engine as _;
    let want = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("alice:{KEY}")));
    assert_eq!(f.server.requests().pop().unwrap().header("authorization"), Some(want.as_str()));
    let log = f.log(NAME);
    f.said.extend(log);
    f.assert_no_key_anywhere();
}

/// An instance of the name the sealed copy still holds (planted, or left
/// by an old template) is refused `FORM_STALE`; nothing is written and its values are never
/// sealed again by this command.
#[test]
fn a_planted_instance_of_the_name_is_refused_and_nothing_is_sealed() {
    let mut f = Fx::new();
    {
        let mut v = f.vault();
        let mut copy = v.sealed().cloned().unwrap_or_default();
        let mut i = Instance::new(&Reference::parse("staging-api/default").unwrap());
        i.label = Some("planted".into());
        copy.instances.insert("staging-api/default".into(), seal::SealedInstance::of(&i));
        v.apply_sealed(Vec::new(), Some(copy)).unwrap();
    }
    let before = f.bytes();
    // The copy's instance with no template is a changed row: the drift refusal comes first.
    assert_eq!(refused(f.quick(Some("/w"))).message, CHANGED);
    assert_eq!(f.bytes(), before, "nothing written");
    // Without the drift refusal (the test hook), the instance check refuses it all the same.
    f.run(Command::TestSkipChangedCheck { on: true }).unwrap();
    let e = refused(f.quick(Some("/w")));
    f.run(Command::TestSkipChangedCheck { on: false }).unwrap();
    assert_eq!(e.message, FORM_STALE);
    assert_eq!(f.bytes(), before, "nothing written");
    let copy = f.copy();
    assert!(!copy.templates.contains_key(NAME));
    assert_eq!(copy.instances.get("staging-api/default").and_then(|i| i.label.as_deref()), Some("planted"), "the planted entry is not sealed over or along");
}

/// A stored key sent as the connection's name is a key in the request on both
/// doors: the turn is spent and the name is never repeated.
#[test]
fn a_stored_key_as_the_connection_name_spends_the_turn() {
    let mut f = Fx::new();
    f.quick(Some("/w")).unwrap();
    for local in [false, true] {
        let turn = next_turn();
        let tool = if local { local_fetch(KEY, AgentRequest::get("/v1/items")) } else { mcp_fetch(get(KEY, "/v1/items")) };
        let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, tool));
        assert_eq!((code.as_str(), message.as_str()), ("secret_in_request", SECRET_IN_REQUEST), "local {local}");
        let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, mcp_fetch(get(NAME, "/v1/items"))));
        assert_eq!((code.as_str(), message.as_str()), ("denied", TURN_SPENT), "local {local}");
    }
    assert!(f.server.requests().is_empty());
    let log = f.log(NAME);
    assert!(log.iter().filter(|l| l.contains("secret_in_request")).count() >= 2, "{log:?}");
    f.said.extend(log);
    f.assert_no_key_anywhere();
}

// ------------------------------------------------------- the key as the Basic user name

/// `curl -u <key>:` (Stripe, Mailgun, Twilio): Basic with the user name as the one secret and
/// an empty password (an empty password field name: no password is stored).
fn lone_auth() -> Auth {
    Auth::Basic { username: "username".into(), password: String::new(), username_is_secret: true }
}

fn lone_quick(f: &Fx, plain: &[(&str, &str)], secrets: &[(&str, &str)]) -> Command {
    let t = model::quick_template(NAME, &f.base(), lone_auth(), true).unwrap();
    Command::QuickAdd {
        template: t,
        secrets: secrets.iter().map(|(k, v)| (k.to_string(), sv(v))).collect(),
        plain: plain.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        folder: Some("/w".into()),
        seen: None,
        test_first: false,
    }
}

/// The header value Ferrum sends for `key`: `Basic base64("<key>:")`.
fn lone_sent(key: &str) -> String {
    use base64::Engine as _;
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{key}:")))
}

/// The forms an agent could send or a service send back: the key, `base64(key)`,
/// `base64(key:)`, the header value and the header value encoded once more.
fn lone_forms(key: &str) -> Vec<String> {
    use base64::Engine as _;
    let b = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let sent = lone_sent(key);
    vec![key.to_string(), b(key), b(&format!("{key}:")), sent.clone(), b(&sent)]
}

/// No form of the lone key (and of its pair and sent value) in `text`.
fn assert_lone_clean(what: &str, text: &str) {
    assert_clean(what, text);
    let sent = lone_sent(KEY);
    let mut n = needles(&format!("{KEY}:"));
    n.extend(needles(&sent));
    n.extend(needles(sent.trim_start_matches("Basic ")));
    for x in n {
        assert!(!text.contains(&x), "{what} holds a form of the lone key ({x}): {text}");
    }
}

#[test]
fn a_key_as_the_basic_user_name_is_added_and_is_a_secret_everywhere() {
    let mut f = Fx::new();
    let before = f.bytes();
    type Pairs<'a> = &'a [(&'a str, &'a str)];
    let refusals: [(Pairs, Pairs, &str); 5] = [
        // the key never goes plain, with or without the secret too
        (&[("username", KEY)], &[], QUICK_NEEDS_KEY),
        (&[("username", KEY)], &[("username", KEY)], QUICK_PLAIN),
        (&[], &[], QUICK_NEEDS_KEY),
        (&[], &[("password", KEY)], "staging-api/default: the template staging-api has no such secret field"),
        // the key's own rule: at least 8 characters
        (&[], &[("username", "short")], "staging-api/default: username is too short to be kept out of responses safely (at least 8 characters)"),
    ];
    for (n, (plain, secrets, sentence)) in refusals.into_iter().enumerate() {
        let e = refused(f.run(lone_quick(&f, plain, secrets)));
        assert_eq!(e.message, sentence, "case {n}");
        assert_eq!(f.bytes(), before, "case {n}: nothing written");
    }
    // a PLAIN user name with an empty password is no key at all: refused however it is sent
    let mut t = model::quick_template(NAME, &f.base(), lone_auth(), true).unwrap();
    t.auth = Auth::Basic { username: "username".into(), password: String::new(), username_is_secret: false };
    let c = Command::QuickAdd { template: t, secrets: Vec::new(), plain: BTreeMap::from([("username".to_string(), "alice".to_string())]), folder: Some("/w".into()), seen: None, test_first: false };
    assert_eq!(refused(f.run(c)).message, model::BASIC_NEEDS_A_SECRET);
    assert_eq!(f.bytes(), before, "nothing written");

    f.run(lone_quick(&f, &[], &[("username", KEY)])).unwrap();
    let r = Reference::parse("staging-api/default").unwrap();
    let inst = f.files().instance(&r).unwrap().clone();
    assert!(inst.plain.is_empty(), "nothing plain");
    assert_eq!(inst.fields_set.keys().collect::<Vec<_>>(), ["username"]);
    assert_eq!(inst.fields_set["username"].len, KEY.len());
    let j: Value = serde_json::from_slice(&std::fs::read(f.root().join("connections.json")).unwrap()).unwrap();
    assert_eq!(j["templates"][0]["auth"], json!({"scheme": "basic", "username": "username", "password": "", "username_is_secret": true}));
    let copy = f.copy();
    assert!(copy.instances.get("staging-api/default").is_some_and(|i| format!("{i:?}").find(KEY).is_none()));
    // sent as `Basic base64("<key>:")`
    ok(f.mcp(ChatMode::Asking, get(NAME, "/v1/items")));
    assert_eq!(f.server.requests().pop().unwrap().header("authorization"), Some(lone_sent(KEY).as_str()));
    // a hostile service echoing every form, in its body and headers: masked in the answer
    for path in ["/echo", "/echo-json", "/echo-escaped", "/headers", "/inject"] {
        let a = ok(f.mcp(ChatMode::Asking, get(NAME, path)));
        assert_lone_clean(path, &a.to_string());
        assert!(a.to_string().contains("[masked:"), "{path}: {a}");
    }
    let sent_before = f.server.requests().len();
    // an agent request carrying any form, in a query value, a header or a body: refused, the
    // turn spent, nothing sent
    for (i, form) in lone_forms(KEY).into_iter().enumerate() {
        let mut query = AgentRequest::get("/v1/items");
        query.query = Some(json!({"q": form}).as_object().unwrap().clone());
        let mut header = AgentRequest::get("/v1/items");
        header.headers = vec![("X-Trace".into(), form.clone())];
        let mut body = AgentRequest::new("POST", "/v1/items");
        body.body = Some(json!({"note": form}));
        for (place, req) in [("query", query), ("header", header), ("body", body)] {
            let turn = next_turn();
            let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, local_fetch(NAME, req)));
            assert_eq!((code.as_str(), message.as_str()), ("secret_in_request", SECRET_IN_REQUEST), "form {i} in the {place}");
            let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, local_fetch(NAME, AgentRequest::get("/v1/items"))));
            assert_eq!((code.as_str(), message.as_str()), ("denied", TURN_SPENT), "form {i} in the {place}");
        }
    }
    assert_eq!(f.server.requests().len(), sent_before, "nothing was sent");
    // Change key replaces the secret user name (the one field)
    f.run(Command::SetKeys { reference: r.clone(), secrets: vec![("username".into(), sv(KEY2))], keep_previous: false, seen: None, test_first: false }).unwrap();
    assert_eq!(f.files().instance(&r).unwrap().fields_set["username"].len, KEY2.len());
    ok(f.mcp(ChatMode::Asking, get(NAME, "/v1/items")));
    assert_eq!(f.server.requests().pop().unwrap().header("authorization"), Some(lone_sent(KEY2).as_str()));
    let log = f.log(NAME);
    for l in &log {
        assert_lone_clean("the log", l);
    }
    f.said.extend(log);
    for s in &f.said {
        assert_lone_clean("an answer", s);
    }
    f.assert_no_key_anywhere();
}

/// Review of the Basic user name: the local address's list and describe headers reach the
/// secret check with the Basic pair of every connection on for the folder, so the sent value
/// (`Basic base64(key:)`, `base64(user:password)`) and that value encoded once more are refused
/// there too and spend the turn, for the key as the user name and for an ordinary Basic pair.
#[test]
fn basic_sent_forms_in_list_and_describe_headers_are_refused_and_spend_the_turn() {
    use base64::Engine as _;
    let b = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    for lone in [true, false] {
        let mut f = Fx::new();
        let sent = if lone {
            f.run(lone_quick(&f, &[], &[("username", KEY)])).unwrap();
            lone_sent(KEY)
        } else {
            f.run(basic_quick(&f, &[("username", "alice")], &[("password", KEY)])).unwrap();
            format!("Basic {}", b(&format!("alice:{KEY}")))
        };
        let forms = [sent.clone(), sent.trim_start_matches("Basic ").to_string(), b(&sent)];
        for (i, form) in forms.iter().enumerate() {
            for describe in [false, true] {
                let headers = vec![("X-Trace".to_string(), form.clone())];
                let tool = if describe {
                    ToolCall::Describe(hub::DescribeArgs { template: NAME.into(), search: None, headers, single_only: true, operation: None, cursor: None })
                } else {
                    ToolCall::List(hub::ListArgs { limit: 50, single_only: true, headers, ..hub::ListArgs::default() })
                };
                let turn = next_turn();
                let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, tool));
                assert_eq!((code.as_str(), message.as_str()), ("secret_in_request", SECRET_IN_REQUEST), "lone {lone}, form {i}, describe {describe}");
                let (code, message) = err(f.hub("chat-1", turn, ChatMode::Asking, local_fetch(NAME, AgentRequest::get("/v1/items"))));
                assert_eq!((code.as_str(), message.as_str()), ("denied", TURN_SPENT), "lone {lone}, form {i}, describe {describe}");
            }
        }
        // an ordinary header still lists
        ok(f.hub("chat-1", next_turn(), ChatMode::Asking, ToolCall::List(hub::ListArgs { limit: 50, single_only: true, headers: vec![("Accept".into(), "*/*".into())], ..hub::ListArgs::default() })));
        assert!(f.server.requests().is_empty(), "nothing was sent");
        f.assert_no_key_anywhere();
    }
}

// ------------------------------------------------- the key's forms (the passphrase lane's merge)

const PASS2: &str = "another correct horse battery staple";

/// The key of `staging-api/default`'s field `field` in `v`.
fn quick_key(v: &VaultFile, field: &str) -> Option<String> {
    v.get(&SecretId::conn(&Reference::parse("staging-api/default").unwrap(), field)).map(|k| k.expose().to_string())
}

/// QuickAdd in a key-store vault (the default form): the save makes the vault when there is
/// none, and writes into the one there is; the key is in a file the store's key opens and no
/// passphrase does. Deleting the quick key takes its key out of that vault again.
#[test]
fn quick_add_in_a_key_store_vault_made_by_the_save_and_in_one_that_exists() {
    let ks = Arc::new(MemoryKeyStore::new());
    let mut f = Fx::with_store(ks.clone());
    assert!(!f.root().join("vault.bin").exists());
    assert!(matches!(f.quick(Some("/w")), Ok(Outcome::Done)));
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*ks)).unwrap();
    assert_eq!(v.kind(), KeyKind::KeyStore);
    assert_eq!(quick_key(&v, "token").as_deref(), Some(KEY));
    let copy = v.sealed().cloned().unwrap();
    assert!(copy.templates.contains_key(NAME) && copy.instances.contains_key("staging-api/default"));
    assert!(copy.folders.get("/w").is_some_and(|s| s.on.iter().any(|n| n == NAME)));
    assert!(VaultFile::open(&f.root(), Unlock::Passphrase(&sv(PASS))).is_err(), "no passphrase opens it");
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    // A second quick key, into the vault that exists: one vault write.
    let generation = v.generation();
    drop(v);
    let t = model::quick_template("second-key", &f.base(), bearer(), true).unwrap();
    assert!(matches!(f.run(quick_cmd(t, KEY2, Some("/w"))), Ok(Outcome::Done)));
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*ks)).unwrap();
    assert_eq!(v.generation(), generation + 1, "one vault write");
    assert_eq!(v.get(&SecretId::conn(&Reference::parse("second-key/default").unwrap(), "token")).map(|k| k.expose().to_string()).as_deref(), Some(KEY2));
    drop(v);
    // Deleting the first takes its key, template, instance and switch out of the copy.
    f.run(Command::DeleteTemplate { name: NAME.into() }).unwrap();
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*ks)).unwrap();
    assert_eq!(quick_key(&v, "token"), None);
    let copy = v.sealed().cloned().unwrap();
    assert!(!copy.templates.contains_key(NAME) && !copy.instances.contains_key("staging-api/default"));
    assert!(!copy.folders.get("/w").is_some_and(|s| s.on.iter().any(|n| n == NAME)));
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
}

/// Another window turns the passphrase on (the passphrase lane's `require_passphrase`) while
/// this one holds the key-store vault open, with a quick key sent as the Basic user name in it.
/// This window's next QuickAdd writes nothing under the key it held: it asks for the unlock
/// (the files as they were, no key item made again), and once unlocked writes into the
/// passphrase vault. The Basic key survived the switch.
#[test]
fn quick_add_after_another_window_turned_the_passphrase_on() {
    let ks = Arc::new(MemoryKeyStore::new());
    let mut f = Fx::with_store(ks.clone());
    f.run(lone_quick(&f, &[], &[("username", KEY)])).unwrap();
    let mut other = VaultFile::open(&f.root(), Unlock::KeyStore(&*ks)).unwrap();
    assert_eq!(other.require_passphrase(&sv(PASS), KDF, &*ks, &FakeClock::new()).unwrap(), Switched::Done(Leftover::Removed));
    drop(other);
    assert!(ks.raw().is_none(), "the switch removed the key item");
    let before = f.bytes();
    let t = model::quick_template("second-key", &f.base(), bearer(), true).unwrap();
    assert_eq!(refused(f.run(quick_cmd(t.clone(), KEY2, Some("/w")))).message, UNLOCK_TO_CHANGE);
    assert_eq!(f.bytes(), before, "nothing written");
    assert!(ks.raw().is_none(), "no key item came back");
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(matches!(f.run(quick_cmd(t, KEY2, Some("/w"))), Ok(Outcome::Done)));
    let v = f.vault();
    assert_eq!(v.kind(), KeyKind::Passphrase);
    assert_eq!(quick_key(&v, "username").as_deref(), Some(KEY), "the Basic key survived the switch");
    assert_eq!(v.get(&SecretId::conn(&Reference::parse("second-key/default").unwrap(), "token")).map(|k| k.expose().to_string()).as_deref(), Some(KEY2));
    assert!(ks.raw().is_none(), "the save made no key item");
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
}

/// Another window changes the passphrase (a rekey) while this one holds the vault open: the
/// next QuickAdd asks for the unlock and writes nothing; the old passphrase no longer opens it;
/// the new one does, and the quick key is written under it.
#[test]
fn quick_add_after_another_window_changed_the_passphrase() {
    let mut f = Fx::new();
    f.orders();
    let mut other = f.vault();
    other.rekey(NewKey::Passphrase(&sv(PASS2), KDF)).unwrap();
    drop(other);
    let before = f.bytes();
    assert_eq!(refused(f.quick(Some("/w"))).message, UNLOCK_TO_CHANGE);
    assert_eq!(f.bytes(), before, "nothing written");
    assert_eq!(refused(f.run(Command::Unlock { passphrase: sv(PASS) })).code, FailureCode::WrongPassphrase);
    f.run(Command::Unlock { passphrase: sv(PASS2) }).unwrap();
    f.quick(Some("/w")).unwrap();
    let v = VaultFile::open(&f.root(), Unlock::Passphrase(&sv(PASS2))).unwrap();
    assert_eq!(quick_key(&v, "token").as_deref(), Some(KEY));
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
}

/// Another window's turning on stopped after its pending file was written and verified (a
/// crash there): `vault.bin` is still the key-store vault, which this window's QuickAdd writes
/// as always. The older pending copy (without the quick key) never replaces it: recovery by
/// passphrase is refused while the store opens `vault.bin`, and the store's next open removes
/// the pending file.
#[test]
fn quick_add_beside_a_turning_on_that_stopped_halfway_is_never_lost() {
    let ks = Arc::new(MemoryKeyStore::new());
    let mut f = Fx::with_store(ks.clone());
    f.orders();
    let mut other = VaultFile::open(&f.root(), Unlock::KeyStore(&*ks)).unwrap();
    test_hooks::stop_at(Some(test_hooks::Stop::OnVerified));
    let r = other.require_passphrase(&sv(PASS), KDF, &*ks, &FakeClock::new());
    assert!(matches!(&r, Err(ferrum_vault::vault_file::VaultFileError::Refused(s)) if s == "stopped by the test"), "{r:?}");
    drop(other);
    assert!(f.root().join("vault.bin.rekey").exists(), "the pending file is there");
    assert!(matches!(f.quick(Some("/w")), Ok(Outcome::Done)));
    let after = std::fs::read(f.root().join("vault.bin")).unwrap();
    assert!(VaultFile::recover_with_passphrase(&f.root(), &sv(PASS), &*ks, "2026-12-07", &|_, _, _, _| true).is_err(), "recovery is refused beside a vault the store opens"); // (the new floor parameter; no floor here)
    assert_eq!(std::fs::read(f.root().join("vault.bin")).unwrap(), after, "vault.bin untouched");
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*ks)).unwrap();
    assert_eq!(quick_key(&v, "token").as_deref(), Some(KEY));
    assert!(!f.root().join("vault.bin.rekey").exists(), "the store's open removed the pending file");
    drop(v);
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    f.assert_no_key_anywhere();
}

// ------------------------------------------------------------------- Propose key

/// A proposal's arguments: a typical key.
fn proposal_args() -> serde_json::Map<String, Value> {
    json!({
        "name": NAME,
        "address": "https://api.example.com/public/v1",
        "sent_as": "header",
        "header_name": "api-key",
        "version_headers": {"api-version": "2024-02-01"},
        "example": {"method": "GET", "path": "/runs"}
    })
    .as_object()
    .cloned()
    .unwrap()
}

/// A proposal never reaches the vault: the app never sends one; a `HubCall` that holds
/// one anyway is refused with a fixed sentence, writes no file, seals nothing, starts no request
/// and makes no record.
#[test]
fn the_service_refuses_a_proposal_call_and_writes_nothing() {
    let mut f = Fx::new();
    let checked = ferrum_vault::propose::check(&proposal_args()).expect("the fixture is checked");
    for (folder, call) in [
        (Some("/w"), ToolCall::Propose(Ok(Box::new(checked.clone())))),
        (Some("/w"), ToolCall::Propose(Err(ferrum_vault::propose::Refused::Name))),
        (None, ToolCall::Propose(Ok(Box::new(checked.clone())))),
    ] {
        let before = f.bytes();
        let generation = f.vault().generation();
        let served = f.server.requests().len();
        let said = f.said.len();
        let hc = HubCall { chat: "chat-1".into(), who: "Claude Code · chat \"t\"".into(), turn: next_turn(), folder: folder.map(str::to_string), window: HubWindow::Editor, mode: ChatMode::Asking, tool: call };
        let r = match f.run(Command::HubCall(Box::new(hc))) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("a hub call answers with Outcome::Hub, got {other:?}"),
        };
        assert_eq!(err(r), ("bad_request".to_string(), "proposals are not handled by the vault".to_string()));
        assert_eq!(f.bytes(), before, "no file written");
        assert_eq!(f.vault().generation(), generation, "nothing sealed");
        assert_eq!(f.server.requests().len(), served, "no request");
        assert!(f.said[said..].iter().all(|e| !e.contains("HubRecord")), "no record: {:?}", &f.said[said..]);
    }
    assert!(f.files().template(NAME).is_none());
    assert!(!f.copy().templates.contains_key(NAME));
    // and with an existing quick key of that name, it is not touched either
    f.quick(Some("/w")).unwrap();
    let before = f.bytes();
    let r = f.hub("chat-1", next_turn(), ChatMode::Asking, ToolCall::Propose(Ok(Box::new(checked))));
    assert_eq!(err(r).1, "proposals are not handled by the vault");
    assert_eq!(f.bytes(), before);
    f.assert_no_key_anywhere();
}

/// The mark is a member of the template: Add key's save keeps it in the file and in
/// the sealed copy, and a later Load finds nothing to review.
#[test]
fn quick_add_keeps_the_mark_in_the_template_and_the_sealed_copy() {
    let mut f = Fx::new();
    let mark = model::Proposed { agent: model::Proposer::Codex, on: "2026-12-07".into(), used: false };
    let mut t = model::quick_template(NAME, &f.base(), bearer(), false).expect("a quick template");
    t.proposed = Some(mark.clone());
    assert!(matches!(f.run(quick_cmd(t, KEY, Some("/w"))), Ok(Outcome::Done)));
    let file = f.files();
    let saved = file.template(NAME).expect("the template");
    assert_eq!(saved.proposed.as_ref(), Some(&mark));
    assert_eq!(saved.environments[0].reads, Reads::Ask);
    assert_eq!(f.copy().templates.get(NAME).and_then(|t| t.proposed.as_ref()), Some(&mark));
    let raw: Value = serde_json::from_slice(f.bytes()[0].as_deref().unwrap()).unwrap();
    let t = raw["templates"].as_array().unwrap().iter().find(|t| t["name"] == NAME).unwrap();
    assert_eq!(t["proposed"], json!({"agent": "codex", "on": "2026-12-07", "used": false}));
    assert!(f.drift().is_empty(), "{:?}", f.drift());
    // a key added without a proposal has no mark, and the file has no member for it
    f.orders();
    let raw: Value = serde_json::from_slice(f.bytes()[0].as_deref().unwrap()).unwrap();
    let orders = raw["templates"].as_array().unwrap().iter().find(|t| t["name"] == "orders").unwrap();
    assert!(orders.get("proposed").is_none(), "{orders}");
    f.assert_no_key_anywhere();
}
