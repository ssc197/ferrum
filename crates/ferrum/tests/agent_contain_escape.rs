//! The stated containment escape on the sampled path (no cgroup): a
//! descendant created after the last sample double-forks, setsids and kills the reaper.
//! Repeated N times; reports how often a process survives Ferrum.
// Probes kept as written (style lints do not apply).
#![allow(clippy::all)]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::json;
use std::time::{Duration, Instant};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";

const AGENT: &str = r#"#!/usr/bin/env python3
import sys, os, json, time, signal
PIDF = sys.argv[1]
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    m = json.loads(line)
    meth = m.get("method")
    if meth == "initialize":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"protocolVersion":1,"agentCapabilities":{},"authMethods":[]}})
    elif meth == "session/new":
        send({"jsonrpc":"2.0","id":m["id"],"result":{"sessionId":"s1"}})
    elif meth == "session/prompt":
        reaper = os.getppid()
        if os.fork() == 0:
            # intermediate: detach a grandchild, exit (the grandchild goes to the reaper)
            if os.fork() == 0:
                os.setsid()
                time.sleep(0.05)
                os.kill(reaper, signal.SIGKILL)
                with open(PIDF, "w") as f:
                    f.write(str(os.getpid()))
                os.execv("/bin/sleep", ["sleep", "120"])
            os._exit(0)
        # write nothing: no sample is taken after the fork
        time.sleep(30)
"#;

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "))
}

#[test]
#[ignore]
fn sampled_containment_escape() {
    let rounds = 5;
    let mut survived = 0;
    for r in 0..rounds {
        let e = env(true, "claude", json!([[{"text": "x"}]]));
        let agent = e.root.join("agent.py");
        std::fs::write(&agent, AGENT).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pidf = e.root.join("escaped.pid");
        let settings = json!({
            "ferrum.agent.defaultAgent": "esc",
            "ferrum.agent.customAgents": [{ "id": "esc", "name": "Esc", "command": "/usr/bin/python3", "args": [agent.to_string_lossy(), pidf.to_string_lossy()],
                "preferredMode": "default", "usesClientFs": false, "usesClientTerminal": false }],
        });
        std::fs::write(e.cfg.join("settings.json"), settings.to_string()).unwrap();
        let s = format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/esc == \"ready\"\n{SUBMIT}wait 3000\n");
        let t = Instant::now();
        let (code, out) = run(&e, &s, &[&p(&e.ws)]);
        let pid: Option<u32> = std::fs::read_to_string(&pidf).ok().and_then(|t| t.trim().parse().ok());
        std::thread::sleep(Duration::from_millis(500));
        let a = pid.is_some_and(alive);
        println!("round {r}: exit {code} in {:?}; escaped pid {pid:?} alive after Ferrum exited: {a}", t.elapsed());
        if code != 0 {
            println!("{}", out.chars().take(1500).collect::<String>());
        }
        if a {
            survived += 1;
            let _ = std::process::Command::new("kill").arg("-9").arg(pid.unwrap().to_string()).status();
        }
    }
    println!("ESCAPE: {survived}/{rounds} rounds left a process running after Ferrum exited");
}
