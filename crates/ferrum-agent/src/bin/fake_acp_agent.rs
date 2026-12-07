//! A scriptable fake ACP agent for tests (protocol v1 over stdio).
//!
//! Usage: `fake-acp-agent <script.json>` (or `FAKE_ACP_SCRIPT`). The script:
//! ```json
//! { "profile": "generic" | "claude" | "codex",   // initialize / session/new answers
//!   "protocol_version": 1, "init_delay_ms": 0, "init_error": false,
//!   "auth_required": false,                       // session/new fails with -32000
//!   "turns": [ [step, ...], ... ] }               // one list per session/prompt
//! ```
//! Steps (one JSON object each; see the match in `run_step`): `text`, `thought`,
//! `chunks` (flood), `plan`, `tool`, `tool_update`, `tool_flood`, `read`, `echo_last`,
//! `write`, `replace`, `terminal`, `permission`, `sleep_ms`, `wait_cancel`, `raw`, `big`,
//! `crash`, `hang`, `stop`, `spawn_child`; agent-side file changes like Claude Code / Codex
//! make them (an announced tool call, then the write on disk): `write_disk`,
//! `delete_disk`, `rename_disk`; `usage`, `update_flood`; hostile / lifecycle probes:
//! `delete_quiet` (delete without a tool call), `pid` / `pwd` (report the agent's pid / cwd),
//! `spawn_detached` (a child in its own process group). `permission` takes `options` (the
//! option list) and `no_wait` (send and go on); the top-level `refuse_set_mode` makes
//! `session/set_mode` fail.
//! Everything received is appended to `FAKE_ACP_LOG` (if set), one JSON line each.

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use serde_json::{Value, json};

struct Agent {
    rx: Receiver<Value>,
    queued: VecDeque<Value>,
    out: std::io::Stdout,
    next_id: i64,
    cancelled: bool,
    session: String,
    last: Value,
    log: Option<std::fs::File>,
    profile: String,
}

impl Agent {
    fn send(&mut self, v: &Value) {
        let mut s = serde_json::to_string(v).unwrap_or_default();
        s.push('\n');
        let _ = self.out.write_all(s.as_bytes());
        let _ = self.out.flush();
    }

    fn raw(&mut self, s: &str) {
        let _ = self.out.write_all(s.as_bytes());
        let _ = self.out.write_all(b"\n");
        let _ = self.out.flush();
    }

    fn update(&mut self, u: Value) {
        let sid = self.session.clone();
        self.send(&json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId": sid, "update": u}}));
    }

    fn recv(&mut self) -> Option<Value> {
        if let Some(v) = self.queued.pop_front() {
            return Some(v);
        }
        let v = self.rx.recv().ok()?;
        if let Some(f) = &mut self.log {
            let _ = writeln!(f, "{v}");
        }
        Some(v)
    }

    /// Send a request and wait for its response, noting cancellations meanwhile.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc":"2.0","id": id, "method": method, "params": params}));
        let mut later = VecDeque::new();
        let r = loop {
            let Some(m) = self.recv() else { std::process::exit(0) };
            if m.get("id").and_then(Value::as_i64) == Some(id) && m.get("method").is_none() {
                break m;
            }
            if m.get("method").and_then(Value::as_str) == Some("session/cancel") {
                self.cancelled = true;
                continue;
            }
            later.push_back(m);
        };
        self.queued.extend(later);
        r
    }

    fn check_cancel(&mut self) {
        // non-blocking: look at what already arrived
        while let Ok(m) = self.rx.try_recv() {
            if let Some(f) = &mut self.log {
                let _ = writeln!(f, "{m}");
            }
            if m.get("method").and_then(Value::as_str) == Some("session/cancel") {
                self.cancelled = true;
            } else {
                self.queued.push_back(m);
            }
        }
    }
}

