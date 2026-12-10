//! Process containment (Linux). Ferrum runs in the background so the test can act on the
//! processes while it runs (kill the reaper, stop the agent, count reapers).
#![cfg(target_os = "linux")]

#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"go\"}\n";

fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z ") && !s.contains(") X "))
}
fn stat_field(pid: u32, n: usize) -> Option<String> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = &s[s.rfind(')')? + 2..];
    after.split_whitespace().nth(n - 3).map(str::to_string)
}
fn ppid(pid: u32) -> Option<u32> {
    stat_field(pid, 4)?.parse().ok()
}
fn kill(pid: u32, sig: &str) {
    let _ = Command::new("/bin/kill").arg(format!("-{sig}")).arg(pid.to_string()).stderr(std::process::Stdio::null()).status();
}
fn pid_after(text: &str, tag: &str) -> Option<u32> {
    let i = text.find(tag)? + tag.len();
    text[i..].chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}
fn children(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        if let Ok(p) = e.file_name().to_string_lossy().parse::<u32>()
            && ppid(p) == Some(pid)
        {
            out.push(p);
        }
    }
    out
}
fn status_val(pid: u32, key: &str) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    s.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse().ok())
}
fn spawn(e: &Env, script: &str) -> Child {
    let sp = e.root.join("script.txt");
    std::fs::write(&sp, script).unwrap();
    Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .arg("--no-render")
        .arg("--script")
        .arg(&sp)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", "/usr/bin:/bin")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap()
}
/// Wait (spinning, no sleep) for a file to hold JSON.
fn wait_file(p: &Path, ms: u64) -> Option<Value> {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if let Ok(t) = std::fs::read_to_string(p)
            && let Ok(v) = serde_json::from_str::<Value>(&t)
        {
            return Some(v);
        }
        std::thread::yield_now();
    }
    None
}
/// Wait (spinning) until every pid is gone or `ms` passed; returns the ones still alive.
fn still_alive_after(pids: &[u32], ms: u64) -> Vec<u32> {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        let a: Vec<u32> = pids.iter().copied().filter(|p| alive(*p)).collect();
        if a.is_empty() || Instant::now() >= end {
            return a;
        }
        std::thread::yield_now();
    }
}
fn tr(v: &Value) -> String {
    v["agent"]["conns"][0]["transcript"].to_string()
}

/// SIGKILL of the reaper alone (what any agent descendant can do with `kill -9 $PPID`)
/// does not free the agent's descendants: the agent, its same-group child and its detached
/// child all die (cgroup `cgroup.kill` where available, else Ferrum kills the sampled tree
/// on the reaper's death). Also reports the reaper's idle cost.
#[test]
fn killing_only_the_reaper_frees_no_descendant() {
    let e = env(true, "claude", json!([[{"pid": true}, {"spawn_child": true}, {"spawn_detached": true}, {"text": "ready"}]]));
    let a: PathBuf = e.root.join("a.json");
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/fake == \"ready\"\n{SUBMIT}wait-for 20000 /agent/conns/0/turns/0/running == false\ndump-state {}\nwait 9000\n",
        a.display()
    );
    let mut ferrum = spawn(&e, &s);
    let st = wait_file(&a, 30000).expect("dump a");
    let t = tr(&st);
    let (ag, ch, de) = (pid_after(&t, "agentpid:").unwrap(), pid_after(&t, "child:").unwrap(), pid_after(&t, "detached:").unwrap());
    let reaper = ppid(ag).unwrap();
    eprintln!("ferrum {} reaper {reaper} agent {ag} child {ch} detached {de}", ferrum.id());
    assert_eq!(ppid(reaper), Some(ferrum.id()));
    let (v0, n0) = (status_val(reaper, "voluntary_ctxt_switches:").unwrap_or(0), status_val(reaper, "nonvoluntary_ctxt_switches:").unwrap_or(0));
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(3) {
        std::thread::park_timeout(Duration::from_millis(100));
    }
    let (v1, n1) = (status_val(reaper, "voluntary_ctxt_switches:").unwrap_or(0), status_val(reaper, "nonvoluntary_ctxt_switches:").unwrap_or(0));
    eprintln!("reaper idle 3 s: {} voluntary + {} involuntary switches; VmRSS {} kB", v1 - v0, n1 - n0, status_val(reaper, "VmRSS:").unwrap_or(0));
    kill(reaper, "KILL");
    let left = still_alive_after(&[ag, ch, de], 3000);
    eprintln!("still alive 3 s after SIGKILL of the reaper only: {left:?} (detached ppid {:?})", ppid(de));
    let _ = ferrum.kill();
    let _ = ferrum.wait();
    for p in [ag, ch, de] {
        kill(p, "KILL");
    }
    assert!(left.is_empty(), "descendants outlived the reaper: {left:?}");
}

