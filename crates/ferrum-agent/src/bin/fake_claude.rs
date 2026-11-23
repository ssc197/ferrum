//! A fake `claude` for tests: speaks Claude Code's stream-JSON protocol on stdin / stdout,
//! driven by a script (`FAKE_CLAUDE_SCRIPT`, a JSON file; default `<argv0>.json`, so a
//! `claude` link on a test's PATH finds its script). It records its argv and every line it
//! receives to `FAKE_CLAUDE_LOG` (JSON lines; default `<argv0>.log` when the script is the
//! default one). The probes Ferrum runs answer like 2.1.329: `--help` (the options the
//! bridge needs; the script's `"help"` replaces the text), `--version`, `auth --help`,
//! `auth status --json` (`"logged_in": false` in the script: signed out).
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
//! interrupted result), `{"write": {"path", "content"}}` (written without any tool call),
//! `{"exit": code}`, lifecycle probes `{"pid": true}` / `{"pwd": true}` / `{"parent": true}`
//! (text `agentpid:N` / `cwd:P` / `parent:<program that started it>`), `{"spawn_child": true}` / `{"spawn_detached": true}` (a `sleep` child, the
//! latter in its own process group; text `child:N` / `detached:N`), `{"hang": true}` (stops
//! reading stdin forever: a stalled CLI that never sees EOF). A turn without its own
//! `result` line ends with a success result.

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
            } else if let Some(n) = s.get("flood").and_then(Value::as_u64) {
                // n streamed text deltas of one message
                self.msg += 1;
                let id = format!("msg_{}", self.msg);
                self.emit(json!({"type":"stream_event","event":{"type":"message_start","message":{"id":id}},"parent_tool_use_id":null}));
                for i in 0..n {
                    self.emit(json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":format!("{} ", i % 10)}},"parent_tool_use_id":null}));
                }
            } else if s.get("pid").is_some() {
                steps.insert(0, json!({"text": format!("agentpid:{} ", std::process::id())}));
            } else if s.get("pwd").is_some() {
                steps.insert(0, json!({"text": format!("cwd:{} ", self.cwd)}));
            } else if s.get("parent").is_some() {
                // who started this process: the name of the parent's program (the agent
                // reaper: `ferrum` locally, `ferrum-server` inside a remote host)
                let ppid = std::fs::read_to_string("/proc/self/stat").ok().and_then(|t| t.rsplit(')').next().and_then(|r| r.split_whitespace().nth(1).map(str::to_string))).unwrap_or_default();
                let exe = std::fs::read_link(format!("/proc/{ppid}/exe")).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
                steps.insert(0, json!({"text": format!("parent:{exe} ")}));
            } else if s.get("spawn_child").is_some() || s.get("spawn_detached").is_some() {
                let mut c = std::process::Command::new("/bin/sleep");
                c.arg("1000");
                #[cfg(unix)]
                if s.get("spawn_detached").is_some() {
                    std::os::unix::process::CommandExt::process_group(&mut c, 0);
                }
                if let Ok(c) = c.spawn() {
                    let tag = if s.get("spawn_detached").is_some() { "detached" } else { "child" };
                    steps.insert(0, json!({"text": format!("{tag}:{} ", c.id())}));
                    std::mem::forget(c);
                }
            } else if s.get("hang").is_some() {
                let _ = self.out.flush();
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(3600));
                }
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

/// What `claude --help` of 2.1.329 lists for the options the bridge uses.
const HELP: &str = "Usage: claude [options] [command] [prompt]

Options:
  --add-dir <directories...>            More directories Claude can access
  --append-system-prompt <prompt>       Add text to the end of the default
  --disallowedTools, --disallowed-tools <tools...>
  --include-partial-messages            Include partial message chunks
  --model <model>                       Model for the current session
  --output-format <format>              Output format (only works with --print)
  --permission-mode <mode>              Permission mode to use for the session
                                        (choices: \"acceptEdits\", \"auto\",
                                        \"bypassPermissions\", \"manual\",
                                        \"dontAsk\", \"plan\")
  --permission-prompts <target>         Who answers permission prompts
  --session-id <uuid>                   Use a specific session ID
  --setting-sources <sources>           Comma-separated list of setting sources
  --settings <file-or-json>             Settings file or JSON string to load
  --strict-mcp-config                   Only use MCP servers from --mcp-config
Commands:
  auth                                  Manage authentication
";

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let after = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let sid = after("--session-id").or_else(|| after("--resume")).unwrap_or_else(|| "no-session".into());
    let argv0 = std::env::args().next().unwrap_or_default();
    let default_script = std::env::var_os("FAKE_CLAUDE_SCRIPT").is_none();
    let script_path = std::env::var("FAKE_CLAUDE_SCRIPT").unwrap_or_else(|_| format!("{argv0}.json"));
    let script = std::fs::read_to_string(&script_path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}));
    // the probes Ferrum runs (detection, features)
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    match a.as_slice() {
        ["--help"] => {
            print!("{}", script.get("help").and_then(Value::as_str).unwrap_or(HELP));
            return;
        }
        ["--version"] => {
            println!("{} (Claude Code)", script.get("version").and_then(Value::as_str).unwrap_or("2.1.329"));
            return;
        }
        ["auth", "--help"] => {
            println!("Usage: claude auth [options] [command]\n\nCommands:\n  login\n  logout\n  status");
            return;
        }
        ["auth", "login", ..] => {
            // The user's own sign-in, run in a terminal (Ferrum's welcome): `"login": "ok"`
            // (default) signs in (the script then reports signed in), `"fail"` exits 1,
            // `"wait"` waits for a line on stdin first (a sign-in the user can abandon).
            // Each run is appended to `<argv0>.login.log` with its working directory.
            let how = script.get("login").and_then(Value::as_str).unwrap_or("ok").to_string();
            let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{argv0}.login.log")) {
                let _ = writeln!(f, "auth login cwd={cwd} args={}", args.join(" "));
            }
            println!("Opening the browser to sign in...");
            if how == "wait" {
                let mut line = String::new();
                let _ = std::io::stdin().lock().read_line(&mut line);
            }
            if how == "fail" {
                eprintln!("Login failed.");
                std::process::exit(1);
            }
            let mut s = script.clone();
            s["logged_in"] = json!(true);
            let _ = std::fs::write(&script_path, s.to_string());
            println!("Login successful.");
            return;
        }
        ["auth", "status", ..] => {
            println!("{}", json!({"loggedIn": script.get("logged_in").and_then(Value::as_bool).unwrap_or(true)}));
            return;
        }
        _ => {}
    }
    let log_path = std::env::var("FAKE_CLAUDE_LOG").ok().or_else(|| default_script.then(|| format!("{argv0}.log")));
    let log = log_path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let mut f = Fake { sid, cwd, script, turn: 0, waiting: None, log, out: std::io::stdout(), result_sent: false, msg: 0, resumed: args.iter().any(|a| a == "--resume") };
    f.log(json!({ "argv": args, "pid": std::process::id() }));
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        f.on_line(line.trim_end());
    }
}
