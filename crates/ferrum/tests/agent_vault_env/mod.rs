//! Shared by the Vault hub tests: a vault seeded through
//! a vault service on the test's config directory (so its settings are sealed as the app's
//! own saves seal them), the fake `claude` on PATH, the scripted runner with the test switch,
//! the canary keys and every form of them to look for. Portable; symlinks only on Unix (as
//! `agent_env` does). Needs `agent_env` beside it (`#[path]` in the test file).
#![allow(dead_code)]

use super::agent_env::{self, Env};
use ferrum_vault::engine::SystemClock;
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Instance, Reference, Template};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::{Command, Event, Outcome, Service, ServiceConfig};
use ferrum_vault::vault_file::KdfParams;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The test switch that attaches the hub in a debug build in scripted test mode.
pub const OVERRIDE: (&str, &str) = ("FERRUM_TEST_VAULT_HUB", "1");

/// The passphrase of the seeded vault.
pub const PASS: &str = "correct horse battery staple";

/// The leak oracle in every key.
pub const WORD: &str = "zq7canary";

pub const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");

/// Opens the chat and waits until Claude Code (the fake) is detected.
pub const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

/// What a seeded vault holds beyond templates, keys and switches.
#[derive(Default)]
pub struct Seed<'a> {
    pub templates: &'a [Template],
    /// (reference, [(field, value)]).
    pub keys: &'a [(&'a str, &'a [(&'a str, &'a str)])],
    /// (folder key, template) turned on.
    pub on: &'a [(&'a str, &'a str)],
    /// (reference, label).
    pub labels: &'a [(&'a str, &'a str)],
    /// (template, OpenAPI JSON document): stored and sealed with the template.
    pub docs: &'a [(&'a str, &'a [u8])],
}

/// Seeds through a vault service started on `cfg` (so the settings are sealed): templates,
/// keys, folder switches. A passphrase vault ([`PASS`]).
pub fn seed_vault(cfg: &Path, templates: &[Template], keys: &[(&str, &[(&str, &str)])], on: &[(&str, &str)]) {
    seed_vault_with(cfg, &Seed { templates, keys, on, ..Default::default() });
}

struct Svc {
    s: Service,
    rx: std::sync::mpsc::Receiver<Event>,
}

impl Svc {
    fn run(&mut self, c: Command) -> Outcome {
        let id = self.s.send(c);
        loop {
            match self.rx.recv_timeout(Duration::from_secs(60)).expect("no event within 60 s") {
                Event::Finished { id: got, result } if got == id => return result.unwrap_or_else(|f| panic!("a seeding command failed: {}", f.message)),
                _ => {}
            }
        }
    }
}

/// [`seed_vault`] with labels and OpenAPI documents.
pub fn seed_vault_with(cfg: &Path, seed: &Seed) {
    let config = ServiceConfig {
        config_dir: cfg.to_path_buf(),
        keystore: Arc::new(MemoryKeyStore::unavailable("no keyring in the tests")),
        clock: Arc::new(SystemClock::new()),
        kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
        os_roots: false,
        version: "test".into(),
    };
    let (s, rx) = Service::start(config, Arc::new(|| {}));
    let mut f = Svc { s, rx };
    f.run(Command::Load);
    f.run(Command::SetPassphrase { new: SecretValue::from_str_copy(PASS) });
    let root = cfg.join(ferrum_vault::store::DIR_NAME);
    for t in seed.templates {
        let mut t = t.clone();
        f.run(Command::SaveTemplate { template: t.clone(), ca_seen: None, seen: None, replaces: None });
        if let Some((_, doc)) = seed.docs.iter().find(|(n, _)| *n == t.name) {
            let reduced = ferrum_vault::openapi::reduce(doc).expect("an OpenAPI document");
            let sha = ferrum_vault::openapi::save(&root, &t.name, &reduced).expect("the stored document");
            t.openapi = serde_json::from_value(json!({"source": "file", "sha256": sha})).expect("the document's member");
            let name = t.name.clone();
            f.run(Command::SaveTemplate { template: t, ca_seen: None, seen: None, replaces: Some(name) });
        }
    }
    for (reference, fields) in seed.keys {
        let r = Reference::parse(reference).expect("a reference");
        let mut i = Instance::new(&r);
        i.label = seed.labels.iter().find(|(x, _)| x == reference).map(|(_, l)| l.to_string());
        let secrets = fields.iter().map(|(k, v)| (k.to_string(), SecretValue::from_str_copy(v))).collect();
        f.run(Command::SaveInstance { instance: i, secrets, keep_previous: false, seen: None, test_first: false });
    }
    for (folder, template) in seed.on {
        f.run(Command::SetFolder { folder: folder.to_string(), template: template.to_string(), seen: None, on: true });
    }
    // the service's Drop ends its thread after the commands above (all answered)
    drop(f);
}

