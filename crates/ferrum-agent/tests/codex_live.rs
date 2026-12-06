//! ONE small live conformance check of the Codex bridge against the installed `codex`
//! (it uses the running user's Codex subscription: three short turns). Ignored by default:
//!
//! `cargo test -p ferrum-agent --test codex_live -- --ignored --nocapture`
//!
//! In a fresh temporary directory with a tiny git repository, in the asking mode: (1)
//! "Reply with the single word OK", (2) "Create a file named a.txt containing hi" answered
//! with deny, (3) the same answered with allow. The native traffic is captured in the
//! test's temporary directory only, with account fields removed as it is written
//! (`native-in.jsonl` / `native-out.jsonl`), checked against the method lists of the
//! schema the bridge was built from (`tests/fixtures/codex-0.145/methods.json`, or the
//! full schema in `$FERRUM_CODEX_SCHEMA_DIR`), and deleted with the directory when the
//! test ends, passed or failed.

mod common;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Harness, MemHost};
use ferrum_agent::bridge::{self, BridgeKind, BridgeOptions};
use ferrum_agent::connection::{AgentConnection, ConnectionConfig, Waker};
use ferrum_agent::policy::{Policy, PolicyConfig, StdFs};
use ferrum_agent::protocol::PermissionKind;
use ferrum_agent::runtime::{AgentRuntime, Choice, Purpose, RuntimeConfig, RuntimeEvent};
use ferrum_agent::transport::{EnvSpec, SpawnSpec, SpawnTarget};
use ferrum_text::oplog::AgentId;
use serde_json::Value;

/// Copies the bytes of one direction, line by line with account fields removed
/// ([`ferrum_agent::bridge::redact_account`]), into a capture file.
struct Tee<T> {
    inner: T,
    file: Arc<Mutex<std::fs::File>>,
    buf: Vec<u8>,
}

impl<T> Tee<T> {
    fn new(inner: T, file: Arc<Mutex<std::fs::File>>) -> Tee<T> {
        Tee { inner, file, buf: Vec::new() }
    }
    fn copy(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
        while let Some(i) = self.buf.iter().position(|&c| c == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let text = match serde_json::from_slice::<Value>(&line) {
                Ok(mut v) => {
                    ferrum_agent::bridge::redact_account(&mut v);
                    v.to_string()
                }
                Err(_) => "(not JSON)".to_string(),
            };
            let _ = writeln!(self.file.lock().unwrap(), "{text}");
        }
    }
}

impl<T: Read> Read for Tee<T> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(b)?;
        self.copy(&b[..n]);
        Ok(n)
    }
}

impl<T: Write> Write for Tee<T> {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(b)?;
        self.copy(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn rss_kib(pid: &str) -> u64 {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)?.parse().ok()))
        .unwrap_or(0)
}

fn threads(pid: &str) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/task")).map(|d| d.count()).unwrap_or(0)
}

fn ctx_switches(pid: &str) -> u64 {
    let mut n = 0;
    for t in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        if let Ok(s) = std::fs::read_to_string(t.path().join("status")) {
            for l in s.lines().filter(|l| l.contains("ctxt_switches")) {
                n += l.split_whitespace().nth(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            }
        }
    }
    n
}

