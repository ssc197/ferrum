//! A fake `claude` for tests: speaks Claude Code's stream-JSON protocol on stdin / stdout,
//! driven by a script (`FAKE_CLAUDE_SCRIPT`, a JSON file). It records its argv and every
//! line it receives to `FAKE_CLAUDE_LOG` (JSON lines) when set.
//!
//! Script:
//! ```json
//! { "init": "ok" | "error" | "silent" | {"exit": 3},
//!   "set_mode": "ok" | "error",
//!   "turns": [ [step, ...], ... ] }
//! ```
//! The n-th user message runs `turns[n]` (`resume_turns[n]` in a process started with
//! `--resume`, when given) (beyond the list: a reply "OK"). Steps:
//! `{"emit": <line>}` (`$SID` / `$CWD` substituted in strings), `{"text": "OK"}` (stream
//! events + the complete message), `{"ask": <can_use_tool request>, "id": "r1",
//! "allow": [steps], "deny": [steps]}` (waits for the answer), `{"cancel_ask": "r1"}`,
//! `{"wait_interrupt": [steps]}` (waits for an interrupt, then runs the steps, by default an
//! interrupted result), `{"write": {"path", "content"}}`, `{"exit": code}`. A turn
//! without its own `result` line ends with a success result.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

struct Fake {
    sid: String,
    cwd: String,
    script: Value,
    turn: usize,
    /// A step waiting for input: (kind, data, the rest of the turn).
    waiting: Option<(Wait, Vec<Value>)>,
    log: Option<std::fs::File>,
    out: std::io::Stdout,
    result_sent: bool,
    msg: u64,
    /// Started with `--resume` (uses `resume_turns` when the script has them).
    resumed: bool,
}

enum Wait {
    Ask { id: String, allow: Vec<Value>, deny: Vec<Value> },
    Interrupt(Vec<Value>),
}

fn subst(v: &Value, sid: &str, cwd: &str) -> Value {
    match v {
        Value::String(s) => Value::String(s.replace("$SID", sid).replace("$CWD", cwd)),
        Value::Array(a) => Value::Array(a.iter().map(|x| subst(x, sid, cwd)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), subst(x, sid, cwd))).collect()),
        other => other.clone(),
    }
}

impl Fake {
    fn emit(&mut self, v: Value) {
        let v = subst(&v, &self.sid, &self.cwd);
        if v.get("type").and_then(Value::as_str) == Some("result") {
            self.result_sent = true;
        }
        let _ = writeln!(self.out, "{v}");
        let _ = self.out.flush();
    }

    fn log(&mut self, v: Value) {
        if let Some(f) = self.log.as_mut() {
            let _ = writeln!(f, "{v}");
        }
    }

