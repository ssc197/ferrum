//! The live check of the Vault attachment against the installed `claude`.
//! turns. It is written to be run manually only, and is never run by the build or by an
//! agent:
//!
//! `FERRUM_ALLOW_LIVE_AGENT=1 cargo test -p ferrum-agent --test claude_live -- --ignored --nocapture --test-threads=1 sdk_server_on_the_control_channel`
//!
//! Two gates: `#[ignore]` (a plain `cargo test` lists it and runs nothing) and the
//! environment switch `FERRUM_ALLOW_LIVE_AGENT=1` (`--ignored` alone starts nothing).
//!
//! What it does and does not touch: the working directory of the child is a fresh temporary
//! directory (deleted when the test ends, passed, failed or panicked); nothing is written
//! CLI (no `--add-dir`, the built-in file and shell tools are switched off, and every
//! `can_use_tool` for a tool other than `mcp__ferrum__ping` / `mcp__ferrum__wait` is
//! DENIED and its name printed). One short fixed prompt per turn. A hard overall timeout
//! kills the child. One line per check is printed (`L0` ... `L8`); no account field (every
//! recorded line goes through `redact_account` first), no token and no environment is ever
//! printed, and the CLI's stderr is printed only as the few filtered lines about MCP.
//!

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use ferrum_agent::bridge::claude::launch::{plan_launch, limits_refusal, LaunchFor, LaunchLimits, Mode, MCP_CONFIG_SLOT};
use ferrum_agent::bridge::claude::seam::probe_features;
use ferrum_agent::bridge::redact_account;
use ferrum_agent::registry::StdRunner;
use serde_json::{json, Value};

/// How long the `wait` tool keeps its answer back (seconds): longer than any timeout the CLI
/// is likely to have, so the check shows what the CLI does with a call that waits for a person.
const WAIT_SECS: u64 = 120;
/// The whole test: past this the child is killed.
const HARD_TIMEOUT: Duration = Duration::from_secs(600);
const PROMPT_PING: &str = "Call the tool ping of the MCP server ferrum and reply with exactly what it returned.";
const PROMPT_WAIT: &str = "Call the tool wait of the MCP server ferrum and reply DONE when it returns.";
/// Built-in tools switched off at the flag level, as a second line behind the deny answers.
const OFF_TOOLS: &[&str] = &["Bash", "Read", "Write", "Edit", "MultiEdit", "Glob", "Grep", "WebFetch", "WebSearch", "NotebookEdit", "Task", "TodoWrite"];

/// Kills the child (and waits for it) when dropped, whatever ends the test.
struct Guard(Option<Child>);

impl Guard {
    fn kill(&mut self) {
        if let Some(c) = self.0.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.kill();
    }
}

enum Ev {
    Line(Instant, String),
    Eof,
}

/// One tool-permission question seen.
struct Asked {
    tool: String,
    server: Option<String>,
    source: Option<String>,
}

/// One turn (a user message and its `result`).
struct Turn {
    started: f64,
    ended: Option<f64>,
    text: String,
    is_error: bool,
}

struct Pending {
    due: Instant,
    request_id: String,
    reply: Value,
    is_wait: bool,
}

fn secs(t0: Instant, t: Instant) -> f64 {
    ((t.duration_since(t0).as_millis() as f64) / 100.0).round() / 10.0
}

fn line(label: &str, verdict: &str, detail: impl AsRef<str>) {
    println!("{label} {verdict} {}", detail.as_ref());
}

/// A short, printable piece of CLI text: no control characters, bounded.
fn tidy(s: &str, max: usize) -> String {
    let mut o: String = s.chars().filter(|c| !c.is_control()).take(max).collect();
    if s.chars().count() > max {
        o.push('~');
    }
    o
}

fn control_ok(request_id: &str, response: Value) -> String {
    json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": response}}).to_string()
}

fn control_err(request_id: &str, error: &str) -> String {
    json!({"type": "control_response", "response": {"subtype": "error", "request_id": request_id, "error": error}}).to_string()
}

fn user_message(text: &str) -> String {
    json!({"type": "user", "message": {"role": "user", "content": text}}).to_string()
}

fn control_request(id: &str, request: Value) -> String {
    json!({"type": "control_request", "request_id": id, "request": request}).to_string()
}

