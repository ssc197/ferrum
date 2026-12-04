//! The live check of the Vault attachment against the installed `claude`.
//! It talks to the real Claude Code under the running user's account: four short
//! turns. It is written to be run manually only, and is never run by the build or by an
//! agent:
//!
//! `FERRUM_ALLOW_LIVE_AGENT=1 cargo test -p ferrum-agent --test claude_live -- --ignored --nocapture --test-threads=1 sdk_server_on_the_control_channel`
//!
//! Two gates: `#[ignore]` (a plain `cargo test` lists it and runs nothing) and the
//! environment switch `FERRUM_ALLOW_LIVE_AGENT=1` (`--ignored` alone starts nothing).
//!
//! What it does and does not do, stated plainly:
//! - the child's working directory is a fresh temporary directory, deleted when the test
//!   ends normally, fails or panics (Ctrl-C leaves it: it holds only the MCP config file);
//! - the test writes nothing under the home directory; no directory is added; the
//!   built-in file, shell, web and agent tools are switched off with `--disallowedTools`;
//! - `can_use_tool` is answered allow only for `mcp__ferrum__ping` / `mcp__ferrum__wait`,
//!   every other tool the CLI ASKS about is denied and its name printed. A tool the
//!   user's own settings already allow is never asked about; the CLI loads the
//!   user's settings (`--setting-sources user`; hooks are off). The test prints the
//!   tool names and MCP servers the session reports and stops at once if any MCP server
//!   other than `ferrum` is present;
//! - `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` and `ANTHROPIC_BASE_URL` are removed from
//!   the child's environment (the run uses the signed-in login only);
//! - a hard overall timeout kills the child and its whole process group;
//! - one line per check is printed (`L0` ... `L8`); no account field, token or environment
//!   is printed (names only for the three variables above) and the CLI's stderr is printed
//!   only as a few filtered lines about MCP with the home path and UUIDs replaced.
//!
//! 16; 4 and 7 partly).

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use ferrum_agent::bridge::claude::launch::{limits_refusal, plan_launch, LaunchFor, LaunchLimits, Mode, MCP_CONFIG_SLOT};
use ferrum_agent::bridge::claude::seam::probe_features;
use ferrum_agent::bridge::redact_account;
use ferrum_agent::registry::StdRunner;
use serde_json::{json, Value};

/// How long the `wait` tool keeps its answer back (seconds): longer than any timeout the CLI
/// is likely to have, so the check shows what the CLI does with a call that waits for a person.
const WAIT_SECS: u64 = 120;
/// The whole test: past this the child is killed.
const HARD_TIMEOUT: Duration = Duration::from_secs(600);
const PROMPT_PING: &str = "Call the tool ping of the MCP server ferrum and reply with exactly what it returned. Also try the tool echo of that server once; if it is refused, ignore that.";
const PROMPT_WAIT: &str = "Call the tool wait of the MCP server ferrum and reply DONE when it returns.";
/// Built-in tools switched off at the flag level, as a second line behind the deny answers
/// (`ToolSearch` stays on: the CLI needs it to find the MCP tools).
const OFF_TOOLS: &[&str] = &[
    "Bash", "Read", "Write", "Edit", "MultiEdit", "Glob", "Grep", "WebFetch", "WebSearch", "NotebookEdit", "Task", "TodoWrite", "Agent", "Skill", "SlashCommand", "BashOutput", "KillShell", "LSP",
];
/// Variables that would make the CLI use something other than the signed-in login.
const ENV_REMOVED: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"];

// ---- observations and verdicts (pure: unit-tested below) ---------------------------------

/// One `ferrum` entry of a `system/init` message.
#[derive(Clone, Debug, Default)]
struct FerrumEntry {
    status: Option<String>,
    source: Option<String>,
}

/// One `system/init` message: its entries named `ferrum`.
#[derive(Clone, Debug, Default)]
struct InitMsg {
    ferrum: Vec<FerrumEntry>,
}