/// The `catalogs` template at `origin`: Basic `public_key` / `secret_key`, projects, `stage`
/// (reads allowed by rule), `tst`, `prod` (protected), notes.
pub fn catalogs(origin: &str) -> Template {
    serde_json::from_value(json!({
        "name": "catalogs",
        "description": "Catalog services",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "notes": "Call stage first. Never delete.",
        "limits": {"per_second": 100, "concurrent": 8, "timeout_secs": 30}
    }))
    .expect("the catalogs template")
}

/// The window's folder key of `e.ws` (a local folder: its canonical path).
pub fn folder(e: &Env) -> String {
    e.ws.to_string_lossy().into_owned()
}

/// `HOME` / `USERPROFILE` of the app under test: an empty directory of the test.
fn home(e: &Env) -> String {
    let h = e.root.join("home");
    std::fs::create_dir_all(&h).unwrap();
    h.to_string_lossy().into_owned()
}

/// The app on `e.ws` with `HOME` and `USERPROFILE` in the test's directory and the test
/// switch [`OVERRIDE`] on (local or, in the remote suites, through the server).
pub fn run_vault(e: &Env, script: &str) -> (i32, String) {
    run_vault_env(e, script, &[OVERRIDE])
}

/// [`run_vault`] with these variables instead of [`OVERRIDE`] (none: the switch is off).
pub fn run_vault_env(e: &Env, script: &str, vars: &[(&str, &str)]) -> (i32, String) {
    let h = home(e);
    let ws = agent_env::p(&e.ws);
    let mut env: Vec<(&str, &str)> = vec![("HOME", h.as_str()), ("USERPROFILE", h.as_str())];
    env.extend_from_slice(vars);
    if agent_env::remote() {
        return agent_env::run_remote(e, script, &[&ws], &env);
    }
    agent_env::run_local_env(e, script, &[&ws], &env)
}

/// A trusted workspace whose default agent is Claude Code (the fake on PATH plays `script`).
pub fn env_claude(script: Value) -> Env {
    let e = agent_env::env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    claude_with(&e, script);
    e
}