fn send(stdin: &mut std::process::ChildStdin, s: &str) {
    let _ = writeln!(stdin, "{s}");
    let _ = stdin.flush();
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// A session id shaped like a UUID, different on every run (a resumed id would be refused).
fn fresh_session_id() -> String {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(1) ^ ((std::process::id() as u128) << 64);
    let h = format!("{n:032x}");
    format!("{}-{}-4{}-8{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

#[test]
#[ignore = "talks to the real claude (uses the running user's account); run manually only"]
fn sdk_server_on_the_control_channel() {
    if std::env::var("FERRUM_ALLOW_LIVE_AGENT").as_deref() != Ok("1") {
        eprintln!("claude_live: FERRUM_ALLOW_LIVE_AGENT=1 is not set; nothing was started");
        return;
    }
    let t0 = Instant::now();

    // 1. `claude` from PATH (the first absolute, non-workspace entry); its features.
    let program = ferrum_agent::registry::resolve_program("claude", &[]).expect("claude not found on PATH");
    let features = probe_features(&program, &[], &StdRunner).expect("the installed claude's help could not be read");
    println!("L-- claude version: {}", features.version.clone().unwrap_or_else(|| "unknown".into()));

    // 2. A fresh temp directory as cwd; argv from plan_launch(Mode::Ask) with the config slot
    //    replaced by a temp file naming a stdio server `ferrum` (the L7 collision).
    let dir = tempfile::tempdir().expect("temp dir");
    let cwd: PathBuf = dir.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let fake_mcp = PathBuf::from(env!("CARGO_BIN_EXE_fake_mcp"));
    let cfg_path = dir.path().join("mcp.json");
    std::fs::write(&cfg_path, json!({"mcpServers": {"ferrum": {"command": fake_mcp.to_string_lossy()}}}).to_string()).unwrap();
    let limits = LaunchLimits { disabled_tools: OFF_TOOLS.iter().map(|s| s.to_string()).collect(), ..LaunchLimits::default() };
    if let Some(why) = limits_refusal(&features, &limits) {
        panic!("L-- the installed claude cannot apply the launch limits, nothing was started: {}", tidy(&why, 300));
    }
    let session = fresh_session_id();
    let add_dirs: Vec<PathBuf> = Vec::new();
    let plan = plan_launch(&program, &features, &limits, &LaunchFor { session_id: &session, resume: false, mode: Mode::Ask, model: None, cwd: &cwd, add_dirs: &add_dirs, append_system_prompt: None });
    let mut args: Vec<std::ffi::OsString> = plan.spec.args.clone();
    let slot = args.iter().position(|a| a == MCP_CONFIG_SLOT).expect("the launch has no --mcp-config slot: nothing was started");
    args[slot] = cfg_path.clone().into_os_string();
    assert!(!args.iter().any(|a| a == "--add-dir"), "no directory is ever added");

    let mut cmd = Command::new(&program);
    cmd.args(&args).current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd.spawn().expect("claude could not be started");
    let mut guard = Guard(Some(child));
    let (mut stdin, stdout, stderr) = {
        let c = guard.0.as_mut().unwrap();
        (c.stdin.take().unwrap(), c.stdout.take().unwrap(), c.stderr.take().unwrap())
    };

    // Readers: stdout lines with their arrival time; stderr kept only as filtered lines.
    let (tx, rx) = mpsc::channel::<Ev>();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines() {
            match l {
                Ok(l) => {
                    if tx.send(Ev::Line(Instant::now(), l)).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(Ev::Eof);
    });
    let stderr_lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    {
        let keep = stderr_lines.clone();
        std::thread::spawn(move || {
            for l in BufReader::new(stderr).lines().map_while(Result::ok) {
                let low = l.to_ascii_lowercase();
                let wanted = (low.contains("mcp") || low.contains("sdk")) && !l.contains('@') && !low.contains("token") && !low.contains("key");
                if wanted {
                    let mut g = keep.lock().unwrap();
                    if g.len() < 12 {
                        g.push(tidy(&l, 200));
                    }
                }
            }
        });
    }
    let mut transcript = std::fs::File::create(dir.path().join("transcript.jsonl")).unwrap();

    // 3. Initialize (names the SDK server and its call timeout), then user message 1.
    let nonce = format!("nonce-{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(7) & 0xffff_ffff_ffff);
    send(&mut stdin, &control_request("live-init", json!({"subtype": "initialize", "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": 600000}}})));
    let mut turns: Vec<Turn> = Vec::new();
    turns.push(Turn { started: secs(t0, Instant::now()), ended: None, text: String::new(), is_error: false });
    send(&mut stdin, &user_message(PROMPT_PING));

    // Observations.
    let mut init_ok_at: Option<f64> = None;
    let mut init_error: Option<String> = None;
    let mut first_mcp_at: Option<f64> = None;
    let mut methods: Vec<String> = Vec::new();
    let mut requested_version: Option<String> = None;
    let mut sysinit_ferrum: Vec<String> = Vec::new();
    let mut sysinit_sdk_count = 0usize;
    let mut sysinit_seen = false;
    let mut asked: Vec<Asked> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let mut ping_calls: Vec<f64> = Vec::new();
    let mut wait_started: Option<Instant> = None;
    let mut wait_answered_at: Option<f64> = None;
    let mut wait_cancel: Vec<String> = Vec::new(); // what the CLI sent about a waiting call, with time
    let mut set_servers_ok: Option<bool> = None;
    let mut set_servers_ping_turn: Option<usize> = None;
    let mut interrupt_sent_at: Option<f64> = None;
    let mut cancel_after_interrupt: Vec<String> = Vec::new();
    let mut wait_calls = 0u32;
    let mut pending: Vec<Pending> = Vec::new();
    let mut stage = 1u8; // 1 ping, 2 wait, 3 set_servers + ping, 4 wait + interrupt, 5 settle
    let mut interrupt_due: Option<Instant> = None;
    let mut settle_until: Option<Instant> = None;
    let mut eof = false;
    let deadline = t0 + HARD_TIMEOUT;
    let mut timed_out = false;

    loop {
        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            break;
        }
        // Replies that were held back (the `wait` tool).
        let mut i = 0;
        while i < pending.len() {
            if pending[i].due <= now {
                let p = pending.remove(i);
                send(&mut stdin, &control_ok(&p.request_id, json!({"mcp_response": p.reply})));
                if p.is_wait {
                    wait_answered_at = Some(secs(t0, now));
                }
            } else {
                i += 1;
            }
        }
        if interrupt_due.is_some_and(|d| d <= now) {
            interrupt_due = None;
            interrupt_sent_at = Some(secs(t0, now));
            send(&mut stdin, &control_request("live-interrupt", json!({"subtype": "interrupt"})));
            settle_until = Some(now + Duration::from_secs(15));
        }
        if settle_until.is_some_and(|d| d <= now) {
            break;
        }
        if eof {
            break;
        }
        let ev = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let (at, raw) = match ev {
            Ev::Eof => {
                eof = true;
                continue;
            }
            Ev::Line(at, raw) => (at, raw),
        };
        let t = secs(t0, at);
        let Ok(mut v) = serde_json::from_str::<Value>(&raw) else { continue };
        redact_account(&mut v);
        let _ = writeln!(transcript, "{t} {v}");
        let ty = v["type"].as_str().unwrap_or("").to_string();
        match ty.as_str() {
            "system" if v["subtype"] == "init" => {
                sysinit_seen = true;
                if let Some(a) = v["mcp_servers"].as_array() {
                    for s in a {
                        if s["name"] == "ferrum" {
                            let st = s["status"].as_str().unwrap_or("?");
                            let src = s["source"].as_str().map(|x| format!(" source={}", tidy(x, 20))).unwrap_or_default();
                            sysinit_ferrum.push(format!("status={}{}", tidy(st, 30), src));
                            if s["source"] == "sdk" {
                                sysinit_sdk_count += 1;
                            }
                        }
                    }
                }
            }
            "control_response" => {
                let r = &v["response"];
                if r["request_id"] == "live-init" {
                    if r["subtype"] == "success" {
                        init_ok_at = Some(t);
                    } else {
                        init_error = Some(tidy(&r["error"].to_string(), 120));
                    }
                } else if r["request_id"] == "live-set-servers" {
                    set_servers_ok = Some(r["subtype"] == "success");
                }
            }
            "control_cancel_request" => {
                let rid = v["request_id"].as_str().unwrap_or("");
                let before = pending.len();
                pending.retain(|p| !(p.request_id == rid && p.is_wait));
                let waiting = before != pending.len();
                let note = format!("control_cancel_request at {t}s{}", if waiting { " (for the waiting call)" } else { "" });
                if interrupt_sent_at.is_some() {
                    cancel_after_interrupt.push(note.clone());
                }
                if waiting {
                    wait_cancel.push(note);
                }
            }
            "control_request" => {
                let rid = v["request_id"].as_str().unwrap_or("").to_string();
                let req = &v["request"];
                match req["subtype"].as_str().unwrap_or("") {
                    "mcp_message" => {
                        if first_mcp_at.is_none() {
                            first_mcp_at = Some(t);
                        }
                        if req["server_name"] != "ferrum" {
                            send(&mut stdin, &control_err(&rid, "unknown server"));
                            continue;
                        }
                        let m = &req["message"];
                        let method = m["method"].as_str().unwrap_or("").to_string();
                        methods.push(method.clone());
                        let id = m.get("id").cloned().unwrap_or(Value::Null);
                        let ack = json!({"jsonrpc": "2.0", "result": {}, "id": 0});
                        let reply = if method.starts_with("notifications/") {
                            if method == "notifications/cancelled" {
                                let note = format!("notifications/cancelled at {t}s");
                                if interrupt_sent_at.is_some() {
                                    cancel_after_interrupt.push(note.clone());
                                }
                                if wait_started.is_some() && wait_answered_at.is_none() {
                                    wait_cancel.push(note);
                                }
                                pending.retain(|p| !p.is_wait);
                            }
                            ack
                        } else {
                            match method.as_str() {
                                "initialize" => {
                                    let ver = m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18").to_string();
                                    requested_version = Some(ver.clone());
                                    rpc_result(&id, json!({"protocolVersion": ver, "capabilities": {"tools": {}}, "serverInfo": {"name": "ferrum-live-check", "version": "0"}}))
                                }
                                "tools/list" => rpc_result(
                                    &id,
                                    json!({"tools": [
                                        {"name": "ping", "description": "Returns a fixed token. Takes no arguments.", "inputSchema": {"type": "object", "properties": {}}},
                                        {"name": "wait", "description": "Returns DONE after a long wait. Takes no arguments.", "inputSchema": {"type": "object", "properties": {}}}
                                    ]}),
                                ),
                                "tools/call" => match m["params"]["name"].as_str().unwrap_or("") {
                                    "ping" => {
                                        ping_calls.push(t);
                                        rpc_result(&id, json!({"content": [{"type": "text", "text": nonce}]}))
                                    }
                                    "wait" => {
                                        wait_calls += 1;
                                        wait_started = Some(at);
                                        wait_answered_at = None;
                                        pending.push(Pending {
                                            due: at + Duration::from_secs(WAIT_SECS),
                                            request_id: rid.clone(),
                                            reply: rpc_result(&id, json!({"content": [{"type": "text", "text": "DONE"}]})),
                                            is_wait: true,
                                        });
                                        continue; // answered later
                                    }
                                    _ => rpc_error(&id, -32602, "unknown tool"),
                                },
                                "ping" => rpc_result(&id, json!({})),
                                _ => rpc_error(&id, -32601, "method not found"),
                            }
                        };
                        send(&mut stdin, &control_ok(&rid, json!({"mcp_response": reply})));
                    }
                    "can_use_tool" => {
                        let tool = req["tool_name"].as_str().unwrap_or("").to_string();
                        asked.push(Asked {
                            tool: tool.clone(),
                            server: req["mcp_server"]["name"].as_str().map(|s| tidy(s, 40)),
                            source: req["mcp_server"]["source"].as_str().map(|s| tidy(s, 40)),
                        });
                        if tool == "mcp__ferrum__ping" || tool == "mcp__ferrum__wait" {
                            let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
                            send(&mut stdin, &control_ok(&rid, json!({"behavior": "allow", "updatedInput": input})));
                        } else {
                            println!("L-- denied tool: {}", tidy(&tool, 80));
                            denied.push(tool);
                            send(&mut stdin, &control_ok(&rid, json!({"behavior": "deny", "message": "not allowed in this check"})));
                        }
                    }
                    _ => send(&mut stdin, &control_err(&rid, "unsupported in this check")),
                }
            }
            "assistant" => {
                if let Some(a) = v["message"]["content"].as_array() {
                    for c in a {
                        if c["type"] == "text"
                            && let (Some(txt), Some(turn)) = (c["text"].as_str(), turns.last_mut())
                        {
                            turn.text.push_str(txt);
                        }
                    }
                }
            }
            "result" => {
                if let Some(turn) = turns.last_mut() {
                    turn.ended = Some(t);
                    turn.is_error = v["is_error"] == true;
                    if let Some(r) = v["result"].as_str() {
                        turn.text.push(' ');
                        turn.text.push_str(r);
                    }
                }
                // Next step of the script.
                let next = Instant::now();
                match stage {
                    1 => {
                        stage = 2;
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), is_error: false });
                        send(&mut stdin, &user_message(PROMPT_WAIT));
                    }
                    2 => {
                        stage = 3;
                        pending.retain(|p| !p.is_wait);
                        send(&mut stdin, &control_request("live-set-servers", json!({"subtype": "mcp_set_servers", "servers": {"ferrum": {"type": "sdk", "name": "ferrum"}}})));
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), is_error: false });
                        set_servers_ping_turn = Some(turns.len() - 1);
                        send(&mut stdin, &user_message(PROMPT_PING));
                    }
                    3 => {
                        stage = 4;
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), is_error: false });
                        send(&mut stdin, &user_message(PROMPT_WAIT));
                        interrupt_due = Some(next + Duration::from_secs(5));
                    }
                    _ => {
                        // the turn ended (interrupted or finished): let late lines arrive, then stop
                        stage = 5;
                        if settle_until.is_none() {
                            settle_until = Some(Instant::now() + Duration::from_secs(5));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let end_t = secs(t0, Instant::now());
    drop(stdin);
    guard.kill();

    // ---- the checks -------------------------------------------------------------------
    if timed_out {
        line("L-- timeout", "FAIL", format!("the hard limit of {}s was reached at stage {stage}; the child was killed", HARD_TIMEOUT.as_secs()));
    }
    // L0
    let order = match (first_mcp_at, init_ok_at) {
        (Some(m), Some(i)) if m < i => format!("first mcp_message at {m}s BEFORE the initialize response at {i}s"),
        (Some(m), Some(i)) => format!("first mcp_message at {m}s AFTER the initialize response at {i}s"),
        (Some(m), None) => format!("first mcp_message at {m}s, no initialize response seen"),
        (None, Some(i)) => format!("no mcp_message seen; initialize response at {i}s"),
        (None, None) => "no mcp_message and no initialize response seen".into(),
    };
    line("L0 order", "INFO", order);
    // L1
    match (init_ok_at, &init_error) {
        (Some(t), _) => line("L1 initialize", "PASS", format!("success at {t}s")),
        (None, Some(e)) => line("L1 initialize", "FAIL", format!("error: {e}")),
        (None, None) => line("L1 initialize", "FAIL", "no response"),
    }
    // L2
    let pos = |m: &str| methods.iter().position(|x| x == m);
    let l2 = matches!((pos("initialize"), pos("tools/list")), (Some(a), Some(b)) if a < b);
    line("L2 handshake", if l2 { "PASS" } else { "FAIL" }, format!("methods seen {:?}; requested protocolVersion {}", methods.iter().take(12).collect::<Vec<_>>(), requested_version.as_deref().unwrap_or("none")));
    // L3
    let l3 = sysinit_ferrum.iter().any(|s| s.starts_with("status=connected"));
    let l3_detail = if sysinit_seen { format!("system/init entries named ferrum: {sysinit_ferrum:?}") } else { "no system/init line seen".to_string() };
    line("L3 status", if l3 { "PASS" } else { "FAIL" }, l3_detail);
    // L4
    let ping_asked: Vec<&Asked> = asked.iter().filter(|a| a.tool == "mcp__ferrum__ping").collect();
    let sdk_ping = ping_asked.iter().any(|a| a.server.as_deref() == Some("ferrum") && a.source.as_deref() == Some("sdk"));
    let nonce_in_turn1 = turns.first().is_some_and(|t| t.text.contains(&nonce));
    let l4 = sdk_ping && !ping_calls.is_empty() && nonce_in_turn1;
    line(
        "L4 call",
        if l4 { "PASS" } else { "FAIL" },
        format!(
            "can_use_tool ping asked {} time(s) with (server, source) {:?}; tools/call ping {} time(s); final text has the nonce: {nonce_in_turn1}",
            ping_asked.len(),
            ping_asked.iter().map(|a| (a.server.clone(), a.source.clone())).collect::<Vec<_>>(),
            ping_calls.len()
        ),
    );
    // L5
    {
        let t2 = turns.get(1);
        let ended = t2.and_then(|t| t.ended);
        let started = wait_started.map(|s| secs(t0, s));
        let done = t2.is_some_and(|t| t.text.contains("DONE"));
        if wait_calls > 0 && wait_answered_at.is_some() && done {
            line("L5 wait", "PASS", format!("turn 2 began at {}s; wait call at {}s answered at {}s, the turn ended with DONE at {}s", t2.map(|t| t.started).unwrap_or(0.0), started.unwrap_or(0.0), wait_answered_at.unwrap_or(0.0), ended.unwrap_or(0.0)));
        } else {
            let background = match (ended, wait_answered_at) {
                (Some(e), Some(a)) => format!("{}", a > e),
                (Some(_), None) => "unknown: the reply was never due before the stage moved on".into(),
                _ => "unknown".into(),
            };
            line(
                "L5 wait",
                "FAIL",
                format!(
                    "wait calls {wait_calls}; call at {:?}s; reply sent at {:?}s; turn 2 ended at {:?}s (error: {}); CLI withdrawal signals: {:?}; call outlived the turn: {background}",
                    started,
                    wait_answered_at,
                    ended,
                    t2.is_some_and(|t| t.is_error),
                    wait_cancel
                ),
            );
        }
    }
    // L6
    {
        let t = set_servers_ping_turn.and_then(|i| turns.get(i));
        let ok = set_servers_ok == Some(true) && t.is_some_and(|t| t.text.contains(&nonce)) && ping_calls.len() >= 2;
        line("L6 set_servers", if ok { "PASS" } else { "FAIL" }, format!("mcp_set_servers answered success: {set_servers_ok:?}; second ping text has the nonce: {}; tools/call ping total {}", t.is_some_and(|t| t.text.contains(&nonce)), ping_calls.len()));
    }
    // L7
    {
        let served = if !ping_calls.is_empty() { "the SDK server (this test's responder)" } else { "not the SDK server (no tools/call reached the responder)" };
        let any_ferrum_stdio_as_sdk = sysinit_sdk_count > 1;
        let bad_ping = ping_asked.iter().any(|a| a.source.as_deref() != Some("sdk"));
        let verdict = if any_ferrum_stdio_as_sdk || bad_ping {
            "FAIL"
        } else if sdk_ping && !ping_calls.is_empty() && sysinit_seen {
            "PASS"
        } else {
            "UNKNOWN"
        };
        line("L7 collision", verdict, format!("system/init entries named ferrum: {sysinit_ferrum:?} (with source sdk: {sysinit_sdk_count}); ping served by {served}"));
    }
    // L8
    {
        let what = if interrupt_sent_at.is_none() {
            "the interrupt was never sent (the script did not reach it)".to_string()
        } else if cancel_after_interrupt.is_empty() {
            format!("interrupt sent at {:?}s; after it the CLI sent nothing about the waiting call (reply was due at +{WAIT_SECS}s)", interrupt_sent_at)
        } else {
            format!("interrupt sent at {:?}s; then {:?}", interrupt_sent_at, cancel_after_interrupt)
        };
        line("L8 interrupt", "INFO", what);
    }
    if !denied.is_empty() {
        line("L-- denied tools", "INFO", format!("{denied:?}"));
    }
    let se = stderr_lines.lock().unwrap().clone();
    if !se.is_empty() {
        line("L-- stderr (filtered to MCP lines)", "INFO", format!("{se:?}"));
    }
    println!("L-- done at {end_t}s; the temporary directory is deleted now");
}
