//! A tiny MCP stdio server for tests: answers `initialize` and `tools/list` (two pages:
//! `echo`, `add`, then `env_probe`), logs a notification and a stderr line first. Options:
//! `--hang` (never answers), `--exit` (exits at once with code 3), `--tools N` (N tools on
//! one page). `FAKE_MCP_LOG`: append one JSON line per start with argv, cwd and the
//! environment variable NAMES it got (values never written).

use serde_json::{Value, json};
use std::io::{BufRead, Write};

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(p) = std::env::var("FAKE_MCP_LOG")
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p)
    {
        let mut names: Vec<String> = std::env::vars().map(|(k, _)| k).collect();
        names.sort();
        let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let _ = f.write_all(format!("{}\n", json!({"argv": args, "cwd": cwd, "env": names, "token_set": std::env::var("FAKE_TOKEN").is_ok_and(|v| !v.is_empty())})).as_bytes());
    }
    if args.iter().any(|a| a == "--exit") {
        eprintln!("fake-mcp: exiting on request");
        std::process::exit(3);
    }
    let hang = args.iter().any(|a| a == "--hang");
    let many: Option<usize> = args.iter().position(|a| a == "--tools").and_then(|i| args.get(i + 1)?.parse().ok());
    eprintln!("fake-mcp: started");
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if hang {
            continue;
        }
        let id = v.get("id").cloned();
        let result = match v.get("method").and_then(Value::as_str) {
            Some("initialize") => {
                let _ = writeln!(out, "{}", json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"hello"}}));
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake-mcp","version":"1.0.0"}})
            }
            Some("tools/list") => match (many, v.pointer("/params/cursor").and_then(Value::as_str)) {
                (Some(n), _) => json!({"tools": (0..n).map(|i| json!({"name": format!("tool{i}"), "description": "x", "inputSchema": {"type":"object"}})).collect::<Vec<_>>()}),
                (None, None) => json!({"tools":[{"name":"echo","description":"Echo the input back","inputSchema":{"type":"object"}},{"name":"add","description":"Add two numbers\nmore","inputSchema":{"type":"object"}}],"nextCursor":"p2"}),
                (None, Some(_)) => json!({"tools":[{"name":"env_probe","description":"Says whether FAKE_TOKEN is set","inputSchema":{"type":"object"}}]}),
            },
            Some(_) if id.is_some() => {
                let _ = writeln!(out, "{}", json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"no such method"}}));
                let _ = out.flush();
                continue;
            }
            _ => continue,
        };
        let _ = writeln!(out, "{}", json!({"jsonrpc":"2.0","id":id,"result":result}));
        let _ = out.flush();
    }
}
