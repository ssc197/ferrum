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
//! reading stdin forever: a stalled CLI that never sees EOF), `{"sleep_ms": n}` (waits n ms,
//! at most 60 s, reading nothing). A turn without its own `result` line ends with a success
//! result. The script's top-level `"by_text": {"<message>": [steps]}`: a user message whose
//! text is exactly a key plays those steps instead of `turns[n]` (it still counts as a turn).
//! `"unique_rids": true`: the `mcp_message` request ids are `mcp-<pid>-<n>` (processes of
//! several chats write one log). `"init_delay_ms": n`: each process answers `initialize` n ms
//! late (a session that takes a while to start).
//!
//! MCP on the control channel (the servers Ferrum hosts as SDK-type servers).
//! Each step sends one `mcp_message` control request (request ids `mcp-<n>`, logged as
//! `{"mcp_sent": {rid, server, id}}`) and waits for its control response, which ends the
//! wait with the text `mcp:<compact mcp_response>` (`mcp:control_error` for an error
//! response). No response within 60 s: the text `mcp:timeout`. Members of every such step:
//! `"server"` (default `ferrum`), `"id"` (the JSON-RPC id; default a counter), `"tool_use":
//! "<id>"` (an `mcp_call` only: the CLI's `tool_use` of `mcp__<server>__<name>` is emitted
//! first and its `tool_result`, the MCP result's content, when the answer comes), `"nowait":
//! true` (send and go on; the answer is only logged), `"quiet": true` (no text).
//! - `{"mcp_initialize": true}`, `{"mcp_tools_list": true}`, `{"mcp_call": {"name": "fetch",
//!   "arguments": {...}}, "id": 7}`;
//! - `{"mcp_raw": <any JSON>, "server": "<name>"}`: exactly that as `message`
//!   (`"omit_message": true`: a request without a `message` member);
//! - `{"mcp_deep": n}`: a `tools/call` whose `params` nest `n` objects (built as text, so it
//!   can be deeper than any JSON parser takes);
//! - `{"mcp_cancel": 7}`: `notifications/cancelled` `{requestId: 7}` (does not wait);
//!   `{"ctl_cancel": 7}`: `control_cancel_request` for the `mcp_message` whose JSON-RPC id
//!   is 7 (type included: `7` is not `"7"`; logged as `{"ctl_cancel_sent": rid}`).
//!
//! The script's top-level `"mcp_handshake": "early"` (the default when the `initialize`
//! control request names `sdkMcpServers`) or `"none"`: early, before answering the
//! `initialize` it sends `initialize`, `notifications/initialized` and `tools/list` for each
//! named server and waits for each answer (logged; `{"init_answered": true}` follows);
//! `system/init` then lists each as `{"name", "status", "source": "sdk"}`: `connected`, or
//! `failed` when the answer to its `initialize` or `tools/list` was an error (a control
//! error or an MCP error) or did not come in time. `"mcp_handshake_id": x` gives that
//! `initialize` the JSON-RPC id `x` (a test breaks the handshake with an id Ferrum refuses).
//!
//! The local Vault address: a real HTTP/1.1 request to the
//! address in this process's OWN `FERRUM_VAULT_URL` (so a test proves the variable reached
//! it), only ever to `127.0.0.1`; the log gets `{"http": {"status", "headers", "body"}}` or
//! `{"http": {"error": "no variable" | "refused" | "closed"}}` and never the address; the
//! turn shows the text `http:<status> <body>` (`http:<error>`; none with `"quiet": true`).
//! - `{"http": {"method", "path", "headers", "body", "read_timeout_ms"}}`: `<method>
//!   <the address's path><path> HTTP/1.1`, `Host: 127.0.0.1:<port>`, the script's headers
//!   (`[[name, value], ...]`) in order, `Content-Length` when there is a body and the headers
//!   name none; nothing else. The answer is read until the server closes (at most
//!   `read_timeout_ms`, default 30 s);
//! - `{"http_raw": "<bytes>"}` (a hostile client): exactly these bytes, `{URLPATH}` replaced
//!   by the address's path (`/k/<token>`) and `{HOSTPORT}` by `127.0.0.1:<port>`;
//! - `{"http_close_after_ms": n, "http": {...}}`: sends the request, waits n ms (at most
//!   60 s) and closes before reading an answer (logged `{"http": {"closed_after_ms": n}}`).
//!
//! At start the fake logs its environment variable NAMES (`env_names`) and, for each entry
//! of `FAKE_CLAUDE_ENV_NEEDLES` (a `;`-separated list given by the test), whether any
//! environment value contains it (`env_needles`, booleans in order). Values are never
//! written.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long an MCP step waits for its answer.
const MCP_TIMEOUT: Duration = Duration::from_secs(60);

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
    /// The SDK-type servers the `initialize` control request named.
    sdk_servers: Vec<String>,
    /// `mcp_message` request ids sent so far: the last one's number.
    mcp_n: u64,
    /// The JSON-RPC id counter of MCP steps without their own `"id"`.
    mcp_next: u64,
    /// `mcp_message` request ids still unanswered.
    mcp_sent: HashSet<String>,
    /// Compact JSON-RPC id of a sent message → its request id (for `ctl_cancel`).
    mcp_ids: HashMap<String, String>,
    /// `mcp_message` request ids of calls that showed the CLI's own tool call → its id.
    tool_uses: HashMap<String, String>,
    /// Handshake requests (`initialize`, `tools/list`) still unanswered: request id → server.
    handshake: HashMap<String, String>,
    /// SDK servers whose handshake got an error or no answer in time (reported `failed`).
    sdk_failed: HashSet<String>,
}

