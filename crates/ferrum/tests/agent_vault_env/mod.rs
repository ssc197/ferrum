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
        wall: std::sync::Arc::new(std::time::SystemTime::now), // (the new ServiceConfig member wall)
        kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
        protection_switch: false, // (the new ServiceConfig member; no switch here)
        os_roots: false,
        version: "test".into(),
        user_key: None,
    };
    let (s, rx) = Service::start(config, Arc::new(|| {}));
    let mut f = Svc { s, rx };
    f.run(Command::Load);
    f.run(Command::SetPassphrase { new: SecretValue::from_str_copy(PASS) });
    for t in seed.templates {
        let t = t.clone();
        f.run(Command::SaveTemplate { based_on: None, template: t.clone(), ca_seen: None, seen: None, replaces: None }); // The new based_on member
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
        f.run(Command::SaveInstance { based_on: None, instance: i, secrets, keep_previous: false, seen: None, test_first: false }); // The new based_on member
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

/// The app on `e.ws` with `HOME` and `USERPROFILE` in the test's directory (local or, in the
/// remote suites, through the server). The hub attaches because the attachment is verified.
pub fn run_vault(e: &Env, script: &str) -> (i32, String) {
    run_vault_env(e, script, &[])
}

/// [`run_vault`] with these variables too (no variable turns the hub on or off).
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

/// [`run_vault`] of a window started in Agent Mode on `e.ws` (`--agent <ws>`; local only).
pub fn run_vault_agent_mode(e: &Env, script: &str) -> (i32, String) {
    let h = home(e);
    let ws = agent_env::p(&e.ws);
    let env: Vec<(&str, &str)> = vec![("HOME", h.as_str()), ("USERPROFILE", h.as_str())];
    agent_env::run_local_env(e, script, &["--agent", &ws], &env)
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

/// One encoding step of `s` as it may sit inside a longer text: base64 and base64url at the
/// three alignments ([`base64_forms`]), the whole of `s` encoded in both alphabets with and
/// without padding, hex in both cases, and percent-encoded (both cases, and the URL component
/// form).
fn encoded_forms(s: &str) -> Vec<String> {
    let mut out = base64_forms(s);
    for a in [STANDARD, URL_SAFE] {
        let whole = base64(s.as_bytes(), a);
        out.push(whole.trim_end_matches('=').to_string());
        out.push(whole);
    }
    let hex: String = s.bytes().map(|b| format!("{b:02x}")).collect();
    out.push(hex.to_uppercase());
    out.push(hex);
    out.push(s.bytes().map(|b| format!("%{b:02X}")).collect());
    out.push(s.bytes().map(|b| format!("%{b:02x}")).collect());
    out.push(s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect());
    out
}

/// Every form of key pair `n` to look for: the word, each key in plain, base64 at three
/// alignments, hex (both cases), percent-encoded (both cases, and the URL component form),
/// JSON-escaped, and (when given) the exact `Authorization` value the fake server recorded
/// and its credential without the scheme word, each in plain and one encoding step away
/// ([`encoded_forms`]).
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
        // Mixed-case hex and percent forms, the percent forms of encoders that
        // leave reserved bytes as they are, and every character as a `\uXXXX` escape (an
        // NDJSON line's decoded pass)
        let mixed = |s: String| -> String { s.chars().enumerate().map(|(i, c)| if i % 2 == 0 { c.to_ascii_uppercase() } else { c.to_ascii_lowercase() }).collect() };
        out.push(mixed(k.bytes().map(|b| format!("{b:02x}")).collect()));
        out.push(mixed(k.bytes().map(|b| format!("%{b:02x}")).collect()));
        for keep in [&b"/"[..], b"!'()*", b"!$&'()*+,;=:@", b"!'()*;,/?:@&=+$#"] {
            out.push(k.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) || keep.contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect());
        }
        out.push(k.chars().map(|c| format!("\\u{:04x}", c as u32)).collect());
    }
    out.extend(base64_forms(WORD));
    if let Some(a) = authorization {
        // the whole header value as sent, and its credential without the scheme word: each
        // one encoding step away (base64 / base64url at three alignments, whole with and
        // without padding, hex in both cases, percent-encoded)
        let token = a.split_once(' ').map(|(_, t)| t.trim_start()).filter(|t| !t.is_empty());
        for v in std::iter::once(a).chain(token) {
            out.push(v.to_string());
            out.extend(encoded_forms(v));
        }
    }
    out.sort();
    out.dedup();
    out.into_iter().map(String::into_bytes).collect()
}

/// The first needle found in `bytes`, as text (never the bytes around it).
pub fn found(bytes: &[u8], needles: &[Vec<u8>]) -> Option<String> {
    find_any(bytes, needles, &by_first_byte(needles)).map(|i| format!("a form {} bytes long", needles[i].len()))
}

