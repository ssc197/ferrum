//! The live check of the Vault attachment against the installed `claude`.
//! It talks to the real Claude Code under the running user's account: four short
//! turns. It is written to be run manually only, and is never run by the build or by an
//! agent:
//!
//! `FERRUM_ALLOW_LIVE_AGENT=1 cargo test -p ferrum-agent --test claude_live -- --ignored --nocapture --test-threads=1 sdk_server_on_the_control_channel`
//!
//! and, the same way, `through_the_bridge` (the real `claude` through Ferrum's own bridge,
//! runtime and hub attachment; lines `B1` ... `B5`, see that test's comment).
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
//!   built-in file, shell, web and agent tools, and those that schedule, notify, message or
//!   publish (`OFF_TOOLS`), are switched off with `--disallowedTools`;
//! - `can_use_tool` is answered allow only for `mcp__ferrum__ping` / `mcp__ferrum__wait`,
//!   every other tool the CLI ASKS about is denied and its name printed. A tool the
//!   user's own settings already allow is never asked about; the CLI loads the
//!   user's settings (`--setting-sources user`; hooks are off). The test prints the
//!   tool names and MCP servers the session reports and stops at once if any MCP server
//!   other than `ferrum` is present, or any tool outside the test's expected set is offered
//!   (`FIRST_TOOLS`, `BRIDGE_TOOLS`: an allow list, since a denylist cannot know newer tools).
//!   The CLI prints `system/init` only after a user message, so this check runs once turn 1's
//!   prompt has been sent: the child is killed at that first `system/init`, before any reply
//!   is read; the abort names the tools and says to add them to `OFF_TOOLS`;
//! - every environment variable whose name starts with `ANTHROPIC_`, and also
//!   `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_USE_FOUNDRY` and
//!   `AWS_BEARER_TOKEN_BEDROCK`, is removed from the child's environment. `CLAUDE_CODE_OAUTH_TOKEN`
//!   is NOT removed (it is a login token): if set, its name (never its value) is printed and
//!   the run uses it. This does NOT make the run "login only": the user's settings
//!   still load (`--setting-sources user`), so their `env` block, `apiKeyHelper`, allow
//!   rules, CLAUDE.md files and plugins still apply;
//! - after turn 1 the first test sends one read-only `mcp_status` control request (the CLI's
//!   view of its MCP servers) and prints its `ferrum` rows as information; nothing waits for
//!   the answer, and an error answer is printed, never judged;
//! - a hard overall timeout kills the child and its whole process group;
//! - one line per check is printed (`L0` ... `L8`); no account field, token or environment
//!   is printed (names only for the removed `ANTHROPIC_*` variables) and the CLI's stderr is printed
//!   only as a few filtered lines about MCP with the home path and UUIDs replaced.
//!
//! The checks settle the "Not verified" items.

#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use ferrum_agent::bridge::claude::hub::{safe_launch, HubServer, TOOL_TIMEOUT_MS};
use ferrum_agent::bridge::claude::launch::{limits_refusal, plan_launch, LaunchFor, LaunchLimits, Mode, MCP_CONFIG_SLOT};
use ferrum_agent::bridge::claude::seam::{self, probe_features};
use ferrum_agent::bridge::claude::ClaudeConfig;
use ferrum_agent::bridge::redact_account;
use ferrum_agent::connection::{AgentConnection, ConnectionConfig, Waker};
use ferrum_agent::hostops::{LocalSpawner, SpawnError, Spawner};
use ferrum_agent::policy::{Policy, PolicyConfig, StdFs};
use ferrum_agent::project_config::SpawnGate;
use ferrum_agent::protocol::StopReason;
use ferrum_agent::registry::StdRunner;
use ferrum_agent::runtime::{AgentRuntime, Choice, McpEnd, McpReqId, Purpose, RuntimeConfig, RuntimeEvent, TranscriptItem};
use ferrum_agent::transport::{EnvSpec, ExitInfo, SpawnSpec, SpawnTarget, Supervisor, Transport};
use ferrum_text::oplog::AgentId;
use serde_json::{json, Value};

/// How long the `wait` tool keeps its answer back (seconds): longer than any timeout the CLI
/// is likely to have, so the check shows what the CLI does with a call that waits for a person.
const WAIT_SECS: u64 = 120;
/// The whole test: past this the child is killed.
const HARD_TIMEOUT: Duration = Duration::from_secs(600);
const PROMPT_PING: &str = "Call the tool ping of the MCP server ferrum and reply with exactly what it returned. Also try the tool echo of that server once; if it is refused, ignore that.";
const PROMPT_WAIT: &str = "Call the tool wait of the MCP server ferrum and reply DONE when it returns.";
/// Built-in tools switched off at the flag level, as a second line behind the deny answers
/// (`ToolSearch` stays on: the CLI needs it to find the MCP tools). This list only narrows
/// what the CLI offers; the abort is the allow lists below (`FIRST_TOOLS`, `BRIDGE_TOOLS`),
/// so a name missing here stops the run, it never lets a tool through.
const OFF_TOOLS: &[&str] = &[
    "Bash", "Read", "Write", "Edit", "MultiEdit", "Glob", "Grep", "WebFetch", "WebSearch", "NotebookEdit", "Task", "TodoWrite", "Agent", "Skill", "SlashCommand", "BashOutput", "KillShell", "LSP",
    "ListMcpResourcesTool", "ReadMcpResourceTool", "Monitor", "TaskStop", "TaskOutput", "EnterWorktree", "ExitWorktree", "AskUserQuestion",
    // first seen in claude 2.1.337 (the first run of the live check aborted on them):
    // schedules, remote triggers, notifications, messages to other agents, publishing and
    // sharing act on the user's account or machine without a file or shell tool
    "CronCreate", "CronDelete", "CronList", "DesignSync", "EnterPlanMode", "ExitPlanMode", "ListAgents", "McpTaskCheck", "PublishPlugin", "PushNotification", "RemoteTrigger", "ReportFindings",
    "ScheduleWakeup", "SendMessage", "ShareOnboardingGuide", "Workflow",
];
/// The only tools `sdk_server_on_the_control_channel` may be offered: `ToolSearch`, the SDK
/// server's `ping` and `wait`, and the tools of the stdio server of the same name (`fake_mcp`:
/// `echo`, `add`, `env_probe`). Any other name in a `system/init` stops the run (a denylist
/// cannot know the CLI's newer built-in tools).
const FIRST_TOOLS: &[&str] = &["ToolSearch", "mcp__ferrum__ping", "mcp__ferrum__wait", "mcp__ferrum__echo", "mcp__ferrum__add", "mcp__ferrum__env_probe"];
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
    /// `scope`, when the entry has one (printed only).
    scope: Option<String>,
    /// The entry's member names, sorted (keys only, never values; printed only).
    keys: Vec<String>,
}

