//! `list_connections` and `describe_connection`, answered by
//! the service from the sealed copy for the folder's templates only. An agent's call never opens the vault and never reaches the key store.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use base64::Engine as _;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::hub::{self, Route, ToolCall};
use ferrum_vault::hub_tools::OPENAPI_NOTE;
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore, MigratingKeyStore};
use ferrum_vault::model::{Folders, Instance, LastTest, Reference, Template};
use ferrum_vault::openapi::{self, Reduced};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::*;
use ferrum_vault::store::{LEGACY_DIR_NAME, VaultDir};
use ferrum_vault::vault_file::{KdfParams, NewKey, Unlock, VAULT_FILE, VaultFile}; // Unlock
use serde_json::{Value, json};

const PASS: &str = "correct horse battery staple";
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };
const PROJECTS: [&str; 3] = ["catalog", "harbour", "valley"];
const ENVS: [&str; 3] = ["stage", "tst", "prod"];
/// The instance saved without keys, and the one whose last test failed.
const NO_KEYS: &str = "catalogs/harbour/tst";
const FAILED: &str = "catalogs/valley/prod";
const NOT_ON: &str = "is not a connection turned on for this folder";

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn reference(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

/// The fixture keys of `r` (`n` its place in the list): the leak oracle `zq7canary` in each,
/// and characters that percent-encoding and JSON escaping change (`/ + " \ %`).
fn keys(n: usize) -> [(String, String); 2] {
    [("public_key".into(), format!("pk-zq7canary-{n}-01/23+45%67")), ("secret_key".into(), format!("sk-zq7canary-{n}-01/23+45\"67\\89%ab"))]
}

/// The `orders` instance's token.
const TOKEN: &str = "tk-zq7canary-99-01/23+45\"67\\89%ab";

fn catalogs() -> Template {
    serde_json::from_value(json!({
        "name": "catalogs",
        "description": "Catalog services",
        "base_url": "https://example.invalid/p/{project}/{env}",
        "has_projects": true,
        "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "methods": ["GET", "HEAD", "POST"],
        "read_posts": ["/search"],
        "agent_headers": ["x-trace"],
        "notes": "Call stage first. Never delete.",
        "vars": ["region"],
        "limits": {"per_second": 7, "concurrent": 2, "timeout_secs": 20}
    }))
    .unwrap()
}

fn orders() -> Template {
    serde_json::from_value(json!({
        "name": "orders",
        "description": "Orders",
        "base_url": "https://orders.invalid/{project}/{env}",
        "has_projects": true,
        "environments": [{"name": "stage"}],
        "auth": {"scheme": "bearer"}
    }))
    .unwrap()
}

/// `catalogs` with the stored document of digest `sha`.
fn catalogs_with(sha: &str) -> Template {
    let mut t = catalogs();
    t.openapi = serde_json::from_value(json!({"source": "file", "sha256": sha})).unwrap();
    t
}

fn save_t(t: Template) -> Command {
    Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None } // The new based_on member
}

fn replace_t(t: Template) -> Command {
    let name = t.name.clone();
    Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some(name) } // The new based_on member
}

fn save_i(i: Instance, secrets: &[(String, String)]) -> Command {
    Command::SaveInstance { based_on: None, instance: i, secrets: secrets.iter().map(|(f, v)| (f.clone(), sv(v))).collect(), keep_previous: false, seen: None, test_first: false } // The new based_on member
}

fn folder(template: &str, on: bool) -> Command {
    Command::SetFolder { folder: "/w".into(), template: template.into(), seen: None, on }
}

/// A tool call as the agent sends it, through the hub's own argument checks.
fn tool(name: &str, args: Value) -> ToolCall {
    match hub::route(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})) {
        Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    }
}

fn ok(r: HubReply) -> Value {
    match r {
        HubReply::Result(v) => v,
        HubReply::NeedsCard(c) => panic!("expected a result, got a card: {c:?}"), // The reply's new variant
        HubReply::Error { code, message } => panic!("expected a result, got {code}: {message}"),
    }
}

fn err(r: HubReply) -> (String, String) {
    match r {
        HubReply::Error { code, message } => (code, message),
        HubReply::NeedsCard(c) => panic!("expected an error, got a card: {c:?}"), // The reply's new variant
        HubReply::Result(v) => panic!("expected an error, got {v}"),
    }
}

fn config(cfg: &Path, ks: Arc<dyn KeyStore>) -> ServiceConfig {
    ServiceConfig { config_dir: cfg.to_path_buf(), keystore: ks, clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None } // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
}

/// A service on a temp config directory.
struct Fx {
    _d: tempfile::TempDir,
    cfg: PathBuf,
    ks: Arc<dyn KeyStore>,
    s: Service,
    rx: Receiver<Event>,
    /// Snapshots received while the last command ran.
    snaps: usize,
    /// Every event other than the last command's `Finished` and snapshots.
    others: usize,
    /// The `HubRecord`s seen by the last `run`.
    recs: usize,
}

impl Fx {
    /// A fresh service; `Load` not sent.
    fn bare(ks: Arc<dyn KeyStore>, prepare: impl FnOnce(&Path)) -> Fx {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        prepare(&cfg);
        let (s, rx) = Service::start(config(&cfg, ks.clone()), Arc::new(|| {}));
        Fx { _d: d, cfg, ks, s, rx, snaps: 0, others: 0, recs: 0 }
    }

