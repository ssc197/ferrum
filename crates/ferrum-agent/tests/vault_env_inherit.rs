//! An inherited `FERRUM_VAULT_URL` never reaches an agent process
//! A binary of its own: its one test puts the variable into
//! this process's environment first, as a Ferrum started from an agent's shell would have it.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ferrum_agent::bridge::claude::ClaudeConfig;
use ferrum_agent::bridge::claude::launch::CliFeatures;
use ferrum_agent::bridge::claude::seam;
use ferrum_agent::transport::{EnvSpec, SpawnSpec, SpawnTarget, spawn_local};
use serde_json::{Value, json};

/// An address of the exact shape: only the rule "never inherited" keeps it out.
const STALE_TOKEN: &str = "zq7staleZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ";

fn fake_claude() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_claude"))
}

/// The fake's environment as it logged it: (names, needles).
fn logged_env(log: &Path) -> (Vec<String>, Vec<bool>) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        if let Some(v) = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v.get("env_names").is_some()) {
            let names = v["env_names"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect();
            let needles = v["env_needles"].as_array().unwrap().iter().map(|b| b.as_bool().unwrap()).collect();
            return (names, needles);
        }
        assert!(Instant::now() < end, "the fake did not start");
        std::thread::yield_now();
    }
}

fn template(dir: &Path, log: &Path) -> SpawnSpec {
    let script = dir.join("script.json");
    std::fs::write(&script, "{}").unwrap();
    SpawnSpec {
        program: fake_claude(),
        args: vec![],
        env: EnvSpec {
            inherit: true,
            set: vec![("FAKE_CLAUDE_SCRIPT".into(), script.into_os_string()), ("FAKE_CLAUDE_LOG".into(), log.as_os_str().to_owned()), ("FAKE_CLAUDE_ENV_NEEDLES".into(), "zq7stale;zq7own".into())],
            remove: vec![],
        },
        cwd: dir.to_path_buf(),
        target: SpawnTarget::Local,
        reaper: None,
        chosen_modes: Vec::new(),
    }
}

/// One Claude Code chat through the seam, `session/new` with `meta`: what its `claude` got.
fn claude_chat(meta: Option<Value>) -> (Vec<String>, Vec<bool>) {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let log = root.join("fake.log");
    let help = "--permission-mode <m> (choices: \"acceptEdits\", \"manual\", \"plan\")\n--setting-sources\n--strict-mcp-config\n--mcp-config\n--include-partial-messages\n--settings\n--append-system-prompt\n";
    let cfg = ClaudeConfig::new(fake_claude(), CliFeatures::from_help(help, None), seam::seed());
    let (mut t, _) = seam::transport(template(&root, &log), cfg, false, seam::MAX_CHILD_LINE).unwrap();
    let mut p = json!({"cwd": root.to_string_lossy(), "mcpServers": []});
    if let Some(m) = meta {
        p["_meta"] = m;
    }
    t.writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n").unwrap();
    t.writer.write_all(format!("{}\n", json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":p})).as_bytes()).unwrap();
    t.writer.flush().unwrap();
    let mut r = std::io::BufReader::new(t.reader);
    let mut line = String::new();
    loop {
        line.clear();
        assert!(r.read_line(&mut line).unwrap() > 0, "the session/new is answered");
        let v: Value = serde_json::from_str(&line).unwrap();
        if v["id"] == 2 {
            assert!(v.get("result").is_some(), "{v}");
            break;
        }
    }
    let env = logged_env(&log);
    // the connection ends: its children with it
    drop(t.writer);
    drop(r);
    env
}

#[test]
fn an_inherited_address_reaches_no_agent_process() {
    let stale = format!("http://127.0.0.1:1111/k/{STALE_TOKEN}");
    // SAFETY: the only test of this binary, and it has started no thread yet: nothing reads
    // the environment while it is written.
    unsafe { std::env::set_var("FERRUM_VAULT_URL", &stale) };
    assert_eq!(std::env::var("FERRUM_VAULT_URL").as_deref(), Ok(stale.as_str()));

    // Claude Code, a chat given nothing: no variable at all
    let (names, needles) = claude_chat(None);
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("FERRUM_VAULT_URL")), "{names:?}");
    assert_eq!(needles, [false, false]);
    // a chat given its own address: that one, never the inherited one
    let own = "http://127.0.0.1:2222/k/zq7ownZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ";
    let (names, needles) = claude_chat(Some(json!({"ferrum": {"vaultEnv": [["FERRUM_VAULT_URL", own]]}})));
    assert!(names.iter().any(|n| n == "FERRUM_VAULT_URL"), "{names:?}");
    assert_eq!(needles, [false, true]);

    // any other agent process (Codex, an ACP agent: `transport::spawn_local` from the
    // registry's spec): no variable
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let log = root.join("plain.log");
    let t = spawn_local(&template(&root, &log)).unwrap();
    let (names, needles) = logged_env(&log);
    if let Some(s) = &t.supervisor {
        s.kill();
        s.wait_exit();
        s.reap();
    }
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("FERRUM_VAULT_URL")), "{names:?}");
    assert_eq!(needles, [false, false]);
    // the spec's own value of another shape is dropped too
    let log2 = root.join("bad.log");
    let mut spec = template(&root, &log2);
    spec.env.set.push(("FERRUM_VAULT_URL".into(), "http://localhost:1/k/zq7own".into()));
    let t = spawn_local(&spec).unwrap();
    let (names, _) = logged_env(&log2);
    if let Some(s) = &t.supervisor {
        s.kill();
        s.wait_exit();
        s.reap();
    }
    assert!(!names.iter().any(|n| n.eq_ignore_ascii_case("FERRUM_VAULT_URL")), "{names:?}");
}