/// The needles' indices by their first byte.
fn by_first_byte(needles: &[Vec<u8>]) -> Vec<Vec<usize>> {
    let mut by: Vec<Vec<usize>> = vec![Vec::new(); 256];
    for (i, n) in needles.iter().enumerate() {
        if let Some(b) = n.first() {
            by[*b as usize].push(i);
        }
    }
    by
}

/// The index of a needle that occurs in `hay` (one pass: at each byte only the needles that
/// start with it are compared).
fn find_any(hay: &[u8], needles: &[Vec<u8>], by_first: &[Vec<usize>]) -> Option<usize> {
    for i in 0..hay.len() {
        for &k in &by_first[hay[i] as usize] {
            if hay[i..].starts_with(&needles[k]) {
                return Some(k);
            }
        }
    }
    None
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
/// Regions are read in order; a needle across two adjacent mappings (one's end is the next
/// one's start) is found. A page the kernel will not read (`EIO`: `[vvar]`, a device mapping,
/// a page that went away) is skipped and counted; more than [`SKIP_BUDGET`] of the readable
/// bytes outside `[vvar]` / `[vvar_vclock]` / `[vsyscall]` skipped is an `Err` (the probe
/// would not have seen the memory).
#[cfg(target_os = "linux")]
pub fn memory_find(pid: u32, needles: &[Vec<u8>]) -> std::io::Result<Option<usize>> {
    use std::io::Error;
    use std::os::unix::fs::FileExt;
    const PAGE: u64 = 4096;
    const CHUNK: usize = 4 << 20;
    let maps = std::fs::read_to_string(format!("/proc/{pid}/maps"))?;
    let mem = std::fs::File::open(format!("/proc/{pid}/mem"))?;
    let by_first = by_first_byte(needles);
    let longest = needles.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let mut buf = vec![0u8; CHUNK + longest];
    let (mut read_total, mut readable, mut skipped) = (0u64, 0u64, 0u64);
    // the tail of the last read carried into the next one, and where that read ended
    let (mut carry, mut carried_to) = (0usize, u64::MAX);
    for line in maps.lines() {
        let mut f = line.split_whitespace();
        let (Some(range), Some(perms)) = (f.next(), f.next()) else { continue };
        if !perms.starts_with('r') {
            continue;
        }
        let Some((a, b)) = range.split_once('-') else { continue };
        let (Ok(start), Ok(end)) = (u64::from_str_radix(a, 16), u64::from_str_radix(b, 16)) else { continue };
        let special = ["[vvar]", "[vvar_vclock]", "[vsyscall]"].iter().any(|n| line.ends_with(n));
        if !special {
            readable += end - start;
        }
        let mut at = start;
        while at < end {
            if carried_to != at {
                carry = 0;
            }
            let want = ((end - at) as usize).min(CHUNK);
            let n = match mem.read_at(&mut buf[carry..carry + want], at) {
                Ok(0) => {
                    // the mapping ends early (the process changed it): the rest is not seen
                    if !special {
                        skipped += end - at;
                    }
                    break;
                }
                Ok(n) => n,
                // a page the kernel does not let anyone read: skip it, count it
                Err(err) if err.raw_os_error() == Some(5) => {
                    let next = ((at / PAGE) + 1) * PAGE;
                    if !special {
                        skipped += next.min(end) - at;
                    }
                    at = next;
                    continue;
                }
                // not permitted (or the process is gone): the probe cannot say "no"
                Err(err) => return Err(err),
            };
            read_total += n as u64;
            let have = carry + n;
            if let Some(k) = find_any(&buf[..have], needles, &by_first) {
                return Ok(Some(k));
            }
            carry = (longest - 1).min(have);
            buf.copy_within(have - carry..have, 0);
            at += n as u64;
            carried_to = at;
        }
    }
    if read_total == 0 {
        return Err(Error::other(format!("nothing of process {pid}'s memory could be read")));
    }
    if skipped * SKIP_BUDGET.1 > readable * SKIP_BUDGET.0 {
        return Err(Error::other(format!("process {pid}: {skipped} of {readable} readable bytes could not be read ({read_total} read)")));
    }
    Ok(None)
}

/// The share of a process's readable bytes (outside `[vvar]`, `[vvar_vclock]`, `[vsyscall]`)
/// [`memory_find`] may skip on `EIO` and still answer: 1 in 100.
#[cfg(target_os = "linux")]
pub const SKIP_BUDGET: (u64, u64) = (1, 100);

/// The first file under `dir` (recursively, links not followed) holding one of `needles`:
/// its path and what was found. A directory or file that cannot be read is an `Err` (its
/// path), never "nothing found".
pub fn file_holding(dir: &Path, needles: &[Vec<u8>]) -> Result<Option<String>, String> {
    let rd = std::fs::read_dir(dir).map_err(|x| format!("{}: {}", dir.display(), x.kind()))?;
    for x in rd {
        let x = x.map_err(|x| format!("{}: {}", dir.display(), x.kind()))?;
        let t = x.file_type().map_err(|err| format!("{}: {}", x.path().display(), err.kind()))?;
        let p = x.path();
        if t.is_dir() {
            if let Some(f) = file_holding(&p, needles)? {
                return Ok(Some(f));
            }
        } else if t.is_file() {
            let bytes = std::fs::read(&p).map_err(|err| format!("{}: {}", p.display(), err.kind()))?;
            if let Some(what) = found(&bytes, needles) {
                return Ok(Some(format!("{}: {what}", p.display())));
            }
        }
    }
    Ok(None)
}

/// Every `*.log` file under `dir` (recursively, links not followed).
fn logs_under(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for x in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = x.path();
        match x.file_type() {
            Ok(t) if t.is_dir() => logs_under(&p, out),
            Ok(t) if t.is_file() && p.extension().is_some_and(|e| e == "log") => out.push(p),
            _ => {}
        }
    }
}

