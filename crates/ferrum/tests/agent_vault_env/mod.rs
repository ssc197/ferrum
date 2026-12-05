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
    for t in seed.templates {
        let t = t.clone();
        f.run(Command::SaveTemplate { template: t.clone(), ca_seen: None, seen: None, replaces: None });
        if let Some((_, doc)) = seed.docs.iter().find(|(n, _)| *n == t.name) {
            // SaveTemplate never sets the document: it is attached
            let file = cfg.join(format!("{}-openapi.json", t.name));
            std::fs::write(&file, doc).expect("the document file");
            f.run(Command::AttachOpenApi { template: t.name.clone(), source: ferrum_vault::service::OpenApiSource::File(file) });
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
        f.run(Command::SetFolder { folder: window_key(folder), template: template.to_string(), seen: None, on: true });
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

/// The label of this run's remote host as the window shows it (`WSL: Ubuntu` for the direct
/// test host, `SSH: devbox`, `Container: devbox`).
pub fn remote_label() -> String {
    agent_env::launcher().map(|l| l.label()).unwrap_or_else(|| "WSL: Ubuntu".into())
}

/// The key `folders.json` holds for folder `f` in this run's window: in a remote suite a path
/// of the host carries the host's label (`crate::agent::customize::root_key`: `<label>:<path>`,
/// the form `ferrum_vault::model::folder_key_ok` accepts; the trust prefix `test+Ubuntu` is not
/// one); anything else, and every key of a local run, as given.
pub fn window_key(f: &str) -> String {
    if agent_env::remote() && f.starts_with('/') {
        return format!("{}:{f}", remote_label());
    }
    f.to_string()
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

// ------------------------------------------------------------------ the remote host's side (Linux)

/// `/proc/<pid>/<what>`, empty when not readable.
#[cfg(target_os = "linux")]
fn proc_bytes(pid: u32, what: &str) -> Vec<u8> {
    std::fs::read(format!("/proc/{pid}/{what}")).unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

#[cfg(target_os = "linux")]
fn all_pids() -> Vec<u32> {
    std::fs::read_dir("/proc").map(|d| d.filter_map(|x| x.ok()?.file_name().to_str()?.parse().ok()).collect()).unwrap_or_default()
}

/// The `ferrum-server` processes of this test: named so (their `comm` or the file name of
/// their first argument) and naming this test's root in their command line or environment
/// (its home, its installed copy): found by what they are, not by their parent, so a server
/// that was reparented is found too.
#[cfg(target_os = "linux")]
pub fn server_pids(e: &Env) -> Vec<u32> {
    let root = e.root.to_string_lossy().into_owned();
    all_pids()
        .into_iter()
        .filter(|pid| {
            let comm = String::from_utf8_lossy(&proc_bytes(*pid, "comm")).trim_end().to_string();
            let cmd = proc_bytes(*pid, "cmdline");
            let argv0 = cmd.split(|b| *b == 0).next().map(|a| String::from_utf8_lossy(a).rsplit('/').next().unwrap_or_default().to_string()).unwrap_or_default();
            (comm == "ferrum-server" || argv0 == "ferrum-server") && (contains(&cmd, root.as_bytes()) || contains(&proc_bytes(*pid, "environ"), root.as_bytes()))
        })
        .collect()
}

/// The `ferrum` client processes of this test: the test's binary with this test's config
/// directory in its environment.
#[cfg(target_os = "linux")]
pub fn client_pids(e: &Env) -> Vec<u32> {
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_ferrum")).unwrap_or_default();
    let cfg = format!("FERRUM_CONFIG_DIR={}", e.cfg.display());
    all_pids()
        .into_iter()
        .filter(|pid| std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|x| x == exe) && proc_bytes(*pid, "environ").split(|b| *b == 0).any(|v| v == cfg.as_bytes()))
        .collect()
}

/// The names of the threads of `pid`.
#[cfg(target_os = "linux")]
pub fn thread_names(pid: u32) -> Vec<String> {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .map(|d| d.filter_map(|t| std::fs::read_to_string(t.ok()?.path().join("comm")).ok()).map(|n| n.trim_end().to_string()).collect())
        .unwrap_or_default()
}

/// Does the memory of `pid` hold `needle`? Every readable region of `/proc/<pid>/maps`, read
/// through `/proc/<pid>/mem`. A process that cannot be read (gone, or not permitted) is an
/// `Err`, never "no".
#[cfg(target_os = "linux")]
pub fn memory_contains(pid: u32, needle: &[u8]) -> std::io::Result<bool> {
    Ok(memory_find(pid, &[needle.to_vec()])?.is_some())
}

/// [`memory_contains`] for many needles in one pass: the index of the first needle found.
#[cfg(target_os = "linux")]
pub fn memory_find(pid: u32, needles: &[Vec<u8>]) -> std::io::Result<Option<usize>> {
    use std::io::Error;
    use std::os::unix::fs::FileExt;
    let maps = std::fs::read_to_string(format!("/proc/{pid}/maps"))?;
    let mem = std::fs::File::open(format!("/proc/{pid}/mem"))?;
    let mut by_first: Vec<Vec<usize>> = vec![Vec::new(); 256];
    for (i, n) in needles.iter().enumerate() {
        if let Some(b) = n.first() {
            by_first[*b as usize].push(i);
        }
    }
    let longest = needles.iter().map(Vec::len).max().unwrap_or(1).max(1);
    const CHUNK: usize = 4 << 20;
    let mut buf = vec![0u8; CHUNK + longest];
    let mut read_total = 0u64;
    for line in maps.lines() {
        let mut f = line.split_whitespace();
        let (Some(range), Some(perms)) = (f.next(), f.next()) else { continue };
        if !perms.starts_with('r') {
            continue;
        }
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) else { continue };
        let mut at = start;
        let mut carry = 0usize;
        while at < end {
            let want = ((end - at) as usize).min(CHUNK);
            let n = match mem.read_at(&mut buf[carry..carry + want], at) {
                Ok(n) => n,
                // a mapping the kernel does not let anyone read ([vvar], a device): skip it
                Err(err) if err.raw_os_error() == Some(5) => break,
                // not permitted (or the process is gone): the probe cannot say "no"
                Err(err) => return Err(err),
            };
            if n == 0 {
                break;
            }
            read_total += n as u64;
            let have = carry + n;
            let hay = &buf[..have];
            for i in 0..have {
                for &k in &by_first[hay[i] as usize] {
                    if hay[i..].starts_with(&needles[k]) {
                        return Ok(Some(k));
                    }
                }
            }
            carry = (longest - 1).min(have);
            buf.copy_within(have - carry..have, 0);
            at += n as u64;
        }
    }
    if read_total == 0 {
        return Err(Error::other(format!("nothing of process {pid}'s memory could be read")));
    }
    Ok(None)
}

/// The first file under `dir` (recursively, links not followed) holding one of `needles`:
/// its path and what was found.
pub fn file_holding(dir: &Path, needles: &[Vec<u8>]) -> Option<String> {
    let rd = std::fs::read_dir(dir).ok()?;
    for x in rd.flatten() {
        let Ok(t) = x.file_type() else { continue };
        let p = x.path();
        if t.is_dir() {
            if let Some(f) = file_holding(&p, needles) {
                return Some(f);
            }
        } else if t.is_file()
            && let Ok(bytes) = std::fs::read(&p)
            && let Some(what) = found(&bytes, needles)
        {
            return Some(format!("{}: {what}", p.display()));
        }
    }
    None
}

/// The remote suites' proof that the server never holds a key: a turn in a remote
/// window lists, describes, fetches `/echo`, gets a card for a read of `tst` that the user
/// allows (`agent.test.answer`: past the card's input guard, which a later move of the card
/// re-arms; the guard is the cards suite's subject), then fetches `/slow?ms=8000`. While that
/// request is in flight: no `ferrum-server` of the test holds any form of the keys in its
/// memory, no file under the remote home, the runtime directory or the temp directory (the
/// server's) holds one, and the engine's worker thread runs in the client and in no server.
/// `extra`: more environment of the client (the server inherits it).
#[cfg(target_os = "linux")]
pub fn check_the_server_never_holds_a_key(extra: &[(&str, &str)]) {
    use ferrum_vault::fake_http::{FakeServer, Script};
    use std::time::Instant;
    let call = |name: &str, args: Value, id: u64| json!({"mcp_call": {"name": name, "arguments": args}, "id": id});
    let mut script = Script::default();
    for env in ["stage", "tst"] {
        script.keys.insert(format!("catalog/{env}"), basic(1));
    }
    let srv = FakeServer::start(script).expect("the fake server");
    let turn = json!([
        call("list_connections", json!({}), 41),
        call("describe_connection", json!({"template": "catalogs"}), 42),
        call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/echo"}), 43),
        call("fetch", json!({"connection": "catalogs/catalog/tst", "method": "GET", "path": "/prompts"}), 44),
        call("fetch", json!({"connection": "catalogs/catalog/stage", "method": "GET", "path": "/slow", "query": {"ms": 8000}}), 45),
        {"text": "done"}
    ]);
    let e = env_claude(json!({"turns": [turn], "unique_rids": true}));
    let (pk, sk) = canary(1);
    let k: &[(&str, &str)] = &[("public_key", &pk), ("secret_key", &sk)];
    seed_vault(&e.cfg, &[catalogs(&srv.origin())], &[("catalogs/catalog/stage", k), ("catalogs/catalog/tst", k)], &[(&folder(&e), "catalogs")]);
    let (run_dir, tmp) = (e.root.join("run"), e.root.join("tmp"));
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(&tmp).unwrap();
    let (run_s, tmp_s) = (run_dir.to_string_lossy().into_owned(), tmp.to_string_lossy().into_owned());
    let mut vars: Vec<(&str, &str)> = vec![OVERRIDE, ("XDG_RUNTIME_DIR", &run_s), ("TMPDIR", &tmp_s)];
    vars.extend_from_slice(extra);
    let s = format!(
        "{}{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\ncmd agent.test.answer {{\"id\": 1, \"option\": 1}}\n{}{}",
        unlock_lines(),
        agent_env::turn_done(0),
        agent_env::dump(&e, "a.json")
    );
    let slow = |srv: &FakeServer| srv.requests().iter().any(|r| r.target.contains("/slow"));
    let (code, out) = std::thread::scope(|sc| {
        let run = sc.spawn(|| run_vault_env(&e, &s, &vars));
        let end = Instant::now() + Duration::from_secs(180);
        while !slow(&srv) {
            assert!(!run.is_finished(), "the run ended before the slow request was made");
            assert!(Instant::now() < end, "the slow request never came");
            std::thread::sleep(Duration::from_millis(20));
        }
        let auth = srv.requests().iter().find(|r| r.target.contains("/echo")).and_then(|r| r.header("Authorization").map(str::to_string)).expect("the /echo request carried the key");
        let n = needles(1, Some(&auth));
        let servers = server_pids(&e);
        assert!(!servers.is_empty(), "no ferrum-server of this test was found");
        let root = e.root.to_string_lossy().into_owned();
        for pid in &servers {
            // the probe reads this server: its environment (on its stack) names the test's root
            assert_eq!(memory_contains(*pid, root.as_bytes()).map_err(|x| x.kind()), Ok(true), "the probe does not see server {pid}'s memory");
            let tmpdir = format!("TMPDIR={tmp_s}");
            assert!(proc_bytes(*pid, "environ").split(|b| *b == 0).any(|v| v == tmpdir.as_bytes()), "server {pid}'s temp files are not in the scanned directory");
            let hit = memory_find(*pid, &n).unwrap_or_else(|x| panic!("server {pid}'s memory could not be read: {x}"));
            assert_eq!(hit.map(|i| format!("a form {} bytes long", n[i].len())), None, "server {pid} holds a key in its memory");
            assert!(!thread_names(*pid).iter().any(|t| t == "vault-worker"), "the engine runs in server {pid}");
        }
        for dir in [e.root.join("home"), run_dir.clone(), tmp.clone()] {
            assert_eq!(file_holding(&dir, &n), None, "a file under {} holds a key", dir.display());
        }
        let clients = client_pids(&e);
        assert_eq!(clients.len(), 1, "the ferrum client of this test: {clients:?}");
        assert!(thread_names(clients[0]).iter().any(|t| t == "vault-worker"), "the engine's worker runs in the client: {:?}", thread_names(clients[0]));
        run.join().expect("the run")
    });
    assert_eq!(code, 0, "{out}");
    for id in 41..=45 {
        let (v, err) = tool_answer(&e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id}: {:?}", claude_log(&e).iter().rev().take(8).collect::<Vec<_>>()));
        assert!(!err, "call {id} failed: {}", v["error"]);
    }
    let a = agent_env::state(&e, "a.json");
    assert_eq!(a["agent"]["cards"][0]["answer"], "Allowed once and sent", "{}", a["agent"]["cards"]);
    assert_eq!(srv.requests().iter().filter(|r| r.target.contains("/p/catalog/tst/prompts")).count(), 1);
    // after the run: still nothing on the host's disk
    let auth = srv.requests().iter().find(|r| r.target.contains("/echo")).and_then(|r| r.header("Authorization").map(str::to_string));
    let n = needles(1, auth.as_deref());
    for dir in [e.root.join("home"), run_dir, tmp] {
        assert_eq!(file_holding(&dir, &n), None, "a file under {} holds a key", dir.display());
    }
}