    /// A passphrase vault, unlocked, with `catalogs` (3 projects × 3 environments, keys for
    /// all but `NO_KEYS`, `FAILED` with a failed last test) on for "/w" and `orders` (one
    /// instance, keys) off.
    fn new() -> Fx {
        let mut f = Fx::bare(Arc::new(MemoryKeyStore::unavailable("no keyring")), |_| {});
        f.run(Command::Load).unwrap();
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        f.run(save_t(catalogs())).unwrap();
        let mut n = 0;
        for p in PROJECTS {
            for e in ENVS {
                n += 1;
                let r = format!("catalogs/{p}/{e}");
                let mut i = Instance::new(&reference(&r));
                i.label = Some(format!("{}{}", p[..1].to_uppercase(), &p[1..]));
                i.vars.insert("region".into(), "eu".into());
                if r == FAILED {
                    i.last_test = Some(LastTest { at: "2026-12-05T00:00:00Z".into(), status: Some(401), ms: Some(3), ok: false, error: None });
                }
                let k = if r == NO_KEYS { Vec::new() } else { keys(n).to_vec() };
                f.run(save_i(i, &k)).unwrap();
            }
        }
        f.run(save_t(orders())).unwrap();
        f.run(save_i(Instance::new(&reference("orders/secretshop/stage")), &[("token".into(), TOKEN.into())])).unwrap();
        f.run(folder("catalogs", true)).unwrap();
        f
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        (self.snaps, self.others, self.recs) = (0, 0, 0); // (the records of this run are counted too)
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(_) => self.snaps += 1,
                Event::Finished { id: got, result } if got == id => return result,
                Event::HubRecord { .. } => self.recs += 1, // (a hub call's record is not another event; counted in `recs`)
                _ => self.others += 1,
            }
        }
    }

    fn hub(&mut self, folder: Option<&str>, tool: ToolCall) -> HubReply {
        let call = HubCall { chat: "chat-1".into(), who: "Claude Code".into(), turn: 1, folder: folder.map(str::to_string), window: HubWindow::Editor, mode: ChatMode::Asking, tool }; // The new turn member (every call states its window; an editor window here)
        match self.run(Command::HubCall(Box::new(call))) {
            Ok(Outcome::Hub(r)) => r,
            other => panic!("a hub call answers with Outcome::Hub, got {other:?}"),
        }
    }

    fn list(&mut self, args: Value) -> HubReply {
        self.hub(Some("/w"), tool("list_connections", args))
    }

    fn describe(&mut self, args: Value) -> HubReply {
        self.hub(Some("/w"), tool("describe_connection", args))
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }

    fn dir(&self) -> VaultDir {
        VaultDir::open(&self.cfg, &MemoryKeyStore::new()).unwrap()
    }

    /// Store `doc` as the template's document (as an attach will) and seal its digest.
    fn attach(&mut self, doc: &Reduced) -> String {
        let sha = openapi::save(&self.root(), "catalogs", doc).unwrap();
        // SaveTemplate no longer sets the reference, so the
        // files name the document and the review seals it
        let dir = VaultDir::open(&self.cfg, &MemoryKeyStore::new()).unwrap();
        let mut c = dir.load_connections().unwrap();
        c.template_mut("catalogs").unwrap().openapi = catalogs_with(&sha).openapi;
        dir.save_connections(&c).unwrap();
        let copy = VaultFile::open(&self.root(), Unlock::Passphrase(&sv(PASS))).unwrap().sealed().cloned();
        let d = ferrum_vault::seal::drift(&c, &dir.load_folders().unwrap(), copy.as_ref(), None, &|_| None);
        self.run(Command::ConfirmSettings { allow: Vec::new(), seen: ferrum_vault::seal::drift_digest(&d) }).unwrap();
        sha
    }
}