/// The regular files process `pid` has open (deleted ones and memory files included), each
/// read through its `/proc/<pid>/fd/<n>` link: the first holding a needle (its fd and target
/// path, what was found). A file that cannot be read is an `Err`.
#[cfg(target_os = "linux")]
pub fn open_file_holding(pid: u32, needles: &[Vec<u8>]) -> Result<Option<String>, String> {
    let dir = format!("/proc/{pid}/fd");
    let rd = std::fs::read_dir(&dir).map_err(|x| format!("{dir}: {}", x.kind()))?;
    for x in rd.flatten() {
        let link = x.path();
        // the fd may close between the listing and here: then there is nothing to read
        let Ok(meta) = std::fs::metadata(&link) else { continue };
        if !meta.is_file() {
            continue;
        }
        let target = std::fs::read_link(&link).map(|t| t.display().to_string()).unwrap_or_default();
        let bytes = match std::fs::read(&link) {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(format!("{} ({target}): {}", link.display(), err.kind())),
        };
        if let Some(what) = found(&bytes, needles) {
            return Ok(Some(format!("{} ({target}): {what}", link.display())));
        }
    }
    Ok(None)
}

/// Is `pid` the server's agent reaper (a fresh image of the same binary)?
#[cfg(target_os = "linux")]
fn is_reaper(pid: u32) -> bool {
    contains(&proc_bytes(pid, "cmdline"), b"--ferrum-agent-reaper")
}

/// Text that reaches the server only over the link, inside a relayed message (in its heap,
/// never in its binary): the describe result's notes and the in-flight call's arguments.
#[cfg(target_os = "linux")]
const HEAP_MARKERS: [&[u8]; 2] = [b"Never delete.", b"\"ms\":8000"];