/// The fake claude on PATH (as `agent_claude.rs`'s `claude_on_path`), playing `turns` (the
/// whole script: `{"turns": [...]}`).
pub fn claude_with(e: &Env, turns: Value) {
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(FAKE_CLAUDE, bin.join("claude")).unwrap();
    #[cfg(not(unix))]
    std::fs::copy(FAKE_CLAUDE, bin.join("claude.exe")).unwrap();
    std::fs::write(bin.join("claude.json"), turns.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
}

/// Every JSON line the fake claude logged.
pub fn claude_log(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// The `initialize` control requests the fake received.
pub fn initializes(e: &Env) -> Vec<Value> {
    claude_log(e).into_iter().filter_map(|v| v.get("in").cloned()).filter(|v| v.pointer("/request/subtype").and_then(Value::as_str) == Some("initialize")).collect()
}

/// The control response to the `mcp_message` whose JSON-RPC id is `id` (`None`: none came).
pub fn mcp_response(e: &Env, id: &Value) -> Option<Value> {
    let log = claude_log(e);
    let rid = log.iter().filter_map(|v| v.get("mcp_sent")).find(|s| s.get("id").and_then(Value::as_str) == Some(id.to_string().as_str())).and_then(|s| s.get("rid")).cloned()?;
    log.into_iter().filter_map(|v| v.get("in").cloned()).find(|v| v.get("type").and_then(Value::as_str) == Some("control_response") && v.pointer("/response/request_id") == Some(&rid))
}

/// The tool result's JSON (the text item of the `mcp_response` to call `id`) and whether it
/// is an error.
pub fn tool_answer(e: &Env, id: &Value) -> Option<(Value, bool)> {
    let r = mcp_response(e, id)?;
    let m = r.pointer("/response/response/mcp_response")?;
    let text = m.pointer("/result/content/0/text")?.as_str()?;
    Some((serde_json::from_str(text).ok()?, m.pointer("/result/isError") == Some(&json!(true))))
}

/// The script lines that open the seeded vault: the passphrase prompt.
pub fn unlock_lines() -> String {
    format!("cmd vault.refresh\nwait-for 15000 /vault/loaded == true\ncmd vault.unlock\nwait-for 5000 /quickInput/mode == \"secret\"\ntext {PASS}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\n")
}

/// Key pair `n`: the leak oracle in each, and characters that percent-encoding and JSON
/// escaping change.
pub fn canary(n: usize) -> (String, String) {
    (format!("pk-{WORD}-{n}-01/23+45%67"), format!("sk-{WORD}-{n}-01/23+45\"67\\89%ab"))
}

/// `Authorization: Basic …` of key pair `n`.
pub fn basic(n: usize) -> String {
    let (pk, sk) = canary(n);
    format!("Basic {}", base64(format!("{pk}:{sk}").as_bytes(), STANDARD))
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64(bytes: &[u8], a: &[u8; 64]) -> String {
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(a[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
        for _ in c.len()..3 {
            out.push('=');
        }
    }
    out
}

/// The base64 text `s` leaves inside any longer text, at each of the three alignments (only
/// the characters `s` alone decides), in both alphabets.
fn base64_forms(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    for a in [STANDARD, URL_SAFE] {
        for k in 0..3 {
            let mut b = vec![b' '; k];
            b.extend_from_slice(s.as_bytes());
            let all = base64(&b, a);
            let (skip, end) = ([0, 2, 3][k], (b.len() * 8) / 6);
            out.push(all[skip..end].to_string());
        }
    }
    out
}

/// Every form of key pair `n` to look for: the word, each key in plain, base64 at three
/// alignments, hex (both cases), percent-encoded (both cases, and the URL component form),
/// JSON-escaped, and the exact `Authorization` value the fake server recorded (when given).
pub fn needles(n: usize, authorization: Option<&str>) -> Vec<Vec<u8>> {
    let (pk, sk) = canary(n);
    let mut out: Vec<String> = vec![WORD.to_string()];
    for k in [&pk, &sk] {
        out.push(k.clone());
        out.extend(base64_forms(k));
        let hex: String = k.bytes().map(|b| format!("{b:02x}")).collect();
        out.push(hex.to_uppercase());
        out.push(hex);
        out.push(k.bytes().map(|b| format!("%{b:02X}")).collect());
        out.push(k.bytes().map(|b| format!("%{b:02x}")).collect());
        out.push(k.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect());
        out.push(serde_json::to_string(k).unwrap().trim_matches('"').to_string());
    }
    out.extend(base64_forms(WORD));
    if let Some(a) = authorization {
        out.push(a.to_string());
    }
    out.sort();
    out.dedup();
    out.into_iter().map(String::into_bytes).collect()
}

/// The first needle found in `bytes`, as text (never the bytes around it).
pub fn found(bytes: &[u8], needles: &[Vec<u8>]) -> Option<String> {
    needles.iter().find(|n| !n.is_empty() && bytes.windows(n.len()).any(|w| w == n.as_slice())).map(|n| format!("a form {} bytes long", n.len()))
}