pub fn main() {
    let path = std::env::args().nth(1).or_else(|| std::env::var("FAKE_ACP_SCRIPT").ok()).unwrap_or_default();
    let script: Value = std::fs::read_to_string(&path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}));
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    let log = std::env::var("FAKE_ACP_LOG").ok().and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let mut a = Agent {
        rx,
        queued: VecDeque::new(),
        out: std::io::stdout(),
        next_id: 1000,
        cancelled: false,
        session: "sess-1".into(),
        last: Value::Null,
        log,
        profile: script.get("profile").and_then(Value::as_str).unwrap_or("generic").to_string(),
    };
    let turns: Vec<Value> = script.get("turns").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut turn_ix = 0;
    let mut sessions = 0u32;
    while let Some(m) = a.recv() {
        let method = m.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let id = m.get("id").cloned();
        match (method.as_str(), id) {
            ("initialize", Some(id)) => {
                if let Some(d) = script.get("init_delay_ms").and_then(Value::as_u64) {
                    std::thread::sleep(Duration::from_millis(d));
                }
                if script.get("init_error").and_then(Value::as_bool) == Some(true) {
                    a.send(&json!({"jsonrpc":"2.0","id": id, "error": {"code": -32603, "message": "boom"}}));
                    continue;
                }
                let pv = script.get("protocol_version").and_then(Value::as_u64).unwrap_or(1);
                let (name, version) = match a.profile.as_str() {
                    "claude" => ("@agentclientprotocol/claude-agent-acp", "0.109.0"),
                    "codex" => ("@agentclientprotocol/codex-acp", "2.8.0"),
                    _ => ("fake-acp-agent", "1.0.0"),
                };
                a.send(&json!({"jsonrpc":"2.0","id": id, "result": {
                    "protocolVersion": pv,
                    "agentCapabilities": {"loadSession": false, "promptCapabilities": {"embeddedContext": true},
                        "sessionCapabilities": {"systemPrompt": {}, "close": {}}},
                    "agentInfo": {"name": name, "version": version},
                    "authMethods": []
                }}));
            }
            ("session/new", Some(id)) => {
                if script.get("auth_required").and_then(Value::as_bool) == Some(true) {
                    a.send(&json!({"jsonrpc":"2.0","id": id, "error": {"code": -32000, "message": "Authentication required"}}));
                    continue;
                }
                let modes = match a.profile.as_str() {
                    "claude" => json!({"currentModeId": "auto", "availableModes": [{"id":"default","name":"Manual"},{"id":"acceptEdits","name":"Accept edits"},{"id":"plan","name":"Plan"},{"id":"auto","name":"Auto"}]}),
                    "codex" => json!({"currentModeId": "agent", "availableModes": [{"id":"read-only","name":"Read-only"},{"id":"workspace-write","name":"Workspace"},{"id":"agent","name":"Auto review"},{"id":"agent-full-access","name":"Full access"}]}),
                    _ => Value::Null,
                };
                // Each session/new gets its own id (sess-1, sess-2, ...).
                sessions += 1;
                a.session = format!("sess-{sessions}");
                let mut r = json!({"sessionId": a.session});
                if !modes.is_null() {
                    r["modes"] = modes;
                }
                if a.profile == "claude" || a.profile == "codex" || script.get("config_options").and_then(Value::as_bool) == Some(true) {
                    r["configOptions"] = json!([{"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "default",
                        "options": [{"value": "default", "name": "Default"}, {"value": "fast", "name": "Fast"}]}]);
                    // many models, for the tests of the dropdown's scrolling
                    if script.get("many_models").and_then(Value::as_bool) == Some(true) {
                        let opts: Vec<Value> = (1..=14).map(|i| json!({"value": format!("m{i:02}"), "name": format!("Model {i:02}")})).collect();
                        let o = r["configOptions"].as_array_mut().unwrap().iter_mut().find(|o| o["id"] == "model").unwrap();
                        o["options"] = Value::Array(opts);
                        o["currentValue"] = json!("m01");
                    }
                    // a reasoning-effort select, for the tests of the anchored dropdowns
                    if script.get("effort_option").and_then(Value::as_bool) == Some(true) {
                        r["configOptions"].as_array_mut().unwrap().insert(0, json!({"id": "effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": "medium",
                            "options": [{"value": "low", "name": "Low"}, {"value": "medium", "name": "Medium"}, {"value": "high", "name": "High"}]}));
                    }
                }
                a.send(&json!({"jsonrpc":"2.0","id": id, "result": r}));
            }
            ("session/set_config_option", Some(id)) => {
                a.send(&json!({"jsonrpc":"2.0","id": id, "result": {}}));
            }
            ("session/set_mode", Some(id)) if script.get("refuse_set_mode").and_then(Value::as_bool) == Some(true) => {
                a.send(&json!({"jsonrpc":"2.0","id": id, "error": {"code": -32603, "message": "no"}}));
            }
            ("session/set_mode", Some(id)) => {
                let mode = m["params"]["modeId"].as_str().unwrap_or("").to_string();
                a.send(&json!({"jsonrpc":"2.0","id": id, "result": {}}));
                a.update(json!({"sessionUpdate":"current_mode_update","currentModeId": mode}));
            }
            ("session/prompt", Some(id)) => {
                a.cancelled = false;
                if let Some(sid) = m.pointer("/params/sessionId").and_then(Value::as_str) {
                    a.session = sid.to_string();
                }
                let steps = turns.get(turn_ix).and_then(Value::as_array).cloned().unwrap_or_default();
                turn_ix += 1;
                let mut stop = "end_turn".to_string();
                for s in &steps {
                    a.check_cancel();
                    if a.cancelled {
                        stop = "cancelled".into();
                        break;
                    }
                    if let Some(st) = run_step(&mut a, s) {
                        stop = st;
                        break;
                    }
                }
                if a.cancelled {
                    stop = "cancelled".into();
                }
                a.send(&json!({"jsonrpc":"2.0","id": id, "result": {"stopReason": stop}}));
            }
            ("session/cancel", None) => a.cancelled = true,
            (_, Some(id)) if !method.is_empty() => {
                a.send(&json!({"jsonrpc":"2.0","id": id, "error": {"code": -32601, "message": "unknown"}}));
            }
            _ => {}
        }
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

/// Run one step; `Some(stop)` ends the turn.
fn run_step(a: &mut Agent, step: &Value) -> Option<String> {
    let sid = a.session.clone();
    if let Some(t) = step.get("text").and_then(Value::as_str) {
        a.update(json!({"sessionUpdate":"agent_message_chunk","messageId": step.get("message_id"), "content":{"type":"text","text": t}}));
    } else if let Some(t) = step.get("thought").and_then(Value::as_str) {
        a.update(json!({"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text": t}}));
    } else if let Some(c) = step.get("chunks") {
        let n = c.get("count").and_then(Value::as_u64).unwrap_or(1);
        let t = s(c, "text");
        for _ in 0..n {
            a.update(json!({"sessionUpdate":"agent_message_chunk","messageId": c.get("message_id"), "content":{"type":"text","text": t}}));
        }
    } else if let Some(p) = step.get("plan").and_then(Value::as_array) {
        let entries: Vec<Value> = p.iter().map(|e| json!({"content": e[0], "status": e[1], "priority": "medium"})).collect();
        a.update(json!({"sessionUpdate":"plan","entries": entries}));
    } else if let Some(t) = step.get("tool") {
        let mut u = t.clone();
        u["sessionUpdate"] = json!("tool_call");
        u["toolCallId"] = t.get("id").cloned().unwrap_or(json!("t"));
        if u.get("title").is_none() {
            u["title"] = json!("tool");
        }
        a.update(u);
    } else if let Some(t) = step.get("tool_update") {
        let mut u = t.clone();
        u["sessionUpdate"] = json!("tool_call_update");
        u["toolCallId"] = t.get("id").cloned().unwrap_or(json!("t"));
        a.update(u);
    } else if let Some(f) = step.get("tool_flood") {
        let n = f.get("count").and_then(Value::as_u64).unwrap_or(1);
        let prefix = s(f, "path_prefix");
        let kind = f.get("kind").and_then(Value::as_str).unwrap_or("read").to_string();
        for i in 0..n {
            a.update(json!({"sessionUpdate":"tool_call","toolCallId": format!("flood-{i}"), "title": format!("Read {i}"), "kind": kind,
                "status": "completed", "locations": [{"path": format!("{prefix}{}", i % 50), "line": 1 + i % 7}]}));
        }
    } else if let Some(r) = step.get("read") {
        let mut p = json!({"sessionId": sid, "path": r["path"]});
        if let Some(l) = r.get("line") {
            p["line"] = l.clone();
        }
        if let Some(l) = r.get("limit") {
            p["limit"] = l.clone();
        }
        a.last = a.request("fs/read_text_file", p);
    } else if step.get("echo_last").is_some() {
        let text = a.last.pointer("/result/content").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("ERROR {}", a.last.get("error").cloned().unwrap_or(Value::Null)));
        a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": text}}));
    } else if let Some(w) = step.get("write") {
        a.last = a.request("fs/write_text_file", json!({"sessionId": sid, "path": w["path"], "content": w["content"]}));
        report(a, "write");
    } else if let Some(r) = step.get("replace") {
        let path = r["path"].clone();
        let got = a.request("fs/read_text_file", json!({"sessionId": sid, "path": path}));
        let Some(content) = got.pointer("/result/content").and_then(Value::as_str).map(str::to_string) else {
            a.last = got;
            report(a, "replace-read");
            return None;
        };
        let new = content.replacen(&s(r, "find"), &s(r, "with"), 1);
        a.last = a.request("fs/write_text_file", json!({"sessionId": sid, "path": path, "content": new}));
        report(a, "replace");
    } else if let Some(t) = step.get("terminal") {
        let mut p = json!({"sessionId": sid, "command": t["command"], "args": t.get("args").cloned().unwrap_or(json!([]))});
        if let Some(c) = t.get("cwd") {
            p["cwd"] = c.clone();
        }
        if let Some(e) = t.get("env") {
            p["env"] = e.clone();
        }
        let r = a.request("terminal/create", p);
        a.last = r.clone();
        report(a, "terminal");
        let tid = r.pointer("/result/terminalId").and_then(Value::as_str).map(str::to_string)?;
        if step.get("wait").and_then(Value::as_bool).unwrap_or(true) {
            let w = a.request("terminal/wait_for_exit", json!({"sessionId": sid, "terminalId": tid}));
            a.last = w;
            report(a, "exit");
        }
        if step.get("output").and_then(Value::as_bool).unwrap_or(true) {
            let o = a.request("terminal/output", json!({"sessionId": sid, "terminalId": tid}));
            a.last = o;
            report(a, "output");
        }
        if step.get("release").and_then(Value::as_bool).unwrap_or(true) {
            a.request("terminal/release", json!({"sessionId": sid, "terminalId": tid}));
        }
    } else if let Some(p) = step.get("permission") {
        let tool_id = p.get("tool_id").cloned().unwrap_or(json!("t"));
        let mut tc = p.get("tool_call").cloned().unwrap_or(json!({}));
        tc["toolCallId"] = tool_id;
        // `options` overrides the option list; `no_wait` sends the request and goes on
        // (several requests pending at once; the answers are logged via FAKE_ACP_LOG).
        let options = p.get("options").cloned().unwrap_or(json!([
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "always", "name": "Always allow edits in this folder", "kind": "allow_always"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"}]));
        if p.get("no_wait").and_then(Value::as_bool) == Some(true) {
            let id = a.next_id;
            a.next_id += 1;
            a.send(&json!({"jsonrpc":"2.0","id": id, "method": "session/request_permission", "params": {"sessionId": sid, "toolCall": tc, "options": options}}));
            return None;
        }
        let r = a.request("session/request_permission", json!({"sessionId": sid, "toolCall": tc, "options": options}));
        a.last = r.clone();
        report(a, "permission");
        let allowed = r.pointer("/result/outcome/optionId").and_then(Value::as_str).is_some_and(|o| o == "allow" || o == "always");
        if !allowed && p.get("stop_if_rejected").and_then(Value::as_bool).unwrap_or(false) {
            return Some(if a.cancelled { "cancelled".into() } else { "end_turn".into() });
        }
        if allowed && let Some(w) = p.get("then_write_disk") {
            // what Claude Code / Codex do: write the file themselves
            let _ = std::fs::write(s(w, "path"), s(w, "content"));
        }
    } else if let Some(ms) = step.get("sleep_ms").and_then(Value::as_u64) {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
            a.check_cancel();
            if a.cancelled {
                return Some("cancelled".into());
            }
        }
    } else if step.get("wait_cancel").is_some() {
        while !a.cancelled {
            let Some(m) = a.recv() else { std::process::exit(0) };
            if m.get("method").and_then(Value::as_str) == Some("session/cancel") {
                a.cancelled = true;
            }
        }
        return Some("cancelled".into());
    } else if let Some(r) = step.get("raw").and_then(Value::as_str) {
        a.raw(r);
    } else if let Some(n) = step.get("big").and_then(Value::as_u64) {
        let text = "x".repeat(n as usize);
        a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": text}}));
    } else if let Some(c) = step.get("crash").and_then(Value::as_i64) {
        std::process::exit(c as i32);
    } else if step.get("hang").is_some() {
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    } else if let Some(w) = step.get("write_disk") {
        // What Claude Code / Codex do: announce an edit tool call with a diff, write the file
        // themselves, report completion. `claim` replaces the diff's new text (a lie);
        // `announce: false` writes without any tool call.
        let path = s(w, "path");
        let content = s(w, "content");
        let tid = w.get("tool_id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("w-{}", a.next_id));
        a.next_id += 1;
        let announce = w.get("announce").and_then(Value::as_bool).unwrap_or(true);
        let old = std::fs::read_to_string(&path).ok();
        if announce {
            let claimed = w.get("claim").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| content.clone());
            let mut diff = json!({"type": "diff", "path": path, "newText": claimed});
            if let Some(o) = &old {
                diff["oldText"] = json!(o);
            }
            a.update(json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": format!("Edit {}", path.rsplit('/').next().unwrap_or("")),
                "kind": "edit", "status": "in_progress", "locations": [{"path": path}], "content": [diff]}));
        }
        if let Some(d) = w.get("delay_ms").and_then(Value::as_u64) {
            std::thread::sleep(Duration::from_millis(d));
        }
        if w.get("parents").and_then(Value::as_bool) == Some(true)
            && let Some(d) = std::path::Path::new(&path).parent()
        {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(&path, &content);
        if announce {
            a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed"}));
        }
    } else if let Some(d) = step.get("delete_quiet") {
        // Delete without any tool call (what a buggy / hostile agent can do).
        let _ = std::fs::remove_file(s(d, "path"));
    } else if step.get("pid").is_some() {
        a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": format!("agentpid:{}", std::process::id())}}));
    } else if let Some(name) = step.get("has_env").and_then(Value::as_str) {
        // whether this process has the variable (never its value)
        let has = std::env::var_os(name).is_some();
        a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": format!("has_env:{name}:{has}")}}));
    } else if step.get("pwd").is_some() {
        let cwd = std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_default();
        a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": format!("cwd:{cwd}")}}));
    } else if step.get("spawn_detached").is_some() {
        // A child in its own process group (node's `detached: true` does setsid).
        #[cfg(unix)]
        {
            let mut c = std::process::Command::new("/bin/sleep");
            c.arg("1000");
            std::os::unix::process::CommandExt::process_group(&mut c, 0);
            if let Ok(c) = c.spawn() {
                let pid = c.id();
                std::mem::forget(c);
                a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": format!("detached:{pid}")}}));
            }
        }
    } else if let Some(d) = step.get("delete_disk") {
        let path = s(d, "path");
        let tid = format!("d-{}", a.next_id);
        a.next_id += 1;
        a.update(json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": format!("Delete {path}"), "kind": "delete", "status": "in_progress", "locations": [{"path": path}]}));
        let _ = std::fs::remove_file(&path);
        a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed"}));
    } else if let Some(r) = step.get("rename_disk") {
        let (from, to) = (s(r, "from"), s(r, "to"));
        let tid = format!("m-{}", a.next_id);
        a.next_id += 1;
        a.update(json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": format!("Move {from} to {to}"), "kind": "move", "status": "in_progress",
            "locations": [{"path": from}, {"path": to}]}));
        let _ = std::fs::rename(&from, &to);
        a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed"}));
    } else if let Some(u) = step.get("usage") {
        a.update(json!({"sessionUpdate": "usage_update", "used": u.get("used").cloned().unwrap_or(json!(0)), "size": u.get("size").cloned().unwrap_or(json!(0))}));
    } else if let Some(f) = step.get("update_flood") {
        // Many updates of ONE tool call (progress spam), e.g. hundreds per second.
        let n = f.get("count").and_then(Value::as_u64).unwrap_or(1);
        let tid = f.get("id").and_then(Value::as_str).unwrap_or("flood").to_string();
        let per_ms = f.get("pause_every").and_then(Value::as_u64).unwrap_or(0);
        a.update(json!({"sessionUpdate": "tool_call", "toolCallId": tid, "title": "Searching", "kind": "search", "status": "in_progress"}));
        for i in 0..n {
            a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "title": format!("Searching ({i})")}));
            a.update(json!({"sessionUpdate": "tool_call", "toolCallId": format!("{tid}-r{i}"), "title": format!("Read {i}"), "kind": "read", "status": "completed",
                "locations": [{"path": format!("{}{}", s(f, "path_prefix"), i % 40)}]}));
            if per_ms > 0 && i % per_ms == per_ms - 1 {
                std::thread::sleep(Duration::from_millis(1));
                a.check_cancel();
                if a.cancelled {
                    return Some("cancelled".into());
                }
            }
        }
        a.update(json!({"sessionUpdate": "tool_call_update", "toolCallId": tid, "status": "completed"}));
    } else if let Some(st) = step.get("stop").and_then(Value::as_str) {
        return Some(st.to_string());
    } else if step.get("spawn_child").is_some() {
        #[cfg(unix)]
        if let Ok(c) = std::process::Command::new("/bin/sleep").arg("1000").spawn() {
            let pid = c.id();
            std::mem::forget(c);
            a.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text": format!("child:{pid}")}}));
        }
    }
    None
}

/// Tell the client (as a message) what a request returned: tests read it back.
fn report(a: &mut Agent, what: &str) {
    let v = a.last.clone();
    let text = match v.get("error") {
        Some(e) => format!("[{what}] ERROR {}", e.get("message").and_then(Value::as_str).unwrap_or("")),
        None => format!("[{what}] OK {}", v.get("result").cloned().unwrap_or(Value::Null)),
    };
    a.update(json!({"sessionUpdate":"agent_message_chunk","messageId": format!("report-{}", a.next_id), "content":{"type":"text","text": text}}));
}
