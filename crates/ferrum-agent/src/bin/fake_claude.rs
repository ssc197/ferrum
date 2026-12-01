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
//!   "commands": [{name, description, argumentHint, builtin}],  // initialize's commands
//!   "usage": <get_usage answer> | "error", "status": <get_status answer> | "error",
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
    /// `system/init` `mcp_servers`.
    mcp_servers: Vec<Value>,
    /// The permission mode it is in (`--permission-mode`, then `set_permission_mode`).
    mode: String,
}

enum Wait {
    Ask { id: String, allow: Vec<Value>, deny: Vec<Value> },
    Interrupt(Vec<Value>),
    /// Until a user message arrives in the running turn (steering): then these steps.
    Steer(Vec<Value>),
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
                let usage = match self.used() {
                    // the deterministic token model: the context grows by `per_turn` a turn
                    Some((used, _)) => json!({"input_tokens": used.saturating_sub(5), "cache_read_input_tokens": 0, "output_tokens": 5}),
                    None => json!({"input_tokens":10,"cache_read_input_tokens":100,"output_tokens":5}),
                };
                self.emit(json!({"type":"assistant","message":{"id":id,"role":"assistant","content":[{"type":"text","text":t}],
                    "usage":usage},"parent_tool_use_id":null,"session_id":"$SID"}));
            } else if let Some(ask) = s.get("ask") {
                let id = s.get("id").and_then(Value::as_str).unwrap_or("r1").to_string();
                let list = |k: &str| s.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                let (allow, deny) = (list("allow"), list("deny"));
                self.emit(json!({"type":"control_request","request_id":id,"request":ask}));
                self.waiting = Some((Wait::Ask { id, allow, deny }, steps));
                return;
            } else if let Some(id) = s.get("cancel_ask").and_then(Value::as_str) {
                self.emit(json!({"type":"control_cancel_request","request_id":id}));
            } else if let Some(then) = s.get("wait_steer").and_then(Value::as_array) {
                self.waiting = Some((Wait::Steer(then.clone()), steps));
                return;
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
            let window = self.used().map(|u| u.1).unwrap_or(200_000);
            self.emit(json!({"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","result":"","session_id":"$SID",
                "total_cost_usd":0.001,"usage":{"input_tokens":10,"output_tokens":5},"modelUsage":{"fake-model":{"contextWindow":window}}}));
        }
    }

    /// The script's token model (`"usage": {"base", "per_turn", "window"}`): (context used
    /// after the turns so far, the window). `None`: the old fixed numbers.
    fn used(&self) -> Option<(u64, u64)> {
        let u = self.script.get("usage")?;
        let n = |k: &str, d: u64| u.get(k).and_then(Value::as_u64).unwrap_or(d);
        let window = n("window", 200_000);
        Some(((n("base", 20_000) + n("per_turn", 10_000) * self.turn as u64).min(window), window))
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
                            "commands":self.script.get("commands").cloned().unwrap_or(json!([{"name":"compact","description":"Clear the conversation history but keep a summary","argumentHint":"<optional instructions>","builtin":true},{"name":"review","description":"Review the diff (project)","argumentHint":""},{"name":"pdf","description":"Fill PDF forms (skill)","argumentHint":""}])),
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
                                if let Some(s) = m.as_str() {
                                    self.mode = s.to_string();
                                }
                                self.emit(json!({"type":"system","subtype":"status","status":null,"permissionMode":m,"session_id":"$SID"}));
                            }
                        }
                    }
                    // live changes (Agent Customizations): accepted; the request is in the log
                    "mcp_set_servers" | "mcp_reconnect" | "apply_flag_settings" => {
                        if self.script.get("live").and_then(Value::as_str) == Some("error") {
                            self.emit(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"not now"}}));
                        } else {
                            let names: Vec<Value> = v.pointer("/request/servers").and_then(Value::as_object).map(|m| m.keys().map(|k| json!(k)).collect()).unwrap_or_default();
                            self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{"added":names,"removed":[],"errors":{}}}}));
                        }
                    }
                    // the context meter (the SDK's `get_context_usage`): only with a token model
                    "get_context_usage" if self.used().is_some() => {
                        let (used, window) = self.used().unwrap_or((0, 1));
                        self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{
                            "categories":[],"totalTokens":used,"maxTokens":window,"rawMaxTokens":window,"percentage":used * 100 / window.max(1),
                            "gridRows":[],"model":"fake-model","memoryFiles":[]}}}));
                    }
                    // `/usage` and `/status` (control requests of the CLI 2.1.333): the
                    // script's `"usage"` / `"status"` answers (`"error"`: an error answer)
                    "get_usage" | "get_status" => {
                        let key = if sub == "get_usage" { "usage" } else { "status" };
                        let dflt = if sub == "get_usage" {
                            json!({"session":{"total_cost_usd":0.0123,"total_api_duration_ms":4000,"total_duration_ms":9000,"total_lines_added":3,"total_lines_removed":1,"model_usage":{}},
                                "subscription_type":"max","rate_limits_available":true,
                                "rate_limits":{"five_hour":{"utilization":12,"resets_at":"2026-12-01T10:29:59.99+00:00"},"seven_day":{"utilization":68,"resets_at":"2026-12-03T22:59:59.99+00:00"},"extra_usage":{"is_enabled":false}}})
                        } else {
                            json!({"sections":[{"title":"Session","rows":[{"label":"Version","value":"0.0.0-fake"},{"label":"Email","value":"fake@example.invalid"},{"label":"Organization","value":"Fake Org"}]},{"title":"Environment","rows":[{"label":"Model","value":"fake-model"}]}]})
                        };
                        match self.script.get(key).cloned().unwrap_or(dflt) {
                            Value::String(e) if e == "error" => self.emit(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":format!("{sub} is not supported in this context")}})),
                            r => self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":r}})),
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
            "user" if matches!(self.waiting, Some((Wait::Steer(_), _))) => {
                // a message into the running turn: answered in the same turn
                if let Some((Wait::Steer(then), rest)) = self.waiting.take() {
                    let t = v.pointer("/message/content/0/text").and_then(Value::as_str).unwrap_or("").to_string();
                    let p = v.get("priority").and_then(Value::as_str).unwrap_or("none").to_string();
                    let mut s = vec![json!({"text": format!("steered:{t} priority:{p} ")})];
                    s.extend(then);
                    s.extend(rest);
                    self.steps(s);
                }
            }
            "user" if v.pointer("/message/content/0/text").and_then(Value::as_str).is_some_and(|t| t.starts_with("Write handoff notes")) => {
                // Ferrum's handoff-notes request: answered with the script's `"notes"` (does
                // not use up a scripted turn); the mode it arrived in is logged
                let mode = self.mode.clone();
                self.log(json!({ "notes_request_mode": mode }));
                self.result_sent = false;
                let notes = self.script.get("notes").and_then(Value::as_str).unwrap_or("Goal: finish the parser. Decided: keep the lexer. Next: write tests.").to_string();
                self.steps(vec![json!({ "text": notes })]);
            }
            "user" => {
                let key = if self.resumed && self.script.get("resume_turns").is_some() { "resume_turns" } else { "turns" };
                let turns = self.script.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
                let steps = turns.get(self.turn).and_then(Value::as_array).cloned().unwrap_or_else(|| vec![json!({"text":"OK"})]);
                self.turn += 1;
                self.result_sent = false;
                if self.turn == 1 {
                    self.emit(json!({"type":"system","subtype":"init","session_id":"$SID","cwd":"$CWD","model":"fake-model","permissionMode":self.mode.clone(),
                        "claude_code_version":"0.0.0-fake","tools":["Read","Edit","Bash"],"mcp_servers":self.mcp_servers.clone(),
                        "slash_commands":["compact","review","pdf"],"skills":["pdf"],"uuid":"u"}));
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
  --bare                                Minimal mode. Explicitly provide context via:
                                        --system-prompt[-file],
                                        --append-system-prompt[-file], --add-dir
  --disallowedTools, --disallowed-tools <tools...>
  --include-partial-messages            Include partial message chunks
  --mcp-config <configs...>             Load MCP servers from JSON files or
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
        ["mcp", ..] | ["plugin", ..] => {
            std::process::exit(cli::run(&argv0, &a));
        }
        ["-p", ..] if after("--output-format").as_deref() == Some("json") => {
            // print mode (the Claude Code routines Refresh): argv and cwd to
            // `<argv0>.print.log`, the script's `"print"` text (else an empty list) as the
            // `--output-format json` result
            let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{argv0}.print.log")) {
                let _ = writeln!(f, "{}", json!({"argv": args, "cwd": cwd}));
            }
            let result = script.get("print").and_then(Value::as_str).unwrap_or("[]");
            println!("{}", json!({"type": "result", "subtype": "success", "is_error": false, "result": result, "total_cost_usd": 0.004}));
            return;
        }
        _ => {}
    }
    let log_path = std::env::var("FAKE_CLAUDE_LOG").ok().or_else(|| default_script.then(|| format!("{argv0}.log")));
    let log = log_path.and_then(|p| std::fs::OpenOptions::new().create(true).append(true).open(p).ok());
    let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
    let mut f = Fake { sid, cwd, script, turn: 0, waiting: None, log, out: std::io::stdout(), result_sent: false, msg: 0, resumed: args.iter().any(|a| a == "--resume"), mcp_servers: Vec::new(), mode: after("--permission-mode").map(|m| if m == "manual" { "default".to_string() } else { m }).unwrap_or_else(|| "default".into()) };
    f.log(json!({ "argv": args, "pid": std::process::id() }));
    // the MCP servers Ferrum passed (`--mcp-config <file>`): logged, and reported in
    // `system/init` (a name containing "fail" as failed)
    if let Some(p) = after("--mcp-config") {
        let cfg: Value = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        // env / header VALUES are never logged (a test run without its own HOME passes the
        // user's real servers): names only
        let mut shown = cfg.clone();
        if let Some(m) = shown.get_mut("mcpServers").and_then(Value::as_object_mut) {
            for d in m.values_mut() {
                for k in ["env", "headers"] {
                    if let Some(o) = d.get_mut(k).and_then(Value::as_object_mut) {
                        for v in o.values_mut() {
                            *v = json!("<redacted>");
                        }
                    }
                }
            }
        }
        f.log(json!({ "mcp_config": shown, "mcp_config_path": p }));
        f.mcp_servers = cfg
            .get("mcpServers")
            .and_then(Value::as_object)
            .map(|m| m.keys().map(|k| json!({"name": k, "status": if k.contains("fail") { "failed" } else { "connected" }})).collect())
            .unwrap_or_default();
    }
    // Ferrum's launch settings (`--settings <file>`): logged as read
    if let Some(p) = after("--settings").filter(|s| !s.trim_start().starts_with('{')) {
        let doc: Value = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
        f.log(json!({ "settings_file": doc, "settings_path": p }));
    }
    // the appended system prompt (Ferrum's "Load this project's instructions" file): logged
    if let Some(p) = after("--append-system-prompt-file") {
        let text = std::fs::read_to_string(&p).unwrap_or_default();
        f.log(json!({ "append_system_prompt_file": text, "append_system_prompt_path": p }));
    }
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        f.on_line(line.trim_end());
    }
}

/// `claude mcp …` / `claude plugin …` as the installed CLI's help describes them, against
/// the configuration in `$CLAUDE_CONFIG_DIR` (else `$HOME/.claude` + `$HOME/.claude.json`).
/// Every run is appended to `<argv0>.cli.log` (args, cwd, stdin).
mod cli {
    use serde_json::{Value, json};
    use std::io::{Read, Write};
    use std::path::PathBuf;

    fn dirs() -> (PathBuf, PathBuf) {
        match std::env::var_os("CLAUDE_CONFIG_DIR") {
            Some(d) => (PathBuf::from(&d), PathBuf::from(d).join(".claude.json")),
            None => {
                let h = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
                (h.join(".claude"), h.join(".claude.json"))
            }
        }
    }

    fn load(p: &PathBuf) -> Value {
        std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}))
    }

    fn save(p: &PathBuf, v: &Value) {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, serde_json::to_string_pretty(v).unwrap_or_default());
    }

    fn opt(a: &[&str], f: &str) -> Option<String> {
        a.iter().position(|x| *x == f || (f == "--scope" && *x == "-s")).and_then(|i| a.get(i + 1)).map(|s| s.to_string())
    }

    pub fn run(argv0: &str, a: &[&str]) -> i32 {
        let cwd = std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        let mut stdin = String::new();
        if a.get(1) == Some(&"add-json") && a.get(3) == Some(&"-") {
            let _ = std::io::stdin().read_to_string(&mut stdin);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(format!("{argv0}.cli.log")) {
            let _ = f.write_all(format!("{}\n", json!({"args": a, "cwd": cwd, "stdin": stdin})).as_bytes());
        }
        // `FAKE_CLAUDE_CLI_DELAY_MS`: a slow CLI (progress tests); `FAKE_CLAUDE_CLI_FAIL`: a
        // command whose words contain it fails
        if let Some(ms) = std::env::var("FAKE_CLAUDE_CLI_DELAY_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        if let Ok(w) = std::env::var("FAKE_CLAUDE_CLI_FAIL")
            && !w.is_empty()
            && a.iter().any(|x| *x == w)
        {
            eprintln!("error: {w} failed (fake)");
            return 1;
        }
        let (dir, cj) = dirs();
        let scope = opt(a, "--scope").unwrap_or_else(|| "local".into());
        match a {
            ["mcp", "add-json", name, "-", ..] => {
                let Ok(def) = serde_json::from_str::<Value>(&stdin) else {
                    eprintln!("Invalid JSON");
                    return 1;
                };
                let mut v = load(&cj);
                if scope == "user" {
                    v["mcpServers"][*name] = def;
                } else if scope == "local" {
                    v["projects"][&cwd]["mcpServers"][*name] = def;
                } else {
                    eprintln!("fake: project scope is written by the editor");
                    return 1;
                }
                save(&cj, &v);
                println!("Added stdio MCP server {name} to {scope} config");
                0
            }
            ["mcp", "remove", name, ..] => {
                let mut v = load(&cj);
                let removed = if scope == "user" {
                    v["mcpServers"].as_object_mut().and_then(|m| m.remove(*name)).is_some()
                } else {
                    v["projects"][&cwd]["mcpServers"].as_object_mut().and_then(|m| m.remove(*name)).is_some()
                };
                save(&cj, &v);
                if removed {
                    println!("Removed MCP server {name} from {scope} config");
                    0
                } else {
                    eprintln!("No MCP server found with name: {name}");
                    1
                }
            }
            ["mcp", "list"] => {
                eprintln!("fake: mcp list would start servers; Ferrum must never run it");
                2
            }
            ["plugin", "list", "--json"] => {
                let inst = load(&dir.join("plugins/installed_plugins.json"));
                let on = load(&dir.join("settings.json"));
                let list: Vec<Value> = inst["plugins"]
                    .as_object()
                    .map(|m| m.iter().map(|(id, e)| json!({"id": id, "scope": e[0]["scope"], "enabled": on["enabledPlugins"][id].as_bool().unwrap_or(false), "version": e[0]["version"]})).collect())
                    .unwrap_or_default();
                println!("{}", Value::Array(list));
                0
            }
            ["plugin", "install", id, ..] => {
                if id.starts_with("fail") {
                    eprintln!("Plugin {id} not found in any marketplace");
                    return 1;
                }
                let p = dir.join("plugins/installed_plugins.json");
                let mut inst = load(&p);
                inst["version"] = json!(2);
                inst["plugins"][*id] = json!([{"scope": scope, "version": "1.0.0", "installPath": dir.join("plugins/cache").join(id).to_string_lossy(), "projectPath": if scope == "user" { Value::Null } else { json!(cwd) }}]);
                save(&p, &inst);
                let s = dir.join("settings.json");
                let mut on = load(&s);
                on["enabledPlugins"][*id] = json!(true);
                save(&s, &on);
                println!("Installing plugin {id}...\n✔ Successfully installed plugin: {id} (scope: {scope})");
                0
            }
            ["plugin", "uninstall", id, ..] => {
                let p = dir.join("plugins/installed_plugins.json");
                let mut inst = load(&p);
                let had = inst["plugins"].as_object_mut().and_then(|m| m.remove(*id)).is_some();
                save(&p, &inst);
                println!("{}", if had { "✔ Uninstalled" } else { "not installed" });
                if had { 0 } else { 1 }
            }
            ["plugin", verb @ ("enable" | "disable"), id, ..] => {
                let s = dir.join("settings.json");
                let mut on = load(&s);
                on["enabledPlugins"][*id] = json!(*verb == "enable");
                save(&s, &on);
                println!("✔ {verb}d {id}");
                0
            }
            ["plugin", "marketplace", "add", src, ..] => {
                let p = dir.join("plugins/known_marketplaces.json");
                let mut m = load(&p);
                let name = src.rsplit('/').next().unwrap_or(src).to_string();
                m[&name] = json!({"source": {"source": "github", "repo": src}});
                save(&p, &m);
                println!("✔ Successfully added marketplace: {name}");
                0
            }
            ["plugin", "marketplace", "remove", name, ..] => {
                let p = dir.join("plugins/known_marketplaces.json");
                let mut m = load(&p);
                if let Some(o) = m.as_object_mut() {
                    o.remove(*name);
                }
                save(&p, &m);
                0
            }
            ["plugin", "marketplace", "list", ..] => {
                println!("{}", load(&dir.join("plugins/known_marketplaces.json")));
                0
            }
            ["plugin", "update", id, ..] => {
                // the version the marketplace copy names (else unchanged)
                let p = dir.join("plugins/installed_plugins.json");
                let mut inst = load(&p);
                let (name, mk) = id.split_once('@').unwrap_or((id, ""));
                let mkt = load(&dir.join("plugins/marketplaces").join(mk).join(".claude-plugin/marketplace.json"));
                let latest = mkt["plugins"].as_array().and_then(|a| a.iter().find(|x| x["name"] == *name)).and_then(|x| x["version"].as_str()).map(str::to_string);
                match (latest, inst["plugins"][*id][0].is_object()) {
                    (Some(v), true) => {
                        inst["plugins"][*id][0]["version"] = json!(v);
                        save(&p, &inst);
                        println!("✔ Plugin {id} updated to {v}. Restart to apply.");
                    }
                    _ => println!("✔ {id} is already at the latest version"),
                }
                0
            }
            ["plugin", "marketplace", "update", ..] => {
                println!("✔ up to date");
                0
            }
            _ => {
                eprintln!("fake claude: unknown command {}", a.join(" "));
                1
            }
        }
    }
}
