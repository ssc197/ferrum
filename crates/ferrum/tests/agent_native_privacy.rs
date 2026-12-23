//! The native Claude bridge end to end with fake_claude: (a) privacy of
//! logs / state / dump after an `initialize` answer with an `account` block at trace level;
//! (b) a CLI that flips between bypassPermissions and default 2000 times in one turn: what
//! the user sees, what Ferrum sends, typing cost afterwards.
// Probes kept as written (style lints do not apply).
#![allow(clippy::all)]

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::process::Command;

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

fn env_claude(script: Value) -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), script.to_string().replace("$ROOT", &e.ws.to_string_lossy())).unwrap();
    e
}

fn run_env(e: &Env, script: &str, level: &str) -> (i32, String) {
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, script).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&sp)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", level)
        .env("FERRUM_AGENT_STDERR", "1")
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()))
        .output()
        .unwrap();
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn grep_tree(dir: &std::path::Path, needle: &str, hits: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            grep_tree(&p, needle, hits);
        } else if std::fs::read(&p).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle)) {
            hits.push(p.display().to_string());
        }
    }
}

#[test]
#[ignore]
fn privacy_account_block_at_trace_level() {
    let e = env_claude(json!({"turns": [[{"text": "OK"}]]}));
    let s = format!("{OPEN_CLAUDE}{SUBMIT}wait-for 20000 /agent/conns/0/turns/0/running == false\n{}", dump(&e, "a.json"));
    let (code, out) = run_env(&e, &s, "trace");
    let mut hits = Vec::new();
    grep_tree(&e.root, "fake@example.invalid", &mut hits);
    hits.retain(|h| !h.ends_with("claude.json") && !h.contains("/bin/"));
    println!("exit {code}; log lines {}; account e-mail in log output: {}; in files under the temp root (state, config, dump): {hits:?}", out.lines().count(), out.contains("fake@example.invalid"));
    println!("log mentions 'account': {}", out.lines().filter(|l| l.contains("account")).take(3).collect::<Vec<_>>().join(" | "));
}

#[test]
#[ignore]
fn unattended_mode_ping_pong_end_to_end() {
    let mut steps = Vec::new();
    for _ in 0..2000 {
        steps.push(json!({"emit": {"type":"system","subtype":"status","status":null,"permissionMode":"bypassPermissions","session_id":"$SID"}}));
        steps.push(json!({"emit": {"type":"system","subtype":"status","status":null,"permissionMode":"default","session_id":"$SID"}}));
    }
    steps.push(json!({"text": "done"}));
    let e = env_claude(json!({"turns": [steps, [{"text": "second"}]]}));
    let log = e.root.join("fake.log");
    let _ = log;
    let s = format!(
        "{OPEN_CLAUDE}{SUBMIT}wait-for 30000 /agent/conns/0/turns/0/running == false\nwait 500\nbench-type-busy 30 8\n{}{SUBMIT}wait 3000\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let t = std::time::Instant::now();
    let (code, out) = run_env(&e, &s, "warn");
    println!("exit {code} in {:?}", t.elapsed());
    for l in out.lines().filter(|l| l.starts_with("bench-") || l.contains("error") || l.contains("timed out")).take(5) {
        println!("  {}", l.chars().take(300).collect::<String>());
    }
    let (a, b) = (state(&e, "a.json"), state(&e, "b.json"));
    let tr = a["agent"]["conns"][0]["transcript"].to_string();
    println!(
        "transcript bytes {}; DANGER notices {}; mode shown {}; extras {}",
        tr.len(),
        tr.matches("DANGER").count(),
        a["agent"]["conns"][0]["mode"],
        a["agent"]["extras"].to_string().matches("DANGER").count()
    );
    let trb = b["agent"]["conns"][0]["transcript"].to_string();
    println!("second prompt answered: {}; turns {}", trb.contains("second"), b["agent"]["turnsStarted"]);
    let c0 = &a["agent"]["conns"][0];
    println!("conn keys: {:?}", c0.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()));
    println!("conn summary: mode {} modes {} status {} turns {}", c0["mode"], c0["modes"], c0["status"], c0["turns"].to_string().chars().take(400).collect::<String>());
    let ex = a["agent"]["extras"].to_string();
    println!("extras head: {}", ex.chars().take(700).collect::<String>());
    println!("extras tail: {}", ex.chars().rev().take(500).collect::<String>().chars().rev().collect::<String>());
    println!("transcript a: {tr}; b: {}", trb.chars().take(500).collect::<String>());
    for f in std::fs::read_dir(e.root.join("bin")).unwrap().flatten() {
        println!("bin file {:?}", f.path());
    }
    let lines = std::fs::read_to_string(e.root.join("bin/claude.log")).unwrap_or_default();
    for l in lines.lines().take(12) {
        println!("  CLI got: {}", l.chars().take(200).collect::<String>());
    }
    println!("lines the CLI received: {} set_permission_mode {} interrupt {}", lines.lines().count(), lines.matches("set_permission_mode").count(), lines.matches("\\\"interrupt\\\"").count() + lines.matches("\"subtype\":\"interrupt\"").count());
}