/// The remote suites' proof that the server never holds a key: a turn in a remote
/// window lists, describes, fetches `/echo`, gets a card for a read of `tst` that the user
/// allows (`agent.test.answer`: past the card's input guard, which a later move of the card
/// re-arms; the guard is the cards suite's subject), then fetches `/slow?ms=8000`. While that
/// request is in flight: no `ferrum-server` of the test holds any form of the keys in its
/// memory (the probe shown to read each one's stack, and the main server's heap), no file it
/// has open and no file under the remote home, the runtime, data and temp directories (the
/// server's) or any log of the test holds one, and the engine's worker thread runs in the
/// client and in no server. `extra`: more environment of the client (the server inherits it).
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
    let mut vars: Vec<(&str, &str)> = vec![("XDG_RUNTIME_DIR", &run_s), ("TMPDIR", &tmp_s)];
    vars.extend_from_slice(extra);
    let s = format!(
        "{}{OPEN_CLAUDE}cmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait-for 20000 /vault/hub/waiting == 1\nwait-for 20000 /agent/cards >= 1\ncmd agent.test.answer {{\"id\": 1, \"option\": 1}}\n{}{}",
        unlock_lines(),
        agent_env::turn_done(0),
        agent_env::dump(&e, "a.json")
    );
    // the host's directories (the server's home, runtime, data and temp directories) and
    // every log of the test (the agent's input, the launchers', the app's)
    let disk = |n: &[Vec<u8>]| {
        for dir in [e.root.join("home"), run_dir.clone(), tmp.clone(), e.root.join("xdg")] {
            if dir.exists() {
                assert_eq!(file_holding(&dir, n), Ok(None), "a file under {} holds a key", dir.display());
            }
        }
        let mut logs = Vec::new();
        logs_under(&e.root, &mut logs);
        assert!(logs.iter().any(|l| l.ends_with("bin/claude.log")), "the agent's log was not found: {logs:?}");
        for l in logs {
            let bytes = std::fs::read(&l).unwrap_or_else(|x| panic!("{}: {}", l.display(), x.kind()));
            assert_eq!(found(&bytes, n), None, "{} holds a key", l.display());
        }
    };
    let slow = |srv: &FakeServer| srv.requests().iter().any(|r| r.target.contains("/slow"));
    let (code, out, n) = std::thread::scope(|sc| { // the scope's needles go to the exit-code message
        let run = sc.spawn(|| run_vault_env(&e, &s, &vars));
        let end = Instant::now() + Duration::from_secs(180);
        while !slow(&srv) {
            assert!(!run.is_finished(), "the run ended before the slow request was made");
            assert!(Instant::now() < end, "the slow request never came");
            std::thread::sleep(Duration::from_millis(20));
        }
        // when the fake server recorded `/slow`: the checks below finish inside its 8 s
        let seen_at = Instant::now();
        let auth = srv.requests().iter().find(|r| r.target.contains("/echo")).and_then(|r| r.header("Authorization").map(str::to_string)).expect("the /echo request carried the key");
        let n = needles(1, Some(&auth));
        let servers = server_pids(&e);
        assert!(!servers.is_empty(), "no ferrum-server of this test was found");
        assert!(servers.iter().any(|p| !is_reaper(*p)), "no main server among {servers:?}");
        let root = e.root.to_string_lossy().into_owned();
        for pid in &servers {
            // the probe reads this server: its environment (on its stack) names the test's root
            assert_eq!(memory_contains(*pid, root.as_bytes()).map_err(|x| x.kind()), Ok(true), "the probe does not see server {pid}'s stack");
            // ... and the main server's heap: text that came over the link
            if !is_reaper(*pid) {
                let heap = memory_find(*pid, &HEAP_MARKERS.map(<[u8]>::to_vec)).unwrap_or_else(|x| panic!("server {pid}'s memory could not be read: {x}"));
                assert!(heap.is_some(), "the probe does not see server {pid}'s heap (no relayed text found)");
            }
            let tmpdir = format!("TMPDIR={tmp_s}");
            assert!(proc_bytes(*pid, "environ").split(|b| *b == 0).any(|v| v == tmpdir.as_bytes()), "server {pid}'s temp files are not in the scanned directory");
            let hit = memory_find(*pid, &n).unwrap_or_else(|x| panic!("server {pid}'s memory could not be read: {x}"));
            assert_eq!(hit.map(|i| format!("a form {} bytes long", n[i].len())), None, "server {pid} holds a key in its memory");
            assert_eq!(open_file_holding(*pid, &n), Ok(None), "a file server {pid} has open holds a key");
            assert!(!thread_names(*pid).iter().any(|t| t == "vault-worker"), "the engine runs in server {pid}");
        }
        let clients = client_pids(&e);
        assert_eq!(clients.len(), 1, "the ferrum client of this test: {clients:?}");
        assert!(thread_names(clients[0]).iter().any(|t| t == "vault-worker"), "the engine's worker runs in the client: {:?}", thread_names(clients[0]));
        assert!(slow(&srv) && !run.is_finished(), "the scan ran past the in-flight request");
        let took = seen_at.elapsed();
        assert!(took < Duration::from_millis(7500), "the memory, fd and client checks took {took:?}, past the in-flight request's 8 s");
        disk(&n);
        let (code, out) = run.join().expect("the run");
        (code, out, n)
    });
    assert_eq!(code, 0, "{}", found(out.as_bytes(), &n).map_or(out.clone(), |_| "(the output holds a key)".into())); // the scope's full needle set
    for id in 41..=45 {
        let (v, err) = tool_answer(&e, &json!(id)).unwrap_or_else(|| panic!("no tool answer to {id} ({} lines in the agent's log)", claude_log(&e).len()));
        assert!(!err, "call {id} failed: {}", v["error"]["code"]);
    }
    let a = agent_env::state(&e, "a.json");
    assert_eq!(a["agent"]["cards"][0]["answer"], "Allowed once and sent", "{}", a["agent"]["cards"][0]["answer"]);
    assert_eq!(srv.requests().iter().filter(|r| r.target.contains("/p/catalog/tst/prompts")).count(), 1);
    // after the run: still nothing on the host's disk or in a log
    let auth = srv.requests().iter().find(|r| r.target.contains("/echo")).and_then(|r| r.header("Authorization").map(str::to_string));
    disk(&needles(1, auth.as_deref()));
}