    fn steps(&mut self, mut steps: Vec<Value>) {
        while !steps.is_empty() {
            let s = steps.remove(0);
            if let Some(v) = s.get("emit") {
                self.emit(v.clone());
            } else if let Some(t) = s.get("text").and_then(Value::as_str) {
                self.msg += 1;
                let id = format!("msg_{}", self.msg);
                self.emit(json!({"type":"stream_event","event":{"type":"message_start","message":{"id":id}},"parent_tool_use_id":null,"session_id":"$SID"}));
                for part in t.split_inclusive(' ') {
                    self.emit(json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":part}},"parent_tool_use_id":null,"session_id":"$SID"}));
                }
                self.emit(json!({"type":"assistant","message":{"id":id,"role":"assistant","content":[{"type":"text","text":t}],
                    "usage":{"input_tokens":10,"cache_read_input_tokens":100,"output_tokens":5}},"parent_tool_use_id":null,"session_id":"$SID"}));
            } else if let Some(ask) = s.get("ask") {
                let id = s.get("id").and_then(Value::as_str).unwrap_or("r1").to_string();
                let list = |k: &str| s.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                let (allow, deny) = (list("allow"), list("deny"));
                self.emit(json!({"type":"control_request","request_id":id,"request":ask}));
                self.waiting = Some((Wait::Ask { id, allow, deny }, steps));
                return;
            } else if let Some(id) = s.get("cancel_ask").and_then(Value::as_str) {
                self.emit(json!({"type":"control_cancel_request","request_id":id}));
            } else if let Some(then) = s.get("wait_interrupt").and_then(Value::as_array) {
                self.waiting = Some((Wait::Interrupt(then.clone()), steps));
                return;
            } else if let Some(w) = s.get("write") {
                let p = std::path::Path::new(&self.cwd).join(w.get("path").and_then(Value::as_str).unwrap_or("out.txt"));
                let _ = std::fs::write(p, w.get("content").and_then(Value::as_str).unwrap_or(""));
            } else if let Some(c) = s.get("exit").and_then(Value::as_i64) {
                let _ = self.out.flush();
                std::process::exit(c as i32);
            }
        }
        if !self.result_sent {
            self.emit(json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","result":"","session_id":"$SID",
                "total_cost_usd":0.001,"usage":{"input_tokens":10,"output_tokens":5},"modelUsage":{"fake-model":{"contextWindow":200000}}}));
        }
    }

    fn on_line(&mut self, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return };
        self.log(json!({ "in": v }));
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "control_request" => {
                let rid = v.get("request_id").cloned().unwrap_or(Value::Null);
                let sub = v.pointer("/request/subtype").and_then(Value::as_str).unwrap_or("");
                match sub {
                    "initialize" => match self.script.get("init").cloned().unwrap_or(json!("ok")) {
                        Value::String(s) if s == "silent" => {}
                        Value::String(s) if s == "error" => self.emit(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"initialize failed"}})),
                        Value::Object(o) if o.contains_key("exit") => std::process::exit(o["exit"].as_i64().unwrap_or(1) as i32),
                        _ => self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{
                            "models":[{"value":"default","displayName":"Default"},{"value":"haiku","displayName":"Haiku"}],
                            "commands":[{"name":"compact","description":"x"}],
                            "account":{"email":"fake@example.invalid"},
                            "current_permission_mode":"default"}}})),
                    },
                    "set_permission_mode" | "set_model" => {
                        let mode = self.script.get("set_mode").and_then(Value::as_str).unwrap_or("ok");
                        if mode == "error" {
                            self.emit(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"Cannot set permission mode"}}));
                        } else {
                            self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{}}}));
                            if sub == "set_permission_mode" {
                                let m = v.pointer("/request/mode").cloned().unwrap_or(Value::Null);
                                self.emit(json!({"type":"system","subtype":"status","status":null,"permissionMode":m,"session_id":"$SID"}));
                            }
                        }
                    }
                    "interrupt" => {
                        self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"still_queued":[]}}}));
                        if let Some((w, _rest)) = self.waiting.take() {
                            let then = match w {
                                Wait::Interrupt(t) if !t.is_empty() => t,
                                _ => vec![json!({"emit":{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["[Request interrupted by user]"],"session_id":"$SID"}})],
                            };
                            self.steps(then);
                        }
                    }
                    _ => self.emit(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"unsupported"}})),
                }
            }
            "control_response" => {
                let rid = v.pointer("/response/request_id").and_then(Value::as_str).unwrap_or("").to_string();
                let allow = v.pointer("/response/response/behavior").and_then(Value::as_str) == Some("allow");
                if let Some((Wait::Ask { id, allow: a, deny: d }, rest)) = self.waiting.take() {
                    if id == rid {
                        let mut s = if allow { a } else { d };
                        s.extend(rest);
                        self.steps(s);
                    } else {
                        self.waiting = Some((Wait::Ask { id, allow: a, deny: d }, rest));
                    }
                }
            }
            "user" => {
                let key = if self.resumed && self.script.get("resume_turns").is_some() { "resume_turns" } else { "turns" };
                let turns = self.script.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
                let steps = turns.get(self.turn).and_then(Value::as_array).cloned().unwrap_or_else(|| vec![json!({"text":"OK"})]);
                self.turn += 1;
                self.result_sent = false;
                if self.turn == 1 {
                    self.emit(json!({"type":"system","subtype":"init","session_id":"$SID","cwd":"$CWD","model":"fake-model","permissionMode":"default",
                        "claude_code_version":"0.0.0-fake","tools":["Read","Edit","Bash"],"mcp_servers":[],"uuid":"u"}));
                }
                self.steps(steps);
            }
            _ => {}
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let sid = after("--session-id").or_else(|| after("--resume")).unwrap_or_else(|| "no-session".into());
    let script = std::env::var("FAKE_CLAUDE_SCRIPT")
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(json!({}));
    let log = std::env::var("FAKE_CLAUDE_LOG").ok().and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let mut f = Fake { sid, cwd, script, turn: 0, waiting: None, log, out: std::io::stdout(), result_sent: false, msg: 0, resumed: args.iter().any(|a| a == "--resume") };
    f.log(json!({ "argv": args, "pid": std::process::id() }));
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        f.on_line(line.trim_end());
    }
}
