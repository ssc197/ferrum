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
//! - Ctrl-C (SIGINT), SIGTERM and SIGHUP make the test kill the child's whole process group
//!   (`claude` and `fake_mcp`) with SIGKILL and then die of the signal. What is left behind:
//!   that temporary directory, and the CLI's own session files under its own directory. If the
//!   test is killed with SIGKILL (no handler can run), on Linux the kernel kills `claude`
//!   (`PR_SET_PDEATHSIG`) and `fake_mcp` exits when its stdin closes; on other Unix systems
//!   `claude` is not killed by the kernel and ends when its stdin closes, which can take a
//!   while (a `wait` call may be pending for up to 120 s);
//! - the test writes nothing under the home directory; no directory is added; the
//!   built-in file, shell, web and agent tools are switched off with `--disallowedTools`;
//! - `can_use_tool` is answered allow only for `mcp__ferrum__ping` / `mcp__ferrum__wait`,
//!   every other tool the CLI ASKS about is denied and its name printed. A tool the
//!   user's own settings already allow is never asked about; the CLI loads the
//!   user's settings (`--setting-sources user`; hooks are off). The test prints the
//!   tool names and MCP servers the session reports and stops at once if any MCP server
//!   other than `ferrum` is present;
//! - every environment variable whose name starts with `ANTHROPIC_`, and also
//!   `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_USE_FOUNDRY` and
//!   `AWS_BEARER_TOKEN_BEDROCK`, is removed from the child's environment. `CLAUDE_CODE_OAUTH_TOKEN`
//!   is NOT removed (it is a login token): if set, its name (never its value) is printed and
//!   the run uses it. This does NOT make the run "login only": the user's settings
//!   still load (`--setting-sources user`), so their `env` block, `apiKeyHelper`, allow
//!   rules, CLAUDE.md files and plugins still apply;
//! - a hard overall timeout kills the child and its whole process group;
//! - one line per check is printed (`L0` ... `L8`); no account field, token or environment
//!   is printed (names only for the removed `ANTHROPIC_*` variables) and the CLI's stderr is printed
//!   only as a few filtered lines about MCP with the home path and UUIDs replaced.
//!
//! 16; 4 and 7 partly).

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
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
/// Every environment variable with this prefix is removed from the child (a sweep, not a list).
const ENV_PREFIX_REMOVED: &str = "ANTHROPIC_";
/// Stages whose `system/init` messages and permission questions describe the launch itself
/// (1 ping, 2 wait); stage 3 follows `mcp_set_servers` and can differ on purpose.
const LAUNCH_STAGES: std::ops::RangeInclusive<u8> = 1..=2;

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
    /// The script stage in which the message arrived (1 ping, 2 wait, 3 set_servers + ping, ...).
    stage: u8,
    ferrum: Vec<FerrumEntry>,
}