/// Quit while the agent is SIGSTOPped (with children): Ferrum exits and nothing survives.
#[test]
fn quit_with_a_stopped_agent_leaves_nothing() {
    let e = env(true, "claude", json!([[{"pid": true}, {"spawn_child": true}, {"spawn_detached": true}, {"hang": true}]]));
    let a = e.root.join("a.json");
    let s = format!("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/fake == \"ready\"\n{SUBMIT}wait-for 15000 /agent/conns/0/transcript contains \"detached\"\ndump-state {}\nwait 1500\n", a.display());
    let mut ferrum = spawn(&e, &s);
    let st = wait_file(&a, 30000).expect("dump");
    let t = tr(&st);
    let (ag, ch, de) = (pid_after(&t, "agentpid:").unwrap(), pid_after(&t, "child:").unwrap(), pid_after(&t, "detached:").unwrap());
    kill(ag, "STOP");
    kill(ch, "STOP");
    let _ = ferrum.wait();
    let left = still_alive_after(&[ag, ch, de], 3000);
    for p in [ag, ch, de] {
        kill(p, "KILL");
    }
    assert!(left.is_empty(), "{left:?}");
}

/// 20 start / stop cycles (trust revoked and granted between turns): no zombies, no fd leak.
#[test]
fn twenty_start_stop_cycles_leak_nothing() {
    let e = env(true, "claude", json!([[{"text": "hi"}]]));
    let mut s = String::from("cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/fake == \"ready\"\n");
    for i in 0..20 {
        s.push_str(SUBMIT);
        s.push_str("wait-for 20000 /agent/conns/0/turns/0/running == false\n");
        if i == 0 {
            s.push_str(&format!("dump-state {}\n", e.root.join("first.json").display()));
        }
        s.push_str("cmd workbench.trust.set {\"trusted\": false}\nwait 300\ncmd workbench.trust.set {\"trusted\": true}\nwait 300\ncmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/fake == \"ready\"\n");
    }
    s.push_str(&format!("wait 1500\ndump-state {}\nwait 4000\n", e.root.join("end.json").display()));
    let mut ferrum = spawn(&e, &s);
    let fid = ferrum.id();
    let _first = wait_file(&e.root.join("first.json"), 60000);
    let fd0 = std::fs::read_dir(format!("/proc/{fid}/fd")).map(|d| d.count()).unwrap_or(0);
    let _end = wait_file(&e.root.join("end.json"), 240000).expect("end dump");
    let kids = children(fid);
    let zombies: Vec<u32> = kids.iter().copied().filter(|p| std::fs::read_to_string(format!("/proc/{p}/stat")).is_ok_and(|s| s.contains(") Z "))).collect();
    let fd1 = std::fs::read_dir(format!("/proc/{fid}/fd")).map(|d| d.count()).unwrap_or(0);
    let _ = ferrum.wait();
    assert!(zombies.is_empty(), "zombies");
    assert!(fd1 <= fd0 + 4, "fd leak {fd0} -> {fd1}");
}
