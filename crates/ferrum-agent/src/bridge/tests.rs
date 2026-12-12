//! Seam tests with a trivial echo bridge over in-memory pipes.

use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use serde_json::{Value, json};

use super::*;
use crate::connection::{AgentConnection, AgentEvent, ConnectionConfig};

/// Forwards client messages verbatim as native lines, native lines verbatim as ACP
/// messages; answers `ping` itself; says goodbye on exit.
struct Echo;

impl Bridge for Echo {
    fn on_start(&mut self) -> Vec<BridgeOut> {
        vec![BridgeOut::ToAgent(r#"{"hello":"native"}"#.into())]
    }
    fn on_client(&mut self, msg: Value) -> Vec<BridgeOut> {
        if msg.get("method").and_then(Value::as_str) == Some("ping") {
            return vec![BridgeOut::ToClient(json!({"id": msg["id"], "result": {"pong": true}}))];
        }
        vec![BridgeOut::ToAgent(msg.to_string())]
    }
    fn on_agent_line(&mut self, line: &str) -> Vec<BridgeOut> {
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.get("fatal").is_some() => vec![BridgeOut::Fatal("asked to".into())],
            Ok(v) => vec![BridgeOut::ToClient(v)],
            Err(_) => vec![],
        }
    }
    fn on_agent_exit(&mut self, code: Option<i32>) -> Vec<BridgeOut> {
        vec![BridgeOut::ToClient(json!({"method": "_echo/exited", "params": {"code": code}}))]
    }
}

fn drain_until(conn: &AgentConnection, pred: impl Fn(&AgentEvent) -> bool) -> Vec<AgentEvent> {
    let end = std::time::Instant::now() + Duration::from_secs(10);
    let mut all = Vec::new();
    while std::time::Instant::now() < end {
        let evs = conn.recv_timeout(Duration::from_millis(200));
        let hit = evs.iter().any(&pred);
        all.extend(evs);
        if hit {
            return all;
        }
    }
    panic!("timed out; events: {all:#?}");
}

#[test]
fn echo_bridge_carries_acp_both_ways() {
    let (native, (agent_in, mut agent_out)) = crate::transport::memory_pair().unwrap();
    let t = bridge_transport(native, Box::new(Echo), 1 << 20).unwrap();
    // the "native agent": reads lines, answers initialize, echoes a notification per line
    let agent = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for line in BufReader::new(agent_in).lines() {
            let Ok(line) = line else { break };
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("method").and_then(Value::as_str) == Some("initialize") {
                let r = json!({"jsonrpc": "2.0", "id": v["id"], "result": {"protocolVersion": 1, "agentInfo": {"name": "echo"}}});
                writeln!(agent_out, "{r}").unwrap();
                writeln!(agent_out, "this is not json").unwrap();
                writeln!(agent_out, "{}", "x".repeat(4 << 20)).unwrap(); // too long: skipped
            }
            if v.get("method").and_then(Value::as_str) == Some("bye") {
                break;
            }
            seen.push(v);
        }
        seen
    });
    let conn = AgentConnection::start(t, ConnectionConfig::default(), Arc::new(|| {})).unwrap();
    let evs = drain_until(&conn, |e| matches!(e, AgentEvent::Ready(_)));
    assert!(evs.iter().any(|e| matches!(e, AgentEvent::Ready(i) if i.name.as_deref() == Some("echo"))));
    // answered by the bridge itself (no native round trip)
    let id = conn.request("ping", json!({}), None);
    let evs = drain_until(&conn, |e| matches!(e, AgentEvent::Response { .. }));
    assert!(evs.iter().any(|e| matches!(e, AgentEvent::Response { id: i, result: Ok(v), .. } if *i == id && v["pong"] == true)));
    conn.notify("bye", json!({}));
    let seen = agent.join().unwrap();
    assert_eq!(seen[0], json!({"hello": "native"}), "on_start lines go first");
    assert_eq!(seen[1]["method"], "initialize");
    // the agent closed its stdout: the bridge's last words, then the exit
    let evs = drain_until(&conn, |e| matches!(e, AgentEvent::Exited { .. }));
    let bye = evs.iter().position(|e| matches!(e, AgentEvent::Notification { method, .. } if method == "_echo/exited")).expect("last words");
    let exit = evs.iter().position(|e| matches!(e, AgentEvent::Exited { .. })).unwrap();
    assert!(bye < exit);
}

#[test]
fn fatal_ends_the_stream() {
    let (native, (agent_in, mut agent_out)) = crate::transport::memory_pair().unwrap();
    let t = bridge_transport(native, Box::new(Echo), 1 << 20).unwrap();
    let _agent = std::thread::spawn(move || {
        for line in BufReader::new(agent_in).lines() {
            let Ok(line) = line else { break };
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("method").and_then(Value::as_str) == Some("initialize") {
                let r = json!({"jsonrpc": "2.0", "id": v["id"], "result": {"protocolVersion": 1}});
                writeln!(agent_out, "{r}").unwrap();
                writeln!(agent_out, "{{\"fatal\":1}}").unwrap();
            }
        }
    });
    let conn = AgentConnection::start(t, ConnectionConfig::default(), Arc::new(|| {})).unwrap();
    drain_until(&conn, |e| matches!(e, AgentEvent::Exited { .. }));
}