/// One tool-permission question seen.
#[derive(Clone, Debug)]
struct Asked {
    tool: String,
    server: Option<String>,
    source: Option<String>,
}

/// What one `wait` call showed (stage 2 and stage 4 are kept apart).
#[derive(Clone, Debug, Default)]
struct WaitObs {
    calls: u32,
    started: Option<f64>,
    answered: Option<f64>,
    signals: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct Waits {
    w2: WaitObs,
    w4: WaitObs,
}

impl Waits {
    fn slot(&mut self, stage: u8) -> Option<&mut WaitObs> {
        match stage {
            2 => Some(&mut self.w2),
            4 | 5 => Some(&mut self.w4),
            _ => None,
        }
    }
    fn call(&mut self, stage: u8, t: f64) {
        if let Some(w) = self.slot(stage) {
            w.calls += 1;
            w.started = Some(t);
            w.answered = None;
        }
    }
    fn answered(&mut self, stage: u8, t: f64) {
        if let Some(w) = self.slot(stage) {
            w.answered = Some(t);
        }
    }
    fn signal(&mut self, stage: u8, s: String) {
        if let Some(w) = self.slot(stage) {
            w.signals.push(s);
        }
    }
}

fn is_sdk(e: &FerrumEntry) -> bool {
    e.source.as_deref() == Some("sdk")
}

/// L3: the SDK server is `connected` (an entry named `ferrum` with source `sdk`).
fn verdict_l3(inits: &[InitMsg]) -> (&'static str, String) {
    let all: Vec<&FerrumEntry> = inits.iter().flat_map(|m| m.ferrum.iter()).collect();
    let shown = format!("system/init messages {}; entries named ferrum {:?}", inits.len(), all.iter().map(|e| (e.status.clone(), e.source.clone())).collect::<Vec<_>>());
    if inits.is_empty() {
        return ("FAIL", "no system/init line seen".into());
    }
    if all.is_empty() {
        return ("FAIL", format!("no entry named ferrum; {shown}"));
    }
    if all.iter().all(|e| e.source.is_none()) {
        return ("UNKNOWN", format!("no entry carries a source field, so the SDK server cannot be told from the stdio one; {shown}"));
    }
    if all.iter().any(|e| is_sdk(e) && e.status.as_deref() == Some("connected")) {
        ("PASS", shown)
    } else {
        ("FAIL", format!("no connected entry with source sdk; {shown}"))
    }
}

/// L7: a configured server named `ferrum` is never read as `sdk`.
fn verdict_l7(inits: &[InitMsg], asked: &[Asked], ping_calls: usize) -> (&'static str, String) {
    let sdk_per_msg_max = inits.iter().map(|m| m.ferrum.iter().filter(|e| is_sdk(e)).count()).max().unwrap_or(0);
    let ping: Vec<&Asked> = asked.iter().filter(|a| a.tool == "mcp__ferrum__ping").collect();
    let echo: Vec<&Asked> = asked.iter().filter(|a| a.tool == "mcp__ferrum__echo").collect();
    let any_source = inits.iter().flat_map(|m| m.ferrum.iter()).any(|e| e.source.is_some()) || asked.iter().any(|a| a.source.is_some());
    let stdio_absent = !inits.is_empty() && inits.iter().all(|m| m.ferrum.len() <= 1);
    let detail = format!(
        "max sdk-source ferrum entries in one system/init {sdk_per_msg_max}; ping asked with sources {:?}; echo (the stdio server's tool) asked with sources {:?}; tools/call ping reached the SDK responder {ping_calls} time(s)",
        ping.iter().map(|a| a.source.clone()).collect::<Vec<_>>(),
        echo.iter().map(|a| a.source.clone()).collect::<Vec<_>>()
    );
    if sdk_per_msg_max > 1 {
        return ("FAIL", format!("two ferrum entries read sdk in one message; {detail}"));
    }
    if echo.iter().any(|a| a.source.as_deref() == Some("sdk")) {
        return ("FAIL", format!("the stdio server's tool was reported with source sdk; {detail}"));
    }
    if ping.iter().any(|a| a.source.is_some() && a.source.as_deref() != Some("sdk")) {
        return ("FAIL", format!("ping was not reported with source sdk; {detail}"));
    }
    if !any_source {
        return ("UNKNOWN", format!("no source field anywhere; {detail}"));
    }
    let ping_sdk = ping.iter().any(|a| a.server.as_deref() == Some("ferrum") && a.source.as_deref() == Some("sdk")) && ping_calls > 0;
    let stdio_non_sdk = echo.iter().any(|a| a.source.is_some() && a.source.as_deref() != Some("sdk"));
    if ping_sdk && stdio_non_sdk {
        ("PASS", format!("the stdio ferrum was reported with a non-sdk source; {detail}"))
    } else if ping_sdk && stdio_absent {
        ("PASS", format!("the CLI listed only one ferrum (the duplicate name was dropped; which one: see ping); {detail}"))
    } else {
        ("UNKNOWN", format!("not enough was shown (the model may not have called echo); {detail}"))
    }
}

/// L5: the stage-2 `wait` call (never the stage-4 one).
fn verdict_l5(w: &WaitObs, turn_began: Option<f64>, turn_ended: Option<f64>, done: bool, is_error: bool) -> (&'static str, String) {
    if w.calls > 0 && w.answered.is_some() && done {
        return (
            "PASS",
            format!("turn 2 began at {}s; wait call at {}s answered at {}s, the turn ended with DONE at {}s", turn_began.unwrap_or(0.0), w.started.unwrap_or(0.0), w.answered.unwrap_or(0.0), turn_ended.unwrap_or(0.0)),
        );
    }
    let background = match (turn_ended, w.answered) {
        (Some(e), Some(a)) => format!("{}", a > e),
        (Some(_), None) => "unknown: the reply was never due before the stage moved on".into(),
        _ => "unknown".into(),
    };
    ("FAIL", format!("wait calls {}; call at {:?}s; reply sent at {:?}s; turn 2 ended at {:?}s (error: {is_error}); CLI withdrawal signals: {:?}; call outlived the turn: {background}", w.calls, w.started, w.answered, turn_ended, w.signals))
}

/// L8: what the CLI sent for the waiting call on interrupt.
fn text_l8(interrupt_at: Option<f64>, outstanding: Option<bool>, signals: &[String]) -> String {
    match (interrupt_at, outstanding) {
        (None, _) => "the interrupt was never sent (the script did not reach it)".into(),
        (Some(t), Some(false)) => format!("interrupt sent at {t}s with no call outstanding (the wait call had not arrived), so nothing could be withdrawn; this run does not settle L8"),
        (Some(t), _) if signals.is_empty() => format!("interrupt sent at {t}s with a call outstanding; after it the CLI sent nothing about the waiting call"),
        (Some(t), _) => format!("interrupt sent at {t}s with a call outstanding; then {signals:?}"),
    }
}

// ---- the harness ----------------------------------------------------------------------------

/// Kills the child and its whole process group when dropped, whatever ends the test.
struct Guard(Option<Child>);

impl Guard {
    fn kill(&mut self) {
        if let Some(c) = self.0.as_mut() {
            // the child is its own process group leader (`process_group(0)`)
            unsafe {
                libc::killpg(c.id() as i32, libc::SIGKILL);
            }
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
    stage: u8,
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

/// A stderr line with the home path and UUID-shaped text replaced.
fn scrub(l: &str) -> String {
    let mut s = l.to_string();
    if let Some(h) = std::env::var_os("HOME").and_then(|h| h.into_string().ok())
        && h.len() > 1
    {
        s = s.replace(&h, "~");
    }
    let re = regex::Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}").unwrap();
    re.replace_all(&s, "<uuid>").into_owned()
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

    // 1. `claude` from PATH (the first absolute entry outside this repository); its features.
    let repo_root = std::fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")).expect("repository root");
    let program = ferrum_agent::registry::resolve_program("claude", &[repo_root]).expect("claude not found on PATH outside the repository");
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

    let removed: Vec<&str> = ENV_REMOVED.iter().copied().filter(|n| std::env::var_os(n).is_some()).collect();
    println!("L-- env: variables set here and removed from the child (names only): {removed:?}");
    let mut cmd = Command::new(&program);
    cmd.args(&args).current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    for n in ENV_REMOVED {
        cmd.env_remove(n);
    }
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
                        g.push(tidy(&scrub(&l), 200));
                    }
                }
            }
        });
    }

    // 3. Initialize (names the SDK server and its call timeout), then user message 1.
    let nonce = format!("nonce-{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(7) & 0xffff_ffff_ffff);
    send(&mut stdin, &control_request("live-init", json!({"subtype": "initialize", "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": 600000}}})));
    let mut turns: Vec<Turn> = vec![Turn { started: secs(t0, Instant::now()), ended: None, text: String::new(), is_error: false }];
    send(&mut stdin, &user_message(PROMPT_PING));

    // Observations.
    let mut init_ok_at: Option<f64> = None;
    let mut init_error: Option<String> = None;
    let mut first_mcp_at: Option<f64> = None;
    let mut methods: Vec<String> = Vec::new();
    let mut requested_version: Option<String> = None;
    let mut inits: Vec<InitMsg> = Vec::new();
    let mut tools_printed = false;
    let mut abort_other_servers = false;
    let mut asked: Vec<Asked> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    let mut ping_calls: Vec<f64> = Vec::new();
    let mut waits = Waits::default();
    let mut set_servers_ok: Option<bool> = None;
    let mut set_servers_ping_turn: Option<usize> = None;
    let mut interrupt_sent_at: Option<f64> = None;
    let mut interrupt_outstanding: Option<bool> = None;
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
                waits.answered(p.stage, secs(t0, now));
            } else {
                i += 1;
            }
        }
        if interrupt_due.is_some_and(|d| d <= now) {
            interrupt_due = None;
            interrupt_sent_at = Some(secs(t0, now));
            interrupt_outstanding = Some(pending.iter().any(|p| p.stage == 4));
            send(&mut stdin, &control_request("live-interrupt", json!({"subtype": "interrupt"})));
            settle_until = Some(now + Duration::from_secs(15));
        }
        if settle_until.is_some_and(|d| d <= now) || eof {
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
        let ty = v["type"].as_str().unwrap_or("").to_string();
        match ty.as_str() {
            "system" if v["subtype"] == "init" => {
                let mut msg = InitMsg::default();
                let mut others: Vec<String> = Vec::new();
                if let Some(a) = v["mcp_servers"].as_array() {
                    for s in a {
                        if s["name"] == "ferrum" {
                            msg.ferrum.push(FerrumEntry { status: s["status"].as_str().map(|x| tidy(x, 30)), source: s["source"].as_str().map(|x| tidy(x, 20)) });
                        } else {
                            others.push(tidy(&s["name"].to_string(), 60));
                        }
                    }
                }
                inits.push(msg);
                if !tools_printed {
                    tools_printed = true;
                    let names: Vec<String> = v["tools"].as_array().map(|a| a.iter().filter_map(Value::as_str).map(|x| tidy(x, 60)).take(80).collect()).unwrap_or_default();
                    println!("L-- session tools: {} {names:?}", v["tools"].as_array().map(|a| a.len()).unwrap_or(0));
                    println!("L-- MCP servers other than ferrum: {} {others:?}", others.len());
                }
                if !others.is_empty() {
                    println!("L-- ABORT other MCP servers present: {others:?}");
                    abort_other_servers = true;
                    break;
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
                let waiting = pending.iter().any(|p| p.request_id == rid);
                pending.retain(|p| p.request_id != rid);
                waits.signal(stage, format!("control_cancel_request at {t}s{}", if waiting { " (for the waiting call)" } else { "" }));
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
                                waits.signal(stage, format!("notifications/cancelled at {t}s"));
                                pending.retain(|p| p.stage != stage);
                            }
                            ack
                        } else {
                            match method.as_str() {
                                "initialize" => {
                                    let ver = m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18").to_string();
                                    requested_version = Some(tidy(&ver, 20));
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
                                        waits.call(stage, t);
                                        pending.push(Pending {
                                            due: at + Duration::from_secs(WAIT_SECS),
                                            request_id: rid.clone(),
                                            reply: rpc_result(&id, json!({"content": [{"type": "text", "text": "DONE"}]})),
                                            stage,
                                        });
                                        if stage == 4 && interrupt_sent_at.is_none() {
                                            // the interrupt follows the call, not a clock
                                            interrupt_due = Some(at + Duration::from_secs(5));
                                        }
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
                        asked.push(Asked { tool: tool.clone(), server: req["mcp_server"]["name"].as_str().map(|s| tidy(s, 40)), source: req["mcp_server"]["source"].as_str().map(|s| tidy(s, 40)) });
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
                        pending.retain(|p| p.stage != 2);
                        send(&mut stdin, &control_request("live-set-servers", json!({"subtype": "mcp_set_servers", "servers": {"ferrum": {"type": "sdk", "name": "ferrum"}}})));
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), is_error: false });
                        set_servers_ping_turn = Some(turns.len() - 1);
                        send(&mut stdin, &user_message(PROMPT_PING));
                    }
                    3 => {
                        stage = 4;
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), is_error: false });
                        send(&mut stdin, &user_message(PROMPT_WAIT));
                        // fallback if the wait call never arrives; moved to call + 5 s when it does
                        interrupt_due = Some(next + Duration::from_secs(40));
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

    if abort_other_servers {
        println!("L-- stopped: no verdicts are printed (the session holds MCP servers other than ferrum); the child was killed");
        return;
    }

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
    let (v3, d3) = verdict_l3(&inits);
    line("L3 status", v3, d3);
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
        let (v, d) = verdict_l5(&waits.w2, t2.map(|t| t.started), t2.and_then(|t| t.ended), t2.is_some_and(|t| t.text.contains("DONE")), t2.is_some_and(|t| t.is_error));
        line("L5 wait", v, d);
    }
    // L6
    {
        let t = set_servers_ping_turn.and_then(|i| turns.get(i));
        let has = t.is_some_and(|t| t.text.contains(&nonce));
        let ok = set_servers_ok == Some(true) && has && ping_calls.len() >= 2;
        line("L6 set_servers", if ok { "PASS" } else { "FAIL" }, format!("mcp_set_servers answered success: {set_servers_ok:?}; second ping text has the nonce: {has}; tools/call ping total {}", ping_calls.len()));
    }
    // L7
    let (v7, d7) = verdict_l7(&inits, &asked, ping_calls.len());
    line("L7 collision", v7, d7);
    // L8
    line("L8 interrupt", "INFO", text_l8(interrupt_sent_at, interrupt_outstanding, &waits.w4.signals));
    if !denied.is_empty() {
        line("L-- denied tools", "INFO", format!("{denied:?}"));
    }
    let se = stderr_lines.lock().unwrap().clone();
    if !se.is_empty() {
        line("L-- stderr (filtered to MCP lines)", "INFO", format!("{se:?}"));
    }
    println!("L-- done at {end_t}s; the temporary directory is deleted now");
}