/// The method names of the schema: `$FERRUM_CODEX_SCHEMA_DIR/<file>` (the full generated
/// schema) or the list copied into the fixtures. Empty (the check is skipped, said so) if
/// neither is there.
fn schema_methods(file: &str) -> Vec<String> {
    if let Some(dir) = std::env::var_os("FERRUM_CODEX_SCHEMA_DIR") {
        let Ok(s) = std::fs::read_to_string(Path::new(&dir).join(file)) else {
            eprintln!("no {file} in FERRUM_CODEX_SCHEMA_DIR: method check skipped");
            return vec![];
        };
        let v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
        return v["oneOf"].as_array().map(|a| a.iter().filter_map(|x| x.pointer("/properties/method/enum/0").and_then(Value::as_str).map(str::to_string)).collect()).unwrap_or_default();
    }
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex-0.145/methods.json");
    let Ok(s) = std::fs::read_to_string(&p) else {
        eprintln!("no {}: method check skipped", p.display());
        return vec![];
    };
    let v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
    let key = if file.contains("Request") { "requests" } else { "notifications" };
    v[key].as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

#[test]
#[ignore = "talks to the real codex (uses the running user's subscription)"]
fn live_codex_conformance() {
    let codex = resolve_codex();
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("README.md"), "tiny\n").unwrap();
    for args in [&["init", "-q"][..], &["add", "."], &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "init"]] {
        assert!(std::process::Command::new("git").args(args).current_dir(&root).status().unwrap().success());
    }
    // captures live only in the temporary directory: deleted when the test ends, passed
    // or failed (the TempDir is dropped while unwinding too)
    let capture = tempfile::tempdir().unwrap();
    let out_dir = capture.path().to_path_buf();
    std::fs::create_dir_all(&out_dir).unwrap();
    let fin = Arc::new(Mutex::new(std::fs::File::create(out_dir.join("native-in.jsonl")).unwrap()));
    let fout = Arc::new(Mutex::new(std::fs::File::create(out_dir.join("native-out.jsonl")).unwrap()));

    let me = std::process::id().to_string();
    let rss0 = rss_kib(&me);
    let thr0 = threads(&me);
    let t0 = Instant::now();
    let spec = bridge::native_spawn_spec(
        BridgeKind::Codex,
        SpawnSpec { program: codex, args: vec![], env: EnvSpec { inherit: true, set: vec![], remove: vec![] }, cwd: root.clone(), target: SpawnTarget::Local, reaper: None, chosen_modes: Vec::new() },
    );
    let mut native = ferrum_agent::transport::spawn_local(&spec).unwrap();
    native.reader = Box::new(Tee::new(native.reader, fin));
    native.writer = Box::new(Tee::new(native.writer, fout));
    let cfg = ConnectionConfig::default();
    let transport = bridge::bridge_transport(native, BridgeKind::Codex.create(&BridgeOptions::default()), cfg.max_message_bytes).unwrap();
    let wakes = Arc::new(AtomicU64::new(0));
    let w = wakes.clone();
    let waker: Waker = Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    });
    let conn = AgentConnection::start(transport, cfg, waker).unwrap();
    let pc = PolicyConfig { trusted: true, roots: vec![root.clone()], editor_dirs: vec![dir.path().join("state")], home: dirs_home(), ..Default::default() };
    let mut rc = RuntimeConfig::new(AgentId(7), "Codex");
    rc.preferred_mode = Some("ask".into());
    let rt = AgentRuntime::new(conn, Policy::new(pc), Box::new(StdFs), rc);
    let mut h = Harness { dir, root: root.clone(), rt, host: MemHost::default(), wakes, events: vec![], script: PathBuf::new() };
    h.ready();
    let t_ready = t0.elapsed();
    h.rt.new_session(&root, Purpose::Chat).unwrap();
    let sid = match h.until("session", Duration::from_secs(60), |e| matches!(e, RuntimeEvent::SessionReady { .. } | RuntimeEvent::SessionFailed { .. })) {
        RuntimeEvent::SessionReady { session, .. } => session, // (the session's events name their extras)
        other => panic!("{other:?}"),
    };
    let t_session = t0.elapsed();
    let settle = std::env::var("FERRUM_CODEX_LIVE_SETTLE_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(500);
    let _ = h.rt.poll_blocking(&mut h.host, Duration::from_millis(settle));
    let _ = h.rt.poll(&mut h.host);
    let pid = h.rt.connection().supervisor().unwrap().pid().unwrap().to_string();
    // idle measurement: connected, session open, nothing running
    let (w0, s0, c_me0, c_cx0) = (h.wakes.load(Ordering::SeqCst), h.rt.connection().stats(), ctx_switches(&me), ctx_switches(&pid));
    let idle = h.rt.poll_blocking(&mut h.host, Duration::from_secs(3));
    let (w1, s1, c_me1, c_cx1) = (h.wakes.load(Ordering::SeqCst), h.rt.connection().stats(), ctx_switches(&me), ctx_switches(&pid));
    eprintln!("MEASURE spawn->ready {t_ready:?}, spawn->session {t_session:?}");
    eprintln!(
        "MEASURE editor RSS +{} KiB, editor threads +{}, codex RSS {} KiB, codex threads {}",
        rss_kib(&me).saturating_sub(rss0),
        threads(&me) - thr0,
        rss_kib(&pid),
        threads(&pid)
    );
    eprintln!(
        "MEASURE idle 3 s: waker {} , connection ticks {}, messages {}, editor ctx switches {}, codex ctx switches {}, events {}",
        w1 - w0,
        s1.ticks - s0.ticks,
        s1.messages_in - s0.messages_in,
        c_me1 - c_me0,
        c_cx1 - c_cx0,
        idle.len()
    );

    // FERRUM_CODEX_LIVE_TURNS=0: measurement only, no model turn
    if std::env::var("FERRUM_CODEX_LIVE_TURNS").as_deref() != Ok("0") {
        // (1) a plain answer
        h.rt.prompt(&sid, "Reply with the single word OK").unwrap();
        let e = h.until("turn 1", Duration::from_secs(180), |e| matches!(e, RuntimeEvent::TurnEnded { .. }));
        eprintln!("LIVE turn 1: {e:?} text={:?}", h.agent_text(&sid));
        // (2) an edit, denied; (3) the same, allowed
        for (n, allow) in [(2, false), (3, true)] {
            h.rt.prompt(&sid, "Create a file named a.txt containing hi").unwrap();
            let end = Instant::now() + Duration::from_secs(240);
            loop {
                let e = h.until("permission or end", end.saturating_duration_since(Instant::now()), |e| {
                    matches!(e, RuntimeEvent::PermissionNeeded(_) | RuntimeEvent::TurnEnded { .. })
                });
                match e {
                    RuntimeEvent::PermissionNeeded(p) => {
                        let tc = h.rt.session(&sid).and_then(|s| s.tool_calls.values().last().cloned());
                        eprintln!("LIVE turn {n} permission: {:?} options {:?} tool {:?}", p.title, p.options.iter().map(|o| &o.label).collect::<Vec<_>>(), tc);
                        let want = |c: &Choice| if allow { matches!(c, Choice::Agent { kind: PermissionKind::AllowOnce, .. }) } else { *c == Choice::Deny };
                        let c = p.options.iter().find(|o| want(&o.choice)).map(|o| o.choice.clone()).unwrap_or(Choice::Deny);
                        h.rt.answer(p.id, &c, None, &mut h.host);
                    }
                    RuntimeEvent::TurnEnded { stop, error, .. } => {
                        eprintln!("LIVE turn {n} ended: {stop:?} {error:?}");
                        break;
                    }
                    _ => unreachable!(),
                }
            }
            eprintln!("LIVE after turn {n}: a.txt = {:?}", std::fs::read_to_string(root.join("a.txt")).ok());
        }
    }
    for e in h.events.drain(..) {
        if let RuntimeEvent::Notice(n) = e {
            eprintln!("LIVE notice: {n}");
        }
    }
    drop(h);
    // conformance: every native message against the schema's method lists
    let notes = schema_methods("ServerNotification.json");
    let reqs = schema_methods("ServerRequest.json");
    let raw = std::fs::read_to_string(out_dir.join("native-in.jsonl")).unwrap();
    let mut findings: std::collections::BTreeMap<String, u32> = Default::default();
    let mut note = |s: String| *findings.entry(s).or_default() += 1;
    for l in raw.lines() {
        let v: Value = match serde_json::from_str(l) {
            Ok(v) => v,
            Err(_) => {
                note("not JSON".into());
                continue;
            }
        };
        assert!(v.pointer("/result/account").is_none(), "the capture never holds account fields");
        if v.get("jsonrpc").is_some() {
            note("has a jsonrpc field".into());
        }
        match (v.get("id"), v.get("method").and_then(Value::as_str)) {
            (None, Some(m)) if !notes.is_empty() && !notes.iter().any(|x| x == m) => note(format!("notification not in schema: {m}")),
            (Some(_), Some(m)) if !reqs.is_empty() && !reqs.iter().any(|x| x == m) => note(format!("request not in schema: {m}")),
            _ => {}
        }
        let extra: Vec<&String> = v.as_object().map(|o| o.keys().filter(|k| !["id", "method", "params", "result", "error"].contains(&k.as_str())).collect()).unwrap_or_default();
        if !extra.is_empty() {
            note(format!("top-level fields beyond JSON-RPC: {extra:?}"));
        }
    }
    for (k, n) in &findings {
        eprintln!("CONFORMANCE {k} (x{n})");
    }
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn resolve_codex() -> PathBuf {
    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    ferrum_agent::registry::resolve_program(exe, &[]).expect("codex not found on PATH")
}