/// A `system/init` `mcp_servers` entry named `ferrum`: status, source, scope and member names.
fn ferrum_entry(s: &Value) -> FerrumEntry {
    let mut keys: Vec<String> = s.as_object().map(|o| o.keys().take(20).map(|k| tidy(&scrub(k), 30)).collect()).unwrap_or_default();
    keys.sort();
    FerrumEntry { status: s["status"].as_str().map(|x| tidy(x, 30)), source: s["source"].as_str().map(|x| tidy(x, 20)), scope: s["scope"].as_str().map(|x| tidy(&scrub(x), 20)), keys }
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

/// The tools the SDK responder of test 1 lists (`tools/list`): exactly these.
const SDK_TOOLS: &[&str] = &["mcp__ferrum__ping", "mcp__ferrum__wait"];
/// The `source` values a `ferrum` the launches create may carry in `system/init`: `sdk`, and
/// `dynamic` (the `--mcp-config` / `mcp_set_servers` scope; 2.1.337 also shows the SDK server
/// so). Any other value means a `ferrum` got past the launch's exclusions.
const LAUNCH_SOURCES: &[&str] = &["sdk", "dynamic"];

/// The `ferrum` entries of each `system/init` (stage, [(status, source, scope, member names)]).
fn init_entries(inits: &[InitMsg]) -> String {
    format!("{:?}", inits.iter().take(12).map(|m| (m.stage, m.ferrum.iter().map(|e| (e.status.clone(), e.source.clone(), e.scope.clone(), e.keys.clone())).collect::<Vec<_>>())).collect::<Vec<_>>())
}

/// L3' (v): every `system/init` of turns 1-2 lists a `connected` `ferrum`, none `failed`,
/// and every `source` present is one the launch created (`LAUNCH_SOURCES`); with `single`
/// (test 2: only the hub was launched) exactly one `ferrum` each. `Ok` holds what was shown.
fn l3p_inits(inits: &[InitMsg], single: bool) -> Result<String, String> {
    let inits: Vec<&InitMsg> = inits.iter().filter(|m| LAUNCH_STAGES.contains(&m.stage)).collect();
    let shown = format!("system/init ferrum entries (stage, [(status, source)]) {:?}", inits.iter().map(|m| (m.stage, m.ferrum.iter().map(|e| (e.status.clone(), e.source.clone())).collect::<Vec<_>>())).collect::<Vec<_>>());
    if inits.is_empty() {
        return Err("no system/init of turns 1-2 seen".into());
    }
    if let Some(m) = inits.iter().find(|m| !m.ferrum.iter().any(|e| e.status.as_deref() == Some("connected"))) {
        return Err(format!("a system/init (turn {}) lists no connected ferrum; {shown}", m.stage));
    }
    if inits.iter().flat_map(|m| m.ferrum.iter()).any(|e| e.status.as_deref() == Some("failed")) {
        return Err(format!("a ferrum is listed as failed; {shown}"));
    }
    if let Some(src) = inits.iter().flat_map(|m| m.ferrum.iter()).filter_map(|e| e.source.as_deref()).find(|s| !LAUNCH_SOURCES.contains(s)) {
        return Err(format!("a ferrum with source {src:?}, which the launch does not create (a ferrum got past the launch's exclusions); {shown}"));
    }
    if single && let Some(m) = inits.iter().find(|m| m.ferrum.len() != 1) {
        return Err(format!("a system/init (turn {}) lists {} ferrum entries where only the hub was launched; {shown}", m.stage, m.ferrum.len()));
    }
    Ok(shown)
}

/// L3' hub identity: the routing and
/// provenance Ferrum relies on, from turns 1 and 2. (i) the SDK handshake over `mcp_message`
/// and a turn-1 `tools/call` at the SDK responder; (ii) every question about an SDK tool
/// carries `(ferrum, sdk)`; (iii) every question about another `mcp__ferrum__` tool carries a
/// source that is present and not `sdk`; (iv) each `tool_use` of `mcp__ferrum__ping` in turn 1
/// is matched by a `tools/call ping` at the SDK responder; (v) `l3p_inits`. The `system/init`
/// source of the SDK server is printed, never judged.
fn verdict_l3p(inits: &[InitMsg], methods: &[String], asked: &[Asked], tool_uses: &[(u8, String)], ping_stages: &[u8]) -> (&'static str, String) {
    let asked: Vec<&Asked> = asked.iter().filter(|a| LAUNCH_STAGES.contains(&a.stage)).collect();
    let sdk_calls = pings_in(ping_stages, 1);
    let i = verdict_l2(methods, None).0 == "PASS" && sdk_calls > 0;
    let sdk_asks: Vec<&Asked> = asked.iter().copied().filter(|a| SDK_TOOLS.contains(&a.tool.as_str())).collect();
    let ii = sdk_asks.iter().all(|a| a.server.as_deref() == Some("ferrum") && a.source.as_deref() == Some("sdk"));
    let others: Vec<&Asked> = asked.iter().copied().filter(|a| a.tool.starts_with("mcp__ferrum__") && !SDK_TOOLS.contains(&a.tool.as_str())).collect();
    let iii = others.iter().all(|a| a.source.as_deref().is_some_and(|s| s != "sdk"));
    let uses = tool_uses.iter().filter(|(s, n)| *s == 1 && n == "mcp__ferrum__ping").count();
    let iv = uses > 0 && uses == sdk_calls;
    let v = l3p_inits(inits, false);
    let mark = |ok: bool| if ok { "ok" } else { "NO" };
    let detail = format!(
        "(i) handshake {:?}, tools/call ping at the SDK responder in turn 1 {sdk_calls}: {}; (ii) questions about the SDK tools (tool, server, source) {:?}: {}; (iii) questions about other mcp__ferrum__ tools (tool, source) {:?}: {}; (iv) tool_use mcp__ferrum__ping in turn 1 {uses}, tools/call ping at the SDK responder in turn 1 {sdk_calls}: {}; (v) {}: {}; the system/init source is printed, never judged",
        methods.iter().take(6).collect::<Vec<_>>(),
        mark(i),
        sdk_asks.iter().map(|a| (a.tool.clone(), a.server.clone(), a.source.clone())).take(8).collect::<Vec<_>>(),
        mark(ii),
        others.iter().map(|a| (a.tool.clone(), a.source.clone())).take(8).collect::<Vec<_>>(),
        mark(iii),
        mark(iv),
        match &v {
            Ok(shown) => shown.clone(),
            Err(why) => why.clone(),
        },
        mark(v.is_ok()),
    );
    let failed: Vec<&str> = [(i, "i"), (ii, "ii"), (iii, "iii"), (iv, "iv"), (v.is_ok(), "v")].iter().filter(|(ok, _)| !ok).map(|(_, n)| *n).collect();
    if !failed.is_empty() {
        return ("FAIL", format!("part(s) {failed:?} do not hold; {detail}"));
    }
    // (ii) needs `source == "sdk"` on every SDK question, so a run without source fields fails
    // there; one without any SDK question cannot show the provenance at all
    if sdk_asks.is_empty() {
        return ("UNKNOWN", format!("the CLI never asked about an SDK tool (an allow rule?), so (ii) was not exercised; {detail}"));
    }
    ("PASS", detail)
}

/// `L-- mcp_status ferrum`: the answer to the read-only `mcp_status` control request, for
/// each server named `ferrum`: status, source, scope, `serverInfo.name`, `config.type` and its
/// tool names (never the rest of `config`: it holds the temporary path). An error answer, or
/// an answer of another shape, is shown as such (information only).
fn mcp_status_text(r: &Value) -> String {
    if r["subtype"] != "success" {
        return format!("the CLI answered with an error: {}", tidy(&scrub(&r["error"].to_string()), 200));
    }
    let body = &r["response"];
    let Some(list) = body["mcpServers"].as_array().or_else(|| body.as_array()) else {
        let keys: Vec<String> = body.as_object().map(|o| o.keys().take(12).map(|k| tidy(&scrub(k), 30)).collect()).unwrap_or_default();
        return format!("an answer without a server list (members {keys:?})");
    };
    let s = |v: &Value, n: usize| v.as_str().map(|x| tidy(&scrub(x), n));
    let ferrum: Vec<_> = list
        .iter()
        .filter(|e| e["name"] == "ferrum")
        .take(8)
        .map(|e| (s(&e["status"], 30), s(&e["source"], 20), s(&e["scope"], 20), s(&e["serverInfo"]["name"], 40), s(&e["config"]["type"], 20), e["tools"].as_array().map(|t| t.iter().take(12).filter_map(|x| s(&x["name"], 40)).collect::<Vec<_>>())))
        .collect();
    format!("{} server(s) listed; ferrum (status, source, scope, serverInfo.name, config.type, tools) {ferrum:?}", list.len())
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
/// A `claude` is being started and its group id is not stored yet (the spawning thread blocks
/// the three signals; the handler, on another thread, waits for the store).
static SPAWNING: AtomicBool = AtomicBool::new(false);

extern "C" fn kill_group_then_die(sig: libc::c_int) {
    // a spawn in progress on another thread: wait for its group id (at most about 5 s; the
    // spawning thread cannot run this handler, it blocks the signals)
    let mut waited = 0;
    while SPAWNING.load(Ordering::SeqCst) && waited < 500 {
        let ts = libc::timespec { tv_sec: 0, tv_nsec: 10_000_000 };
        // nanosleep is async-signal-safe
        unsafe {
            libc::nanosleep(&ts, std::ptr::null_mut());
        }
        waited += 1;
    }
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

/// Runs `spawn` with SIGINT/SIGTERM/SIGHUP blocked on this thread and `SPAWNING` set, and
/// stores the group id it returns before either is undone: a signal in that window either
/// waits here (this thread) or waits in the handler (another thread) until the group is known.
fn spawn_window<T>(spawn: impl FnOnce() -> (T, Option<i32>)) -> T {
    let (blocked, old) = block_kill_signals();
    SPAWNING.store(true, Ordering::SeqCst);
    let (t, pgid) = spawn();
    if let Some(g) = pgid {
        CHILD_PGID.store(g, Ordering::SeqCst);
    }
    SPAWNING.store(false, Ordering::SeqCst);
    if blocked {
        restore_mask(&old);
    }
    t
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

/// This thread's signal mask.
fn current_mask() -> libc::sigset_t {
    unsafe {
        let mut m: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut m);
        libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut m);
        m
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
    let limits = live_limits();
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
    // (the mask the child gets back: this thread's before `spawn_window` blocks the signals)
    let old_mask = current_mask();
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
    let spawned = spawn_window(|| {
        let r = cmd.spawn();
        let pgid = r.as_ref().ok().map(|c| c.id() as i32);
        (r, pgid)
    });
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
    let mut abort: Option<String> = None;
    let mut asked: Vec<Asked> = Vec::new();
    let mut denied: Vec<String> = Vec::new();
    // `tool_use` blocks of the assistant messages: (stage, tool name)
    let mut tool_uses: Vec<(u8, String)> = Vec::new();
    // the read-only `mcp_status` request after turn 1: sent, and the answer as printed
    let mut mcp_status_sent = false;
    let mut mcp_status: Option<String> = None;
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
                            msg.ferrum.push(ferrum_entry(s));
                        } else {
                            others.push(tidy(&s["name"].to_string(), 60));
                        }
                    }
                }
                inits.push(msg);
                // (every name, compared as sent; printed only tidied)
                let raw: Vec<String> = v["tools"].as_array().map(|a| a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default();
                if !tools_printed {
                    tools_printed = true;
                    let names: Vec<String> = raw.iter().map(|x| tidy(&scrub(x), 60)).take(80).collect();
                    println!("L-- session tools: {} {names:?}", raw.len());
                    println!("L-- MCP servers other than ferrum: {} {others:?}", others.len());
                }
                if !others.is_empty() {
                    println!("L-- ABORT other MCP servers present: {others:?}");
                    abort = Some("the session holds MCP servers other than ferrum".into());
                    break;
                }
                let extra: Vec<String> = unexpected_tools(&raw, FIRST_TOOLS).iter().map(|x| tidy(&scrub(x), 60)).take(40).collect();
                if let Some(lines) = tools_abort("L", &extra) {
                    for l in lines {
                        println!("{l}");
                    }
                    abort = Some("the CLI offers tools outside the expected set".into());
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
                } else if r["request_id"] == "live-mcp-status" && mcp_status.is_none() {
                    mcp_status = Some(mcp_status_text(r));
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
                            println!("L-- denied tool (turn {stage}): {}", tidy(&tool, 80));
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
                        if c["type"] == "tool_use" && tool_uses.len() < 200 {
                            tool_uses.push((stage, tidy(c["name"].as_str().unwrap_or(""), 80)));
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
                        // read-only: the CLI's view of its MCP servers (information only; its
                        // answer is read whenever it comes, nothing waits for it)
                        send(&mut stdin, &control_request("live-mcp-status", json!({"subtype": "mcp_status"})));
                        mcp_status_sent = true;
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

    if let Some(why) = abort {
        println!("L-- stopped: no verdicts are printed ({why}); the child was killed");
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
    // L3 (L3' hub identity; the old status check stays visible as INFO)
    let (v3, d3) = verdict_l3p(&inits, &methods, &asked, &tool_uses, &ping_stages);
    line("L3 hub identity", v3, d3);
    let (old3, old3d) = verdict_l3(&inits);
    line("L3-old status", "INFO", format!("{old3} under the rule before 2026-12-06 (the system/init label, not judged now): {old3d}"));
    line("L-- init ferrum entries per message", "INFO", format!("(stage, [(status, source, scope, member names)]) {}", init_entries(&inits)));
    let ms = match (&mcp_status, mcp_status_sent) {
        (Some(t), _) => t.clone(),
        (None, true) => "sent after turn 1; no answer came".into(),
        (None, false) => "not sent (turn 1 did not end)".into(),
    };
    line("L-- mcp_status ferrum", "INFO", ms);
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


// ---- through the bridge ---------------------------------------------------------

/// The live check's hub server. It uses the hub's own tool names because the bridge's
/// auto-allow covers exactly those (`hub::HUB_TOOLS`): `list_connections` returns the turn's
/// nonce, `fetch` is held (never answered by the test) until Stop or the interrupt ends it.
fn live_hub() -> HubServer {
    HubServer {
        name: "ferrum".into(),
        tools: json!({"tools": [
            {"name": "list_connections", "description": "Returns a fixed token. Takes no arguments.", "inputSchema": {"type": "object", "properties": {}}},
            {"name": "fetch", "description": "Returns DONE after a long wait. Takes no arguments.", "inputSchema": {"type": "object", "properties": {}}}
        ]}),
        instructions: "A test server of Ferrum's live check. Call its tools only when asked.".into(),
        versions: vec!["2025-06-18".into(), "2025-03-26".into(), "2024-11-05".into()],
        server_version: "0".into(),
    }
}

const B_PROMPT_LIST: &str = "Call the tool list_connections of the MCP server ferrum and reply with exactly what it returned.";
const B_PROMPT_FETCH: &str = "Call the tool fetch of the MCP server ferrum and reply DONE when it returns.";
const B_PROMPT_OK: &str = "Reply with the single word OK.";
/// How long a stage waits for the model's `fetch` call; then it stops the turn anyway.
const B_CALL_WAIT: Duration = Duration::from_secs(90);
/// How long the turn may take to end after Stop or the interrupt.
const B_END_WAIT: Duration = Duration::from_secs(60);

/// One permission request of the CLI for a tool of `mcp__ferrum__`, and the bridge's answer.
#[derive(Clone, Debug, Default)]
struct HubAsk {
    tool: String,
    server: Option<String>,
    source: Option<String>,
    /// The bridge answered allow (`Some(true)`) or deny; `None`: no answer seen.
    allowed: Option<bool>,
}

/// What a held `fetch` call came to (Stop, or the interrupt alone).
#[derive(Clone, Debug, Default)]
struct HeldObs {
    /// The model's `fetch` call reached the app (and was held).
    call: bool,
    /// How the call ended in the runtime (`McpCancelled`), in order.
    ends: Vec<McpEnd>,
    /// How the turn ended (`None`: not at all).
    stop: Option<StopReason>,
    /// The turn ended within `B_END_WAIT` of Stop / the interrupt.
    in_time: bool,
    /// The answers the CLI got for the call's `mcp_message` (true: an MCP or control error).
    cli_answers: Vec<bool>,
    /// The CLI withdrew the call (`control_cancel_request`).
    cli_withdrew: bool,
    /// A later `answer_mcp` for the call was taken.
    late_taken: bool,
}

/// What the in-memory capture of the native lines showed (both directions).
#[derive(Default)]
struct BridgeObs {
    init_sent: Option<Value>,
    init_rid: Option<String>,
    init_answered: Option<bool>,
    /// `mcp_message` methods for `ferrum` before its first `tools/call`, and whether the
    /// bridge answered each with success.
    handshake: Vec<(String, Option<bool>)>,
    handshake_rids: HashMap<String, usize>,
    inits: Vec<InitMsg>,
    others: Vec<String>,
    tools: Option<Vec<String>>,
    asks: Vec<HubAsk>,
    ask_rids: HashMap<String, usize>,
    /// The `mcp_message` request id of the first `fetch` call, per stage.
    fetch_rid: HashMap<u8, String>,
    /// Answers to the CLI per `mcp_message` request id (true: an error).
    answers: HashMap<String, Vec<bool>>,
    /// `control_cancel_request` ids from the CLI.
    withdrawn: Vec<String>,
    /// User messages sent to the CLI so far: the turn a line arrived in (stamped in the
    /// capture's own order, however late it is read).
    turn: u8,
    /// Tools a `system/init` offered outside `BRIDGE_TOOLS` (tidied for printing).
    unexpected: Vec<String>,
    /// The `protocolVersion` the CLI asked for in its first MCP `initialize` for `ferrum`, the
    /// request id of that `mcp_message`, and the version the hub answered.
    proto_asked: Option<String>,
    proto_rid: Option<String>,
    proto_answered: Option<String>,
}

impl BridgeObs {
    /// One captured line (`{"child": n, "in": line}`: to the CLI; `"out"`: from it).
    fn see(&mut self, v: &Value) {
        if let Some(m) = v.get("in") {
            let rid = m["response"]["request_id"].as_str().unwrap_or("").to_string();
            if m["type"] == "user" {
                self.turn = self.turn.saturating_add(1);
            } else if m["type"] == "control_request" && m["request"]["subtype"] == "initialize" {
                self.init_sent = Some(m["request"].clone());
                self.init_rid = m["request_id"].as_str().map(str::to_string);
            } else if m["type"] == "control_response" {
                let ok = m["response"]["subtype"] == "success";
                if let Some(i) = self.ask_rids.get(&rid) {
                    self.asks[*i].allowed = Some(ok && m["response"]["response"]["behavior"] == "allow");
                }
                if let Some(i) = self.handshake_rids.get(&rid) {
                    self.handshake[*i].1 = Some(ok && m["response"]["response"]["mcp_response"].get("error").is_none());
                }
                if let Some(a) = self.answers.get_mut(&rid) {
                    a.push(!ok || m["response"]["response"]["mcp_response"].get("error").is_some());
                }
                if self.proto_answered.is_none() && self.proto_rid.as_deref() == Some(rid.as_str()) {
                    let r = &m["response"]["response"]["mcp_response"];
                    self.proto_answered = Some(match r["result"]["protocolVersion"].as_str() {
                        Some(v) => tidy(&scrub(v), 30),
                        None => format!("no version (answer {})", tidy(&scrub(&r.to_string()), 120)),
                    });
                }
            }
            return;
        }
        let Some(m) = v.get("out") else { return };
        let rid = m["request_id"].as_str().unwrap_or("").to_string();
        match m["type"].as_str().unwrap_or("") {
            "control_response" if self.init_rid.is_some() && m["response"]["request_id"].as_str() == self.init_rid.as_deref() => {
                self.init_answered = Some(m["response"]["subtype"] == "success");
            }
            "system" if m["subtype"] == "init" => {
                // one sent before turn 1 began describes the launch too
                let mut msg = InitMsg { stage: self.turn.max(1), ..InitMsg::default() };
                for s in m["mcp_servers"].as_array().into_iter().flatten() {
                    if s["name"] == "ferrum" {
                        msg.ferrum.push(ferrum_entry(s));
                    } else {
                        self.others.push(tidy(&scrub(&s["name"].to_string()), 60));
                    }
                }
                self.inits.push(msg);
                // (every name, compared as sent; kept only tidied)
                let raw: Vec<String> = m["tools"].as_array().map(|a| a.iter().map(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default();
                for t in unexpected_tools(&raw, BRIDGE_TOOLS) {
                    if self.unexpected.len() < 40 {
                        self.unexpected.push(tidy(&scrub(&t), 60));
                    }
                }
                if self.tools.is_none() {
                    self.tools = Some(raw.iter().map(|x| tidy(&scrub(x), 60)).take(80).collect());
                }
            }
            "control_request" if m["request"]["subtype"] == "mcp_message" => {
                self.answers.insert(rid.clone(), Vec::new());
                let msg = &m["request"]["message"];
                if m["request"]["server_name"] != "ferrum" {
                    return;
                }
                let method = msg["method"].as_str().unwrap_or("").to_string();
                if method == "initialize" && self.proto_rid.is_none() {
                    self.proto_rid = Some(rid.clone());
                    self.proto_asked = Some(msg["params"]["protocolVersion"].as_str().map(|v| tidy(&scrub(v), 30)).unwrap_or_else(|| "none".into()));
                }
                if method == "tools/call" {
                    if msg["params"]["name"] == "fetch" {
                        self.fetch_rid.entry(self.turn).or_insert(rid);
                    }
                } else if self.fetch_rid.is_empty() && self.handshake.len() < 32 {
                    self.handshake_rids.insert(rid, self.handshake.len());
                    self.handshake.push((tidy(&scrub(&method), 40), None));
                }
            }
            "control_request" if m["request"]["subtype"] == "can_use_tool" => {
                let r = &m["request"];
                let tool = r["tool_name"].as_str().unwrap_or("");
                if tool.starts_with("mcp__ferrum__") {
                    self.ask_rids.insert(rid, self.asks.len());
                    let clean = |s: &str| tidy(&scrub(s), 40);
                    self.asks.push(HubAsk { tool: tidy(&scrub(tool), 80), server: r["mcp_server"]["name"].as_str().map(clean), source: r["mcp_server"]["source"].as_str().map(clean), allowed: None });
                }
            }
            "control_cancel_request" => self.withdrawn.push(rid),
            _ => {}
        }
    }

    /// The CLI's answers and withdrawal for the `fetch` call of `stage`.
    fn held(&self, stage: u8, o: &mut HeldObs) {
        if let Some(rid) = self.fetch_rid.get(&stage) {
            o.cli_answers = self.answers.get(rid).cloned().unwrap_or_default();
            o.cli_withdrew = self.withdrawn.contains(rid);
        }
    }
}

/// The only tools `through_the_bridge` may be offered (a trailing `*`: a prefix); any other
/// name in a `system/init` stops the run before a verdict.
const BRIDGE_TOOLS: &[&str] = &["ToolSearch", "mcp__ferrum__*"];

/// The tools of the CLI's `system/init` outside `allowed` (exact names, or a prefix ending in
/// `*`), in order.
fn unexpected_tools(tools: &[String], allowed: &[&str]) -> Vec<String> {
    tools
        .iter()
        .filter(|t| {
            !allowed.iter().any(|a| match a.strip_suffix('*') {
                Some(prefix) => t.starts_with(prefix),
                None => t.as_str() == *a,
            })
        })
        .cloned()
        .collect()
}

/// The lines a live test prints when a `system/init` offered tools outside its expected set
/// (`unexpected`, already tidied; `prefix` `L` or `B`): `None` when there are none. With
/// `Some` the caller stops at once (no verdicts) and its guard kills the child's group.
fn tools_abort(prefix: &str, unexpected: &[String]) -> Option<[String; 2]> {
    if unexpected.is_empty() {
        return None;
    }
    Some([format!("{prefix}-- ABORT unexpected tools offered: {unexpected:?}"), format!("{prefix}-- to fix: add these names to OFF_TOOLS in crates/ferrum-agent/tests/claude_live.rs")])
}

/// The launch limits of both live tests: user settings only, no hooks, `OFF_TOOLS` off.
fn live_limits() -> LaunchLimits {
    LaunchLimits { disabled_tools: OFF_TOOLS.iter().map(|s| s.to_string()).collect(), ..LaunchLimits::default() }
}

/// Cards shown for a hub tool: the CLI's permission requests for a `mcp__ferrum__` tool that
/// the bridge did not allow itself (it passed them on as a card; the test denies every card).
fn hub_cards(asks: &[HubAsk]) -> usize {
    asks.iter().filter(|a| a.allowed == Some(false)).count()
}

/// Whether the `initialize` control request Ferrum sent names exactly the hub's server
/// with Ferrum's call timeout.
fn initialize_names_hub(req: &Value) -> bool {
    req["subtype"] == "initialize" && req["sdkMcpServers"] == json!(["ferrum"]) && req["sdkMcpServerConfigs"] == json!({"ferrum": {"timeout": TOOL_TIMEOUT_MS}})
}

/// The bridge's `initialize` named the hub, the CLI answered it, the session became
/// ready, the bridge itself answered the CLI's `initialize` then `tools/list` for `ferrum`,
/// and L3' (v) holds for the lone hub (exactly one `ferrum` per `system/init` of turns 1-2).
/// `proto`: the `protocolVersion` the CLI asked for and the one the hub answered.
fn verdict_b1(sent: Option<&Value>, answered: Option<bool>, ready: bool, handshake: &[(String, Option<bool>)], inits: &[InitMsg], proto: (Option<&str>, Option<&str>)) -> (&'static str, String) {
    let shown = format!(
        "initialize answered {answered:?}; session ready {ready}; handshake (method, answered) {:?}; protocolVersion asked {}, answered {}",
        handshake.iter().take(12).collect::<Vec<_>>(),
        proto.0.unwrap_or("none"),
        proto.1.unwrap_or("none")
    );
    if !sent.is_some_and(initialize_names_hub) {
        return ("FAIL", format!("the initialize Ferrum sent does not name ferrum with its timeout (the hub was not attached); {shown}"));
    }
    if answered != Some(true) || !ready {
        return ("FAIL", format!("the CLI did not take the initialize; {shown}"));
    }
    let pos = |m: &str| handshake.iter().position(|(x, ok)| x == m && *ok == Some(true));
    if !matches!((pos("initialize"), pos("tools/list")), (Some(a), Some(b)) if a < b) {
        if pos("initialize").is_some() && pos("tools/list").is_none() && proto.0.is_some() && proto.0 != proto.1 {
            return ("FAIL", format!("the CLI did not go on to tools/list after the hub answered protocolVersion {} to its {} (the CLI may have refused that version); {shown}", proto.1.unwrap_or("none"), proto.0.unwrap_or("none")));
        }
        return ("FAIL", format!("the bridge did not answer initialize then tools/list for ferrum; {shown}"));
    }
    match l3p_inits(inits, true) {
        Ok(d) => ("PASS", format!("{shown}; L3' (v) {d}")),
        Err(why) => ("FAIL", format!("L3' (v) does not hold: {why}; {shown}")),
    }
}

/// The CLI's permission request for the hub tool came from `(ferrum, sdk)` and the
/// bridge allowed it itself: no card, the call reached the app.
fn verdict_b2(asks: &[HubAsk], calls: usize) -> (&'static str, String) {
    let cards = hub_cards(asks);
    let detail = format!(
        "permission requests for hub tools (tool, server, source, allowed by the bridge) {:?}; cards shown for hub tools {cards}; hub calls that reached the app {calls}",
        asks.iter().map(|a| (a.tool.clone(), a.server.clone(), a.source.clone(), a.allowed)).collect::<Vec<_>>()
    );
    if cards > 0 {
        return ("FAIL", format!("a card was shown for a hub tool: the auto-allow did not apply; {detail}"));
    }
    if asks.iter().any(|a| a.server.as_deref() != Some("ferrum") || a.source.as_deref() != Some("sdk")) {
        return ("FAIL", format!("a hub tool was asked about without (ferrum, sdk); {detail}"));
    }
    if asks.iter().any(|a| a.allowed != Some(true)) {
        return ("FAIL", format!("a request for a hub tool was not allowed by the bridge; {detail}"));
    }
    if calls == 0 {
        return ("FAIL", format!("no hub call reached the app; {detail}"));
    }
    if asks.is_empty() {
        return ("UNKNOWN", format!("the CLI never asked about a hub tool (an allow rule in the user settings, or no permission check for SDK tools): the auto-allow was not exercised; {detail}"));
    }
    ("PASS", detail)
}

/// The `list_connections` call reached the app in turn 1, was answered, and turn 1
/// ended normally with the nonce in its text.
fn verdict_b3(calls: usize, answered: usize, nonce_in_text: bool, stop: Option<&StopReason>) -> (&'static str, String) {
    let ok = calls >= 1 && answered >= 1 && nonce_in_text && stop == Some(&StopReason::EndTurn);
    (if ok { "PASS" } else { "FAIL" }, format!("list_connections calls in turn 1 {calls}, answered {answered}; turn 1 text has the nonce: {nonce_in_text}; turn 1 ended {stop:?}"))
}

fn held_detail(o: &HeldObs) -> String {
    format!(
        "call held {}; ended in the runtime {:?}; turn ended {:?} (in time: {}); answers the CLI got for it (true: error) {:?}; the CLI withdrew it: {}; a later answer was taken: {}",
        o.call, o.ends, o.stop, o.in_time, o.cli_answers, o.cli_withdrew, o.late_taken
    )
}

/// Stop while the `fetch` call waits: the turn ends cancelled in time, the call ends once
/// (Stopped), the CLI gets exactly one answer for it (an error), a later answer is refused.
fn verdict_b4(o: &HeldObs) -> (&'static str, String) {
    if !o.call {
        return ("UNKNOWN", format!("the model never called fetch: nothing was in flight, Stop was not exercised; {}", held_detail(o)));
    }
    let ok = o.call && o.ends == [McpEnd::Stopped] && o.in_time && o.stop == Some(StopReason::Cancelled) && o.cli_answers == [true] && !o.late_taken;
    (if ok { "PASS" } else { "FAIL" }, held_detail(o))
}

/// Only the CLI's interrupt (the runtime does not answer the call first): the turn ends
/// in time, the call has exactly one outcome (withdrawn by the CLI, or ended with the turn
/// and answered once with an error), and a later answer is refused.
fn verdict_b5(o: &HeldObs) -> (&'static str, String) {
    let d = held_detail(o);
    if !o.call {
        return ("UNKNOWN", format!("the model never called fetch: nothing was in flight, the interrupt was not exercised; {d}"));
    }
    if !o.in_time || o.stop.is_none() {
        return ("FAIL", format!("the turn did not end in time after the interrupt while the call waited; {d}"));
    }
    if o.ends.len() != 1 || o.cli_answers.len() > 1 || o.late_taken {
        return ("FAIL", format!("the call did not have exactly one outcome; {d}"));
    }
    if o.cli_answers.iter().any(|error| !error) {
        return ("FAIL", format!("the CLI got a success result for a call nobody answered; {d}"));
    }
    if o.cli_withdrew {
        return ("PASS", format!("the CLI withdrew the waiting call itself; {d}"));
    }
    if o.cli_answers == [true] {
        return ("PASS", format!("the CLI did not withdraw it; it ended with the turn and the CLI got one error for it; {d}"));
    }
    ("FAIL", format!("the CLI's call was neither withdrawn nor answered; {d}"))
}

/// The supervisors of the `claude` processes the bridge started (for the guard).
type Children = Arc<Mutex<Vec<Arc<dyn Supervisor>>>>;

/// The `claude` children of the bridge are started by the local spawner; this records each
/// one's process group (the child leads its own) for the signal handler, inside the spawn
/// window (`spawn_window`), and keeps its supervisor for the guard.
struct RecordingSpawner(Children);

impl Spawner for RecordingSpawner {
    fn spawn(&self, spec: &SpawnSpec, gate: Option<&SpawnGate>, cancelled: &dyn Fn() -> bool) -> Result<Transport, SpawnError> {
        spawn_window(|| {
            let mut t = LocalSpawner.spawn(spec, gate, cancelled);
            let mut pgid = None;
            if let Ok(t) = &mut t
                && let Some(inner) = t.supervisor.take()
            {
                let pid = inner.pid().map(|p| p as i32).filter(|p| may_kill_group(*p));
                pgid = pid;
                let sup: Arc<dyn Supervisor> = Arc::new(RecordedChild { inner, pgid: pid.unwrap_or(0), cell: &CHILD_PGID });
                self.0.lock().unwrap_or_else(|e| e.into_inner()).push(sup.clone());
                t.supervisor = Some(sup);
            }
            (t, pgid)
        })
    }
}

/// A `claude` the bridge started: its group id leaves `cell` (the signal handler's) BEFORE
/// the bridge reaps it, so a pid the system reuses afterwards is never signalled.
struct RecordedChild {
    inner: Arc<dyn Supervisor>,
    pgid: i32,
    cell: &'static AtomicI32,
}

impl RecordedChild {
    fn forget(&self) {
        let _ = self.cell.compare_exchange(self.pgid, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

impl Supervisor for RecordedChild {
    fn wait_exit(&self) {
        self.inner.wait_exit();
    }
    fn reap(&self) -> ExitInfo {
        self.forget();
        self.inner.reap()
    }
    fn kill(&self) {
        // the inner supervisor signals the group only while the child is not reaped
        self.inner.kill();
    }
    fn pid(&self) -> Option<u32> {
        self.inner.pid()
    }
}

/// Kills every `claude` the bridge started, with its group, when dropped (normal end,
/// failure, panic): the handler's group id is cleared first, then each supervisor kills what
/// it still owns (never a reaped, possibly reused, pid).
struct GroupGuard(Children);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        CHILD_PGID.store(0, Ordering::SeqCst);
        for s in self.0.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            s.kill();
        }
    }
}

fn agent_text(rt: &AgentRuntime, sid: &str) -> String {
    rt.session(sid).map(|s| s.transcript.iter().filter_map(|t| if let TranscriptItem::Agent { text, .. } = t { Some(text.as_str()) } else { None }).collect::<Vec<_>>().join("\n")).unwrap_or_default()
}

/// The real `claude` through Ferrum's own Claude bridge (`seam::transport`), runtime and hub
/// attachment (`ClaudeConfig.hub` = one `ferrum` server; the runtime accepts `ferrum`); the
/// test plays the app: it answers `McpRequest`s with a small responder and every card with
/// Deny. Four short turns:
/// 1. `list_connections` (returns a nonce): B1 initialize, B2 auto-allow, B3 call;
/// 2. `fetch`, held; Stop (`cancel`) as soon as it arrives: B4 stop;
/// 3. `fetch`, held; only `session/cancel` reaches the bridge (the CLI is interrupted with the
///    call still unanswered): B5 withdraw;
/// 4. "OK": nothing of the earlier calls arrives late.
///
/// The safety measures are those of `sdk_server_on_the_control_channel` (the gate before
/// anything runs `claude`; the same environment removal; the built-in tools off; an abort
/// at a `system/init` that lists another MCP server or a tool outside `ToolSearch` and
/// `mcp__ferrum__*`; the process group killed on
/// drop, on SIGINT/SIGTERM/SIGHUP and at the hard timeout; `PR_SET_PDEATHSIG` from the
/// spawn). The native lines are captured into a pipe and read in memory only (account
/// fields removed by the bridge): nothing of the conversation is written to a file by the
/// test. No `--mcp-config` file is written (no user servers are passed).
#[test]
#[ignore = "talks to the real claude (uses the running user's account); run manually only"]
fn through_the_bridge() {
    if std::env::var("FERRUM_ALLOW_LIVE_AGENT").as_deref() != Ok("1") {
        eprintln!("claude_live: FERRUM_ALLOW_LIVE_AGENT=1 is not set; nothing was started");
        return;
    }
    let t0 = Instant::now();

    // 1. `claude` from PATH outside this repository; its features; the safe launch.
    let repo_root = std::fs::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")).expect("repository root");
    let program = ferrum_agent::registry::resolve_program("claude", &[repo_root]).expect("claude not found on PATH outside the repository");
    let features = probe_features(&program, &[], &StdRunner).expect("the installed claude's help could not be read");
    println!("B-- claude version: {}", features.version.clone().unwrap_or_else(|| "unknown".into()));
    let limits = live_limits();
    if let Some(why) = limits_refusal(&features, &limits) {
        panic!("B-- the installed claude cannot apply the launch limits, nothing was started: {}", tidy(&why, 300));
    }
    assert!(safe_launch(&features, &limits), "B-- the installed claude lacks --strict-mcp-config / --mcp-config: the bridge would attach nothing; nothing was started");

    // 2. A fresh temp directory as cwd; the environment without the credential routes.
    let dir = tempfile::tempdir().expect("temp dir");
    let cwd: PathBuf = dir.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let removed = removed_vars(std::env::vars_os().map(|(k, _)| k));
    println!("B-- env: {ENV_PREFIX_REMOVED}* and {ENV_NAMES_REMOVED:?} variables set here and removed from the child (names only): {:?}", removed.iter().map(|n| tidy(&n.to_string_lossy(), 60)).collect::<Vec<_>>());
    for n in login_token_names(std::env::vars_os().map(|(k, _)| k)) {
        println!("B-- env: {} is set and is NOT removed: the run uses it (value never printed)", tidy(&n.to_string_lossy(), 60));
    }
    let template = SpawnSpec { program: program.clone(), args: vec![], env: EnvSpec { inherit: true, set: vec![], remove: removed }, cwd: cwd.clone(), target: SpawnTarget::Local, reaper: None, chosen_modes: Vec::new() };
    let mut cfg = ClaudeConfig::new(program, features, seam::seed());
    cfg.limits = limits;
    let children: Children = Arc::default();
    cfg.spawner = Arc::new(RecordingSpawner(children.clone()));
    cfg.hub.set(vec![live_hub()]);

    // 3. The capture: a pipe read on a thread into memory.
    let (cap_r, cap_w) = std::io::pipe().expect("a pipe");
    let (ctx, crx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for l in BufReader::new(cap_r).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&l)
                && ctx.send(v).is_err()
            {
                return;
            }
        }
    });
    let capture = std::fs::File::from(std::os::fd::OwnedFd::from(cap_w));

    // 4. The bridge and the runtime (the claude child starts with the session).
    install_kill_on_signal();
    let group = GroupGuard(children);
    let (transport, _stats) = seam::transport_with_capture(template, cfg, false, seam::MAX_CHILD_LINE, Some(capture)).expect("the bridge");
    let waker: Waker = Arc::new(|| {});
    let conn = AgentConnection::start(transport, ConnectionConfig::default(), waker).expect("the connection");
    let pc = PolicyConfig { trusted: true, roots: vec![cwd.clone()], editor_dirs: vec![dir.path().join("state")], home: Some(dir.path().join("home")), ..Default::default() };
    let mut rc = RuntimeConfig::new(AgentId(7), "Claude Code");
    rc.preferred_mode = Some("default".into());
    rc.restrictive_modes = vec!["plan".into(), "default".into()];
    rc.mcp_servers = vec!["ferrum".into()];
    let mut rt = AgentRuntime::new(conn, Policy::new(pc), Box::new(StdFs), rc);
    let mut host = common::MemHost::default();

    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(7);
    let nonce = format!("nonce-b-{:x}", ns & 0xffff_ffff_ffff);
    let mut obs = BridgeObs::default();
    let mut stage = 0u8; // 0 starting, 1 list, 2 Stop, 3 interrupt, 4 OK, 5 settle
    let mut sid = String::new();
    let mut asked_session = false;
    let mut ready = false;
    let (mut list_calls, mut list_answered) = (0usize, 0usize);
    let mut turn1: Option<StopReason> = None;
    let mut turn1_text = String::new();
    let mut held: HashMap<u8, (Option<McpReqId>, HeldObs)> = HashMap::new();
    let mut call_due: Option<Instant> = None;
    let mut end_due: Option<Instant> = None;
    let mut settle_until: Option<Instant> = None;
    let mut aborted: Option<&str> = None;
    let mut tools_printed = false;
    let mut timed_out = false;
    let mut failed: Option<String> = None;
    let deadline = t0 + HARD_TIMEOUT;
    let refuse = |id: &Value| json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "not part of this check"}});

    loop {
        while let Ok(v) = crx.try_recv() {
            obs.see(&v);
        }
        if !tools_printed && let Some(t) = &obs.tools {
            tools_printed = true;
            println!("B-- session tools: {} {t:?}", t.len());
            println!("B-- MCP servers other than ferrum: {} {:?}", obs.others.len(), obs.others);
        }
        if !obs.others.is_empty() {
            println!("B-- ABORT other MCP servers present: {:?}", obs.others);
            aborted = Some("the session holds MCP servers other than ferrum");
            break;
        }
        if let Some(lines) = tools_abort("B", &obs.unexpected) {
            for l in lines {
                println!("{l}");
            }
            aborted = Some("the CLI offers tools outside ToolSearch and mcp__ferrum__*");
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            timed_out = true;
            break;
        }
        if settle_until.is_some_and(|d| d <= now) {
            break;
        }
        if call_due.is_some_and(|d| d <= now) {
            // the model did not call fetch: end the turn anyway (the stage's verdict says so)
            call_due = None;
            end_due = Some(now + B_END_WAIT);
            rt.cancel(&sid);
        }
        if end_due.is_some_and(|d| d <= now) {
            // the turn is still open: Stop it (the stage's verdict already failed: not in time)
            end_due = None;
            if let Some((_, o)) = held.get_mut(&stage) {
                o.in_time = false;
            }
            rt.cancel(&sid);
        }
        for e in rt.poll_blocking(&mut host, Duration::from_millis(200)) {
            match e {
                RuntimeEvent::Ready(_) if !asked_session => {
                    asked_session = true;
                    if let Err(e) = rt.new_session(&cwd, Purpose::Chat) {
                        failed = Some(format!("the session could not be asked for: {}", tidy(&scrub(&e), 200)));
                    }
                }
                RuntimeEvent::SessionReady { session, .. } if stage == 0 => { // (the session's events name their extras)
                    sid = session;
                    ready = true;
                    stage = 1;
                    if rt.prompt(&sid, B_PROMPT_LIST).is_err() {
                        failed = Some("turn 1 could not be sent".into());
                    }
                }
                RuntimeEvent::SessionFailed { error, .. } => failed = Some(format!("the session failed: {}", tidy(&scrub(&error), 300))), // (the session's events name their extras)
                RuntimeEvent::McpRequest { req, message, .. } => {
                    let name = message["params"]["name"].as_str().unwrap_or("").to_string();
                    let id = message["id"].clone();
                    if stage == 1 && name == "list_connections" {
                        list_calls += 1;
                        if rt.answer_mcp(req, json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": nonce}]}})) {
                            list_answered += 1;
                        }
                    } else if (stage == 2 || stage == 3) && name == "fetch" && held.get(&stage).is_none_or(|h| h.0.is_none()) {
                        let entry = held.entry(stage).or_default();
                        entry.0 = Some(req);
                        entry.1.call = true;
                        entry.1.in_time = true;
                        call_due = None;
                        end_due = Some(Instant::now() + B_END_WAIT);
                        if stage == 2 {
                            // Stop as the app does it: the runtime answers the call, then cancels
                            rt.cancel(&sid);
                        } else {
                            // only the interrupt: the call is still unanswered when the CLI gets it
                            rt.connection().notify("session/cancel", json!({ "sessionId": sid }));
                        }
                    } else {
                        rt.answer_mcp(req, refuse(&id));
                    }
                }
                RuntimeEvent::McpCancelled { req, why } => {
                    for (r, o) in held.values_mut() {
                        if *r == Some(req) {
                            o.ends.push(why);
                        }
                    }
                }
                RuntimeEvent::PermissionNeeded(p) => {
                    // (B2 counts hub cards from the CLI's own permission requests, not from here)
                    println!("B-- card shown and denied: {}", tidy(&scrub(&p.title), 120));
                    rt.answer(p.id, &Choice::Deny, Some(p.sig), &mut host);
                }
                RuntimeEvent::TurnEnded { stop, .. } => {
                    let next = Instant::now();
                    end_due = None;
                    call_due = None;
                    match stage {
                        1 => {
                            turn1 = stop;
                            turn1_text = agent_text(&rt, &sid);
                            stage = 2;
                            held.entry(2).or_default();
                            call_due = Some(next + B_CALL_WAIT);
                            let _ = rt.prompt(&sid, B_PROMPT_FETCH);
                        }
                        2 | 3 => {
                            if let Some((_, o)) = held.get_mut(&stage) {
                                o.stop = stop;
                            }
                            if stage == 2 {
                                stage = 3;
                                held.entry(3).or_default();
                                call_due = Some(next + B_CALL_WAIT);
                                let _ = rt.prompt(&sid, B_PROMPT_FETCH);
                            } else {
                                stage = 4;
                                let _ = rt.prompt(&sid, B_PROMPT_OK);
                            }
                        }
                        4 => {
                            stage = 5;
                            settle_until = Some(next + Duration::from_secs(3));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if failed.is_some() {
            break;
        }
    }
    let end_t = secs(t0, Instant::now());
    // nothing of the held calls may be taken now
    for (r, o) in held.values_mut() {
        if let Some(r) = r {
            o.late_taken = rt.answer_mcp(*r, json!({"jsonrpc": "2.0", "id": 0, "result": {"content": []}}));
        }
    }
    // the group first (its supervisors still own the children), then the bridge
    drop(group);
    drop(rt);
    while let Ok(v) = crx.try_recv() {
        obs.see(&v);
    }

    if let Some(why) = aborted {
        println!("B-- stopped: no verdicts are printed ({why}); the child was killed");
        return;
    }
    if let Some(f) = &failed {
        line("B-- error", "FAIL", f);
    }
    if timed_out {
        line("B-- timeout", "FAIL", format!("the hard limit of {}s was reached at stage {stage}; the child was killed", HARD_TIMEOUT.as_secs()));
    }
    line("B-- protocol", "INFO", format!("the CLI asked protocolVersion {}; the hub answered {}", obs.proto_asked.as_deref().unwrap_or("none (no MCP initialize seen)"), obs.proto_answered.as_deref().unwrap_or("none (no answer seen)")));
    line("B-- init ferrum entries per message", "INFO", format!("(stage, [(status, source, scope, member names)]) {}", init_entries(&obs.inits)));
    let (v, d) = verdict_b1(obs.init_sent.as_ref(), obs.init_answered, ready, &obs.handshake, &obs.inits, (obs.proto_asked.as_deref(), obs.proto_answered.as_deref()));
    line("B1 initialize", v, d);
    let (v, d) = verdict_b2(&obs.asks, list_calls + held.values().filter(|h| h.1.call).count());
    line("B2 auto-allow", v, d);
    let (v, d) = verdict_b3(list_calls, list_answered, turn1_text.contains(&nonce), turn1.as_ref());
    line("B3 call", v, d);
    for (stage, label) in [(2u8, "B4 stop"), (3u8, "B5 withdraw")] {
        let mut o = held.get(&stage).map(|h| h.1.clone()).unwrap_or_default();
        obs.held(stage, &mut o);
        let (v, d) = if stage == 2 { verdict_b4(&o) } else { verdict_b5(&o) };
        line(label, v, d);
    }
    println!("B-- done at {end_t}s; the temporary directory is deleted now");
}

// ---- unit tests of the verdicts (not ignored: they run in every listing run) -------------------

#[cfg(test)]
mod verdicts {
    use super::*;

    fn e(status: &str, source: Option<&str>) -> FerrumEntry {
        FerrumEntry { status: Some(status.into()), source: source.map(str::to_string), ..FerrumEntry::default() }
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

    // L3' hub identity
    /// One capture for `verdict_l3p`: system/inits, the SDK methods, the questions, the
    /// `tool_use` blocks, the stages of the `tools/call ping` at the SDK responder.
    struct Cap {
        inits: Vec<InitMsg>,
        methods: Vec<String>,
        asked: Vec<Asked>,
        uses: Vec<(u8, String)>,
        pings: Vec<u8>,
    }
    impl Cap {
        /// Run 2's shape (claude 2.1.337): both system/inits list ferrum `(connected, dynamic)`,
        /// ping asked `sdk`, the stdio server's echo asked `dynamic`, wait asked `sdk`.
        fn run2() -> Cap {
            Cap {
                inits: vec![init_at(1, vec![e("connected", Some("dynamic"))]), init_at(2, vec![e("connected", Some("dynamic"))])],
                methods: ["initialize", "notifications/initialized", "tools/list", "tools/call", "tools/call"].iter().map(|m| m.to_string()).collect(),
                asked: vec![ask("mcp__ferrum__ping", Some("sdk")), ask("mcp__ferrum__echo", Some("dynamic")), ask_at(2, "mcp__ferrum__wait", Some("sdk"))],
                uses: vec![(1, "ToolSearch".into()), (1, "mcp__ferrum__ping".into()), (1, "mcp__ferrum__echo".into()), (2, "mcp__ferrum__wait".into())],
                pings: vec![1, 3],
            }
        }
        fn verdict(&self) -> (&'static str, String) {
            verdict_l3p(&self.inits, &self.methods, &self.asked, &self.uses, &self.pings)
        }
    }
    fn fails_on(c: &Cap, part: &str) {
        let (v, d) = c.verdict();
        assert_eq!(v, "FAIL", "{d}");
        assert!(d.contains(&format!("part(s) [\"{part}\"]")), "only part {part}: {d}");
    }

    #[test]
    fn l3p_passes_on_run_2s_shape_and_prints_every_part() {
        let (v, d) = Cap::run2().verdict();
        assert_eq!(v, "PASS", "{d}");
        for part in ["(i)", "(ii)", "(iii)", "(iv)", "(v)", "never judged", "(\"mcp__ferrum__echo\", Some(\"dynamic\"))"] {
            assert!(d.contains(part), "{part}: {d}");
        }
        // the SDK server labelled sdk, or two ferrum entries in one message: also fine in test 1
        let mut c = Cap::run2();
        c.inits = vec![init_at(1, vec![e("connected", Some("sdk")), e("connected", Some("dynamic"))]), init_at(2, vec![e("connected", None)])];
        assert_eq!(c.verdict().0, "PASS");
        // turn 3 and later (after mcp_set_servers) are not judged
        let mut c = Cap::run2();
        c.inits.push(init_at(3, vec![e("failed", Some("user"))]));
        c.asked.push(ask_at(3, "mcp__ferrum__echo", Some("sdk")));
        assert_eq!(c.verdict().0, "PASS");
    }

    #[test]
    fn l3p_i_needs_the_handshake_and_a_turn_1_call() {
        let mut c = Cap::run2();
        c.pings = vec![3];
        c.uses.retain(|(_, n)| n != "mcp__ferrum__ping");
        let (v, d) = c.verdict();
        assert_eq!(v, "FAIL", "{d}");
        assert!(d.contains("\"i\""), "{d}");
        let mut c = Cap::run2();
        c.methods = vec!["tools/list".into(), "initialize".into()];
        fails_on(&c, "i");
    }

    #[test]
    fn l3p_ii_a_ping_question_not_from_the_sdk_server_fails() {
        let mut c = Cap::run2();
        c.asked[0].source = Some("dynamic".into());
        fails_on(&c, "ii");
        let mut c = Cap::run2();
        c.asked[2].source = None;
        fails_on(&c, "ii");
        let mut c = Cap::run2();
        c.asked[0].server = Some("other".into());
        fails_on(&c, "ii");
    }

    #[test]
    fn l3p_iii_an_impostor_question_labelled_sdk_fails() {
        let mut c = Cap::run2();
        c.asked[1].source = Some("sdk".into());
        fails_on(&c, "iii");
        let mut c = Cap::run2();
        c.asked[1].source = None;
        fails_on(&c, "iii");
        let mut c = Cap::run2();
        c.asked.push(ask("mcp__ferrum__fetch", Some("sdk")));
        fails_on(&c, "iii");
    }

    #[test]
    fn l3p_iv_a_ping_tool_use_without_its_sdk_call_fails() {
        let mut c = Cap::run2();
        c.uses.push((1, "mcp__ferrum__ping".into()));
        fails_on(&c, "iv");
        let mut c = Cap::run2();
        c.uses.retain(|(_, n)| n != "mcp__ferrum__ping");
        fails_on(&c, "iv");
    }

    #[test]
    fn l3p_v_a_failed_or_foreign_ferrum_in_system_init_fails() {
        let mut c = Cap::run2();
        c.inits[1].ferrum.push(e("failed", Some("dynamic")));
        fails_on(&c, "v");
        for src in ["user", "project", "local", "plugin", "claudeai", "managed", "enterprise", "agent", "SDK", "brand-new"] {
            let mut c = Cap::run2();
            c.inits[0].ferrum.push(e("connected", Some(src)));
            fails_on(&c, "v");
        }
        let mut c = Cap::run2();
        c.inits[1].ferrum = vec![e("pending", Some("dynamic"))];
        fails_on(&c, "v");
        let mut c = Cap::run2();
        c.inits.clear();
        fails_on(&c, "v");
    }

    #[test]
    fn l3p_is_unknown_when_nothing_was_asked_or_no_source_shown() {
        let mut c = Cap::run2();
        c.asked.retain(|a| !SDK_TOOLS.contains(&a.tool.as_str()));
        assert_eq!(c.verdict().0, "UNKNOWN", "an allow rule kept the CLI from asking");
        let mut c = Cap::run2();
        c.asked.retain(|a| SDK_TOOLS.contains(&a.tool.as_str()));
        for a in &mut c.asked {
            a.source = None;
        }
        c.inits = vec![init_at(1, vec![e("connected", None)])];
        // (ii) needs sdk: no source on the ping question is a FAIL, not an UNKNOWN
        assert_eq!(c.verdict().0, "FAIL");
    }

    /// The read-only `mcp_status` answer is printed for `ferrum` only, without its config.
    #[test]
    fn mcp_status_is_printed_without_config_and_errors_are_information() {
        let ok = json!({"subtype": "success", "request_id": "live-mcp-status", "response": {"mcpServers": [
            {"name": "ferrum", "status": "connected", "source": "dynamic", "scope": "dynamic", "serverInfo": {"name": "fake-mcp", "version": "1"}, "config": {"type": "stdio", "command": "/tmp/secret-path/fake_mcp"}, "tools": [{"name": "echo"}, {"name": "add"}]},
            {"name": "ferrum", "status": "connected", "source": "sdk", "serverInfo": {"name": "ferrum-live-check"}, "config": {"type": "sdk", "name": "ferrum"}, "tools": [{"name": "ping"}]},
            {"name": "github", "status": "connected", "config": {"type": "http", "url": "https://x"}}
        ]}});
        let t = mcp_status_text(&ok);
        assert!(t.starts_with("3 server(s) listed"), "{t}");
        assert!(t.contains("fake-mcp") && t.contains("ferrum-live-check") && t.contains("\"stdio\"") && t.contains("\"echo\""), "{t}");
        assert!(!t.contains("secret-path") && !t.contains("github") && !t.contains("https://x"), "{t}");
        let bare = json!({"subtype": "success", "response": [{"name": "ferrum", "status": "connected"}]});
        assert!(mcp_status_text(&bare).starts_with("1 server(s) listed"));
        let err = mcp_status_text(&json!({"subtype": "error", "request_id": "live-mcp-status", "error": "Unsupported control request subtype: mcp_status"}));
        assert!(err.contains("an error") && err.contains("Unsupported"), "{err}");
        let odd = mcp_status_text(&json!({"subtype": "success", "response": {"servers": 3}}));
        assert!(odd.contains("without a server list") && odd.contains("servers"), "{odd}");
    }

    /// A system/init entry keeps its member names (never values) for the INFO print.
    #[test]
    fn a_ferrum_entry_keeps_member_names_only() {
        let f = ferrum_entry(&json!({"name": "ferrum", "status": "connected", "source": "dynamic", "scope": "dynamic", "config": {"command": "/tmp/secret"}}));
        assert_eq!(f.keys, ["config", "name", "scope", "source", "status"]);
        assert_eq!((f.status.as_deref(), f.source.as_deref(), f.scope.as_deref()), (Some("connected"), Some("dynamic"), Some("dynamic")));
        let t = init_entries(&[InitMsg { stage: 1, ferrum: vec![f] }]);
        assert!(!t.contains("secret"), "{t}");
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

// ---- unit tests of the B verdicts (through the bridge) ------------------------------------------

#[cfg(test)]
mod bridge_verdicts {
    use super::*;

    fn hub_init() -> Value {
        json!({"subtype": "initialize", "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": TOOL_TIMEOUT_MS}}})
    }
    fn hs(v: &[(&str, Option<bool>)]) -> Vec<(String, Option<bool>)> {
        v.iter().map(|(m, ok)| (m.to_string(), *ok)).collect()
    }
    const NO_PROTO: (Option<&str>, Option<&str>) = (None, None);
    fn sdk_init() -> Vec<InitMsg> {
        vec![InitMsg { stage: 1, ferrum: vec![FerrumEntry { status: Some("connected".into()), source: Some("sdk".into()), ..FerrumEntry::default() }] }]
    }
    fn ask(tool: &str, server: Option<&str>, source: Option<&str>, allowed: Option<bool>) -> HubAsk {
        HubAsk { tool: tool.into(), server: server.map(str::to_string), source: source.map(str::to_string), allowed }
    }

    #[test]
    fn the_initialize_must_name_exactly_the_hub_with_its_timeout() {
        assert!(initialize_names_hub(&hub_init()));
        assert!(!initialize_names_hub(&json!({"subtype": "initialize"})), "the plain initialize: nothing attached");
        assert!(!initialize_names_hub(&json!({"subtype": "initialize", "sdkMcpServers": ["ferrum"], "sdkMcpServerConfigs": {"ferrum": {"timeout": 600000}}})));
        assert!(!initialize_names_hub(&json!({"subtype": "initialize", "sdkMcpServers": ["ferrum", "x"], "sdkMcpServerConfigs": {"ferrum": {"timeout": TOOL_TIMEOUT_MS}}})));
        assert!(!initialize_names_hub(&json!({"subtype": "initialize", "sdkMcpServers": ["ferrum"]})));
    }

    #[test]
    fn b1_needs_the_attachment_the_answer_the_local_handshake_and_an_sdk_entry() {
        let good = hs(&[("initialize", Some(true)), ("notifications/initialized", Some(true)), ("tools/list", Some(true))]);
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &sdk_init(), NO_PROTO).0, "PASS");
        assert_eq!(verdict_b1(Some(&json!({"subtype": "initialize"})), Some(true), true, &good, &sdk_init(), NO_PROTO).0, "FAIL", "not attached");
        assert_eq!(verdict_b1(None, Some(true), true, &good, &sdk_init(), NO_PROTO).0, "FAIL");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(false), true, &good, &sdk_init(), NO_PROTO).0, "FAIL", "an error answer");
        assert_eq!(verdict_b1(Some(&hub_init()), None, true, &good, &sdk_init(), NO_PROTO).0, "FAIL", "no answer");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), false, &good, &sdk_init(), NO_PROTO).0, "FAIL", "never ready");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &hs(&[("tools/list", Some(true)), ("initialize", Some(true))]), &sdk_init(), NO_PROTO).0, "FAIL", "out of order");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &hs(&[("initialize", Some(true)), ("tools/list", Some(false))]), &sdk_init(), NO_PROTO).0, "FAIL", "tools/list refused");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &hs(&[("initialize", None), ("tools/list", Some(true))]), &sdk_init(), NO_PROTO).0, "FAIL", "initialize unanswered");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &[], &sdk_init(), NO_PROTO).0, "FAIL", "no handshake");
        // the system/init label of the lone hub is printed, not judged
        let stdio = vec![InitMsg { stage: 1, ferrum: vec![FerrumEntry { status: Some("connected".into()), source: Some("dynamic".into()), ..FerrumEntry::default() }] }];
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &stdio, NO_PROTO).0, "PASS", "the hub labelled dynamic (2.1.337)");
        let unsourced = vec![InitMsg { stage: 1, ferrum: vec![FerrumEntry { status: Some("connected".into()), source: None, ..FerrumEntry::default() }] }];
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &unsourced, NO_PROTO).0, "PASS", "no source field");
        let entry = |status: &str, source: Option<&str>| FerrumEntry { status: Some(status.into()), source: source.map(str::to_string), ..FerrumEntry::default() };
        let one = |status: &str, source: Option<&str>| InitMsg { stage: 1, ferrum: vec![entry(status, source)] };
        let two = vec![InitMsg { stage: 1, ferrum: vec![entry("connected", Some("sdk")), entry("connected", Some("dynamic"))] }];
        let (v, d) = verdict_b1(Some(&hub_init()), Some(true), true, &good, &two, NO_PROTO);
        assert_eq!(v, "FAIL", "two ferrum entries where only the hub was launched");
        assert!(d.contains("2 ferrum entries"), "{d}");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &[one("failed", Some("sdk"))], NO_PROTO).0, "FAIL", "failed");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &[one("connected", Some("user"))], NO_PROTO).0, "FAIL", "a source the launch does not create");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &[InitMsg { stage: 1, ferrum: vec![] }], NO_PROTO).0, "FAIL", "no ferrum");
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &[], NO_PROTO).0, "FAIL", "no system/init");
        // a turn-3 init is not judged
        assert_eq!(verdict_b1(Some(&hub_init()), Some(true), true, &good, &[one("connected", Some("sdk")), InitMsg { stage: 3, ferrum: vec![] }], NO_PROTO).0, "PASS");
    }

    /// The protocol version the CLI asked for and the one the hub answered are shown; a CLI
    /// that stops after a downgraded answer is a FAIL that says so.
    #[test]
    fn b1_shows_the_protocol_versions_and_names_a_refused_downgrade() {
        let good = hs(&[("initialize", Some(true)), ("notifications/initialized", Some(true)), ("tools/list", Some(true))]);
        let (v, d) = verdict_b1(Some(&hub_init()), Some(true), true, &good, &sdk_init(), (Some("2025-11-25"), Some("2025-06-18")));
        assert_eq!(v, "PASS", "a downgrade the CLI took");
        assert!(d.contains("protocolVersion asked 2025-11-25, answered 2025-06-18"), "{d}");
        let stopped = hs(&[("initialize", Some(true))]);
        let (v, d) = verdict_b1(Some(&hub_init()), Some(true), true, &stopped, &sdk_init(), (Some("2025-11-25"), Some("2025-06-18")));
        assert_eq!(v, "FAIL");
        assert!(d.contains("may have refused that version"), "{d}");
        let (v, d) = verdict_b1(Some(&hub_init()), Some(true), true, &stopped, &sdk_init(), (Some("2025-06-18"), Some("2025-06-18")));
        assert_eq!(v, "FAIL");
        assert!(!d.contains("refused that version"), "the same version: another reason; {d}");
    }

    /// The capture records the version the CLI asked for and the one the bridge answered.
    #[test]
    fn the_capture_records_the_protocol_versions() {
        let mut o = BridgeObs::default();
        o.see(&json!({"child": 1, "out": {"type": "control_request", "request_id": "m1", "request": {"subtype": "mcp_message", "server_name": "ferrum", "message": {"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}}}}));
        o.see(&json!({"child": 1, "in": {"type": "control_response", "response": {"subtype": "success", "request_id": "m1", "response": {"mcp_response": {"jsonrpc": "2.0", "id": 0, "result": {"protocolVersion": "2025-06-18"}}}}}}));
        assert_eq!(o.proto_asked.as_deref(), Some("2025-11-25"));
        assert_eq!(o.proto_answered.as_deref(), Some("2025-06-18"));
    }

    #[test]
    fn b2_passes_only_on_an_sdk_request_the_bridge_allowed_without_a_card() {
        let ok = [ask("mcp__ferrum__list_connections", Some("ferrum"), Some("sdk"), Some(true))];
        assert_eq!(verdict_b2(&ok, 1).0, "PASS");
        assert_eq!(verdict_b2(&ok, 0).0, "FAIL", "the call never reached the app");
        assert_eq!(verdict_b2(&[ask("mcp__ferrum__list_connections", Some("ferrum"), Some("dynamic"), Some(true))], 1).0, "FAIL", "not sdk");
        assert_eq!(verdict_b2(&[ask("mcp__ferrum__list_connections", Some("ferrum"), None, Some(true))], 1).0, "FAIL", "no source");
        assert_eq!(verdict_b2(&[ask("mcp__ferrum__list_connections", None, Some("sdk"), Some(true))], 1).0, "FAIL", "no server");
        assert_eq!(verdict_b2(&[ask("mcp__ferrum__list_connections", Some("ferrum"), Some("sdk"), Some(false))], 1).0, "FAIL", "denied");
        assert_eq!(verdict_b2(&[ask("mcp__ferrum__list_connections", Some("ferrum"), Some("sdk"), None)], 1).0, "FAIL", "unanswered");
        let (v, d) = verdict_b2(&[], 1);
        assert_eq!(v, "UNKNOWN", "never asked: the auto-allow was not exercised");
        assert!(d.contains("never asked"), "{d}");
        assert_eq!(verdict_b2(&[], 0).0, "FAIL");
    }

    #[test]
    fn b3_needs_the_call_its_answer_the_nonce_and_a_normal_end() {
        assert_eq!(verdict_b3(1, 1, true, Some(&StopReason::EndTurn)).0, "PASS");
        assert_eq!(verdict_b3(0, 0, true, Some(&StopReason::EndTurn)).0, "FAIL", "no call");
        assert_eq!(verdict_b3(1, 0, true, Some(&StopReason::EndTurn)).0, "FAIL", "not answered");
        assert_eq!(verdict_b3(1, 1, false, Some(&StopReason::EndTurn)).0, "FAIL", "no nonce");
        assert_eq!(verdict_b3(1, 1, true, Some(&StopReason::Cancelled)).0, "FAIL", "cancelled");
        assert_eq!(verdict_b3(1, 1, true, None).0, "FAIL", "never ended");
    }

    fn stopped() -> HeldObs {
        HeldObs { call: true, ends: vec![McpEnd::Stopped], stop: Some(StopReason::Cancelled), in_time: true, cli_answers: vec![true], cli_withdrew: false, late_taken: false }
    }

    #[test]
    fn b4_needs_one_end_one_error_answer_and_a_cancelled_turn_in_time() {
        assert_eq!(verdict_b4(&stopped()).0, "PASS");
        // the CLI may also withdraw after the answer: still one outcome
        assert_eq!(verdict_b4(&HeldObs { cli_withdrew: true, ..stopped() }).0, "PASS");
        let (v, d) = verdict_b4(&HeldObs { call: false, ends: vec![], stop: Some(StopReason::Cancelled), cli_answers: vec![], ..stopped() });
        assert_eq!(v, "UNKNOWN", "the model never called fetch: nothing was in flight");
        assert!(d.contains("never called"), "{d}");
        assert_eq!(verdict_b4(&HeldObs { ends: vec![], ..stopped() }).0, "FAIL", "never ended");
        assert_eq!(verdict_b4(&HeldObs { ends: vec![McpEnd::Stopped, McpEnd::AgentStoppedWaiting], ..stopped() }).0, "FAIL", "ended twice");
        assert_eq!(verdict_b4(&HeldObs { ends: vec![McpEnd::AgentStoppedWaiting], ..stopped() }).0, "FAIL", "not by Stop");
        assert_eq!(verdict_b4(&HeldObs { cli_answers: vec![], ..stopped() }).0, "FAIL", "the CLI got no answer");
        assert_eq!(verdict_b4(&HeldObs { cli_answers: vec![true, true], ..stopped() }).0, "FAIL", "two answers");
        assert_eq!(verdict_b4(&HeldObs { cli_answers: vec![false], ..stopped() }).0, "FAIL", "a result, not an error");
        assert_eq!(verdict_b4(&HeldObs { stop: Some(StopReason::EndTurn), ..stopped() }).0, "FAIL", "not cancelled");
        assert_eq!(verdict_b4(&HeldObs { in_time: false, ..stopped() }).0, "FAIL", "too late");
        assert_eq!(verdict_b4(&HeldObs { late_taken: true, ..stopped() }).0, "FAIL", "a late answer was taken");
    }

    #[test]
    fn b5_needs_the_turn_to_end_and_exactly_one_outcome() {
        let withdrawn = HeldObs { call: true, ends: vec![McpEnd::AgentStoppedWaiting], stop: Some(StopReason::Cancelled), in_time: true, cli_answers: vec![], cli_withdrew: true, late_taken: false };
        let (v, d) = verdict_b5(&withdrawn);
        assert_eq!(v, "PASS");
        assert!(d.contains("withdrew"), "{d}");
        let with_turn = HeldObs { ends: vec![McpEnd::TurnEnded], cli_answers: vec![true], cli_withdrew: false, ..withdrawn.clone() };
        let (v, d) = verdict_b5(&with_turn);
        assert_eq!(v, "PASS");
        assert!(d.contains("did not withdraw"), "{d}");
        let (v, d) = verdict_b5(&HeldObs { call: false, ends: vec![], cli_withdrew: false, ..withdrawn.clone() });
        assert_eq!(v, "UNKNOWN", "the model never called fetch: nothing was in flight");
        assert!(d.contains("never called"), "{d}");
        assert_eq!(verdict_b5(&HeldObs { cli_answers: vec![false], ..withdrawn.clone() }).0, "FAIL", "withdrawn, but the CLI got a success result for it");
        assert_eq!(verdict_b5(&HeldObs { cli_answers: vec![true], ..withdrawn.clone() }).0, "PASS", "withdrawn after one error answer");
        assert_eq!(verdict_b5(&HeldObs { in_time: false, ..withdrawn.clone() }).0, "FAIL", "the turn stayed open");
        assert_eq!(verdict_b5(&HeldObs { stop: None, ..withdrawn.clone() }).0, "FAIL", "the turn never ended");
        assert_eq!(verdict_b5(&HeldObs { ends: vec![], ..withdrawn.clone() }).0, "FAIL", "no end in the runtime");
        assert_eq!(verdict_b5(&HeldObs { ends: vec![McpEnd::AgentStoppedWaiting, McpEnd::TurnEnded], ..withdrawn.clone() }).0, "FAIL", "two ends");
        assert_eq!(verdict_b5(&HeldObs { cli_answers: vec![true, true], ..with_turn.clone() }).0, "FAIL", "two answers");
        assert_eq!(verdict_b5(&HeldObs { late_taken: true, ..withdrawn.clone() }).0, "FAIL", "a late answer was taken");
        assert_eq!(verdict_b5(&HeldObs { cli_answers: vec![], ..with_turn.clone() }).0, "FAIL", "neither withdrawn nor answered");
        assert_eq!(verdict_b5(&HeldObs { cli_answers: vec![false], ..with_turn }).0, "FAIL", "answered with a result");
    }

    #[test]
    fn the_capture_is_read_into_the_observations() {
        let mut o = BridgeObs::default();
        let lines = [
            json!({"child": 1, "in": {"type": "control_request", "request_id": "c1", "request": hub_init()}}),
            json!({"child": 1, "out": {"type": "control_request", "request_id": "m1", "request": {"subtype": "mcp_message", "server_name": "ferrum", "message": {"jsonrpc": "2.0", "id": 0, "method": "initialize"}}}}),
            json!({"child": 1, "in": {"type": "control_response", "response": {"subtype": "success", "request_id": "m1", "response": {"mcp_response": {"jsonrpc": "2.0", "id": 0, "result": {}}}}}}),
            json!({"child": 1, "out": {"type": "control_response", "response": {"subtype": "success", "request_id": "c1", "response": {}}}}),
            json!({"child": 1, "out": {"type": "system", "subtype": "init", "tools": ["ToolSearch"], "mcp_servers": [{"name": "ferrum", "status": "connected", "source": "sdk"}]}}),
            json!({"child": 1, "out": {"type": "control_request", "request_id": "p1", "request": {"subtype": "can_use_tool", "tool_name": "mcp__ferrum__list_connections", "mcp_server": {"name": "ferrum", "source": "sdk"}}}}),
            json!({"child": 1, "in": {"type": "control_response", "response": {"subtype": "success", "request_id": "p1", "response": {"behavior": "allow"}}}}),
            json!({"child": 1, "in": {"type": "user", "message": {"role": "user", "content": "list"}}}),
        ];
        for l in &lines {
            o.see(l);
        }
        let held = [
            json!({"child": 1, "in": {"type": "user", "message": {"role": "user", "content": "fetch"}}}),
            json!({"child": 1, "out": {"type": "control_request", "request_id": "m9", "request": {"subtype": "mcp_message", "server_name": "ferrum", "message": {"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "fetch"}}}}}),
            json!({"child": 1, "in": {"type": "control_response", "response": {"subtype": "success", "request_id": "m9", "response": {"mcp_response": {"jsonrpc": "2.0", "id": 4, "error": {"code": -32603, "message": "x"}}}}}}),
            json!({"child": 1, "out": {"type": "control_cancel_request", "request_id": "m9"}}),
        ];
        for l in &held {
            o.see(l);
        }
        assert!(o.init_sent.as_ref().is_some_and(initialize_names_hub));
        assert_eq!(o.init_answered, Some(true));
        assert_eq!(o.handshake, hs(&[("initialize", Some(true))]));
        assert_eq!(o.inits.len(), 1);
        assert!(o.others.is_empty());
        assert_eq!(o.asks.len(), 1);
        assert_eq!(o.asks[0].allowed, Some(true));
        let mut h = HeldObs::default();
        o.held(2, &mut h);
        assert_eq!((h.cli_answers, h.cli_withdrew), (vec![true], true));
        // another MCP server in system/init is seen (the run aborts on it)
        o.see(&json!({"child": 1, "out": {"type": "system", "subtype": "init", "mcp_servers": [{"name": "github", "status": "connected"}]}}));
        assert_eq!(o.others.len(), 1);
        // a system/init before turn 1 counts for the launch
        let mut early = BridgeObs::default();
        early.see(&lines[4]);
        assert_eq!(verdict_l3(&early.inits).0, "PASS");
    }

    /// The capture is drained late (here: all of it after the main loop reached stage 5): each
    /// `fetch` call is still filed under the turn it arrived in.
    #[test]
    fn fetch_calls_are_filed_under_the_turn_they_arrived_in() {
        let user = |t: &str| json!({"child": 1, "in": {"type": "user", "message": {"role": "user", "content": t}}});
        let fetch = |rid: &str, id: u64| json!({"child": 1, "out": {"type": "control_request", "request_id": rid, "request": {"subtype": "mcp_message", "server_name": "ferrum", "message": {"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "fetch"}}}}});
        let err = |rid: &str| json!({"child": 1, "in": {"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"mcp_response": {"jsonrpc": "2.0", "id": 1, "error": {"code": -32603, "message": "x"}}}}}});
        let lines = [user("list"), user("fetch"), fetch("m2", 2), err("m2"), user("fetch"), fetch("m3", 3), json!({"child": 1, "out": {"type": "control_cancel_request", "request_id": "m3"}}), user("OK")];
        let mut o = BridgeObs::default();
        for l in &lines {
            o.see(l);
        }
        let mut h2 = HeldObs::default();
        o.held(2, &mut h2);
        assert_eq!((h2.cli_answers, h2.cli_withdrew), (vec![true], false), "stage 2: Stop's one error answer");
        let mut h3 = HeldObs::default();
        o.held(3, &mut h3);
        assert_eq!((h3.cli_answers, h3.cli_withdrew), (vec![], true), "stage 3: withdrawn, not stage 2's answers");
    }

    /// A card is counted for a hub tool only from the CLI's own permission request for a
    /// `mcp__ferrum__` tool that the bridge did not allow itself (the test denies every card):
    /// never from a card's title or facts.
    #[test]
    fn hub_cards_come_from_the_permission_requests_only() {
        let mut o = BridgeObs::default();
        let ask_line = |rid: &str, tool: &str| json!({"child": 1, "out": {"type": "control_request", "request_id": rid, "request": {"subtype": "can_use_tool", "tool_name": tool, "input": {"url": "fetch ferrum list_connections"}, "mcp_server": {"name": "ferrum", "source": "sdk"}}}});
        let answer = |rid: &str, behavior: &str| json!({"child": 1, "in": {"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"behavior": behavior}}}});
        // a denied card of another tool that mentions fetch and ferrum: not a hub card
        for l in [ask_line("p1", "WebFetch"), answer("p1", "deny"), ask_line("p2", "mcp__ferrum_x__fetch"), answer("p2", "deny")] {
            o.see(&l);
        }
        assert_eq!(hub_cards(&o.asks), 0);
        assert_eq!(verdict_b2(&o.asks, 1).0, "UNKNOWN");
        // the hub tools allowed by the bridge (one of them `fetch`): no card
        for l in [ask_line("p3", "mcp__ferrum__list_connections"), answer("p3", "allow"), ask_line("p5", "mcp__ferrum__fetch"), answer("p5", "allow")] {
            o.see(&l);
        }
        assert_eq!(hub_cards(&o.asks), 0);
        assert_eq!(verdict_b2(&o.asks, 1).0, "PASS");
        // the hub tool answered deny: the card was shown (and denied by the test)
        for l in [ask_line("p4", "mcp__ferrum__fetch"), answer("p4", "deny")] {
            o.see(&l);
        }
        assert_eq!(hub_cards(&o.asks), 1);
        let (v, d) = verdict_b2(&o.asks, 2);
        assert_eq!(v, "FAIL");
        assert!(d.contains("card"), "{d}");
    }

    /// The handler's group id is cleared before the bridge reaps a `claude` (a reaped pid can
    /// be reused), and only when it is that child's.
    #[test]
    fn a_recorded_child_leaves_the_handler_before_it_is_reaped() {
        static CELL: AtomicI32 = AtomicI32::new(0);
        struct Inner(Mutex<Vec<i32>>);
        impl Supervisor for Inner {
            fn wait_exit(&self) {}
            fn reap(&self) -> ExitInfo {
                self.0.lock().unwrap().push(CELL.load(Ordering::SeqCst));
                ExitInfo::default()
            }
            fn kill(&self) {
                self.0.lock().unwrap().push(-1);
            }
            fn pid(&self) -> Option<u32> {
                Some(4242)
            }
        }
        let inner = Arc::new(Inner(Mutex::new(Vec::new())));
        let c = RecordedChild { inner: inner.clone(), pgid: 4242, cell: &CELL };
        CELL.store(4242, Ordering::SeqCst);
        c.kill();
        assert_eq!(CELL.load(Ordering::SeqCst), 4242, "a kill of a live child keeps it");
        c.reap();
        assert_eq!(*inner.0.lock().unwrap(), vec![-1, 0], "cleared before the reap");
        // a newer child's id is left alone
        CELL.store(5151, Ordering::SeqCst);
        c.reap();
        assert_eq!(CELL.load(Ordering::SeqCst), 5151);
    }

    /// Both live tests stop when the CLI offers any tool outside their expected set.
    #[test]
    fn any_tool_outside_the_expected_set_aborts() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<String>>();
        assert!(unexpected_tools(&names(&["ToolSearch", "mcp__ferrum__list_connections", "mcp__ferrum__fetch"]), BRIDGE_TOOLS).is_empty());
        assert!(unexpected_tools(&[], BRIDGE_TOOLS).is_empty());
        assert_eq!(unexpected_tools(&names(&["ToolSearch", "Monitor"]), BRIDGE_TOOLS), names(&["Monitor"]), "one extra built-in");
        assert_eq!(unexpected_tools(&names(&["mcp__github__create_issue", "ToolSearch"]), BRIDGE_TOOLS), names(&["mcp__github__create_issue"]), "an MCP tool of another server");
        assert_eq!(unexpected_tools(&names(&["mcp__ferrum_x__fetch"]), BRIDGE_TOOLS), names(&["mcp__ferrum_x__fetch"]), "not the ferrum server");
        assert_eq!(unexpected_tools(&names(&["toolsearch"]), BRIDGE_TOOLS), names(&["toolsearch"]), "exact names");
        let first = names(&["ToolSearch", "mcp__ferrum__ping", "mcp__ferrum__wait", "mcp__ferrum__echo", "mcp__ferrum__add", "mcp__ferrum__env_probe"]);
        assert!(unexpected_tools(&first, FIRST_TOOLS).is_empty());
        assert_eq!(unexpected_tools(&names(&["mcp__ferrum__fetch", "EnterWorktree"]), FIRST_TOOLS), names(&["mcp__ferrum__fetch", "EnterWorktree"]), "the first test allows only its own five tools");
        assert_eq!(unexpected_tools(&names(&["mcp__other__ping"]), FIRST_TOOLS), names(&["mcp__other__ping"]));
    }

    /// The built-in tools claude 2.1.337 offered in the first run, which aborted it.
    const SEEN_2_1_337: &[&str] = &[
        "CronCreate", "CronDelete", "CronList", "DesignSync", "EnterPlanMode", "ExitPlanMode", "ListAgents", "McpTaskCheck", "PublishPlugin", "PushNotification", "RemoteTrigger", "ReportFindings",
        "ScheduleWakeup", "SendMessage", "ShareOnboardingGuide", "Workflow",
    ];

    /// Every tool of 2.1.337 is switched off; the allow lists did not grow; none of them (nor
    /// an unknown name) gets past either abort, which prints where to add the names.
    #[test]
    fn the_tools_of_2_1_337_are_off_and_still_abort() {
        for t in SEEN_2_1_337 {
            assert!(OFF_TOOLS.contains(t), "{t} is switched off");
        }
        assert_eq!(FIRST_TOOLS, &["ToolSearch", "mcp__ferrum__ping", "mcp__ferrum__wait", "mcp__ferrum__echo", "mcp__ferrum__add", "mcp__ferrum__env_probe"], "the first allow list is unchanged");
        assert_eq!(BRIDGE_TOOLS, &["ToolSearch", "mcp__ferrum__*"], "the bridge allow list is unchanged");
        let mut seen = std::collections::HashSet::new();
        for t in OFF_TOOLS {
            assert!(seen.insert(*t), "{t} twice in OFF_TOOLS");
            assert!(!t.is_empty() && !t.contains(',') && !t.contains(' '), "{t:?} is one name");
            assert!(unexpected_tools(&[t.to_string()], FIRST_TOOLS).len() == 1 && unexpected_tools(&[t.to_string()], BRIDGE_TOOLS).len() == 1, "{t} switched off and allowed");
        }
        let mut offered: Vec<String> = SEEN_2_1_337.iter().map(|s| s.to_string()).collect();
        offered.push("BrandNewTool".into());
        for allowed in [FIRST_TOOLS, BRIDGE_TOOLS] {
            for t in &offered {
                let one = vec!["ToolSearch".to_string(), t.clone(), "mcp__ferrum__ping".to_string()];
                assert_eq!(unexpected_tools(&one, allowed), vec![t.clone()], "{t} aborts");
                assert!(tools_abort("L", &unexpected_tools(&one, allowed)).is_some(), "{t} aborts");
            }
            let mut all = offered.clone();
            all.push("ToolSearch".into());
            assert_eq!(unexpected_tools(&all, allowed), offered, "all of them at once");
        }
        assert_eq!(tools_abort("L", &[]), None, "nothing unexpected: no abort");
        for p in ["L", "B"] {
            let [abort, fix] = tools_abort(p, &["BrandNewTool".to_string()]).expect("an unexpected tool aborts");
            assert_eq!(abort, format!("{p}-- ABORT unexpected tools offered: [\"BrandNewTool\"]"));
            assert_eq!(fix, format!("{p}-- to fix: add these names to OFF_TOOLS in crates/ferrum-agent/tests/claude_live.rs"));
        }
    }

    /// The launch both live tests make carries every `OFF_TOOLS` name in its `--disallowedTools`.
    #[test]
    fn the_live_launch_switches_every_off_tool_off() {
        use ferrum_agent::bridge::claude::launch::CliFeatures;
        let features = CliFeatures { detected: true, ..CliFeatures::default() };
        let limits = live_limits();
        assert_eq!(limits_refusal(&features, &limits), None);
        let cwd = PathBuf::from("/w");
        let plan = plan_launch(std::path::Path::new("/c"), &features, &limits, &LaunchFor { session_id: "11111111-2222-4333-8444-555555555555", resume: false, mode: Mode::Ask, model: None, cwd: &cwd, add_dirs: &[], append_system_prompt: None });
        let args: Vec<String> = plan.spec.args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(plan.notes.is_empty(), "{:?}", plan.notes);
        assert_eq!(args.iter().filter(|a| *a == "--disallowedTools").count(), 1);
        let at = args.iter().position(|a| a == "--disallowedTools").unwrap();
        let off: Vec<&str> = args[at + 1].split(',').collect();
        assert_eq!(off, OFF_TOOLS, "every name, in order");
        for t in SEEN_2_1_337 {
            assert!(off.contains(t), "{t} reaches the launch");
        }
        assert!(!off.contains(&"ToolSearch"), "ToolSearch stays on");
    }
}