enum Wait {
    Ask { id: String, allow: Vec<Value>, deny: Vec<Value> },
    Interrupt(Vec<Value>),
    /// Until a user message arrives in the running turn (steering): then these steps.
    Steer(Vec<Value>),
    /// Until the control response to `mcp_message` `rid` (or `deadline`).
    Mcp { rid: String, quiet: bool, deadline: Instant },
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
            } else if let Some(rid) = s.get("init_answer") {
                self.answer_init(rid.clone());
            } else if let Some(id) = s.get("ctl_cancel") {
                if let Some(rid) = self.mcp_ids.get(&id.to_string()).cloned() {
                    self.log(json!({ "ctl_cancel_sent": rid }));
                    self.emit(json!({"type":"control_cancel_request","request_id":rid}));
                }
            } else if let Some(id) = s.get("mcp_cancel") {
                let server = s.get("server").and_then(Value::as_str).unwrap_or("ferrum").to_string();
                let text = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id,"reason":"cancelled by the fake"}}).to_string();
                self.mcp_send(&server, Some(&text), None);
            } else if ["mcp_initialize", "mcp_tools_list", "mcp_call", "mcp_raw", "mcp_deep"].iter().any(|k| s.get(*k).is_some()) {
                let server = s.get("server").and_then(Value::as_str).unwrap_or("ferrum").to_string();
                // `"tool_use": "<id>"` on an `mcp_call`: the CLI's own tool call first, as Claude
                // Code shows it (`mcp__<server>__<name>` with the call's arguments)
                let tool_use = s.get("tool_use").and_then(Value::as_str).filter(|_| s.get("mcp_call").is_some()).map(str::to_string);
                if let Some(tu) = &tool_use {
                    let c = &s["mcp_call"];
                    let name = format!("mcp__{server}__{}", c.get("name").and_then(Value::as_str).unwrap_or("fetch"));
                    self.msg += 1;
                    let mid = format!("msg_{}", self.msg);
                    self.emit(json!({"type":"assistant","message":{"id":mid,"role":"assistant","content":[{"type":"tool_use","id":tu,"name":name,"input":c.get("arguments").cloned().unwrap_or(json!({}))}]},"parent_tool_use_id":null,"session_id":"$SID"}));
                }
                let (text, id) = self.mcp_text(&s);
                let rid = self.mcp_send(&server, text.as_deref(), id);
                if s.get("handshake").and_then(Value::as_bool) == Some(true) {
                    self.handshake.insert(rid.clone(), server);
                }
                if let Some(tu) = tool_use {
                    self.tool_uses.insert(rid.clone(), tu);
                }
                if s.get("nowait").and_then(Value::as_bool) != Some(true) {
                    let quiet = s.get("quiet").and_then(Value::as_bool) == Some(true);
                    self.waiting = Some((Wait::Mcp { rid, quiet, deadline: Instant::now() + MCP_TIMEOUT }, steps));
                    return;
                }
            } else if let Some(w) = s.get("write") {
                let p = std::path::Path::new(&self.cwd).join(w.get("path").and_then(Value::as_str).unwrap_or("out.txt"));
                let _ = std::fs::write(p, w.get("content").and_then(Value::as_str).unwrap_or(""));
            } else if let Some(ms) = s.get("sleep_ms").and_then(Value::as_u64) {
                let _ = self.out.flush();
                std::thread::sleep(Duration::from_millis(ms.min(60_000)));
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
            } else if s.get("http").is_some() || s.get("http_raw").is_some() || s.get("http_close_after_ms").is_some() {
                let r = vault_http::step(&s);
                self.log(json!({ "http": r }));
                if s.get("quiet").and_then(Value::as_bool) != Some(true) {
                    let text = match r.get("status") {
                        Some(st) => format!("http:{st} {}", r.get("body").and_then(Value::as_str).unwrap_or("")),
                        None => format!("http:{}", r.get("error").and_then(Value::as_str).or(r.get("closed_after_ms").map(|_| "closed_early")).unwrap_or("?")),
                    };
                    steps.insert(0, json!({ "text": text }));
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

    /// The `message` text of an MCP step (`None`: no `message` member) and its JSON-RPC id
    /// as compact JSON.
    fn mcp_text(&mut self, s: &Value) -> (Option<String>, Option<String>) {
        let mut id = || {
            s.get("id").cloned().unwrap_or_else(|| {
                self.mcp_next += 1;
                json!(self.mcp_next)
            })
        };
        if let Some(n) = s.get("mcp_deep").and_then(Value::as_u64) {
            let id = id();
            let n = n as usize;
            return (Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{}1{}}}"#, r#"{"a":"#.repeat(n), "}".repeat(n))), Some(id.to_string()));
        }
        let message = if let Some(raw) = s.get("mcp_raw") {
            if s.get("omit_message").and_then(Value::as_bool) == Some(true) {
                return (None, None);
            }
            raw.clone()
        } else if s.get("mcp_initialize").is_some() {
            json!({"jsonrpc":"2.0","id":id(),"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"fake_claude","version":"0"}}})
        } else if s.get("mcp_tools_list").is_some() {
            json!({"jsonrpc":"2.0","id":id(),"method":"tools/list","params":{}})
        } else {
            let c = &s["mcp_call"];
            json!({"jsonrpc":"2.0","id":id(),"method":"tools/call","params":{"name":c.get("name").cloned().unwrap_or(json!("fetch")),"arguments":c.get("arguments").cloned().unwrap_or(json!({}))}})
        };
        let key = message.get("id").map(Value::to_string);
        (Some(message.to_string()), key)
    }

    /// Send one `mcp_message` control request (written as text: a message deeper than any
    /// parser takes stays as built). Its request id.
    fn mcp_send(&mut self, server: &str, message: Option<&str>, id: Option<String>) -> String {
        self.mcp_n += 1;
        // `"unique_rids": true`: the process id in each (two chats' processes share one log)
        let rid = if self.script.get("unique_rids").and_then(Value::as_bool) == Some(true) { format!("mcp-{}-{}", std::process::id(), self.mcp_n) } else { format!("mcp-{}", self.mcp_n) };
        let m = message.map(|t| format!(r#","message":{t}"#)).unwrap_or_default();
        let line = format!(r#"{{"type":"control_request","request_id":{},"request":{{"subtype":"mcp_message","server_name":{}{m}}}}}"#, json!(rid), json!(server));
        self.mcp_sent.insert(rid.clone());
        if let Some(k) = &id {
            self.mcp_ids.insert(k.clone(), rid.clone());
        }
        // logged before it is sent: whoever sees its effects finds it in the log
        let shown: String = server.chars().take(80).collect();
        self.log(json!({"mcp_sent": {"rid": rid, "server": shown, "id": id}}));
        let _ = writeln!(self.out, "{line}");
        let _ = self.out.flush();
        rid
    }

    /// The control response to `mcp_message` `rid`: a step waiting for it goes on.
    fn mcp_answered(&mut self, rid: &str, v: &Value) {
        let ok = v.pointer("/response/subtype").and_then(Value::as_str) == Some("success");
        let text = match v.pointer("/response/response/mcp_response") {
            Some(m) if ok => format!("mcp:{m}"),
            _ => "mcp:control_error".to_string(),
        };
        if let Some(server) = self.handshake.remove(rid)
            && (!ok || v.pointer("/response/response/mcp_response/error").is_some())
        {
            self.sdk_failed.insert(server);
        }
        // the CLI's tool result of a call that showed its tool call (`"tool_use"`): the MCP
        // result's content, as Claude Code passes it on
        if let Some(tu) = self.tool_uses.remove(rid) {
            let r = v.pointer("/response/response/mcp_response/result");
            let content = r.and_then(|r| r.get("content")).cloned().unwrap_or_else(|| json!([{"type": "text", "text": text.clone()}]));
            let is_error = !ok || r.and_then(|r| r.get("isError")).and_then(Value::as_bool).unwrap_or(r.is_none());
            self.emit(json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":tu,"content":content,"is_error":is_error}]},"parent_tool_use_id":null,"session_id":"$SID"}));
        }
        if matches!(&self.waiting, Some((Wait::Mcp { rid: r, .. }, _)) if r == rid)
            && let Some((Wait::Mcp { quiet, .. }, rest)) = self.waiting.take()
        {
            let mut s = if quiet { Vec::new() } else { vec![json!({ "text": text })] };
            s.extend(rest);
            self.steps(s);
        }
    }

    /// When the step waiting for an MCP answer gives up.
    fn deadline(&self) -> Option<Instant> {
        match &self.waiting {
            Some((Wait::Mcp { deadline, .. }, _)) => Some(*deadline),
            _ => None,
        }
    }

    /// No MCP answer in time: the step ends with the text `mcp:timeout`.
    fn mcp_timeout(&mut self) {
        if matches!(&self.waiting, Some((Wait::Mcp { .. }, _)))
            && let Some((Wait::Mcp { rid, quiet, .. }, rest)) = self.waiting.take()
        {
            if let Some(server) = self.handshake.remove(&rid) {
                self.sdk_failed.insert(server);
            }
            let mut s = if quiet { Vec::new() } else { vec![json!({ "text": "mcp:timeout" })] };
            s.extend(rest);
            self.steps(s);
        }
    }

    /// The `initialize` control response (logged as `{"init_answered": true}`).
    fn answer_init(&mut self, rid: Value) {
        self.log(json!({ "init_answered": true }));
        self.emit(json!({"type":"control_response","response":{"subtype":"success","request_id":rid,"response":{
            "models":[{"value":"default","displayName":"Default"},{"value":"haiku","displayName":"Haiku"}],
            "commands":self.script.get("commands").cloned().unwrap_or(json!([{"name":"compact","description":"Clear the conversation history but keep a summary","argumentHint":"<optional instructions>","builtin":true},{"name":"review","description":"Review the diff (project)","argumentHint":""},{"name":"pdf","description":"Fill PDF forms (skill)","argumentHint":""}])),
            "account":{"email":"fake@example.invalid"},
            "current_permission_mode":"default"}}}));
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
                    // `"init_delay_ms": n`: the `initialize` is answered n ms later (at most 60 s)
                    "initialize" if self.script.get("init_delay_ms").and_then(Value::as_u64).is_some_and(|ms| {
                        std::thread::sleep(Duration::from_millis(ms.min(60_000)));
                        false
                    }) => {}
                    "initialize" => match self.script.get("init").cloned().unwrap_or(json!("ok")) {
                        Value::String(s) if s == "silent" => {}
                        Value::String(s) if s == "error" => self.emit(json!({"type":"control_response","response":{"subtype":"error","request_id":rid,"error":"initialize failed"}})),
                        Value::Object(o) if o.contains_key("exit") => std::process::exit(o["exit"].as_i64().unwrap_or(1) as i32),
                        _ => {
                            let servers: Vec<String> = v.pointer("/request/sdkMcpServers").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
                            self.sdk_servers = servers.clone();
                            if servers.is_empty() || self.script.get("mcp_handshake").and_then(Value::as_str) == Some("none") {
                                self.answer_init(rid);
                            } else {
                                // the SDK servers are connected before the answer (no turn
                                // runs yet: no result line)
                                let mut s = Vec::new();
                                for n in &servers {
                                    let mut init = json!({"mcp_initialize": true, "server": n, "quiet": true, "handshake": true});
                                    if let Some(id) = self.script.get("mcp_handshake_id") {
                                        init["id"] = id.clone();
                                    }
                                    s.push(init);
                                    s.push(json!({"mcp_raw": {"jsonrpc":"2.0","method":"notifications/initialized"}, "server": n, "quiet": true}));
                                    s.push(json!({"mcp_tools_list": true, "server": n, "quiet": true, "handshake": true}));
                                }
                                s.push(json!({ "init_answer": rid }));
                                self.result_sent = true;
                                self.steps(s);
                            }
                        }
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
                if self.mcp_sent.remove(&rid) {
                    return self.mcp_answered(&rid, &v);
                }
                let allow = v.pointer("/response/response/behavior").and_then(Value::as_str) == Some("allow");
                // only the answer to the waiting ask ends a wait (any other wait stays)
                if matches!(&self.waiting, Some((Wait::Ask { id, .. }, _)) if *id == rid)
                    && let Some((Wait::Ask { allow: a, deny: d, .. }, rest)) = self.waiting.take()
                {
                    let mut s = if allow { a } else { d };
                    s.extend(rest);
                    self.steps(s);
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
                // `"by_text"`: a user message whose text is a key plays those steps instead
                // (two chats of one script do different things)
                let said = v.pointer("/message/content/0/text").and_then(Value::as_str).unwrap_or("");
                let mine = self.script.get("by_text").and_then(|m| m.get(said)).and_then(Value::as_array).cloned();
                let steps = mine.or_else(|| turns.get(self.turn).and_then(Value::as_array).cloned()).unwrap_or_else(|| vec![json!({"text":"OK"})]);
                self.turn += 1;
                self.result_sent = false;
                if self.turn == 1 {
                    let mut servers = self.mcp_servers.clone();
                    servers.extend(self.sdk_servers.iter().map(|n| json!({"name": n, "status": if self.sdk_failed.contains(n) { "failed" } else { "connected" }, "source": "sdk"})));
                    self.emit(json!({"type":"system","subtype":"init","session_id":"$SID","cwd":"$CWD","model":"fake-model","permissionMode":self.mode.clone(),
                        "claude_code_version":"0.0.0-fake","tools":["Read","Edit","Bash"],"mcp_servers":servers,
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
    let mut f = Fake {
        sid,
        cwd,
        script,
        turn: 0,
        waiting: None,
        log,
        out: std::io::stdout(),
        result_sent: false,
        msg: 0,
        resumed: args.iter().any(|a| a == "--resume"),
        mcp_servers: Vec::new(),
        mode: after("--permission-mode").map(|m| if m == "manual" { "default".to_string() } else { m }).unwrap_or_else(|| "default".into()),
        sdk_servers: Vec::new(),
        mcp_n: 0,
        mcp_next: 0,
        mcp_sent: HashSet::new(),
        handshake: HashMap::new(),
        sdk_failed: HashSet::new(),
        mcp_ids: HashMap::new(),
        tool_uses: HashMap::new(),
    };
    f.log(json!({ "argv": args, "pid": std::process::id() }));
    // the environment: names only, and for each needle the test gave whether any value
    // holds it (never a value)
    let mut names: Vec<String> = std::env::vars_os().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
    names.sort();
    let needles: Vec<bool> = std::env::var("FAKE_CLAUDE_ENV_NEEDLES")
        .map(|n| n.split(';').filter(|x| !x.is_empty()).map(|x| std::env::vars_os().any(|(k, v)| k != "FAKE_CLAUDE_ENV_NEEDLES" && v.to_string_lossy().contains(x))).collect())
        .unwrap_or_default();
    f.log(json!({ "env_names": names, "env_needles": needles }));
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
    // stdin is read on its own thread, one line at a time (a rendezvous channel: a step
    // that stops reading leaves the rest in the pipe), so an MCP step can give up waiting
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(0);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        let line = match f.deadline() {
            Some(d) => match rx.recv_timeout(d.saturating_duration_since(Instant::now())) {
                Ok(l) => l,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    f.mcp_timeout();
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(l) => l,
                Err(_) => break,
            },
        };
        f.on_line(line.trim_end());
    }
}

/// The `http` steps: one request to the local Vault address of this process's own
mod vault_http {
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, SocketAddr, TcpStream};
    use std::time::Duration;

    use serde_json::{Value, json};

    /// `(127.0.0.1:<port>, /k/<token>)` of `FERRUM_VAULT_URL`.
    fn address() -> Result<(SocketAddr, String, String), &'static str> {
        let v = std::env::var("FERRUM_VAULT_URL").map_err(|_| "no variable")?;
        let rest = v.strip_prefix("http://").ok_or("refused")?;
        let slash = rest.find('/').ok_or("refused")?;
        let (hostport, path) = rest.split_at(slash);
        let (host, port) = hostport.split_once(':').ok_or("refused")?;
        let port: u16 = port.parse().map_err(|_| "refused")?;
        if host != "127.0.0.1" || port == 0 {
            return Err("refused");
        }
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        Ok((addr, hostport.to_string(), path.to_string()))
    }

    fn request(r: &Value, hostport: &str, base: &str) -> Vec<u8> {
        let method = r.get("method").and_then(Value::as_str).unwrap_or("GET");
        let path = r.get("path").and_then(Value::as_str).unwrap_or("");
        let body = r.get("body").and_then(Value::as_str);
        let mut head = format!("{method} {base}{path} HTTP/1.1\r\nHost: {hostport}\r\n");
        let mut has_length = false;
        for h in r.get("headers").and_then(Value::as_array).into_iter().flatten() {
            let (Some(k), Some(v)) = (h.get(0).and_then(Value::as_str), h.get(1).and_then(Value::as_str)) else { continue };
            has_length |= k.eq_ignore_ascii_case("content-length");
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(b) = body
            && !has_length
        {
            head.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body.unwrap_or("").as_bytes());
        bytes
    }

    /// Status, headers and body of what the server sent (`None`: no status line).
    fn parse(raw: &[u8]) -> Option<Value> {
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&raw[..end]).into_owned();
        let mut lines = head.split("\r\n");
        let status: u16 = lines.next()?.strip_prefix("HTTP/1.1 ")?.get(..3)?.parse().ok()?;
        let headers: Vec<Value> = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| json!([k.trim(), v.trim()])).collect();
        let mut body = &raw[end + 4..];
        let length = headers.iter().find(|h| h[0].as_str().is_some_and(|k| k.eq_ignore_ascii_case("content-length"))).and_then(|h| h[1].as_str()?.parse::<usize>().ok());
        if let Some(n) = length {
            body = &body[..n.min(body.len())];
        }
        Some(json!({ "status": status, "headers": headers, "body": String::from_utf8_lossy(body) }))
    }

    pub fn step(s: &Value) -> Value {
        let (addr, hostport, base) = match address() {
            Ok(a) => a,
            Err(e) => return json!({ "error": e }),
        };
        let r = s.get("http").cloned().unwrap_or(json!({}));
        let bytes = match s.get("http_raw").and_then(Value::as_str) {
            Some(raw) => raw.replace("{URLPATH}", &base).replace("{HOSTPORT}", &hostport).into_bytes(),
            None => request(&r, &hostport, &base),
        };
        let Ok(mut c) = TcpStream::connect_timeout(&addr, Duration::from_secs(5)) else { return json!({ "error": "refused" }) };
        if c.write_all(&bytes).and_then(|_| c.flush()).is_err() {
            return json!({ "error": "closed" });
        }
        if let Some(ms) = s.get("http_close_after_ms").and_then(Value::as_u64) {
            let ms = ms.clamp(1, 60_000);
            let _ = c.set_read_timeout(Some(Duration::from_millis(ms)));
            let _ = c.read(&mut [0u8; 1]);
            let _ = c.shutdown(std::net::Shutdown::Both);
            return json!({ "closed_after_ms": ms });
        }
        let wait = r.get("read_timeout_ms").and_then(Value::as_u64).unwrap_or(30_000).clamp(1, 600_000);
        let _ = c.set_read_timeout(Some(Duration::from_millis(wait)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match c.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if raw.len() > 8 << 20 {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        parse(&raw).unwrap_or_else(|| json!({ "error": "closed" }))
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