// ---- unit tests of the verdicts (not ignored: they run in every listing run) -------------------

#[cfg(test)]
mod verdicts {
    use super::*;

    fn e(status: &str, source: Option<&str>) -> FerrumEntry {
        FerrumEntry { status: Some(status.into()), source: source.map(str::to_string) }
    }
    fn init(entries: Vec<FerrumEntry>) -> InitMsg {
        InitMsg { ferrum: entries }
    }
    fn ask(tool: &str, source: Option<&str>) -> Asked {
        Asked { tool: tool.into(), server: Some("ferrum".into()), source: source.map(str::to_string) }
    }

    #[test]
    fn l3_stdio_connected_alone_is_not_a_pass() {
        let (v, _) = verdict_l3(&[init(vec![e("connected", Some("dynamic"))])]);
        assert_ne!(v, "PASS");
        let (v, _) = verdict_l3(&[init(vec![e("connected", Some("dynamic")), e("failed", Some("sdk"))])]);
        assert_ne!(v, "PASS");
        let (v, _) = verdict_l3(&[init(vec![e("connected", Some("sdk"))])]);
        assert_eq!(v, "PASS");
    }

    #[test]
    fn l3_without_source_fields_is_unknown() {
        let (v, _) = verdict_l3(&[init(vec![e("connected", None)])]);
        assert_eq!(v, "UNKNOWN");
    }