fn fixture() -> Reduced {
    openapi::reduce(&std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/openapi-prompts.json")).unwrap()).unwrap()
}

/// A document with the operations `GET <path>` for each of `paths`, each response described
/// by `description`.
fn doc_of(paths: &[&str], description: &str) -> Reduced {
    let mut p = serde_json::Map::new();
    for path in paths {
        p.insert(path.to_string(), json!({"get": {"summary": "s", "responses": {"200": {"description": description}}}}));
    }
    openapi::reduce(&serde_json::to_vec(&json!({"openapi": "3.0.0", "info": {"title": "t", "version": "1"}, "paths": p})).unwrap()).unwrap()
}

/// The member names of an object, sorted.
fn members(v: &Value) -> Vec<&str> {
    let mut k: Vec<&str> = v.as_object().unwrap_or_else(|| panic!("not an object: {v}")).keys().map(String::as_str).collect();
    k.sort();
    k
}

const SUMMARY: [&str; 8] = ["description", "environments", "has_notes", "has_openapi", "methods", "name", "projects", "reference_format"];
const ROW: [&str; 6] = ["connection", "label", "protected", "reads", "ready", "vars"];
const RULES: [&str; 7] = ["agent_headers", "allow_encoded_slash", "limits", "methods", "protected", "read_posts", "reads"];

fn text(v: &Value) -> String {
    serde_json::to_string(v).unwrap()
}

/// `describe_connection` says `"openapi": null` and gives nothing of a document.
fn no_document(v: &Value) {
    assert_eq!(v.get("openapi"), Some(&Value::Null), "{v}");
    assert!(v.get("operations").is_none() && v.get("operation").is_none() && v.get("openapi_note").is_none(), "{v}");
}

fn ops(v: &Value) -> Vec<String> {
    v["operations"].as_array().expect("operations").iter().map(|o| o["op"].as_str().unwrap().to_string()).collect()
}

#[test]
fn the_summary_lists_only_templates_on_for_the_folder() {
    let mut f = Fx::new();
    let v = ok(f.list(json!({})));
    assert_eq!(f.snaps, 0, "a hub call sends no snapshot");
    assert_eq!(v["off_in_this_folder"], 1);
    let ts = v["templates"].as_array().unwrap();
    assert_eq!(ts.len(), 1, "{v}");
    let t = &ts[0];
    // Exactly these members: nothing of the whole Template (base URL, headers, auth) slips in.
    assert_eq!(members(&v), ["off_in_this_folder", "templates"]);
    assert_eq!(members(t), SUMMARY);
    for e in t["environments"].as_array().unwrap() {
        assert_eq!(members(e), ["name", "protected", "reads"]);
    }
    assert_eq!(t["name"], "catalogs");
    assert_eq!(t["description"], "Catalog services");
    assert_eq!(t["reference_format"], "catalogs/<project>/<environment>");
    assert_eq!(t["environments"], json!([{"name": "stage", "protected": false, "reads": "allow"}, {"name": "tst", "protected": false, "reads": "ask"}, {"name": "prod", "protected": true, "reads": "ask"}]));
    assert_eq!(t["projects"], 3);
    assert_eq!(t["methods"], json!(["GET", "HEAD", "POST"]));
    assert_eq!(t["has_notes"], true);
    assert_eq!(t["has_openapi"], false);
    assert!(!text(&v).contains("orders") && !text(&v).contains("secretshop"), "{v}");
}

#[test]
fn no_folder_or_nothing_on_lists_nothing() {
    let mut f = Fx::new();
    for folder in [None, Some("/v")] {
        let v = ok(f.hub(folder, tool("list_connections", json!({}))));
        assert_eq!(v, json!({"templates": [], "off_in_this_folder": 2}), "{folder:?}");
        let v = ok(f.hub(folder, tool("list_connections", json!({"project": "*"}))));
        assert_eq!(v["instances"], json!([]), "{folder:?}");
        let (code, _) = err(f.hub(folder, tool("list_connections", json!({"template": "catalogs"}))));
        assert_eq!(code, "unknown_connection");
        let (code, _) = err(f.hub(folder, tool("describe_connection", json!({"template": "catalogs"}))));
        assert_eq!(code, "unknown_connection");
    }
}

#[test]
fn template_alone_gives_project_names_and_pages() {
    let mut f = Fx::new();
    let big: Template = serde_json::from_value(json!({
        "name": "big", "base_url": "https://big.invalid/{project}/{env}", "has_projects": true,
        "environments": [{"name": "stage"}], "auth": {"scheme": "none"}
    }))
    .unwrap();
    f.run(save_t(big)).unwrap();
    for n in 0..120 {
        f.run(save_i(Instance::new(&reference(&format!("big/p{n:03}/stage"))), &[])).unwrap();
    }
    f.run(folder("big", true)).unwrap();
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    for (page, want) in [50, 50, 20].into_iter().enumerate() {
        let mut args = json!({"template": "big", "limit": 50});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let v = ok(f.list(args));
        assert_eq!(members(&v), ["next_cursor", "off_in_this_folder", "project_names", "templates"]);
        assert_eq!(members(&v["templates"][0]), SUMMARY);
        let got: Vec<String> = v["project_names"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect();
        assert_eq!(got.len(), want, "page {page}");
        names.extend(got);
        assert_eq!(v["templates"][0]["projects"], 120);
        cursor = v["next_cursor"].as_str().map(str::to_string);
        assert_eq!(cursor.is_none(), page == 2, "page {page}: {}", v["next_cursor"]);
    }
    let want: Vec<String> = (0..120).map(|n| format!("p{n:03}")).collect();
    assert_eq!(names, want);
}

#[test]
fn instances_say_ready_or_why_not() {
    let mut f = Fx::new();
    let v = ok(f.list(json!({"project": "*"})));
    assert_eq!(v["total"], 9);
    assert_eq!(v["next_cursor"], Value::Null);
    let rows = v["instances"].as_array().unwrap();
    let row = |c: &str| rows.iter().find(|r| r["connection"] == c).unwrap_or_else(|| panic!("no {c} in {v}")).clone();
    assert_eq!(members(&v), ["instances", "next_cursor", "total"]);
    for r in rows {
        // Exactly these members (and `why` when not ready): nothing of the whole Instance
        // (fields_set, base URL, plain values) slips in.
        let mut want = ROW.to_vec();
        if r["ready"] == false {
            want.push("why");
            want.sort();
        }
        assert_eq!(members(r), want, "{r}");
    }
    assert_eq!(row("catalogs/catalog/stage"), json!({"connection": "catalogs/catalog/stage", "label": "Catalog", "protected": false, "reads": "allow", "ready": true, "vars": {"region": "eu"}}));
    assert_eq!(row("catalogs/catalog/tst")["reads"], "ask");
    let r = row(NO_KEYS);
    assert_eq!((r["ready"].clone(), r["why"].clone()), (json!(false), json!("no keys")));
    let r = row(FAILED);
    assert_eq!((r["ready"].clone(), r["why"].clone(), r["protected"].clone()), (json!(false), json!("last test failed (401)"), json!(true)));
    // An edit of the files: not ready, and the answer still holds the copy's label.
    let mut c = f.dir().load_connections().unwrap();
    c.instance_mut(&reference("catalogs/harbour/stage")).unwrap().label = Some("Planted".into());
    f.dir().save_connections(&c).unwrap();
    let v = ok(f.list(json!({"project": "harbour", "environment": "stage"})));
    assert_eq!(v["total"], 1);
    let r = &v["instances"][0];
    assert_eq!((r["ready"].clone(), r["why"].clone(), r["label"].clone()), (json!(false), json!("it changed since you last confirmed it"), json!("Harbour")));
    assert!(!text(&v).contains("Planted"));
}

#[test]
fn an_exact_project_never_fuzzes() {
    let mut f = Fx::new();
    let (code, message) = err(f.list(json!({"project": "catalg"})));
    assert_eq!(code, "unknown_connection");
    assert!(message.contains("catalog"), "{message}");
    // Nearest names only from templates on for the folder.
    let (code, message) = err(f.list(json!({"project": "secretsho"})));
    assert_eq!(code, "unknown_connection");
    assert!(!message.contains("secretshop"), "{message}");
    // The agent's text is shown bounded and without control or bidi characters.
    let (_, message) = err(f.list(json!({"project": "a\u{202e}b\u{0}c"})));
    assert!(message.starts_with("a?b?c is not a project"), "{message}");
}

#[test]
fn a_prefix_ends_in_a_star() {
    let mut f = Fx::new();
    let v = ok(f.list(json!({"project": "har*"})));
    let got: Vec<&str> = v["instances"].as_array().unwrap().iter().map(|r| r["connection"].as_str().unwrap()).collect();
    assert_eq!(got, ["catalogs/harbour/prod", "catalogs/harbour/stage", "catalogs/harbour/tst"]);
    assert_eq!(ok(f.list(json!({"project": "*"})))["total"], 9);
    for bad in ["h*r", "*r", "h**"] {
        let (code, _) = err(f.list(json!({"project": bad})));
        assert_eq!(code, "bad_request", "{bad}");
    }
}

#[test]
fn a_forged_cursor_is_bad_request() {
    let mut f = Fx::new();
    let v = ok(f.list(json!({"template": "catalogs", "project": "*", "limit": 4})));
    let c = v["next_cursor"].as_str().unwrap().to_string();
    assert_eq!(c, "catalogs:4");
    let v2 = ok(f.list(json!({"template": "catalogs", "project": "*", "limit": 4, "cursor": c})));
    assert_eq!(v2["instances"].as_array().unwrap().len(), 4);
    for bad in ["orders:4", "*:4", "catalogs:-4", "catalogs:0", "catalogs:9", "catalogs:99999999999999999999999999", "catalogs:+4", "catalogs:4 ", "catalogs", "4", ""] {
        let (code, _) = err(f.list(json!({"template": "catalogs", "project": "*", "limit": 4, "cursor": bad})));
        assert_eq!(code, "bad_request", "{bad:?}");
    }
    // The summary has no pages.
    let (code, _) = err(f.list(json!({"cursor": "catalogs:1"})));
    assert_eq!(code, "bad_request");
}

#[test]
fn describe_gives_notes_rules_and_the_labelled_index() {
    let mut f = Fx::new();
    let doc = fixture();
    f.attach(&doc);
    assert_eq!(ok(f.list(json!({})))["templates"][0]["has_openapi"], true);
    let v = ok(f.describe(json!({"template": "catalogs"})));
    assert_eq!(f.snaps, 0, "a hub call sends no snapshot");
    assert_eq!(v["notes"], "Call stage first. Never delete.");
    let mut top = vec!["next_cursor", "notes", "openapi_note", "operations", "rules", "template"];
    if doc.cut_note().is_some() {
        top.push("openapi_cut");
        top.sort();
    }
    assert_eq!(members(&v), top);
    assert_eq!(members(&v["rules"]), RULES);
    assert_eq!(members(&v["rules"]["limits"]), ["concurrent", "per_second", "timeout_secs"]);
    for o in v["operations"].as_array().unwrap() {
        assert_eq!(members(o), ["op", "summary"]);
    }
    assert_eq!(
        v["rules"],
        json!({"methods": ["GET", "HEAD", "POST"], "reads": {"stage": "allow", "tst": "ask", "prod": "ask"}, "protected": ["prod"],
               "read_posts": ["/search"], "agent_headers": ["x-trace"], "allow_encoded_slash": false,
               "limits": {"per_second": 7, "concurrent": 2, "timeout_secs": 20}})
    );
    assert_eq!(v["openapi_note"], OPENAPI_NOTE);
    assert_eq!(ops(&v).len(), 6);
    assert_eq!(v["next_cursor"], Value::Null);
    assert_eq!(v.get("openapi_cut").and_then(Value::as_str).map(str::to_string), doc.cut_note());
    let v = ok(f.describe(json!({"template": "catalogs", "search": "versions"})));
    assert_eq!(ops(&v), ["GET /prompts/{name}/versions", "PUT /prompts/{name}/versions"]);
    // Without a document: said so.
    let mut g = Fx::new();
    let v = ok(g.describe(json!({"template": "catalogs"})));
    no_document(&v);
    assert_eq!(members(&v), ["notes", "openapi", "rules", "template"]);
}

#[test]
fn describe_one_operation() {
    let mut f = Fx::new();
    f.attach(&fixture());
    let v = ok(f.describe(json!({"template": "catalogs", "operation": "GET /prompts/{name}"})));
    assert_eq!(v["operation"]["op"], "GET /prompts/{name}");
    let mut top = vec!["notes", "openapi_note", "operation", "rules", "template"];
    if fixture().cut_note().is_some() {
        top.push("openapi_cut");
        top.sort();
    }
    assert_eq!(members(&v), top);
    assert_eq!(members(&v["rules"]), RULES);
    assert_eq!(v["openapi_note"], OPENAPI_NOTE);
    assert!(v.get("operations").is_none());
    let (code, message) = err(f.describe(json!({"template": "catalogs", "operation": "GET /nope\u{202e}\u{0}"})));
    assert_eq!(code, "bad_request");
    assert_eq!(message, "no operation GET /nope??");
}

#[test]
fn off_and_missing_templates_answer_the_same() {
    let mut f = Fx::new();
    let (c1, m1) = err(f.describe(json!({"template": "orders"})));
    let (c2, m2) = err(f.describe(json!({"template": "nope"})));
    assert_eq!((c1.as_str(), c2.as_str()), ("unknown_connection", "unknown_connection"));
    assert_eq!(m1.replacen("orders", "X", 1), m2.replacen("nope", "X", 1));
    assert!(m1.contains(NOT_ON), "{m1}");
    for m in [&m1, &m2] {
        let nearest = m.split_once("Nearest:").map(|(_, n)| n).unwrap_or("");
        assert!(!nearest.contains("orders"), "{m}");
    }
    let (c3, m3) = err(f.list(json!({"template": "orders"})));
    let (c4, m4) = err(f.list(json!({"template": "nope"})));
    assert_eq!((c3, c4), (c1, c2));
    assert_eq!((m3, m4), (m1, m2));
}

#[test]
fn a_switch_turned_off_is_seen_by_the_next_call() {
    let mut f = Fx::new();
    assert_eq!(ok(f.list(json!({})))["templates"].as_array().unwrap().len(), 1);
    f.run(folder("catalogs", false)).unwrap();
    assert_eq!(ok(f.list(json!({}))), json!({"templates": [], "off_in_this_folder": 2}));
    assert_eq!(err(f.describe(json!({"template": "catalogs"}))).0, "unknown_connection");
}

#[test]
fn a_switch_written_into_the_file_is_not_trusted() {
    let mut f = Fx::new();
    let mut folders: Folders = f.dir().load_folders().unwrap();
    folders.set_on("/w", "orders", true);
    folders.set_on("/v", "catalogs", true);
    f.dir().save_folders(&folders).unwrap();
    let v = ok(f.list(json!({})));
    assert!(!text(&v).contains("orders"), "{v}");
    assert_eq!(v["off_in_this_folder"], 1);
    assert_eq!(err(f.describe(json!({"template": "orders"}))).0, "unknown_connection");
    assert_eq!(ok(f.hub(Some("/v"), tool("list_connections", json!({}))))["templates"], json!([]));
}

#[test]
fn a_locked_vault_answers_vault_locked() {
    let mut f = Fx::new();
    // A new run of the app: the passphrase vault is not unlocked.
    let (s, rx) = Service::start(config(&f.cfg, f.ks.clone()), Arc::new(|| {}));
    (f.s, f.rx) = (s, rx);
    f.run(Command::Load).unwrap();
    for t in [tool("list_connections", json!({})), tool("describe_connection", json!({"template": "catalogs"})), tool("fetch", json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/x"}))] {
        let (code, _) = err(f.hub(Some("/w"), t));
        assert_eq!(code, "vault_locked");
        assert_eq!((f.snaps, f.others), (0, 0), "no prompt, no snapshot, no other event");
        assert_eq!(f.recs, 1, "one record for the answer, no other");
    }
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(ok(f.list(json!({})))["templates"].as_array().unwrap().len(), 1);
    f.run(Command::Lock).unwrap();
    assert_eq!(err(f.list(json!({}))).0, "vault_locked");
}

/// The current and the legacy key item, each counting its `load` calls.
struct Items {
    cur: Arc<MemoryKeyStore>,
    old: Arc<MemoryKeyStore>,
}

impl Items {
    fn new() -> Items {
        Items { cur: Arc::new(MemoryKeyStore::new()), old: Arc::new(MemoryKeyStore::new()) }
    }
    fn store(&self) -> Arc<dyn KeyStore> {
        Arc::new(MigratingKeyStore::new(self.cur.clone(), self.old.clone()))
    }
    fn loads(&self) -> (usize, usize) {
        (self.cur.loads(), self.old.loads())
    }
}

/// A key-store vault in `<cfg>/<dir>` with its key in `ks`.
fn key_store_vault(cfg: &Path, dir: &str, ks: &dyn KeyStore) {
    let root = cfg.join(dir);
    ferrum_platform::private::ensure_private_dir(&root).unwrap();
    VaultFile::create(&root, NewKey::KeyStore(ks)).unwrap();
}

fn locked_without_a_load(f: &mut Fx, items: &Items, case: &str) {
    let before = items.loads();
    for t in [tool("list_connections", json!({})), tool("describe_connection", json!({"template": "catalogs"}))] {
        let (code, _) = err(f.hub(Some("/w"), t));
        assert_eq!(code, "vault_locked", "{case}");
        assert_eq!(items.loads(), before, "{case}: a hub call reached the key store");
    }
}

#[test]
fn a_hub_call_never_reaches_the_key_store() {
    // 1. The first command of a fresh service with a key-store vault.
    let items = Items::new();
    let mut f = Fx::bare(items.store(), |cfg| key_store_vault(cfg, "vault", &*items.cur));
    locked_without_a_load(&mut f, &items, "first command");
    // The user's own command opens it as before.
    f.run(Command::Unlock { passphrase: sv("unused") }).unwrap();
    assert!(items.loads().0 > 0);
    assert_eq!(ok(f.list(json!({}))), json!({"templates": [], "off_in_this_folder": 0}));

    // 2. The same with the key under the legacy item.
    let items = Items::new();
    let mut f = Fx::bare(items.store(), |cfg| key_store_vault(cfg, "vault", &*items.old));
    locked_without_a_load(&mut f, &items, "legacy item");
    f.run(Command::Load).unwrap();
    assert!(items.loads().1 > 0, "Load settles the legacy key as before");

    // 3. A vault folder of before the rename (its move reads the key items).
    let items = Items::new();
    let mut f = Fx::bare(items.store(), |cfg| key_store_vault(cfg, LEGACY_DIR_NAME, &*items.old));
    locked_without_a_load(&mut f, &items, "legacy folder");
    f.run(Command::Load).unwrap();
    assert!(items.loads().1 > 0, "Load moves the folder as before");

    // 4. No vault.bin: the probe of the key store waits for the user.
    let items = Items::new();
    let mut f = Fx::bare(items.store(), |_| {});
    locked_without_a_load(&mut f, &items, "no vault");
    f.run(Command::Load).unwrap();
    assert!(items.loads().0 > 0, "Load probes the key store as before");

    // 5. vault.bin deleted between two hub calls.
    let items = Items::new();
    let mut f = Fx::bare(items.store(), |cfg| key_store_vault(cfg, "vault", &*items.cur));
    f.run(Command::Load).unwrap();
    locked_without_a_load(&mut f, &items, "before the delete");
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    locked_without_a_load(&mut f, &items, "after the delete");
    let before = items.loads();
    f.run(Command::Load).unwrap();
    assert!(items.loads().0 > before.0, "Load probes the key store as before");
}

/// Every form of `s` the leak check looks for: plain, hex in both cases,
/// base64 and URL-safe base64 (with and without padding) at the three alignments,
/// percent-encoded, and JSON-escaped.
fn needles(s: &str) -> Vec<String> {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
    let hex: String = s.bytes().map(|b| format!("{b:02x}")).collect();
    let json = serde_json::to_string(s).unwrap();
    let mut v = vec![s.to_string(), hex.to_uppercase(), hex, json[1..json.len() - 1].to_string()];
    v.push(percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string());
    for e in [STANDARD.encode(s), URL_SAFE.encode(s), URL_SAFE_NO_PAD.encode(s)] {
        v.push(e);
    }
    for pad in ["", "x", "xx"] {
        for e in [STANDARD.encode(format!("{pad}{s}")), URL_SAFE.encode(format!("{pad}{s}"))] {
            // The middle that does not depend on what is around it.
            v.push(e[4..e.len() - 4].to_string());
        }
    }
    v
}

#[test]
fn the_needles_differ_from_the_plain_key() {
    let [_, (_, s)] = keys(1);
    let n = needles(&s);
    // the JSON-escaped and percent-encoded forms are forms of their own
    assert!(n[3] != s && n[4] != s, "{n:?}");
    assert!(n[3].contains("\\\"") && n[3].contains("\\\\") && n[4].contains("%2F") && n[4].contains("%2B") && n[4].contains("%25"), "{n:?}");
}

#[test]
fn tool_answers_hold_no_secret() {
    let mut f = Fx::new();
    f.attach(&fixture());
    let mut answers = Vec::new();
    for args in [json!({}), json!({"project": "*"}), json!({"template": "catalogs"}), json!({"query": "har"}), json!({"project": "catalg"}), json!({"template": "orders"})] {
        answers.push(f.list(args));
    }
    for args in [json!({"template": "catalogs"}), json!({"template": "catalogs", "operation": "POST /prompts"}), json!({"template": "orders"})] {
        answers.push(f.describe(args));
    }
    let mut secrets: Vec<String> = (1..=9).flat_map(|n| keys(n).map(|(_, v)| v)).collect();
    secrets.push(TOKEN.into());
    for n in 1..=9 {
        let [(_, p), (_, s)] = keys(n);
        secrets.push(format!("{p}:{s}"));
    }
    for a in &answers {
        let shown = match a {
            HubReply::Result(v) => text(v),
            HubReply::NeedsCard(c) => format!("{c:?}"), // The reply's new variant
            HubReply::Error { code, message } => format!("{code} {message}"),
        };
        let debug = format!("{a:?}");
        assert!(!shown.contains("zq7canary") && !debug.contains("zq7canary"));
        for s in &secrets {
            for n in needles(s) {
                assert!(!shown.contains(&n) && !debug.contains(&n), "a form of a fixture key in a tool answer");
            }
        }
    }
}

/// List and describe run without a card and carry text the user
/// typed. A key pasted into a template's description, its notes, an instance's label or a
/// variable comes out masked in both answers.
#[test]
fn a_key_pasted_into_user_text_is_masked() {
    let mut f = Fx::new();
    let [(_, u), (_, p)] = keys(1);
    let mut t = catalogs();
    t.description = format!("Use {p} first");
    t.notes = format!("The public key is {u}; the token is {TOKEN}.");
    f.run(replace_t(t)).unwrap();
    let mut i = Instance::new(&reference("catalogs/catalog/stage"));
    i.label = Some(format!("Catalog {u}"));
    i.vars.insert("region".into(), p.clone());
    f.run(save_i(i, &[])).unwrap();
    let mut answers = Vec::new();
    for args in [json!({}), json!({"project": "*"}), json!({"template": "catalogs"}), json!({"query": "coun"})] {
        answers.push(ok(f.list(args)));
    }
    answers.push(ok(f.describe(json!({"template": "catalogs"}))));
    let all = answers.iter().map(text).collect::<Vec<_>>().join("\n");
    assert!(all.contains("Use [masked:catalogs/catalog/stage#secret_key] first"), "the description is masked in place");
    assert!(all.contains("Catalog [masked:catalogs/catalog/stage#public_key]"), "the label is masked in place");
    assert!(all.contains("[masked:orders/secretshop/stage#token]"), "the notes are masked");
    assert!(!all.contains("zq7canary"), "an answer holds the leak oracle");
    for s in [u, p, TOKEN.to_string()] {
        for n in needles(&s) {
            assert!(!all.contains(&n), "a form of a pasted key in a tool answer");
        }
    }
}

#[test]
fn describe_reports_what_was_cut() {
    let mut f = Fx::new();
    let cut = doc_of(&["/a"], &"x".repeat(600));
    assert!(cut.cut_note().is_some());
    f.attach(&cut);
    let v = ok(f.describe(json!({"template": "catalogs"})));
    assert_eq!(v["openapi_cut"].as_str(), cut.cut_note().as_deref());
    let whole = doc_of(&["/a", "/b"], "short");
    assert_eq!(whole.cut_note(), None);
    f.attach(&whole);
    let v = ok(f.describe(json!({"template": "catalogs"})));
    assert_eq!(ops(&v), ["GET /a", "GET /b"]);
    assert!(v.get("openapi_cut").is_none(), "{v}");
}

#[test]
fn a_stored_document_that_does_not_match_is_none() {
    let mut f = Fx::new();
    f.attach(&fixture());
    // Rewritten after the copy took its digest.
    openapi::save(&f.root(), "catalogs", &doc_of(&["/planted"], "planted text")).unwrap();
    let v = ok(f.describe(json!({"template": "catalogs"})));
    no_document(&v);
    assert!(!text(&v).contains("planted"), "{v}");
    let v = ok(f.describe(json!({"template": "catalogs", "operation": "GET /planted"})));
    no_document(&v);
    assert!(!text(&v).contains("planted") && v.get("operation").is_none(), "{v}");
    // Removed: none either.
    std::fs::remove_file(openapi::path(&f.root(), "catalogs").unwrap()).unwrap();
    no_document(&ok(f.describe(json!({"template": "catalogs"}))));
}

#[test]
fn the_document_is_read_once_and_cached() {
    let mut f = Fx::new();
    f.attach(&fixture());
    assert_eq!(ops(&ok(f.describe(json!({"template": "catalogs"})))).len(), 6);
    let file = openapi::path(&f.root(), "catalogs").unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(ops(&ok(f.describe(json!({"template": "catalogs"})))).len(), 6, "the second describe uses the cache");
    // A new digest in the copy (what AttachOpenApi does) drops the entry.
    f.attach(&doc_of(&["/b1"], "b"));
    assert_eq!(ops(&ok(f.describe(json!({"template": "catalogs"})))), ["GET /b1"]);
    // Lock clears the cache.
    std::fs::remove_file(&file).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    no_document(&ok(f.describe(json!({"template": "catalogs"}))));
}

#[test]
fn a_document_that_does_not_match_is_read_once_until_it_changes() {
    let mut f = Fx::new();
    f.attach(&fixture());
    let file = openapi::path(&f.root(), "catalogs").unwrap();
    // Planted after the copy took its digest: refused, and not read again for every describe.
    openapi::save(&f.root(), "catalogs", &doc_of(&["/planted"], "p")).unwrap();
    let before = openapi::reads_of(&file);
    for _ in 0..3 {
        no_document(&ok(f.describe(json!({"template": "catalogs"}))));
    }
    assert_eq!(openapi::reads_of(&file) - before, 1, "a refused document is read once");
    // Replaced: read again, once.
    openapi::save(&f.root(), "catalogs", &doc_of(&["/planted", "/again"], "p")).unwrap();
    for _ in 0..3 {
        no_document(&ok(f.describe(json!({"template": "catalogs"}))));
    }
    assert_eq!(openapi::reads_of(&file) - before, 2, "a changed file is read once more");
    // The sealed document put back: read and used (and kept: a later plant is not read).
    openapi::save(&f.root(), "catalogs", &fixture()).unwrap();
    assert_eq!(ops(&ok(f.describe(json!({"template": "catalogs"})))).len(), 6);
    assert_eq!(openapi::reads_of(&file) - before, 3);
    // Closing the vault forgets both caches: the refusal is read again, once.
    openapi::save(&f.root(), "catalogs", &doc_of(&["/planted"], "p")).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let n = openapi::reads_of(&file);
    no_document(&ok(f.describe(json!({"template": "catalogs"}))));
    no_document(&ok(f.describe(json!({"template": "catalogs"}))));
    assert_eq!(openapi::reads_of(&file), n + 1);
}

#[test]
fn unconfirmed_templates_and_instances_do_not_exist_for_agents() {
    let mut f = Fx::new();
    // Only in the files: a template turned on in folders.json, and an instance of catalogs.
    let mut c = f.dir().load_connections().unwrap();
    let mut ghost = orders();
    ghost.name = "ghost".into();
    ghost.base_url = "https://ghost.invalid/{project}/{env}".into();
    c.add_template(ghost).unwrap();
    c.upsert_instance(Instance::new(&reference("ghost/ghostproj/stage"))).unwrap();
    c.upsert_instance(Instance::new(&reference("catalogs/zeta/stage"))).unwrap();
    f.dir().save_connections(&c).unwrap();
    let mut folders = f.dir().load_folders().unwrap();
    folders.set_on("/w", "ghost", true);
    f.dir().save_folders(&folders).unwrap();
    let all = [
        ok(f.list(json!({}))),
        ok(f.list(json!({"project": "*"}))),
        ok(f.list(json!({"template": "catalogs"}))),
    ];
    for v in &all {
        let t = text(v);
        assert!(!t.contains("ghost") && !t.contains("zeta"), "{t}");
    }
    assert_eq!(all[0]["off_in_this_folder"], 1, "the unconfirmed template is not counted either");
    assert_eq!(all[1]["total"], 9);
    // Never a nearest name.
    for (r, word) in [(f.describe(json!({"template": "ghos"})), "ghost"), (f.list(json!({"project": "ghostpro"})), "ghost"), (f.list(json!({"project": "zet"})), "zeta")] {
        let (code, message) = err(r);
        assert_eq!(code, "unknown_connection");
        let nearest = message.split_once("Nearest:").map(|(_, n)| n).unwrap_or("");
        assert!(!nearest.contains(word), "{message}");
    }
    assert_eq!(err(f.describe(json!({"template": "ghost"}))).0, "unknown_connection");
}

#[test]
fn a_template_changed_in_the_files_is_not_ready() {
    let mut f = Fx::new();
    let mut c = f.dir().load_connections().unwrap();
    c.template_mut("catalogs").unwrap().description = "Planted".into();
    f.dir().save_connections(&c).unwrap();
    let v = ok(f.list(json!({"project": "catalog"})));
    for r in v["instances"].as_array().unwrap() {
        assert_eq!((r["ready"].clone(), r["why"].clone()), (json!(false), json!("it changed since you last confirmed it")), "{r}");
    }
    // The copy's description is the one given.
    assert_eq!(ok(f.list(json!({})))["templates"][0]["description"], "Catalog services");
}

/// Size, modification time and content of a file (None: absent).
fn file_state(p: &Path) -> Option<(u64, std::time::SystemTime, Vec<u8>)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().unwrap(), std::fs::read(p).unwrap()))
}

