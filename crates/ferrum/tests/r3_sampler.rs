//! Cost of the descendant sampler (no cgroup on this machine) while an
//! ACP agent streams (a chunk every 20 ms, with 40 child processes) and while it prints a
//! heartbeat every second; Ferrum's per-thread CPU from /proc.
// Probes kept as written (style lints do not apply).
#![allow(clippy::all)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::json;
use std::time::Duration;

const AGENT: &str = r#"#!/usr/bin/env python3
import sys, os, json, time, subprocess
GAP = float(sys.argv[1]); N = int(sys.argv[2])
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
kids = []
for line in sys.stdin:
    m = json.loads(line)
    meth = m.get("method")
    if meth == "initialize":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]}})
    elif meth == "session/new":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s1"}})
    elif meth == "session/prompt":
        kids = [subprocess.Popen(["sleep", "60"]) for _ in range(40)]
        for i in range(N):
            send({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"x"}}}})
            time.sleep(GAP)
        for k in kids: k.kill()
        send({"jsonrpc":"2.0","id":m["id"],"result":{"stopReason":"end_turn"}})
"#;

fn threads(pid: u32) -> Vec<(String, u64)> {
    let mut v = Vec::new();
    for t in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        if let Ok(s) = std::fs::read_to_string(t.path().join("stat")) {
            let comm = s[s.find('(').unwrap() + 1..s.rfind(')').unwrap()].to_string();
            let f: Vec<&str> = s[s.rfind(')').unwrap() + 2..].split_whitespace().collect();
            let ticks: u64 = f[11].parse::<u64>().unwrap_or(0) + f[12].parse::<u64>().unwrap_or(0);
            v.push((comm, ticks));
        }
    }
    v
}

fn run_case(gap: f64, n: usize) {
    let e = env(true, "claude", json!([[{"text": "x"}]]));
    let agent = e.root.join("agent.py");
    std::fs::write(&agent, AGENT).unwrap();
    let settings = json!({
        "ferrum.agent.defaultAgent": "hb",
        "ferrum.agent.customAgents": [{ "id": "hb", "name": "Hb", "command": "/usr/bin/python3", "args": [agent.to_string_lossy(), gap.to_string(), n.to_string()],
            "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false }],
    });
    std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
    let secs = (gap * n as f64) as u64 + 3;
    let s = format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/hb == \"ready\"\ncmd workbench.action.chat.submit {{\"text\": \"go\"}}\nwait {}\n", secs * 1000);
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, s).unwrap();
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render").arg("--script").arg(&sp).arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg).env("FERRUM_STATE_DIR", e.root.join("state")).env("FERRUM_LOG", "warn")
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let a = threads(child.id());
    std::thread::sleep(Duration::from_secs(secs - 2));
    let b = threads(child.id());
    let _ = child.wait();
    let mut rows: Vec<(String, u64)> = b.iter().map(|(c, t)| (c.clone(), t - a.iter().find(|x| x.0 == *c).map_or(0, |x| x.1.min(*t)))).filter(|r| r.1 > 0).collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    println!("gap {gap}s x {n} chunks over ~{} s: per-thread CPU ticks (10 ms): {rows:?}", secs - 2);
}

#[test]
#[ignore]
fn sampler_cost() {
    run_case(0.02, 300);
    run_case(1.0, 8);
}