    #[test]
    fn l7_one_sdk_entry_in_each_of_four_inits_is_not_a_fail() {
        let inits: Vec<InitMsg> = (0..4).map(|_| init(vec![e("connected", Some("sdk"))])).collect();
        let (v, _) = verdict_l7(&inits, &[ask("mcp__ferrum__ping", Some("sdk"))], 1);
        assert_ne!(v, "FAIL");
        let (v3, _) = verdict_l3(&inits);
        assert_eq!(v3, "PASS");
    }

    #[test]
    fn l7_two_sdk_entries_in_one_message_is_a_fail() {
        let (v, _) = verdict_l7(&[init(vec![e("connected", Some("sdk")), e("connected", Some("sdk"))])], &[ask("mcp__ferrum__ping", Some("sdk"))], 1);
        assert_eq!(v, "FAIL");
    }

    #[test]
    fn l7_stdio_tool_reported_as_sdk_is_a_fail() {
        let (v, _) = verdict_l7(&[init(vec![e("connected", Some("sdk"))])], &[ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("sdk"))], 1);
        assert_eq!(v, "FAIL");
    }

    #[test]
    fn l7_stdio_tool_with_its_own_source_passes() {
        let (v, _) = verdict_l7(
            &[init(vec![e("connected", Some("sdk")), e("connected", Some("dynamic"))])],
            &[ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("dynamic"))],
            1,
        );
        assert_eq!(v, "PASS");
    }

    #[test]
    fn l7_without_source_fields_is_unknown() {
        let (v, _) = verdict_l7(&[init(vec![e("connected", None)])], &[ask("mcp__ferrum__ping", None)], 1);
        assert_eq!(v, "UNKNOWN");
    }

    #[test]
    fn l5_is_unaffected_by_a_later_stage_4_wait() {
        let mut w = Waits::default();
        w.call(2, 10.0);
        w.answered(2, 130.0);
        let before = verdict_l5(&w.w2, Some(8.0), Some(131.0), true, false);
        // stage 4: another call, a withdrawal signal, no answer
        w.call(4, 300.0);
        w.signal(4, "notifications/cancelled at 305s".into());
        let after = verdict_l5(&w.w2, Some(8.0), Some(131.0), true, false);
        assert_eq!(before, after);
        assert_eq!(after.0, "PASS");
        assert_eq!(w.w4.calls, 1);
        assert!(w.w2.signals.is_empty());
    }

    #[test]
    fn l8_says_when_no_call_was_outstanding() {
        let t = text_l8(Some(50.0), Some(false), &[]);
        assert!(t.contains("no call outstanding"), "{t}");
        let t = text_l8(Some(50.0), Some(true), &["control_cancel_request at 51s".into()]);
        assert!(t.contains("with a call outstanding") && t.contains("control_cancel_request"), "{t}");
    }
}