#[test]
fn hub_calls_write_nothing() {
    let mut f = Fx::new();
    f.attach(&fixture());
    let root = f.root();
    // connections.json also holds each instance's last_test.
    let files = [root.join("connections.json"), root.join("folders.json"), root.join(VAULT_FILE), openapi::path(&root, "catalogs").unwrap()];
    let before: Vec<_> = files.iter().map(|p| file_state(p)).collect();
    assert!(before.iter().all(Option::is_some));
    let names = |d: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    };
    let listing = names(&root);
    for args in [json!({}), json!({"project": "*"}), json!({"template": "catalogs"}), json!({"project": "catalg"})] {
        f.list(args);
    }
    for args in [json!({"template": "catalogs"}), json!({"template": "catalogs", "operation": "GET /prompts"}), json!({"template": "nope"})] {
        f.describe(args);
    }
    std::thread::sleep(Duration::from_millis(20));
    let after: Vec<_> = files.iter().map(|p| file_state(p)).collect();
    assert!(before == after, "a hub call changed a file");
    assert_eq!(names(&root), listing);
}

/// Agents are not told the mark. `list` and
/// `describe` build their answers member by member, so a template's `proposed` never reaches
/// them; this pins it.
#[test]
fn list_and_describe_never_show_the_proposed_mark() {
    let mut f = Fx::bare(Arc::new(MemoryKeyStore::unavailable("no keyring")), |_| {});
    f.run(Command::Load).unwrap();
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    let mut t = catalogs();
    t.proposed = Some(ferrum_vault::model::Proposed { agent: ferrum_vault::model::Proposer::Codex, on: "2026-12-07".into(), used: false });
    f.run(save_t(t)).unwrap();
    let r = "catalogs/catalog/stage";
    f.run(save_i(Instance::new(&reference(r)), &keys(1))).unwrap();
    f.run(folder("catalogs", true)).unwrap();
    let stored = f.dir().load_connections().unwrap();
    assert!(stored.template("catalogs").unwrap().proposed.is_some(), "the fixture has the mark");
    let answers = [
        ok(f.list(json!({}))),
        ok(f.list(json!({"template": "catalogs"}))),
        ok(f.list(json!({"project": "*"}))),
        ok(f.describe(json!({"template": "catalogs"}))),
    ];
    for v in &answers {
        let s = text(v);
        for word in ["proposed", "propos", "codex", "Codex", "2026-12-07", "\"used\"", "\"on\""] {
            assert!(!s.contains(word), "{word} in {s}");
        }
    }
    assert_eq!(members(&answers[0]["templates"][0]), SUMMARY);
    assert_eq!(members(&answers[3]), ["notes", "openapi", "rules", "template"]);
    assert_eq!(members(&answers[3]["rules"]), RULES);
}