/// One tool-permission question seen.
#[derive(Clone, Debug)]
struct Asked {
    stage: u8,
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

/// L1: the CLI answers the initialize control request.
fn verdict_l1(init_ok_at: Option<f64>, init_error: Option<&str>) -> (&'static str, String) {
    match (init_ok_at, init_error) {
        (Some(t), _) => ("PASS", format!("success at {t}s")),
        (None, Some(e)) => ("FAIL", format!("error: {e}")),
        (None, None) => ("FAIL", "no response".into()),
    }
}

/// L2: `initialize` then `tools/list` reached the SDK responder, in that order.
fn verdict_l2(methods: &[String], requested_version: Option<&str>) -> (&'static str, String) {
    let pos = |m: &str| methods.iter().position(|x| x == m);
    let ok = matches!((pos("initialize"), pos("tools/list")), (Some(a), Some(b)) if a < b);
    (if ok { "PASS" } else { "FAIL" }, format!("methods seen {:?}; requested protocolVersion {}", methods.iter().take(12).collect::<Vec<_>>(), requested_version.unwrap_or("none")))
}

/// L4: `ping` asked in turn 1 with `(ferrum, sdk)`, `tools/call ping` reached the responder in turn 1,
/// and turn 1's text holds the turn-1 nonce.
fn verdict_l4(asked: &[Asked], pings_in_turn1: usize, nonce_in_turn1: bool) -> (&'static str, String) {
    let ping_asked: Vec<&Asked> = asked.iter().filter(|a| a.stage == 1 && a.tool == "mcp__ferrum__ping").collect();
    let sdk_ping = ping_asked.iter().any(|a| a.server.as_deref() == Some("ferrum") && a.source.as_deref() == Some("sdk"));
    let ok = sdk_ping && pings_in_turn1 > 0 && nonce_in_turn1;
    (
        if ok { "PASS" } else { "FAIL" },
        format!(
            "can_use_tool ping asked {} time(s) with (server, source) {:?}; tools/call ping in turn 1 {pings_in_turn1} time(s); final text has the nonce: {nonce_in_turn1}",
            ping_asked.len(),
            ping_asked.iter().map(|a| (a.server.clone(), a.source.clone())).collect::<Vec<_>>(),
        ),
    )
}

/// L6: `mcp_set_servers` answered success, and a ping in turn 3 (its own nonce) reached the
/// responder and came back in turn 3's text.
fn verdict_l6(set_servers_ok: Option<bool>, turn3_has_nonce: bool, pings_in_turn3: usize) -> (&'static str, String) {
    let ok = set_servers_ok == Some(true) && turn3_has_nonce && pings_in_turn3 >= 1;
    (if ok { "PASS" } else { "FAIL" }, format!("mcp_set_servers answered success: {set_servers_ok:?}; turn 3 text has turn 3's own nonce: {turn3_has_nonce}; tools/call ping in turn 3 {pings_in_turn3} time(s)"))
}

/// How many `tools/call ping` arrived in the given script stage.
fn pings_in(ping_stages: &[u8], stage: u8) -> usize {
    ping_stages.iter().filter(|s| **s == stage).count()
}

/// Whether the reply to the `wait` prompt is the word DONE and nothing else (case-sensitive;
/// surrounding punctuation and a repeat of the word, as when the assistant text and the
/// result text are joined, are fine; "not DONE" is not).
fn reply_is_done(text: &str) -> bool {
    let mut words = text.split_whitespace().peekable();
    words.peek().is_some() && words.all(|w| w.trim_matches(|c: char| c.is_ascii_punctuation()) == "DONE")
}

/// Other credential routes removed from the child by name (besides the `ANTHROPIC_` prefix).
const ENV_NAMES_REMOVED: &[&str] = &["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "AWS_BEARER_TOKEN_BEDROCK"];
/// A login token: NOT removed (it is the user's login), but its name is printed when set.
const ENV_LOGIN_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// The environment variables to remove from the child: the `ANTHROPIC_` prefix sweep and the
/// names in `ENV_NAMES_REMOVED`.
fn removed_vars(vars: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    vars.filter(|k| k.as_encoded_bytes().starts_with(ENV_PREFIX_REMOVED.as_bytes()) || ENV_NAMES_REMOVED.iter().any(|n| k == n)).collect()
}

/// The names (never values) of set variables that carry a login token the run will use.
fn login_token_names(vars: impl Iterator<Item = std::ffi::OsString>) -> Vec<std::ffi::OsString> {
    vars.filter(|k| k == ENV_LOGIN_TOKEN).collect()
}

/// Whether the turn's reply is DONE: the `result` string, or (only without a result) the LAST
/// assistant text block. Lead-in text before the tool call does not count against it.
fn turn_is_done(result: Option<&str>, last_assistant: &str) -> bool {
    reply_is_done(result.unwrap_or(last_assistant))
}

/// Whether the signal handler may `killpg` this process group id (0 and 1 would hit the
/// test's own group or every process).
fn may_kill_group(pgid: i32) -> bool {
    pgid > 1
}

fn is_sdk(e: &FerrumEntry) -> bool {
    e.source.as_deref() == Some("sdk")
}

/// L3: the SDK server is `connected` (an entry named `ferrum` with source `sdk`).
fn verdict_l3(inits: &[InitMsg]) -> (&'static str, String) {
    let inits: Vec<&InitMsg> = inits.iter().filter(|m| LAUNCH_STAGES.contains(&m.stage)).collect();
    let all: Vec<&FerrumEntry> = inits.iter().flat_map(|m| m.ferrum.iter()).collect();
    let shown = format!("system/init messages (launch stages) {}; entries named ferrum {:?}", inits.len(), all.iter().map(|e| (e.status.clone(), e.source.clone())).collect::<Vec<_>>());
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
    let inits: Vec<&InitMsg> = inits.iter().filter(|m| LAUNCH_STAGES.contains(&m.stage)).collect();
    let asked: Vec<&Asked> = asked.iter().filter(|a| LAUNCH_STAGES.contains(&a.stage)).collect();
    let sdk_per_msg_max = inits.iter().map(|m| m.ferrum.iter().filter(|e| is_sdk(e)).count()).max().unwrap_or(0);
    let ping: Vec<&Asked> = asked.iter().copied().filter(|a| a.tool == "mcp__ferrum__ping").collect();
    let echo: Vec<&Asked> = asked.iter().copied().filter(|a| a.tool == "mcp__ferrum__echo").collect();
    let any_source = inits.iter().flat_map(|m| m.ferrum.iter()).any(|e| e.source.is_some()) || asked.iter().any(|a| a.source.is_some());
    // the duplicate name was dropped: every init lists exactly one `ferrum`, and it is the sdk one
    let stdio_absent = !inits.is_empty() && inits.iter().all(|m| m.ferrum.len() == 1 && is_sdk(&m.ferrum[0]));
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
    if w.calls == 1 && w.answered.is_some() && w.signals.is_empty() && !is_error && done {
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
    ("FAIL", format!("wait calls {}; call at {:?}s; reply sent at {:?}s; turn 2 ended at {:?}s (error: {is_error}); CLI withdrawal signals: {:?}; reply is DONE: {done}; call outlived the turn: {background}", w.calls, w.started, w.answered, turn_ended, w.signals))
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
        // `take()`: a second call (kill, then Drop) finds nothing, so a pid the system has
        // reused since the first `wait()` is never signalled
        if let Some(mut c) = self.0.take() {
            // zeroed BEFORE the kill and the wait: once the child is reaped its pid can be
            // reused, and the signal handler must not see it any more
            let g = CHILD_PGID.swap(0, Ordering::SeqCst);
            // the child is its own process group leader (`process_group(0)`)
            if may_kill_group(g) {
                unsafe {
                    libc::killpg(g, libc::SIGKILL);
                }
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

/// The child's process group, for the signal handler (0: none to kill).
static CHILD_PGID: AtomicI32 = AtomicI32::new(0);

extern "C" fn kill_group_then_die(sig: libc::c_int) {
    let g = CHILD_PGID.load(Ordering::SeqCst);
    if may_kill_group(g) {
        // only async-signal-safe calls from here on
        unsafe {
            libc::killpg(g, libc::SIGKILL);
        }
    }
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

/// Ctrl-C (SIGINT), SIGTERM and SIGHUP kill the child's whole process group, then the test dies
/// of the same signal. (`process_group(0)` keeps the terminal's Ctrl-C away from the child, so
/// nothing else would.)
fn install_kill_on_signal() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe {
            libc::signal(sig, kill_group_then_die as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
    }
}

fn kill_signals_set() -> libc::sigset_t {
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut set, sig);
        }
        set
    }
}

/// Blocks SIGINT/SIGTERM/SIGHUP in this thread; returns whether it worked and the old mask.
fn block_kill_signals() -> (bool, libc::sigset_t) {
    unsafe {
        let set = kill_signals_set();
        let mut old: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut old);
        let ok = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut old) == 0;
        (ok, old)
    }
}

fn restore_mask(old: &libc::sigset_t) {
    unsafe {
        libc::pthread_sigmask(libc::SIG_SETMASK, old, std::ptr::null_mut());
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
    /// The `result` string of the turn, if the CLI sent one.
    result: Option<String>,
    /// The last assistant text block of the turn.
    last_assistant: String,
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

    let removed = removed_vars(std::env::vars_os().map(|(k, _)| k));
    println!("L-- env: {ENV_PREFIX_REMOVED}* and {ENV_NAMES_REMOVED:?} variables set here and removed from the child (names only): {:?}", removed.iter().map(|n| tidy(&n.to_string_lossy(), 60)).collect::<Vec<_>>());
    for n in login_token_names(std::env::vars_os().map(|(k, _)| k)) {
        println!("L-- env: {} is set and is NOT removed: the run uses it (value never printed)", tidy(&n.to_string_lossy(), 60));
    }
    let mut cmd = Command::new(&program);
    cmd.args(&args).current_dir(&cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    for n in &removed {
        cmd.env_remove(n);
    }
    // The three signals are blocked from before the spawn until the child's group id is stored,
    // so a Ctrl-C in that window waits instead of finding no group to kill; the child gets the
    // old mask back in `pre_exec`. If the test process dies without running Drop (SIGKILL,
    // abort), on Linux the kernel kills `claude` with it (`PR_SET_PDEATHSIG`); `fake_mcp` then
    // reads end-of-file on its stdin and exits.
    let (blocked, old_mask) = block_kill_signals();
    unsafe {
        cmd.pre_exec(move || {
            restore_mask(&old_mask);
            #[cfg(target_os = "linux")]
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    install_kill_on_signal();
    let spawned = cmd.spawn();
    if let Ok(c) = &spawned {
        CHILD_PGID.store(c.id() as i32, Ordering::SeqCst);
    }
    if blocked {
        restore_mask(&old_mask);
    }
    let child = spawned.expect("claude could not be started");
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
    // Turn 1 and turn 3 each get their own nonce (different prefix and digits), so turn 3 cannot
    // pass by repeating turn 1's answer from the conversation history.
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(7);
    let nonce = format!("nonce1-{:x}", ns & 0xffff_ffff_ffff);
    let nonce3 = format!("nonce3-{:x}", (ns.rotate_left(17) ^ 0x5a5a_a5a5_1234) & 0xffff_ffff_ffff);
    send(&mut stdin, &control_request("live-init", json!({"subtype": "initialize", "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": 600000}}})));
    let mut turns: Vec<Turn> = vec![Turn { started: secs(t0, Instant::now()), ended: None, text: String::new(), result: None, last_assistant: String::new(), is_error: false }];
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
    let mut ping_stages: Vec<u8> = Vec::new();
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
                let mut msg = InitMsg { stage, ..InitMsg::default() };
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
                                        ping_stages.push(stage);
                                        let text = if stage == 3 { &nonce3 } else { &nonce };
                                        rpc_result(&id, json!({"content": [{"type": "text", "text": text}]}))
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
                        asked.push(Asked { stage, tool: tool.clone(), server: req["mcp_server"]["name"].as_str().map(|s| tidy(s, 40)), source: req["mcp_server"]["source"].as_str().map(|s| tidy(s, 40)) });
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
                            turn.last_assistant = txt.to_string();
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
                        turn.result = Some(r.to_string());
                    }
                }
                // Next step of the script.
                let next = Instant::now();
                match stage {
                    1 => {
                        stage = 2;
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), result: None, last_assistant: String::new(), is_error: false });
                        send(&mut stdin, &user_message(PROMPT_WAIT));
                    }
                    2 => {
                        stage = 3;
                        pending.retain(|p| p.stage != 2);
                        send(&mut stdin, &control_request("live-set-servers", json!({"subtype": "mcp_set_servers", "servers": {"ferrum": {"type": "sdk", "name": "ferrum"}}})));
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), result: None, last_assistant: String::new(), is_error: false });
                        set_servers_ping_turn = Some(turns.len() - 1);
                        send(&mut stdin, &user_message(PROMPT_PING));
                    }
                    3 => {
                        stage = 4;
                        turns.push(Turn { started: secs(t0, next), ended: None, text: String::new(), result: None, last_assistant: String::new(), is_error: false });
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
    let (v1, d1) = verdict_l1(init_ok_at, init_error.as_deref());
    line("L1 initialize", v1, d1);
    // L2
    let (v2, d2) = verdict_l2(&methods, requested_version.as_deref());
    line("L2 handshake", v2, d2);
    // L3
    let (v3, d3) = verdict_l3(&inits);
    line("L3 status", v3, d3);
    // L4
    let nonce_in_turn1 = turns.first().is_some_and(|t| t.text.contains(&nonce));
    let (v4, d4) = verdict_l4(&asked, pings_in(&ping_stages, 1), nonce_in_turn1);
    line("L4 call", v4, d4);
    // L5
    {
        let t2 = turns.get(1);
        let (v, d) = verdict_l5(&waits.w2, t2.map(|t| t.started), t2.and_then(|t| t.ended), t2.is_some_and(|t| turn_is_done(t.result.as_deref(), &t.last_assistant)), t2.is_some_and(|t| t.is_error));
        line("L5 wait", v, d);
    }
    // L6
    {
        let t = set_servers_ping_turn.and_then(|i| turns.get(i));
        let has = t.is_some_and(|t| t.text.contains(&nonce3));
        let (v, d) = verdict_l6(set_servers_ok, has, pings_in(&ping_stages, 3));
        line("L6 set_servers", v, d);
    }
    // L7
    let (v7, d7) = verdict_l7(&inits, &asked, pings_in(&ping_stages, 1));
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
    fn init_at(stage: u8, entries: Vec<FerrumEntry>) -> InitMsg {
        InitMsg { stage, ferrum: entries }
    }
    fn init(entries: Vec<FerrumEntry>) -> InitMsg {
        init_at(1, entries)
    }
    fn ask_at(stage: u8, tool: &str, source: Option<&str>) -> Asked {
        Asked { stage, tool: tool.into(), server: Some("ferrum".into()), source: source.map(str::to_string) }
    }
    fn ask(tool: &str, source: Option<&str>) -> Asked {
        ask_at(1, tool, source)
    }
    fn os(s: &str) -> std::ffi::OsString {
        s.into()
    }

    // L1
    #[test]
    fn l1_passes_on_success_and_fails_on_error_or_silence() {
        assert_eq!(verdict_l1(Some(1.5), None).0, "PASS");
        assert_eq!(verdict_l1(Some(1.5), Some("late error")).0, "PASS");
        let (v, d) = verdict_l1(None, Some("boom"));
        assert_eq!(v, "FAIL");
        assert!(d.contains("boom"), "{d}");
        assert_eq!(verdict_l1(None, None), ("FAIL", "no response".into()));
    }

    // L2
    #[test]
    fn l2_needs_initialize_before_tools_list() {
        let m = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(verdict_l2(&m(&["initialize", "tools/list"]), Some("2025-06-18")).0, "PASS");
        assert_eq!(verdict_l2(&m(&["initialize", "ping", "tools/list", "tools/call"]), None).0, "PASS");
        assert_eq!(verdict_l2(&m(&["tools/list", "initialize"]), None).0, "FAIL");
        assert_eq!(verdict_l2(&m(&["initialize"]), None).0, "FAIL");
        assert_eq!(verdict_l2(&m(&["tools/list"]), None).0, "FAIL");
        assert_eq!(verdict_l2(&[], None).0, "FAIL");
        assert!(verdict_l2(&m(&["initialize", "tools/list"]), Some("2025-06-18")).1.contains("2025-06-18"));
    }

    // L3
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
    fn l3_ignores_inits_after_set_servers() {
        // the only connected sdk entry comes from a stage-3 init: not evidence for the launch
        let (v, _) = verdict_l3(&[init_at(1, vec![e("failed", Some("sdk"))]), init_at(3, vec![e("connected", Some("sdk"))])]);
        assert_eq!(v, "FAIL");
        // and a stage-3-only run has nothing to judge
        let (v, _) = verdict_l3(&[init_at(3, vec![e("connected", Some("sdk"))])]);
        assert_eq!(v, "FAIL");
    }

    // L4
    #[test]
    fn l4_needs_the_sdk_ask_a_turn_1_call_and_the_nonce() {
        let sdk = [ask("mcp__ferrum__ping", Some("sdk"))];
        assert_eq!(verdict_l4(&sdk, 1, true).0, "PASS");
        assert_eq!(verdict_l4(&sdk, 0, true).0, "FAIL", "no call in turn 1");
        assert_eq!(verdict_l4(&sdk, 1, false).0, "FAIL", "no nonce");
        assert_eq!(verdict_l4(&[], 1, true).0, "FAIL", "never asked");
        assert_eq!(verdict_l4(&[ask("mcp__ferrum__ping", Some("dynamic"))], 1, true).0, "FAIL", "asked with the stdio source");
        assert_eq!(verdict_l4(&[ask("mcp__ferrum__ping", None)], 1, true).0, "FAIL", "no source");
        assert_eq!(verdict_l4(&[ask("mcp__ferrum__echo", Some("sdk"))], 1, true).0, "FAIL", "another tool");
    }

    #[test]
    fn pings_are_counted_per_stage() {
        // two pings in turn 1 must not count for turn 3, and a turn-3 ping not for turn 1
        assert_eq!(pings_in(&[1, 1], 3), 0);
        assert_eq!(pings_in(&[1, 3], 3), 1);
        assert_eq!(pings_in(&[1, 3], 1), 1);
        assert_eq!(pings_in(&[3], 1), 0);
    }

    // L6
    #[test]
    fn l6_needs_success_the_own_nonce_and_a_ping_in_turn_3() {
        assert_eq!(verdict_l6(Some(true), true, 1).0, "PASS");
        assert_eq!(verdict_l6(Some(true), true, 3).0, "PASS");
        assert_eq!(verdict_l6(Some(true), true, 0).0, "FAIL", "no ping after the set_servers turn began");
        assert_eq!(verdict_l6(Some(true), false, 1).0, "FAIL", "nonce missing (or only repeated from history)");
        assert_eq!(verdict_l6(Some(false), true, 1).0, "FAIL");
        assert_eq!(verdict_l6(None, true, 1).0, "FAIL");
    }

    // L7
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
        // the stdio entry is also reported sdk; ping and echo look clean, so only the
        // per-message count can catch it
        let (v, d) = verdict_l7(&[init(vec![e("connected", Some("sdk")), e("connected", Some("sdk"))])], &[ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("dynamic"))], 1);
        assert_eq!(v, "FAIL");
        assert!(d.contains("two ferrum entries"), "{d}");
    }

    #[test]
    fn l7_stdio_tool_reported_as_sdk_is_a_fail() {
        let (v, _) = verdict_l7(&[init(vec![e("connected", Some("sdk"))])], &[ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("sdk"))], 1);
        assert_eq!(v, "FAIL");
    }

    #[test]
    fn l7_ping_with_a_non_sdk_source_is_a_fail() {
        let (v, _) = verdict_l7(&[init(vec![e("connected", Some("sdk"))])], &[ask("mcp__ferrum__ping", Some("dynamic"))], 1);
        assert_eq!(v, "FAIL");
    }

    #[test]
    fn l7_stdio_tool_with_its_own_source_passes() {
        let (v, d) = verdict_l7(
            &[init(vec![e("connected", Some("sdk")), e("connected", Some("dynamic"))])],
            &[ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("dynamic"))],
            1,
        );
        assert_eq!(v, "PASS");
        assert!(d.contains("non-sdk source"), "{d}");
        // without the call that reached the SDK responder it is not a pass
        let (v, _) = verdict_l7(
            &[init(vec![e("connected", Some("sdk")), e("connected", Some("dynamic"))])],
            &[ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("dynamic"))],
            0,
        );
        assert_eq!(v, "UNKNOWN");
    }

    #[test]
    fn l7_one_entry_left_passes_only_when_it_is_the_sdk_one() {
        let ping = [ask("mcp__ferrum__ping", Some("sdk"))];
        // the duplicate name was dropped and the sdk one stayed: PASS
        let (v, d) = verdict_l7(&[init(vec![e("connected", Some("sdk"))])], &ping, 1);
        assert_eq!(v, "PASS");
        assert!(d.contains("only one ferrum"), "{d}");
        // the one left is the stdio one: the SDK server is not what answered, never a pass
        let (v, _) = verdict_l7(&[init(vec![e("connected", Some("dynamic"))])], &ping, 1);
        assert_ne!(v, "PASS");
        // no call reached the SDK responder
        let (v, _) = verdict_l7(&[init(vec![e("connected", Some("sdk"))])], &ping, 0);
        assert_eq!(v, "UNKNOWN");
        // no init at all
        let (v, _) = verdict_l7(&[], &ping, 1);
        assert_ne!(v, "PASS");
    }

    #[test]
    fn l7_ignores_what_the_set_servers_stage_reports() {
        // a stage-3 init with two sdk entries, or an echo asked later, is not the launch collision
        let inits = [init_at(1, vec![e("connected", Some("sdk"))]), init_at(3, vec![e("connected", Some("sdk")), e("connected", Some("sdk"))])];
        let (v, _) = verdict_l7(&inits, &[ask("mcp__ferrum__ping", Some("sdk")), ask_at(3, "mcp__ferrum__echo", Some("sdk"))], 1);
        assert_eq!(v, "PASS");
    }

    #[test]
    fn l7_without_source_fields_is_unknown() {
        let (v, _) = verdict_l7(&[init(vec![e("connected", None)])], &[ask("mcp__ferrum__ping", None)], 1);
        assert_eq!(v, "UNKNOWN");
    }

    // L5
    fn w_answered(calls: u32, started: f64, answered: f64) -> WaitObs {
        WaitObs { calls, started: Some(started), answered: Some(answered), signals: vec![] }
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
    fn l5_passes_only_on_one_call_no_signal_no_error_and_exact_done() {
        let ok = w_answered(1, 10.0, 130.0);
        assert_eq!(verdict_l5(&ok, Some(8.0), Some(131.0), true, false).0, "PASS");
        assert_eq!(verdict_l5(&w_answered(2, 10.0, 130.0), Some(8.0), Some(131.0), true, false).0, "FAIL", "a second call: the CLI retried");
        let mut sig = w_answered(1, 10.0, 130.0);
        sig.signals.push("notifications/cancelled at 60s".into());
        assert_eq!(verdict_l5(&sig, Some(8.0), Some(131.0), true, false).0, "FAIL", "a withdrawal signal");
        assert_eq!(verdict_l5(&ok, Some(8.0), Some(131.0), true, true).0, "FAIL", "the turn is an error");
        assert_eq!(verdict_l5(&ok, Some(8.0), Some(131.0), false, false).0, "FAIL", "no DONE");
    }

    #[test]
    fn l5_fails_when_the_call_never_arrived() {
        let (v, d) = verdict_l5(&WaitObs::default(), Some(8.0), Some(40.0), false, false);
        assert_eq!(v, "FAIL");
        assert!(d.contains("wait calls 0"), "{d}");
    }

    #[test]
    fn l5_fails_and_says_when_the_cli_gave_up_before_the_reply() {
        // the call was made at 10 s, the turn ended at 70 s (error), the reply was due at 130 s
        let gave_up = WaitObs { calls: 1, started: Some(10.0), answered: Some(130.0), signals: vec!["control_cancel_request at 70s".into()] };
        let (v, d) = verdict_l5(&gave_up, Some(8.0), Some(70.0), false, true);
        assert_eq!(v, "FAIL");
        assert!(d.contains("call outlived the turn: true") && d.contains("control_cancel_request"), "{d}");
        // the turn ended before the reply was ever due (the test stopped first)
        let never = WaitObs { calls: 1, started: Some(10.0), answered: None, signals: vec![] };
        let (v, d) = verdict_l5(&never, Some(8.0), Some(70.0), false, true);
        assert_eq!(v, "FAIL");
        assert!(d.contains("never due"), "{d}");
        // no turn end at all (hard timeout)
        let (v, d) = verdict_l5(&never, Some(8.0), None, false, false);
        assert_eq!(v, "FAIL");
        assert!(d.contains("call outlived the turn: unknown"), "{d}");
        // the reply came before the turn ended but the text is wrong
        let (v, d) = verdict_l5(&w_answered(1, 10.0, 130.0), Some(8.0), Some(131.0), false, false);
        assert_eq!(v, "FAIL");
        assert!(d.contains("call outlived the turn: false"), "{d}");
    }

    #[test]
    fn a_lead_in_before_the_tool_call_does_not_fail_l5() {
        // "I will call the tool now." then the tool, then the result DONE
        let ok = w_answered(1, 10.0, 130.0);
        let done = turn_is_done(Some("DONE"), "I will call the tool now.");
        assert!(done);
        assert_eq!(verdict_l5(&ok, Some(8.0), Some(131.0), done, false).0, "PASS");
        // no result: the last assistant block decides, not the lead-in
        assert!(turn_is_done(None, "DONE"));
        assert!(!turn_is_done(None, "Calling the tool."));
        // a wrong result is not rescued by the last assistant block
        assert!(!turn_is_done(Some("not DONE"), "DONE"));
        assert!(!turn_is_done(None, ""));
    }

    #[test]
    fn l5_fail_detail_shows_the_reply_check() {
        let (_, d) = verdict_l5(&w_answered(1, 10.0, 130.0), Some(8.0), Some(131.0), false, false);
        assert!(d.contains("reply is DONE: false"), "{d}");
    }

    #[test]
    fn l4_counts_only_stage_1_asks() {
        let late = [ask_at(3, "mcp__ferrum__ping", Some("sdk"))];
        assert_eq!(verdict_l4(&late, 1, true).0, "FAIL");
        let both = [ask_at(3, "mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__ping", Some("sdk"))];
        assert_eq!(verdict_l4(&both, 1, true).0, "PASS");
    }

    #[test]
    fn other_credential_routes_are_removed_and_the_login_token_is_not() {
        let vars = ["CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX", "CLAUDE_CODE_USE_FOUNDRY", "AWS_BEARER_TOKEN_BEDROCK", "CLAUDE_CODE_OAUTH_TOKEN", "AWS_PROFILE", "CLAUDE_CODE_USE_BEDROCK_X", "PATH"].map(os);
        let got = removed_vars(vars.clone().into_iter());
        assert_eq!(got, vec![os("CLAUDE_CODE_USE_BEDROCK"), os("CLAUDE_CODE_USE_VERTEX"), os("CLAUDE_CODE_USE_FOUNDRY"), os("AWS_BEARER_TOKEN_BEDROCK")]);
        assert_eq!(login_token_names(vars.into_iter()), vec![os("CLAUDE_CODE_OAUTH_TOKEN")]);
        assert!(login_token_names([os("PATH")].into_iter()).is_empty());
    }

    #[test]
    fn done_must_be_the_exact_word() {
        assert!(reply_is_done("DONE"));
        assert!(reply_is_done("DONE."));
        assert!(reply_is_done("  DONE \n"));
        assert!(reply_is_done("DONE DONE"), "assistant text and result text joined");
        assert!(!reply_is_done("not DONE"));
        assert!(!reply_is_done("It is not DONE yet"));
        assert!(!reply_is_done("UNDONE"));
        assert!(!reply_is_done("done"));
        assert!(!reply_is_done(""));
    }

    // L8
    #[test]
    fn l8_says_when_no_call_was_outstanding() {
        let t = text_l8(Some(50.0), Some(false), &[]);
        assert!(t.contains("no call outstanding"), "{t}");
        let t = text_l8(Some(50.0), Some(true), &["control_cancel_request at 51s".into()]);
        assert!(t.contains("with a call outstanding") && t.contains("control_cancel_request"), "{t}");
    }

    // environment and signals
    #[test]
    fn every_anthropic_variable_is_swept_and_nothing_else() {
        let vars = ["ANTHROPIC_API_KEY", "ANTHROPIC_FOO_FUTURE", "ANTHROPIC_", "PATH", "HOME", "NOT_ANTHROPIC_X", "anthropic_lower", "ANTHROPIC"].map(os);
        let got = removed_vars(vars.into_iter());
        assert_eq!(got, vec![os("ANTHROPIC_API_KEY"), os("ANTHROPIC_FOO_FUTURE"), os("ANTHROPIC_")]);
        assert!(removed_vars(std::iter::empty()).is_empty());
    }

    #[test]
    fn a_non_utf8_anthropic_name_is_swept_too() {
        use std::os::unix::ffi::OsStringExt;
        let mut name = b"ANTHROPIC_".to_vec();
        name.push(0xff);
        let got = removed_vars(vec![std::ffi::OsString::from_vec(name.clone())].into_iter());
        assert_eq!(got, vec![std::ffi::OsString::from_vec(name)]);
    }

    #[test]
    fn the_signal_handler_never_kills_group_0_1_or_a_negative_one() {
        assert!(!may_kill_group(0), "0 is the caller's own group");
        assert!(!may_kill_group(1), "1 is init's");
        assert!(!may_kill_group(-1), "-1 is every process");
        assert!(may_kill_group(2));
        assert!(may_kill_group(4242));
    }
}
