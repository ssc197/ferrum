//! The native Claude Code bridge: Ferrum starts the user's own, unmodified `claude`
//! (its stream-JSON mode, `-p --input-format stream-json --output-format stream-json`)
//! and this pure state machine presents it to Ferrum's ACP client as an ACP agent. No
//! Node.js, no adapter download; ACP stays the one agent protocol inside Ferrum.
//!
//! **One process per session.** Claude Code takes the session id, cwd, permission mode,
//! model and setting sources as LAUNCH arguments, while one ACP connection holds several
//! sessions (each chat plus the warm inline-edit session). So the bridge is the agent of
//! one connection and asks the seam for one child per session: `session/new` →
//! [`ClaudeOut::Spawn`] with a fresh `--session-id`; lines are keyed by [`ChildId`]. A
//! child that exits (or that the bridge closes to bound memory: at most
//! [`ClaudeConfig::max_live_children`] live, least recently used idle one first) is
//! started again with `--resume <id>` on the session's next prompt.
//!
//! **Safety.** Permission questions (`can_use_tool`) become `session/request_permission`
//! with the tool call's own id; only the client's explicit choice of an allow option
//! produces an allow; everything else (cancel, error, unparseable answer, unknown control
//! requests, cancelled turns) is a deny. Unattended modes are never offered or passed
//! ([`launch`]). Account data in Claude Code's messages (`initialize.account`,
//! `auth_status`, hook output) is dropped, never forwarded.
//!
//! The wire shapes were taken from the Agent SDK's type definitions (0.3.328) and checked
//! against the installed CLI (2.1.329).

pub mod ask;
pub mod hub;
pub mod launch;
pub mod prompt;
pub mod raw;
pub mod remember;
pub mod seam;
pub mod subagents;
pub mod tools;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod editor_tests;
#[cfg(test)]
mod hub_tests;
#[cfg(test)]
mod vault_tests;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::bridge::paths::{self, FileView};

pub use super::LaunchSpec;
use self::launch::{CliFeatures, LaunchFor, LaunchLimits, Mode, offered_modes, plan_launch, sign_in_hint};

/// A `claude` process of the bridge (one per session), named by the bridge.
pub type ChildId = u32;

/// What the Claude bridge wants done: the seam's `ClaudeOut` for a bridge with one child
/// per session ([`seam`] carries it out).
#[derive(Clone, Debug, PartialEq)]
pub enum ClaudeOut {
    /// A complete ACP JSON-RPC message for Ferrum's client.
    ToClient(Value),
    /// Start a `claude` process.
    Spawn { child: ChildId, spec: LaunchSpec },
    /// One stream-json line (no newline) for a child's stdin.
    ToChild { child: ChildId, line: String },
    /// Close a child's stdin (Claude Code exits on EOF); its tree is killed when the
    /// connection ends.
    CloseChild { child: ChildId },
}
use self::remember::{RememberCtx, remembered};
use self::subagents::Owner;
use self::tools::{Mapped, cap, map_tool_result, map_tool_use, one_line, result_text, strip_ansi};

/// JSON-RPC error codes (same values as `crate::jsonrpc::codes`).
pub mod code {
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const REQUEST_CANCELLED: i64 = -32800;
    pub const AUTH_REQUIRED: i64 = -32000;
    pub const RESOURCE_NOT_FOUND: i64 = -32002;
    pub const AGENT_EXITED: i64 = -31004;
}

/// Bounds on per-session bookkeeping.
const MAX_SESSIONS: usize = 64;
const MAX_TOOLS: usize = 4096;
const MAX_STREAMED_KEYS: usize = 1024;
const MAX_PENDING_PERMS: usize = 64;
const MAX_MODELS: usize = 64;
const MAX_COMMANDS: usize = 200;

/// How the bridge launches Claude Code.
#[derive(Clone, Debug)]
pub struct ClaudeConfig {
    /// The user's own `claude`, resolved by Ferrum's program policy (never inside a
    /// workspace).
    pub program: PathBuf,
    pub features: CliFeatures,
    pub limits: LaunchLimits,
    /// Mode for new sessions (Ask unless the user chose otherwise).
    pub initial_mode: Mode,
    /// Model for new sessions (`None` = Claude Code's own default).
    pub model: Option<String>,
    /// Seed for session ids (the caller passes something unpredictable, e.g. time ^ pid).
    pub seed: u64,
    /// Live `claude` processes kept per connection (idle ones beyond this are closed and
    /// resumed on their next prompt; closing ones count until they are gone).
    pub max_live_children: usize,
    /// Keep the CLI's destination of an "Always allow" suggestion that persists beyond the
    /// session (user setting `ferrum.agent.claude.allowPersistentRules`, default false:
    /// such suggestions are kept for the session only).
    pub allow_persistent_rules: bool,
    /// Ask Claude Code for a suggested next message after each turn of a chat (user setting
    /// `ferrum.agent.claude.promptSuggestions`).
    pub prompt_suggestions: bool,
    /// How old text is read for diffs (default: the session's workspace roots).
    pub file_view: Arc<dyn FileView>,
    /// The project-configuration gate the seam checks right before EVERY `claude` it starts
    /// (`None`: no gate, tests and tools only; the app always passes one).
    pub gate: Option<Arc<crate::project_config::SpawnGate>>,
    /// Where the `claude` processes run (this machine unless the app says otherwise).
    pub spawner: Arc<dyn crate::hostops::Spawner>,
    /// Runs the `--help` / `--version` feature probe on that host.
    pub runner: Arc<dyn crate::registry::ProbeRunner + Send + Sync>,
    /// The path rules of that host (the session's `cwd` and every tool path follow them).
    pub rules: crate::pathrules::PathRules,
    /// When a subagent started and ended (milliseconds; wall clock unless a test sets it).
    pub clock: subagents::Clock,
    /// The `--mcp-config` document of new processes (see [`launch::McpCell`]).
    pub mcp: launch::McpCell,
    /// The servers Ferrum hosts that new processes are told about (Vault; see [`hub`]).
    pub hub: hub::HubCell,
    /// The `--settings` document of new processes (Ferrum's switches; same cell type).
    pub settings: launch::McpCell,
    /// The project's instructions of new processes ("Load this project's instructions":
    /// passed with `--append-system-prompt-file`; `None`: not loaded).
    pub instructions: launch::McpCell,
}

impl ClaudeConfig {
    pub fn new(program: PathBuf, features: CliFeatures, seed: u64) -> ClaudeConfig {
        ClaudeConfig {
            program,
            features,
            limits: LaunchLimits::default(),
            initial_mode: Mode::Ask,
            model: None,
            seed,
            max_live_children: 3,
            allow_persistent_rules: false,
            prompt_suggestions: false,
            file_view: Arc::new(paths::RootsFileView),
            gate: None,
            spawner: Arc::new(crate::hostops::LocalSpawner),
            runner: Arc::new(crate::registry::StdRunner),
            rules: crate::pathrules::PathRules::Host,
            clock: subagents::Clock::default(),
            mcp: launch::McpCell::default(),
            hub: hub::HubCell::default(),
            settings: launch::McpCell::default(),
            instructions: launch::McpCell::default(),
        }
    }
}

/// What the app chooses for Claude Code connections (USER settings only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeOptions {
    pub limits: LaunchLimits,
    /// Mode of new chat sessions (`default` / `acceptEdits` / `plan`; anything else = Ask).
    pub mode: Option<String>,
    /// Model of new sessions (`None` = Claude Code's default).
    pub model: Option<String>,
    /// USER setting `ferrum.agent.claude.allowPersistentRules` (default false).
    pub allow_persistent_rules: bool,
    /// USER setting `ferrum.agent.claude.promptSuggestions`.
    pub prompt_suggestions: bool,
    /// The MCP servers of new `claude` processes (the app keeps it current).
    pub mcp: launch::McpCell,
    /// The servers Ferrum hosts that new `claude` processes are told about (empty: none).
    pub hub: hub::HubCell,
    /// The `--settings` document of new `claude` processes (the app's switches).
    pub settings: launch::McpCell,
    /// The project's instruction text of new `claude` processes (the app's source).
    pub instructions: launch::McpCell,
}

/// Start a Claude Code connection from the registry's spawn spec for the user's own
/// `claude` (`spec.program`): the returned transport speaks ACP; one `claude` child per
/// session is started from `spec` (environment, cwd, reaper); the CLI's features are read
/// from `claude --help` on the connection's writer thread first (or the probe cache).
pub fn spawn(
    spec: &crate::transport::SpawnSpec,
    opts: &ClaudeOptions,
    view: Option<Arc<dyn FileView>>,
    gate: Option<Arc<crate::project_config::SpawnGate>>,
    max_line: usize,
) -> anyhow::Result<crate::transport::Transport> {
    spawn_on(spec, opts, view, gate, max_line, &crate::bridge::HostSeams::default())
}

/// [`spawn`] with the `claude` processes on `host` (a remote host: its spawner, probe
/// runner and path rules).
pub fn spawn_on(
    spec: &crate::transport::SpawnSpec,
    opts: &ClaudeOptions,
    view: Option<Arc<dyn FileView>>,
    gate: Option<Arc<crate::project_config::SpawnGate>>,
    max_line: usize,
    host: &crate::bridge::HostSeams,
) -> anyhow::Result<crate::transport::Transport> {
    if !host.rules.is_absolute(&spec.program) {
        anyhow::bail!("the claude program must be an absolute path: {}", spec.program.display());
    }
    let mut cfg = ClaudeConfig::new(spec.program.clone(), CliFeatures::default(), seam::seed());
    if let Some(s) = &host.spawner {
        cfg.spawner = s.clone();
    }
    if let Some(r) = &host.runner {
        cfg.runner = r.clone();
    }
    cfg.rules = host.rules;
    cfg.limits = opts.limits.clone();
    cfg.initial_mode = opts.mode.as_deref().and_then(Mode::parse).unwrap_or(Mode::Ask);
    cfg.model = opts.model.clone().filter(|m| !m.is_empty());
    cfg.allow_persistent_rules = opts.allow_persistent_rules;
    cfg.prompt_suggestions = opts.prompt_suggestions;
    cfg.mcp = opts.mcp.clone();
    cfg.hub = opts.hub.clone();
    cfg.settings = opts.settings.clone();
    cfg.instructions = opts.instructions.clone();
    if let Some(v) = view {
        cfg.file_view = v;
    }
    cfg.gate = gate;
    let (t, _) = seam::transport(spec.clone(), cfg, true, max_line.max(seam::MAX_CHILD_LINE))?;
    Ok(t)
}

/// For the project-configuration gate, which is shown BEFORE the first start: does this
/// `claude` apply Ferrum's launch limits? From the probe cache only (never blocks):
/// `None` = not probed in this process yet (run [`limits_probe_blocking`] on a background
/// thread, then ask again); `Some(Err(text))` = the bridge will refuse to start it, with
/// that text (version, what is missing, the two choices).
pub fn limits_probe_cached(program: &std::path::Path, limits: &LaunchLimits) -> Option<Result<(), String>> {
    limits_probe_cached_on(program, limits, &crate::registry::StdRunner)
}

/// [`limits_probe_cached`] for a `claude` on `runner`'s host.
pub fn limits_probe_cached_on(program: &std::path::Path, limits: &LaunchLimits, runner: &dyn crate::registry::ProbeRunner) -> Option<Result<(), String>> {
    let f = seam::probe_result_on(program, &[], runner)?;
    Some(limits_verdict(f, limits))
}

/// [`limits_probe_cached`], probing first if needed (`claude --help` / `--version`, bounded:
/// at most ~30 s). Blocking: never on the UI thread. The seam reuses the cached result.
pub fn limits_probe_blocking(program: &std::path::Path, limits: &LaunchLimits) -> Result<(), String> {
    limits_probe_blocking_on(program, limits, &crate::registry::StdRunner)
}

/// [`limits_probe_blocking`] for a `claude` on `runner`'s host (the probe runs there).
pub fn limits_probe_blocking_on(program: &std::path::Path, limits: &LaunchLimits, runner: &dyn crate::registry::ProbeRunner) -> Result<(), String> {
    let f = seam::probe_cached(program, &[], runner);
    limits_verdict(f, limits)
}

fn limits_verdict(f: Option<CliFeatures>, limits: &LaunchLimits) -> Result<(), String> {
    let f = f.unwrap_or_default();
    match launch::limits_refusal(&f, limits) {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// Things the bridge ignored, counted (for tests and diagnostics).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub invalid_lines: u64,
    pub unknown_messages: u64,
    pub unknown_control_requests: u64,
    pub ignored_system: u64,
    pub duplicate_requests: u64,
    pub results_without_turn: u64,
    /// Results of cycles Claude Code started by itself after a background task ended (they
    /// end no prompt turn).
    pub task_cycle_results: u64,
    pub stray_lines: u64,
    pub ignored_client: u64,
    pub unknown_control_responses: u64,
    /// Live changes of the Agent Customizations view Claude Code applied / refused.
    pub live_changes: u64,
    pub live_changes_refused: u64,
    /// Unknown messages that looked like requests (answered with an error).
    pub unknown_requests: u64,
    /// Permission requests the bridge denied itself (too large, needs an interaction).
    pub denied_by_bridge: u64,
    /// Edits the bridge allowed itself under a kept "Always" rule.
    pub allowed_by_held_rule: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Proc {
    /// No process (not started yet, exited, or closed to save memory).
    Down,
    /// Spawned; waiting for the answer to our `initialize` control request.
    Starting,
    Ready,
}

#[derive(Debug)]
struct Turn {
    req: Value,
    cancelling: bool,
    /// Written while a cycle Claude Code started by itself ran (or its result had not come):
    /// the CLI may take the prompt into that cycle, whose result then ends this turn.
    joined_cycle: bool,
    /// The result of a cycle Claude Code started by itself that came while this turn was
    /// open and was not taken as its end: the CLI may have taken the prompt into that cycle,
    /// so its idle report (or a stop) ends the turn with it.
    skipped_cycle: Option<Value>,
    /// Claude Code reported it was running while this turn was open (`session_state_changed`).
    saw_running: bool,
    auth_failed: bool,
    /// Context use from the last assistant message (input + cache + output tokens).
    used: Option<u64>,
}

#[derive(Debug)]
enum Ctl {
    Init,
    Interrupt,
    SetMode { req: Option<Value>, mode: Mode },
    SetModel { req: Option<Value>, model: String },
    /// `apply_flag_settings` with `effortLevel` (`None`: the model's own default, sent as
    /// null). `req`: the client's pick; none for the bridge's own (a level carried over to a
    /// new process, or the fall-back after a model change).
    /// `own`: the bridge's own request (a level carried over, the fall-back); a client's pick
    /// whose request was cancelled has `req` none and `own` false.
    SetEffort { req: Option<Value>, effort: Option<String>, own: bool },
    /// A live change from the Agent Customizations view (`_ferrum/customize`).
    Custom { what: &'static str },
    /// The context meter after a turn (`get_context_usage`).
    ContextUsage,
    /// Stop one subagent (`stop_task`); `req`: the client's request.
    StopTask { req: Value },
    /// A Ferrum slash command answered as a card (`_ferrum/command`: `get_usage`,
    /// `get_status`).
    Command { req: Value, which: &'static str },
}

#[derive(Debug)]
struct Perm {
    client_id: String,
    tool_use_id: String,
    /// The `input` exactly as received (echoed byte for byte as `updatedInput`).
    input_raw: String,
    /// Rebuilt from exactly what the "Always" label shows (echoed as `updatedPermissions`).
    remember: Vec<Value>,
    /// The mode an allowed `remember` switches the CLI to.
    remember_mode: Option<Mode>,
    /// Edit rules the bridge keeps itself when "Always" is chosen (`Remembered::held`).
    held: Vec<(String, Option<String>)>,
    /// The mode an allow-once leads to (ExitPlanMode: leaving plan mode).
    allow_mode: Option<Mode>,
    /// An `AskUserQuestion` asked of the client: the questions (the answer is checked
    /// against them; no allow without the user's own selections).
    ask: Option<Vec<ask::Question>>,
}

#[derive(Debug)]
struct ToolMeta {
    kind: &'static str,
    name: String,
    plan: bool,
    /// The launching call of the subagent whose call this is (sent with its updates).
    parent: Option<String>,
}

#[derive(Debug)]
struct Sess {
    id: String,
    cwd: PathBuf,
    add_dirs: Vec<PathBuf>,
    append: Option<String>,
    /// The environment of every `claude` this session starts (resumes included): the Vault
    /// address of [`vault_env`], or nothing.
    vault_env: VaultEnv,
    /// An inline-edit session (`_meta.ferrum.purpose`), not a chat.
    inline: bool,
    mode: Mode,
    model: Option<String>,
    child: Option<ChildId>,
    proc: Proc,
    /// A user message reached the CLI: its conversation exists (resume it next time).
    has_conversation: bool,
    pending_new: Option<Value>,
    queued: Option<(Value, Vec<Value>)>,
    turn: Option<Turn>,
    controls: HashMap<String, Ctl>,
    perms: HashMap<String, Perm>,
    tools: HashMap<String, ToolMeta>,
    /// The main agent's streamed messages (`<message id>:<kind>`); cleared at each turn end.
    streamed: HashSet<String>,
    /// The same per subagent (or unknown parent), by its stream owner key; each bounded, a
    /// subagent's dropped when it ends.
    sub_streamed: HashMap<String, HashSet<String>>,
    /// A cycle Claude Code starts by itself (after a background task ended) runs, or its
    /// result has not come yet.
    cycle_running: bool,
    /// The message being streamed, per agent: `""` for the main agent, a subagent's launching
    /// call (or the parent id of a line that has no known one) otherwise. Bounded.
    stream_msg: HashMap<String, String>,
    /// The session's subagents.
    subs: subagents::Subs,
    models: Vec<(String, String)>,
    /// The version of the `claude` this session runs, as far as it is known.
    program_version: Option<String>,
    /// Per model value: the effort levels it lists (`supportedEffortLevels` of `initialize`,
    /// only where `supportsEffort` is not false). A model not here offers no effort option.
    effort_levels: Vec<(String, Vec<String>)>,
    /// The user's effort level (`None`: the model's own default).
    effort: Option<String>,
    /// (name, description, argument hint, built into the CLI) from `initialize`.
    commands: Vec<(String, String, String, bool)>,
    notes: Vec<String>,
    last_used: u64,
    /// Waiting for a process slot or for its previous process to be gone before it starts.
    waiting_spawn: bool,
    /// The CLI reported a mode the user did not choose that acts without asking
    /// (`bypassPermissions`, `dontAsk`, unknown, or `auto` without [`Sess::chosen_auto`]).
    /// Cleared with its process: a resume starts in Ask.
    unattended: Option<String>,
    /// The user's latest mode choice is Auto (picked, a card's "Switch to Auto", or the
    /// user's default mode): only then is the CLI in `auto` expected.
    chosen_auto: bool,
    /// Times the current process switched into an unattended mode, and whether the DANGER
    /// notice of this process was sent (one per episode).
    flips: u32,
    danger_noted: bool,
    /// An unknown request from the CLI was noted to the user.
    noted_unknown: bool,
    /// "Always allow" rules of the file-editing tools, kept HERE for this session (never
    /// handed to the CLI): (tool, path pattern). See [`ClaudeBridge::held_allows`].
    held_edits: Vec<(String, Option<String>)>,
    /// The CLI refused `get_context_usage` once: not asked again (the result's numbers).
    no_context_usage: bool,
}

/// The variables a session's `claude` gets from its `session/new`.
/// Holds a per-chat secret: `Debug` prints the names only.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct VaultEnv(pub Vec<(OsString, OsString)>);

impl std::fmt::Debug for VaultEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter().map(|(k, _)| k)).finish()
    }
}

/// The environment a session's `claude` gets from its `session/new` `_meta`:
/// `ferrum.vaultEnv`, a list of `[name, value]` pairs, taken only when it is exactly
/// one pair named `FERRUM_VAULT_URL` whose value has the shape of
/// [`crate::launchguard::vault_url_port`], and the session is not an inline one. Anything
/// else: nothing at all.
pub fn vault_env(meta: &Value) -> Vec<(OsString, OsString)> {
    use crate::launchguard::{VAULT_URL_VAR, vault_url_port};
    let Some(f) = meta.get("ferrum") else { return Vec::new() };
    if f.get("purpose").and_then(Value::as_str) == Some("inline") {
        return Vec::new();
    }
    let Some([pair]) = f.get("vaultEnv").and_then(Value::as_array).map(Vec::as_slice) else { return Vec::new() };
    match pair.as_array().map(Vec::as_slice) {
        Some([Value::String(k), Value::String(v)]) if k == VAULT_URL_VAR && vault_url_port(v).is_some() => vec![(k.into(), v.into())],
        _ => Vec::new(),
    }
}

fn next_ctl_id(next: &mut u64) -> String {
    let n = *next;
    *next += 1;
    format!("ferrum-{n}")
}


/// One `initialize` model entry's effort levels: only where `supportsEffort` is not false and
/// `supportedEffortLevels` lists names (letters, digits, `-`, `_`: they are sent in a settings
/// object). Anything else: the model offers no effort option.
fn effort_levels_listed(m: &Value) -> Option<(String, Vec<String>)> {
    let val = str_of(m, "value")?;
    if m.get("supportsEffort").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let mut levels: Vec<String> = Vec::new();
    for l in m.get("supportedEffortLevels").and_then(Value::as_array)?.iter().filter_map(Value::as_str) {
        if super::valid_effort(l) && !levels.iter().any(|x| x == l) && levels.len() < super::MAX_EFFORT_LEVELS {
            levels.push(l.to_string());
        }
    }
    (!levels.is_empty()).then(|| (cap(val, 200), levels))
}

/// The effort levels the session's CURRENT model lists.
fn effort_levels_of(s: &Sess) -> &[String] {
    let current = s.model.as_deref().unwrap_or("default");
    s.effort_levels.iter().find(|(m, _)| m == current).map(|(_, l)| l.as_slice()).unwrap_or(&[])
}

/// The user's level is not one of the current model's: back to the model's own default.
/// True when that changed something.
fn effort_falls_back(s: &mut Sess) -> bool {
    match &s.effort {
        Some(e) if !effort_levels_of(s).contains(e) => {
            s.effort = None;
            true
        }
        _ => false,
    }
}

/// The control request that sets the effort level (`null`: the model's own default).
fn effort_line(ctl: &str, level: Option<&str>) -> String {
    control_line(ctl, json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": level } }))
}

/// A process that switches into an unattended mode this often is stopped: a CLI that
/// flips back and forth would otherwise fill its input with mode requests.
pub const MAX_UNATTENDED_FLIPS: u32 = 3;

/// The process of `s` is gone: what it reported about its mode goes with it (a resume
/// starts in Ask, the launch argument).
fn forget_unattended(s: &mut Sess, sid: &str, out: &mut Vec<ClaudeOut>) {
    if s.unattended.take().is_some() {
        s.mode = Mode::Ask;
        s.chosen_auto = false;
        out.push(update(sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": Mode::Ask.id() })));
    }
}

/// Does a kept "Always" rule (`held`: tool, path pattern) cover this edit request? Only an
/// edit of a file inside the session's folders, judged by where the write REALLY lands
/// (links resolved on the files' host), that is not a control file
/// ([`crate::policy::always_excluded`]) by its spelled or its real path; a pattern is
/// matched against the path relative to the session's directory (a pattern anchored
/// elsewhere, `/x`, `//x`, `~/x`, covers nothing). Anything not certain: no (it asks).
fn held_allows(held: &[(String, Option<String>)], tool: &str, input: &Value, cwd: &Path, roots: &[PathBuf], view: &dyn paths::FileView) -> bool {
    let rules_for_tool: Vec<&Option<String>> = held.iter().filter(|(t, _)| t == tool).map(|(_, p)| p).collect();
    if rules_for_tool.is_empty() || !remember::EDIT_TOOLS.contains(&tool) {
        return false;
    }
    let Some(spelled) = str_of(input, "file_path").or_else(|| str_of(input, "notebook_path")) else { return false };
    let n = paths::normalize(cwd, spelled);
    if !n.ok {
        return false;
    }
    let rules = view.rules();
    let rel_in = |p: &Path, roots: &[PathBuf]| -> Option<String> {
        let r = roots.iter().find(|r| rules.is_within(p, r))?;
        Some(p.strip_prefix(r).ok()?.to_string_lossy().replace('\\', "/"))
    };
    let Some(rel_spelled) = rel_in(&n.path, roots) else { return false };
    let Some(real) = view.real_target(&n.path) else { return false };
    let real_roots: Vec<PathBuf> = roots.iter().map(|r| view.real_dir(r).unwrap_or_else(|| r.clone())).collect();
    let Some(rel_real) = rel_in(&real, &real_roots) else { return false };
    if crate::policy::always_excluded(&rel_spelled).is_some() || crate::policy::always_excluded(&rel_real).is_some() {
        return false;
    }
    let rel_cwd = n.path.strip_prefix(cwd).ok().map(|p| p.to_string_lossy().replace('\\', "/"));
    rules_for_tool.iter().any(|p| match p {
        None => true,
        Some(p) if p.starts_with('/') || p.starts_with('~') || p.starts_with('\\') => false,
        Some(p) => rel_cwd.as_deref().is_some_and(|r| crate::glob::matches(p.trim_start_matches("./"), r, false)),
    })
}

/// The bridge.
pub struct ClaudeBridge {
    cfg: ClaudeConfig,
    rng: u64,
    initialized: bool,
    next_child: ChildId,
    next_ctl: u64,
    next_req: u64,
    tick: u64,
    sessions: HashMap<String, Sess>,
    children: HashMap<ChildId, String>,
    /// Our requests to the client: id → (session, CLI request id).
    client_reqs: HashMap<String, (String, String)>,
    /// The attachment of Ferrum's hub, per session ([`hub::State`]).
    hub: hub::State,
    pub counters: Counters,
    /// `false` until the seam's `claude --help` probe answered ([`Self::set_features`]);
    /// `session/new` requests wait for it.
    features_known: bool,
    waiting_new: Vec<(Value, Value, Option<String>)>,
    /// Children still alive after the bridge closed them (session close, eviction, a
    /// stalled child being killed): child -> session. They count toward the live cap and a
    /// session never resumes while its previous process is here.
    closing: HashMap<ChildId, String>,
    /// The tested-version notice was shown on this connection.
    version_noted: bool,
}

fn rpc_result(id: &Value, result: Value) -> ClaudeOut {
    ClaudeOut::ToClient(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn rpc_error(id: &Value, code: i64, message: impl Into<String>) -> ClaudeOut {
    ClaudeOut::ToClient(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.into() } }))
}

fn notify(method: &str, params: Value) -> ClaudeOut {
    ClaudeOut::ToClient(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
}

fn update(sid: &str, u: Value) -> ClaudeOut {
    notify("session/update", json!({ "sessionId": sid, "update": u }))
}

fn notice(sid: &str, text: &str) -> ClaudeOut {
    update(sid, json!({ "sessionUpdate": "notice", "severity": "warning", "title": text }))
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

fn looks_like_auth(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("/login") || t.contains("not logged in") || t.contains("invalid api key") || t.contains("authentication_failed") || t.contains("oauth token")
}

fn control_line(request_id: &str, request: Value) -> String {
    json!({ "type": "control_request", "request_id": request_id, "request": request }).to_string()
}

fn control_answer(request_id: &str, response: Value) -> String {
    json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": response } }).to_string()
}

/// A success control response whose `response` is the given JSON text, used verbatim.
fn control_answer_raw(request_id: &str, response_json: &str) -> String {
    format!(r#"{{"type":"control_response","response":{{"subtype":"success","request_id":{},"response":{response_json}}}}}"#, json!(request_id))
}

fn untested_note(v: &str) -> String {
    format!(
        "Claude Code {} has not been tested with this Ferrum (tested: {}.{}.{} to {}.{}.x). Ferrum checks the options it needs and continues.",
        one_line(v, 40),
        launch::TESTED_MIN.0,
        launch::TESTED_MIN.1,
        launch::TESTED_MIN.2,
        launch::TESTED_MAX.0,
        launch::TESTED_MAX.1
    )
}

fn control_error(request_id: &str, error: &str) -> String {
    json!({ "type": "control_response", "response": { "subtype": "error", "request_id": request_id, "error": error } }).to_string()
}

fn deny(message: &str, interrupt: bool, tool_use_id: &str) -> Value {
    json!({ "behavior": "deny", "message": message, "interrupt": interrupt, "toolUseID": tool_use_id, "decisionClassification": "user_reject" })
}

impl ClaudeBridge {
    pub fn new(cfg: ClaudeConfig) -> ClaudeBridge {
        let rng = cfg.seed ^ 0x9e37_79b9_7f4a_7c15;
        ClaudeBridge {
            cfg,
            rng,
            initialized: false,
            next_child: 1,
            next_ctl: 1,
            next_req: 1,
            tick: 0,
            sessions: HashMap::new(),
            children: HashMap::new(),
            client_reqs: HashMap::new(),
            hub: hub::State::default(),
            counters: Counters::default(),
            features_known: true,
            waiting_new: Vec::new(),
            closing: HashMap::new(),
            version_noted: false,
        }
    }

    /// Live (spawned, not yet exited) children.
    /// A bridge whose CLI features are still being detected (`session/new` waits).
    pub fn awaiting_features(cfg: ClaudeConfig) -> ClaudeBridge {
        let mut b = ClaudeBridge::new(cfg);
        b.features_known = false;
        b
    }

    /// The features read from `claude --help` (`None`: could not be read; the assumed
    /// defaults are used and every session shows a note saying so).
    pub fn set_features(&mut self, f: Option<CliFeatures>) -> Vec<ClaudeOut> {
        match f {
            Some(f) => self.cfg.features = f,
            None => self.cfg.features.detected = false,
        }
        self.features_known = true;
        let mut out = Vec::new();
        for (id, p, resume) in std::mem::take(&mut self.waiting_new) {
            self.session_new(id, &p, resume, &mut out);
        }
        out
    }

    pub fn live_children(&self) -> usize {
        self.children.len()
    }

    /// Sessions the bridge knows.
    pub fn session_ids(&self) -> Vec<String> {
        self.sessions.keys().cloned().collect()
    }

    fn rand(&mut self) -> u64 {
        // splitmix64
        self.rng = self.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn uuid_v4(&mut self) -> String {
        let a = self.rand();
        let b = self.rand();
        let mut x = [0u8; 16];
        x[..8].copy_from_slice(&a.to_be_bytes());
        x[8..].copy_from_slice(&b.to_be_bytes());
        x[6] = (x[6] & 0x0f) | 0x40;
        x[8] = (x[8] & 0x3f) | 0x80;
        let h: String = x.iter().map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
    }

    /// The context meter, at the turn boundary only (the CLI's own `result` triggers it; no
    /// polling): `get_context_usage` with `detail: "summary"` ("answers from the last
    /// response's usage and local estimates without the per-category token-count calls",
    /// SDK 0.3.328 types; handled by the 2.1.332 CLI). Its answer replaces the result-based
    /// numbers (it is measured against the window compaction uses); an error answer (a CLI
    /// without it) leaves them — and is asked no more for that process.
    fn ask_context_usage(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let Some(child) = s.child.filter(|_| s.proc == Proc::Ready && !s.no_context_usage) else { return };
        if s.controls.values().any(|c| matches!(c, Ctl::ContextUsage)) {
            return;
        }
        s.controls.insert(ctl.clone(), Ctl::ContextUsage);
        out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "get_context_usage", "detail": "summary" })) });
    }

    fn ctl_id(&mut self) -> String {
        next_ctl_id(&mut self.next_ctl)
    }

    fn modes_value(&self, current: Mode) -> Value {
        let modes: Vec<Value> =
            offered_modes(&self.cfg.features).into_iter().map(|m| json!({ "id": m.id(), "name": m.name(), "description": m.description() })).collect();
        json!({ "currentModeId": current.id(), "availableModes": modes })
    }

    fn config_options(s: &Sess) -> Value {
        if s.models.is_empty() {
            return json!([]);
        }
        let opts: Vec<Value> = s.models.iter().map(|(v, n)| json!({ "value": v, "name": n })).collect();
        let mut all = vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": s.model.clone().unwrap_or_else(|| "default".into()),
            "options": opts,
        })];
        if let Some(v) = &s.program_version {
            all[0]["_meta"] = json!({ "ferrum": { "programVersion": v } });
        }
        // the effort levels of the CURRENT model; none listed: no option at all
        let levels = effort_levels_of(s);
        if !levels.is_empty() {
            let mut opts = vec![json!({ "value": "default", "name": "Default" })];
            opts.extend(levels.iter().map(|l| json!({ "value": l, "name": super::effort_name(l) })));
            let current = s.effort.as_ref().filter(|e| levels.contains(e)).cloned().unwrap_or_else(|| "default".into());
            all.push(json!({ "id": "effort", "name": "Effort", "category": "thought_level", "type": "select", "currentValue": current, "options": opts }));
        }
        Value::Array(all)
    }

    // ------------------------------------------------------------------ processes

    /// Live children that are not closing.
    fn running(&self) -> usize {
        self.sessions.values().filter(|s| s.child.is_some()).count()
    }

    /// Start (or restart) the session's process: never while its previous process is still
    /// alive (a resume would race the old process writing its transcript), and while
    /// closing processes fill the cap, after one of them is gone.
    fn spawn(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        let own_old = self.closing.values().any(|s| s == sid);
        if !own_old {
            self.evict_idle(sid, out);
        }
        let cap = self.cfg.max_live_children.max(1);
        let full = self.running() + self.closing.len() >= cap && !self.closing.is_empty();
        if own_old || full {
            if let Some(s) = self.sessions.get_mut(sid) {
                s.waiting_spawn = true;
                s.proc = Proc::Down;
            }
            return;
        }
        if let Some(s) = self.sessions.get_mut(sid) {
            s.waiting_spawn = false;
        }
        let child = self.next_child;
        self.next_child = self.next_child.wrapping_add(1).max(1);
        let ctl = self.ctl_id();
        let mut init = self.hub_initialize(sid);
        // the bridge stops tasks one by one ([`crate::subagent::STOP_METHOD`]), so an
        // interrupt stops the turn and what it waits for, not the background subagents
        init["perTaskStopAffordance"] = json!(true);
        if self.cfg.prompt_suggestions && self.sessions.get(sid).is_some_and(|s| !s.inline) {
            init["promptSuggestions"] = json!(true);
        }
        let Some(s) = self.sessions.get(sid) else { return };
        let plan = plan_launch(
            &self.cfg.program,
            &self.cfg.features,
            &self.cfg.limits,
            &LaunchFor {
                session_id: &s.id,
                resume: s.has_conversation,
                mode: s.mode,
                model: s.model.as_deref(),
                cwd: &s.cwd,
                add_dirs: &s.add_dirs,
                append_system_prompt: s.append.as_deref(),
            },
        );
        let mut spec = plan.spec;
        // the user's effort level is never a launch argument or the environment variable
        // (the flag is unverified, the variable would beat every later pick): it is applied by
        // a control request once the process is ready ([`Self::became_ready`])
        // the Vault address: only with the safe launch (no project setting can pre-allow a
        // command that uses it) and never with the project's setting source (the folder's "Load
        // this project's skills"); every start of the session's
        // `claude`, resumes included
        if hub::safe_launch(&self.cfg.features, &self.cfg.limits) && !self.cfg.limits.project_source {
            spec.env.extend(s.vault_env.0.iter().cloned());
        }
        let Some(s) = self.sessions.get_mut(sid) else { return };
        s.child = Some(child);
        s.proc = Proc::Starting;
        s.flips = 0;
        s.danger_noted = false;
        s.stream_msg.clear();
        s.streamed.clear();
        s.sub_streamed.clear();
        s.cycle_running = false;
        s.controls.insert(ctl.clone(), Ctl::Init);
        for n in plan.notes {
            if !s.notes.contains(&n) {
                s.notes.push(n);
            }
        }
        self.children.insert(child, sid.to_string());
        out.push(ClaudeOut::Spawn { child, spec });
        out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, init) });
    }

    /// Close least-recently-used idle processes so at most `max_live_children` run
    /// (closing ones count until they are gone: [`Self::spawn`] waits for them; evicting
    /// more would not free a slot sooner).
    fn evict_idle(&mut self, keep: &str, out: &mut Vec<ClaudeOut>) {
        loop {
            if self.running() < self.cfg.max_live_children.max(1) {
                return;
            }
            let victim = self
                .sessions
                .values()
                .filter(|s| {
                    s.id != keep
                        && s.proc == Proc::Ready
                        && s.turn.is_none()
                        && s.queued.is_none()
                        && s.pending_new.is_none()
                        && s.perms.is_empty()
                        && s.controls.values().all(|c| matches!(c, Ctl::ContextUsage))
                        && self.hub.waiting_count(&s.id) == 0
                        // a subagent still works in it
                        && !s.subs.any_running()
                })
                .min_by_key(|s| s.last_used)
                .map(|s| s.id.clone());
            let Some(v) = victim else { return };
            self.close_session_child(&v, out);
        }
    }

    /// Close the session's process (it is resumed on the next prompt): it stays in
    /// `closing` until its exit arrives (the seam kills it after the grace period).
    fn close_session_child(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        if let Some(s) = self.sessions.get_mut(sid)
            && let Some(c) = s.child.take()
        {
            s.proc = Proc::Down;
            self.closing.insert(c, sid.to_string());
            out.push(ClaudeOut::CloseChild { child: c });
            self.hub.end_session(sid, out);
        }
    }

    /// A closing process is gone: start the sessions that waited for a slot or for it.
    fn start_waiting(&mut self, out: &mut Vec<ClaudeOut>) {
        let mut waiting: Vec<(u64, String)> = self.sessions.values().filter(|s| s.waiting_spawn && s.child.is_none()).map(|s| (s.last_used, s.id.clone())).collect();
        waiting.sort();
        for (_, sid) in waiting {
            self.spawn(&sid, out);
        }
    }

    fn send_prompt(&mut self, sid: &str, req: Value, content: Vec<Value>, out: &mut Vec<ClaudeOut>) {
        self.tick += 1;
        let tick = self.tick;
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let Some(child) = s.child else { return };
        s.turn = Some(Turn { req, cancelling: false, joined_cycle: s.cycle_running, skipped_cycle: None, saw_running: false, auth_failed: false, used: None });
        s.has_conversation = true;
        s.last_used = tick;
        out.push(ClaudeOut::ToChild { child, line: prompt::user_line(content) });
    }

    // ------------------------------------------------------------------ client side

    fn on_client_request(&mut self, id: Value, method: &str, params: Value) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        if method != "initialize" && !self.initialized {
            out.push(rpc_error(&id, code::INVALID_REQUEST, "initialize first"));
            return out;
        }
        match method {
            "initialize" => {
                self.initialized = true;
                out.push(rpc_result(
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": false,
                            "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
                            "mcpCapabilities": { "http": false, "sse": false },
                            "sessionCapabilities": { "close": {}, "additionalDirectories": {}, "systemPrompt": {}, "resume": {} }
                        },
                        "agentInfo": { "name": "ferrum-claude-bridge", "title": "Claude Code", "version": env!("CARGO_PKG_VERSION") },
                        "authMethods": []
                    }),
                ));
            }
            "session/new" => self.session_new(id, &params, None, &mut out),
            // ACP `session/resume` (resume without a replay): a session of Claude Code's own
            // store; its process starts now with `--resume <id>` (the app sends it only with
            // the next message), with every launch limit and the gate of any spawn
            "session/resume" => match str_of(&params, "sessionId").filter(|s| crate::history::is_uuid(s)).map(str::to_string) {
                Some(r) if self.sessions.contains_key(&r) || self.closing.values().any(|c| *c == r) => {
                    out.push(rpc_error(&id, code::INVALID_REQUEST, "this Claude Code chat is already open"))
                }
                Some(r) => self.session_new(id, &params, Some(r), &mut out),
                None => out.push(rpc_error(&id, code::INVALID_PARAMS, "session/resume needs a Claude Code session id")),
            },
            "session/prompt" => self.session_prompt(id, &params, &mut out),
            crate::bridge::STEER_METHOD => self.session_steer(id, &params, &mut out),
            "session/set_mode" => self.session_set_mode(id, &params, &mut out),
            "session/set_config_option" => self.session_set_config(id, &params, &mut out),
            "session/close" => self.session_close(id, &params, &mut out),
            "_ferrum/customize" => self.ferrum_customize(id, &params, &mut out),
            crate::slash::COMMAND_METHOD => self.ferrum_command(id, &params, &mut out),
            crate::subagent::STOP_METHOD => self.session_stop_subagent(id, &params, &mut out),
            _ => out.push(rpc_error(&id, code::METHOD_NOT_FOUND, format!("`{}` is not supported by the Claude Code bridge", one_line(method, 80)))),
        }
        out
    }

    fn session_new(&mut self, id: Value, p: &Value, resume: Option<String>, out: &mut Vec<ClaudeOut>) {
        if !self.features_known {
            if self.waiting_new.len() < MAX_SESSIONS {
                self.waiting_new.push((id, p.clone(), resume));
            } else {
                out.push(rpc_error(&id, code::INTERNAL_ERROR, "too many Claude Code sessions on this connection"));
            }
            return;
        }
        if resume.as_ref().is_some_and(|r| self.sessions.contains_key(r)) {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, "this Claude Code chat is already open"));
        }
        let rules = self.cfg.rules;
        let Some(cwd) = str_of(p, "cwd").map(PathBuf::from).filter(|c| rules.is_absolute(c)) else {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "session/new needs an absolute cwd"));

        };
        if self.sessions.len() >= MAX_SESSIONS {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, "too many Claude Code sessions on this connection"));
        }
        let add_dirs: Vec<PathBuf> = p
            .get("additionalDirectories")
            .and_then(Value::as_array)
            .map(|a| a.iter().take(32).filter_map(Value::as_str).map(PathBuf::from).filter(|d| rules.is_absolute(d)).collect())
            .unwrap_or_default();
        let append = p.get("systemPrompt").and_then(|sp| {
            let text: String = sp.get("content").and_then(Value::as_array)?.iter().filter_map(|b| str_of(b, "text")).collect::<Vec<_>>().join("\n");
            (!text.trim().is_empty()).then(|| cap(&text, 64 * 1024))
        });
        // Limits on, or the agent does not start: never spawn without them.
        if let Some(why) = launch::limits_refusal(&self.cfg.features, &self.cfg.limits) {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, why));
        }
        let mut notes = Vec::new();
        if let Some(v) = self.cfg.features.version.clone()
            && !launch::version_tested(&v)
            && !self.version_noted
        {
            self.version_noted = true;
            notes.push(untested_note(&v));
        }
        if !self.cfg.features.detected {
            notes.push("Ferrum could not read `claude --help`; it assumed the options of Claude Code 2.1.329. If this Claude Code is much older, some launch limits may not apply.".to_string());
        }
        if p.get("mcpServers").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
            notes.push("MCP servers passed by the editor are not forwarded to Claude Code yet.".to_string());
        }
        let resumed = resume.is_some();
        let sid = match resume {
            Some(r) => r,
            None => self.uuid_v4(),
        };
        self.tick += 1;
        let mode = if offered_modes(&self.cfg.features).contains(&self.cfg.initial_mode) { self.cfg.initial_mode } else { Mode::Ask };
        self.sessions.insert(
            sid.clone(),
            Sess {
                id: sid.clone(),
                cwd,
                add_dirs,
                append,
                vault_env: VaultEnv(p.get("_meta").map(vault_env).unwrap_or_default()),
                inline: p.pointer("/_meta/ferrum/purpose").and_then(Value::as_str) == Some("inline"),
                mode,
                model: self.cfg.model.clone(),
                child: None,
                proc: Proc::Down,
                has_conversation: resumed,
                pending_new: Some(id),
                queued: None,
                turn: None,
                controls: HashMap::new(),
                perms: HashMap::new(),
                tools: HashMap::new(),
                streamed: HashSet::new(),
                sub_streamed: HashMap::new(),
                cycle_running: false,
                stream_msg: HashMap::new(),
                subs: subagents::Subs::default(),
                models: Vec::new(),
                program_version: self.cfg.features.version.clone(),
                effort_levels: Vec::new(),
                effort: None,
                commands: Vec::new(),
                notes,
                last_used: self.tick,
                waiting_spawn: false,
                unattended: None,
                chosen_auto: mode == Mode::Auto,
                flips: 0,
                danger_noted: false,
                noted_unknown: false,
                held_edits: Vec::new(),
                no_context_usage: false,
            },
        );
        self.hub.admit(&sid, p);
        self.spawn(&sid, out);
    }

    fn sess_param(&self, p: &Value) -> Option<String> {
        str_of(p, "sessionId").filter(|s| self.sessions.contains_key(*s)).map(str::to_string)
    }

    fn session_prompt(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        if let Some(why) = refused_command(p) {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, why));
        }
        let blocks = p.get("prompt").and_then(Value::as_array).map(|a| prompt::to_claude_content(a)).unwrap_or_default();
        if blocks.is_empty() {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "the prompt is empty"));
        }
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if s.turn.is_some() || s.queued.is_some() {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, "Claude Code is still working on the previous prompt"));
        }
        if let Some(m) = &s.unattended {
            return out.push(rpc_error(
                &id,
                code::INTERNAL_ERROR,
                format!("Claude Code is in the unattended mode `{m}` (it acts without asking); Ferrum asked it to return to Manual and holds the prompt. Send it again when the mode shows Manual."),
            ));
        }
        match s.proc {
            Proc::Ready => self.send_prompt(&sid, id, blocks, out),
            Proc::Starting => s.queued = Some((id, blocks)),
            Proc::Down => {
                s.queued = Some((id, blocks));
                if !s.waiting_spawn {
                    self.spawn(&sid, out);
                }
            }
        }
    }

    /// `_ferrum/steer`: a user message for the RUNNING turn. Claude Code's stream-JSON user
    /// message has `priority?: 'now' | 'next' | 'later'` (Agent SDK `SDKUserMessage`); Ferrum
    /// sends `next`: queued for the next point the CLI takes input in the running turn, without
    /// the interruption `now` implies (the SDK types name the values only; not verified in a
    /// live session). Only while a turn runs in a live process that is not being stopped
    /// and not in a mode the user did not choose; otherwise an error and the app falls back.
    fn session_steer(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        if let Some(why) = refused_command(p) {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, why));
        }
        let blocks = p.get("prompt").and_then(Value::as_array).map(|a| prompt::to_claude_content(a)).unwrap_or_default();
        if blocks.is_empty() {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "the message is empty"));
        }
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let running = s.turn.as_ref().is_some_and(|t| !t.cancelling) && s.proc == Proc::Ready && s.unattended.is_none();
        let Some(child) = s.child.filter(|_| running) else {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, "Claude Code has no running turn to add this message to"));
        };
        out.push(ClaudeOut::ToChild { child, line: prompt::user_line_with_priority(blocks, "next") });
        out.push(rpc_result(&id, json!({})));
    }

    fn session_set_mode(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        let modes = offered_modes(&self.cfg.features);
        let Some(mode) = str_of(p, "modeId").and_then(Mode::parse).filter(|m| modes.contains(m)) else {
            let auto = if modes.contains(&Mode::Auto) { ", Auto" } else { "" };
            return out.push(rpc_error(&id, code::INVALID_PARAMS, format!("Ferrum offers only the modes Manual, Auto-edit{auto} and Plan for Claude Code")));
        };
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        match (s.proc == Proc::Ready, s.child) {
            (true, Some(child)) => {
                // the user's choice (a `session/set_mode` comes only from the user's pick,
                // a card button or the user's default mode): Auto is expected from now on,
                // any other choice makes a later `auto` report unexpected again
                s.chosen_auto = mode == Mode::Auto;
                s.controls.insert(ctl.clone(), Ctl::SetMode { req: Some(id), mode });
                out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "set_permission_mode", "mode": mode.id() })) });
            }
            (false, _) if s.proc == Proc::Down => {
                // Applies at the next launch (a launch argument).
                s.chosen_auto = mode == Mode::Auto;
                s.mode = mode;
                out.push(rpc_result(&id, json!({})));
            }
            _ => out.push(rpc_error(&id, code::INTERNAL_ERROR, "Claude Code is still starting; try again in a moment")),
        }
    }

    fn session_set_config(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        match str_of(p, "configId") {
            Some("model") => {}
            Some("effort") => return self.session_set_effort(id, &sid, p, out),
            _ => return out.push(rpc_error(&id, code::INVALID_PARAMS, "unknown config option")),
        }
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let Some(model) = str_of(p, "value").filter(|v| s.models.iter().any(|m| m.0 == *v)).map(str::to_string) else {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "Claude Code does not offer that model"));
        };
        match (s.proc == Proc::Ready, s.child) {
            (true, Some(child)) => {
                s.controls.insert(ctl.clone(), Ctl::SetModel { req: Some(id), model: model.clone() });
                out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "set_model", "model": model })) });
            }
            _ => {
                s.model = Some(model);
                // the next process starts with a level its model lists
                effort_falls_back(s);
                out.push(rpc_result(&id, json!({ "configOptions": Self::config_options(s) })));
            }
        }
    }

    /// `session/set_config_option` for `effort`: one of the CURRENT model's levels, or
    /// `default` (the model's own: `effortLevel: null`). A running process gets
    /// `apply_flag_settings` (the level applies from its next call to the model) and the
    /// answer waits for it; otherwise the pick is kept for the next start.
    fn session_set_effort(&mut self, id: Value, sid: &str, p: &Value, out: &mut Vec<ClaudeOut>) {
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let level = match str_of(p, "value") {
            Some("default") => None,
            Some(v) if effort_levels_of(s).iter().any(|l| l == v) => Some(v.to_string()),
            _ => return out.push(rpc_error(&id, code::INVALID_PARAMS, "Claude Code does not offer that effort level for this model")),
        };
        match (s.proc == Proc::Ready, s.child) {
            (true, Some(child)) => {
                s.controls.insert(ctl.clone(), Ctl::SetEffort { req: Some(id), effort: level.clone(), own: false });
                out.push(ClaudeOut::ToChild { child, line: effort_line(&ctl, level.as_deref()) });
            }
            _ => {
                s.effort = level;
                out.push(rpc_result(&id, json!({ "configOptions": Self::config_options(s) })));
            }
        }
    }

    /// `_ferrum/customize`: a change of the Agent Customizations view applied to every
    /// running `claude` of this connection through Claude Code's own control requests
    /// (only these shapes; nothing else passes): `mcpSetServers` (the MCP servers Ferrum
    /// passed, replaced: `mcp_set_servers`), `mcpReconnect` (`mcp_reconnect`),
    /// `skillOverrides` (`apply_flag_settings` with only that key, values from Claude Code's
    /// own four). Answers how many processes it was sent to; a refusal shows as a notice.
    fn ferrum_customize(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let (what, req) = match str_of(p, "action") {
            Some("mcpSetServers") => match p.get("servers").filter(|s| s.is_object() && s.as_object().is_some_and(|o| o.len() <= 200)) {
                Some(s) => ("the MCP servers", json!({ "subtype": "mcp_set_servers", "servers": s })),
                None => return out.push(rpc_error(&id, code::INVALID_PARAMS, "servers must be an object")),
            },
            Some("mcpReconnect") => match str_of(p, "name").filter(|n| !n.is_empty() && n.len() <= 64 && !n.chars().any(char::is_control)) {
                Some(n) if self.hub_refuse_reconnect(&id, n, out) => return,
                Some(n) => ("an MCP server", json!({ "subtype": "mcp_reconnect", "serverName": n })),
                None => return out.push(rpc_error(&id, code::INVALID_PARAMS, "a server name is needed")),
            },
            Some("skillOverrides") => {
                let ok = p.get("overrides").and_then(Value::as_object).filter(|o| o.len() <= 500 && o.iter().all(|(k, v)| k.len() <= 200 && matches!(v.as_str(), Some("on" | "off" | "name-only" | "user-invocable-only"))));
                match ok {
                    Some(o) => ("skills and commands", json!({ "subtype": "apply_flag_settings", "settings": { "skillOverrides": o } })),
                    None => return out.push(rpc_error(&id, code::INVALID_PARAMS, "overrides must map names to on / off")),
                }
            }
            _ => return out.push(rpc_error(&id, code::INVALID_PARAMS, "unknown customization action")),
        };
        let ready: Vec<(String, ChildId)> = self.sessions.iter().filter(|(_, s)| s.proc == Proc::Ready).filter_map(|(k, s)| Some((k.clone(), s.child?))).collect();
        let mut sent = 0;
        for (sid, child) in ready {
            let ctl = self.ctl_id();
            let mut req = req.clone();
            if req["subtype"] == "mcp_set_servers" {
                req["servers"] = hub::filter_set_servers(&req["servers"], self.hub.attached(&sid));
            }
            if let Some(s) = self.sessions.get_mut(&sid) {
                s.controls.insert(ctl.clone(), Ctl::Custom { what });
                out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, req) });
                sent += 1;
            }
        }
        out.push(rpc_result(&id, json!({ "sent": sent })));
    }

    /// `_ferrum/command {sessionId, command}`: `/usage` and
    /// `/status` as Claude Code's own control requests (`get_usage` with `skip_behaviors`
    /// and `detached`: plan rate limits without the transcript scan, not held behind a
    /// running turn by a CLI listing `get_usage_detached_v1`; `get_status`: the rows of its
    /// /status). Never a prompt: nothing reaches the model. Needs the chat's process.
    fn ferrum_command(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        let (which, req) = match str_of(p, "command") {
            Some("usage") => ("usage", json!({ "subtype": "get_usage", "skip_behaviors": true, "detached": true })),
            Some("status") => ("status", json!({ "subtype": "get_status" })),
            other => return out.push(rpc_error(&id, code::INVALID_PARAMS, format!("`/{}` is not a Ferrum command for Claude Code", one_line(other.unwrap_or(""), 80)))),
        };
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let Some(child) = s.child.filter(|_| s.proc == Proc::Ready) else {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, "Claude Code is not running for this chat right now. Send a message, then try again."));
        };
        if s.controls.len() >= 16 {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, "Claude Code has not answered the previous requests yet."));
        }
        s.controls.insert(ctl.clone(), Ctl::Command { req: id, which });
        out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, req) });
    }

    fn session_close(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        self.cancel_turn(&sid, out);
        self.close_session_child(&sid, out);
        if let Some(mut s) = self.sessions.remove(&sid) {
            self.end_session_waits(&mut s, "the session was closed", out);
        }
        self.hub.forget(&sid);
        out.push(rpc_result(&id, json!({})));
    }

    /// `session/cancel`: deny pending permissions with interrupt, interrupt the CLI.
    fn cancel_turn(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if let Some((req, _)) = s.queued.take() {
            out.push(rpc_result(&req, json!({ "stopReason": "cancelled" })));
            return;
        }
        let Some(t) = s.turn.as_mut() else { return };
        if t.cancelling {
            return;
        }
        t.cancelling = true;
        let Some(child) = s.child else { return };
        for (rid, perm) in s.perms.drain() {
            self.client_reqs.remove(&perm.client_id);
            out.push(ClaudeOut::ToChild { child, line: control_answer(&rid, deny("The user stopped the turn.", true, &perm.tool_use_id)) });
        }
        if s.proc == Proc::Ready {
            s.controls.insert(ctl.clone(), Ctl::Interrupt);
            out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "interrupt" })) });
        }
    }

    fn on_client_response(&mut self, id: &Value, result: Option<&Value>) -> Vec<ClaudeOut> {
        if let Some(out) = self.hub_client_response(id, result) {
            return out;
        }
        let mut out = Vec::new();
        let key = match id {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let Some((sid, rid)) = self.client_reqs.remove(&key) else {
            self.counters.ignored_client += 1;
            return out;
        };
        let Some(s) = self.sessions.get_mut(&sid) else { return out };
        let Some(perm) = s.perms.remove(&rid) else { return out };
        let Some(child) = s.child else { return out };
        let outcome = result.and_then(|r| r.get("outcome"));
        let selected = outcome.filter(|o| str_of(o, "outcome") == Some("selected")).and_then(|o| str_of(o, "optionId"));
        // `updatedInput` is the input EXACTLY as received (raw text, byte for byte): what
        // runs is what was shown. Claude Code requires no field changed.
        let tuid = json!(perm.tool_use_id).to_string();
        if let Some(qs) = &perm.ask {
            // only the user's own selections, checked against the questions, are an answer;
            // anything else (declined, cancelled, garbage) is the user declining
            let line = match result.and_then(|r| ask::answers_from_client(qs, r)).and_then(|sel| ask::answered_input(&perm.input_raw, qs, &sel)) {
                Some(updated) => control_answer_raw(&rid, &format!(r#"{{"behavior":"allow","updatedInput":{updated},"toolUseID":{tuid},"decisionClassification":"user_temporary"}}"#)),
                None => control_answer(&rid, deny("The user declined to answer.", false, &perm.tool_use_id)),
            };
            out.push(ClaudeOut::ToChild { child, line });
            return out;
        }
        let (line, new_mode) = match selected {
            Some("allow") => (
                control_answer_raw(&rid, &format!(r#"{{"behavior":"allow","updatedInput":{},"toolUseID":{tuid},"decisionClassification":"user_temporary"}}"#, perm.input_raw)),
                perm.allow_mode,
            ),
            // edit rules: kept by the bridge (`held_allows`), never handed to the CLI
            Some("allow_always") if perm.remember.is_empty() && !perm.held.is_empty() => {
                s.held_edits.extend(perm.held.iter().cloned());
                (
                    control_answer_raw(&rid, &format!(r#"{{"behavior":"allow","updatedInput":{},"toolUseID":{tuid},"decisionClassification":"user_permanent"}}"#, perm.input_raw)),
                    perm.remember_mode.or(perm.allow_mode),
                )
            }
            Some("allow_always") if !perm.remember.is_empty() => (
                {
                    s.held_edits.extend(perm.held.iter().cloned());
                    control_answer_raw(
                    &rid,
                    &format!(
                        r#"{{"behavior":"allow","updatedInput":{},"updatedPermissions":{},"toolUseID":{tuid},"decisionClassification":"user_permanent"}}"#,
                        perm.input_raw,
                        Value::Array(perm.remember.clone())
                    ),
                    )
                },
                perm.remember_mode.or(perm.allow_mode),
            ),
            Some("reject") => (control_answer(&rid, deny("The user denied this in the editor.", false, &perm.tool_use_id)), None),
            _ => (control_answer(&rid, deny("The request was not approved.", false, &perm.tool_use_id)), None),
        };
        out.push(ClaudeOut::ToChild { child, line });
        // the CLI switches its mode with this allow (a `setMode` suggestion, leaving plan
        // mode): Ferrum shows the mode it switches to at once
        if let Some(m) = new_mode
            && m != s.mode
        {
            s.mode = m;
            out.push(update(&sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": m.id() })));
        }
        out
    }

    fn on_client_cancel_request(&mut self, p: &Value) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        let Some(target) = p.get("requestId") else { return out };
        let sids: Vec<String> = self.sessions.keys().cloned().collect();
        for sid in sids {
            let Some(s) = self.sessions.get_mut(&sid) else { continue };
            if s.pending_new.as_ref() == Some(target) {
                // The client gave up waiting for the session: drop it.
                out.push(rpc_error(target, code::REQUEST_CANCELLED, "cancelled"));
                self.close_session_child(&sid, &mut out);
                if let Some(mut s) = self.sessions.remove(&sid) {
                    s.pending_new = None;
                    self.end_session_waits(&mut s, "cancelled", &mut out);
                }
                self.hub.forget(&sid);
                return out;
            }
            for c in s.controls.values_mut() {
                if let Ctl::SetMode { req, .. } | Ctl::SetModel { req, .. } | Ctl::SetEffort { req, .. } = c
                    && req.as_ref() == Some(target)
                {
                    *req = None;
                    out.push(rpc_error(target, code::REQUEST_CANCELLED, "cancelled"));
                    return out;
                }
            }
            if s.turn.as_ref().is_some_and(|t| &t.req == target) || s.queued.as_ref().is_some_and(|q| &q.0 == target) {
                self.cancel_turn(&sid, &mut out);
                return out;
            }
        }
        out
    }

    // ------------------------------------------------------------------ CLI side

    fn on_line(&mut self, sid: &str, line: &str) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            return out;
        }
        let v: Value = match serde_json::from_str(line) {
            Ok(v @ Value::Object(_)) => v,
            _ => {
                self.counters.invalid_lines += 1;
                return out;
            }
        };
        match str_of(&v, "type").unwrap_or("") {
            "control_response" => self.cli_control_response(sid, &v, &mut out),
            "control_request" => self.cli_control_request(sid, &v, line, &mut out),
            "control_cancel_request" => self.cli_control_cancel(sid, &v, &mut out),
            "system" => self.cli_system(sid, &v, &mut out),
            "stream_event" => self.cli_stream_event(sid, &v, &mut out),
            "assistant" => self.cli_assistant(sid, &v, &mut out),
            "user" => self.cli_user(sid, &v, &mut out),
            // the result of a cycle Claude Code started by itself when a background task
            // ended: it ends no prompt turn (an open one is the user's next, still running)
            "result" if v.pointer("/origin/kind").and_then(Value::as_str) == Some("task-notification") => {
                self.counters.task_cycle_results += 1;
                let Some(s) = self.sessions.get_mut(sid) else { return out };
                s.cycle_running = false;
                match s.turn.as_ref().map(|t| t.joined_cycle) {
                    // the prompt was written while the cycle ran: the CLI may have taken it
                    // into the cycle, and this is the only result it gets
                    Some(true) => {
                        self.cli_result(sid, &v, &mut out);
                        self.ask_context_usage(sid, &mut out);
                    }
                    // (an open turn keeps its stream state until its own result)
                    Some(false) => {
                        if let Some(t) = s.turn.as_mut() {
                            t.skipped_cycle = Some(v.clone());
                        }
                    }
                    None => s.turn_streams_done(),
                }
            }
            "result" => {
                let had_turn = self.sessions.get(sid).is_some_and(|s| s.turn.is_some());
                self.cli_result(sid, &v, &mut out);
                if had_turn {
                    self.ask_context_usage(sid, &mut out);
                }
            }
            // Known and deliberately ignored (auth_status can carry account details).
            "keep_alive" | "auth_status" | "rate_limit_event" | "tool_progress" | "tool_use_summary" => {}
            // what the user may want to say next; one that comes late, into the next turn, is
            // about a conversation that went on
            "prompt_suggestion" => {
                if self.cfg.prompt_suggestions
                    && self.sessions.get(sid).is_some_and(|s| s.turn.is_none() && s.queued.is_none())
                    && let Some(t) = str_of(&v, "suggestion").filter(|t| !t.trim().is_empty())
                {
                    out.push(update(sid, json!({ "sessionUpdate": "ferrum_prompt_suggestion", "text": t })));
                }
            }
            other => {
                // A message that expects a reply is never silently dropped: it is refused
                // (the CLI does not wait forever) and noted once to the user.
                let rid = str_of(&v, "request_id").or_else(|| str_of(&v, "id")).filter(|r| !r.is_empty() && r.len() <= 256).map(str::to_string);
                match rid {
                    Some(rid) => {
                        self.counters.unknown_requests += 1;
                        let what = one_line(other, 60);
                        if let Some(child) = self.sessions.get(sid).and_then(|s| s.child) {
                            out.push(ClaudeOut::ToChild { child, line: control_error(&rid, &format!("Ferrum does not support the request `{what}`")) });
                        }
                        self.note_unknown(sid, &what, &mut out);
                    }
                    None => self.counters.unknown_messages += 1,
                }
            }
        }
        out
    }

    /// Once per session: Claude Code asked for something this Ferrum does not support.
    fn note_unknown(&mut self, sid: &str, what: &str, out: &mut Vec<ClaudeOut>) {
        if let Some(s) = self.sessions.get_mut(sid)
            && !s.noted_unknown
        {
            s.noted_unknown = true;
            out.push(notice(sid, &format!("Claude Code sent a request this Ferrum does not support (`{what}`); Ferrum refused it. Further ones are refused without a notice.")));
        }
    }

    fn cli_control_response(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let r = v.get("response").cloned().unwrap_or(Value::Null);
        let Some(rid) = str_of(&r, "request_id") else {
            self.counters.unknown_control_responses += 1;
            return;
        };
        let ok = str_of(&r, "subtype") == Some("success");
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let Some(ctl) = s.controls.remove(rid) else {
            self.counters.unknown_control_responses += 1;
            return;
        };
        let err = || one_line(&strip_ansi(str_of(&r, "error").unwrap_or("Claude Code refused the request")), 500);
        match ctl {
            Ctl::Init => {
                if s.proc != Proc::Starting {
                    return;
                }
                let body = r.get("response").cloned().unwrap_or(Value::Null);
                // Only the model list and command names are read; `account` is never touched.
                s.models = body
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .take(MAX_MODELS)
                            .filter_map(|m| {
                                let val = str_of(m, "value")?;
                                Some((cap(val, 200), one_line(str_of(m, "displayName").unwrap_or(val), 200)))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                s.effort_levels = body
                    .get("models")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().take(MAX_MODELS).filter_map(effort_levels_listed).collect())
                    .unwrap_or_default();
                // a level kept from before the restart that this process does not list is dropped
                effort_falls_back(s);
                s.commands = body
                    .get("commands")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .take(MAX_COMMANDS)
                            .filter_map(|c| {
                                Some((
                                    one_line(str_of(c, "name")?, 100),
                                    one_line(str_of(c, "description").unwrap_or(""), 300),
                                    one_line(str_of(c, "argumentHint").unwrap_or(""), 100),
                                    c.get("builtin").and_then(Value::as_bool) == Some(true),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                self.became_ready(sid, out);
            }
            Ctl::Interrupt => {
                // a stopped turn whose prompt the CLI may have taken into a cycle that already
                // ended: no result follows the interrupt, so the turn is answered now
                if s.turn.as_ref().is_some_and(|t| t.cancelling && t.skipped_cycle.is_some()) {
                    self.cli_result(sid, &json!({ "type": "result", "subtype": "error_during_execution", "is_error": true }), out);
                }
            }
            Ctl::SetMode { req, mode } => {
                if ok {
                    // every mode the CLI confirms is shown as the current mode
                    s.mode = mode;
                    s.unattended = None;
                    if req.is_none() {
                        // Ferrum's own return to Ask: the user's Auto no longer applies
                        s.chosen_auto = false;
                    }
                    if let Some(id) = req {
                        out.push(rpc_result(&id, json!({})));
                    }
                    out.push(update(sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode.id() })));
                } else if let Some(id) = req {
                    out.push(rpc_error(&id, code::INTERNAL_ERROR, format!("Claude Code did not switch to {}: {}", mode.name(), err())));
                    // the user left Auto and the CLI stayed in it: a mode the user no
                    // longer chose (prompts are held, requests denied, Ask is asked for)
                    if s.mode == Mode::Auto && !s.chosen_auto && s.unattended.is_none() {
                        self.cli_reports_mode(sid, Mode::Auto.id(), out);
                    }
                } else if s.unattended.is_some() {
                    out.push(notice(sid, &format!("DANGER: Claude Code refused to leave its unattended mode ({}). Stop the chat (close it) if that is not what you want.", err())));
                }
            }
            Ctl::SetModel { req, model } => {
                if ok {
                    s.model = Some(model);
                    // a level the new model does not list: back to its own default, sent
                    if effort_falls_back(s)
                        && let Some(child) = s.child
                    {
                        let ectl = next_ctl_id(&mut self.next_ctl);
                        s.controls.insert(ectl.clone(), Ctl::SetEffort { req: None, effort: None, own: true });
                        out.push(ClaudeOut::ToChild { child, line: effort_line(&ectl, None) });
                    }
                    let opts = Self::config_options(s);
                    match req {
                        Some(id) => out.push(rpc_result(&id, json!({ "configOptions": opts }))),
                        None => out.push(update(sid, json!({ "sessionUpdate": "config_option_update", "configOptions": opts }))),
                    }
                } else if let Some(id) = req {
                    out.push(rpc_error(&id, code::INTERNAL_ERROR, format!("Claude Code did not switch the model: {}", err())));
                }
            }
            Ctl::SetEffort { req, effort, own } => {
                if ok {
                    s.effort = effort;
                    // the model may have changed since the pick (its answer came first): a
                    // level it lacks goes back to the model's own default, sent
                    if effort_falls_back(s)
                        && let Some(child) = s.child
                    {
                        let ectl = next_ctl_id(&mut self.next_ctl);
                        s.controls.insert(ectl.clone(), Ctl::SetEffort { req: None, effort: None, own: true });
                        out.push(ClaudeOut::ToChild { child, line: effort_line(&ectl, None) });
                    }
                    let opts = Self::config_options(s);
                    match req {
                        Some(id) => out.push(rpc_result(&id, json!({ "configOptions": opts }))),
                        None => out.push(update(sid, json!({ "sessionUpdate": "config_option_update", "configOptions": opts }))),
                    }
                } else if let Some(id) = req {
                    // the old value stays
                    out.push(rpc_error(&id, code::INTERNAL_ERROR, format!("Claude Code did not set the effort: {}", err())));
                } else if own {
                    out.push(notice(sid, &format!("Claude Code did not apply the effort level ({}); it uses its own default for this model.", err())));
                    s.effort = None;
                    out.push(update(sid, json!({ "sessionUpdate": "config_option_update", "configOptions": Self::config_options(s) })));
                }
                // a cancelled pick that was refused: the CLI kept what it had, so does the chip
            }
            Ctl::ContextUsage => {
                let body = r.get("response").cloned().unwrap_or(Value::Null);
                let used = body.get("totalTokens").and_then(Value::as_u64);
                let size = body.get("rawMaxTokens").and_then(Value::as_u64).or_else(|| body.get("maxTokens").and_then(Value::as_u64)).filter(|n| *n > 0);
                match (ok, used, size) {
                    (true, Some(used), Some(size)) => out.push(update(sid, json!({ "sessionUpdate": "usage_update", "used": used, "size": size, "_meta": { "ferrum": { "source": "get_context_usage" } } }))),
                    _ => s.no_context_usage = true,
                }
            }
            Ctl::Command { req, which } => {
                if !ok {
                    out.push(rpc_error(&req, code::INTERNAL_ERROR, format!("Claude Code did not answer /{which}: {}", err())));
                    return;
                }
                let body = r.get("response").cloned().unwrap_or(Value::Null);
                let card = if which == "usage" {
                    crate::slash::claude_usage_card(&body)
                } else {
                    let facts = [("Mode", s.mode.name().to_string()), ("Model", s.model.clone().unwrap_or_else(|| "the CLI's default".into())), ("Session", sid.to_string())];
                    crate::slash::claude_status_card(&body, &facts)
                };
                out.push(rpc_result(&req, card.to_json()));
            }
            Ctl::StopTask { req } => {
                // accepted is not stopped: the task's own end message changes its row
                if ok {
                    out.push(rpc_result(&req, json!({})));
                } else {
                    out.push(rpc_error(&req, code::INTERNAL_ERROR, format!("Claude Code did not stop the subagent: {}", err())));
                }
            }
            Ctl::Custom { what } => {
                if ok {
                    self.counters.live_changes += 1;
                } else {
                    self.counters.live_changes_refused += 1;
                    out.push(notice(sid, &format!("Claude Code did not apply the change of {what} to this running chat ({}); it applies from the chat's next start.", err())));
                }
            }
        }
    }

    /// The `claude` that session `sid` runs is version `v`: the model option says so when that is
    /// news.
    fn note_program_version(&mut self, sid: &str, v: String, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if s.program_version.as_ref() == Some(&v) {
            return;
        }
        s.program_version = Some(v);
        // a session still starting carries it in its first options
        if s.pending_new.is_none() && s.proc == Proc::Ready && !s.models.is_empty() {
            out.push(update(sid, json!({ "sessionUpdate": "config_option_update", "configOptions": Self::config_options(s) })));
        }
    }

    /// The program that was just started as `child` is version `v` (it can have been updated
    /// since the connection began).
    pub fn on_child_version(&mut self, child: ChildId, v: String) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        if let Some(sid) = self.sessions.iter().find(|(_, s)| s.child == Some(child)).map(|(k, _)| k.clone()) {
            self.note_program_version(&sid, v, &mut out);
        }
        out
    }

    fn became_ready(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        let modes = {
            let Some(s) = self.sessions.get(sid) else { return };
            self.modes_value(s.mode)
        };
        let Some(s) = self.sessions.get_mut(sid) else { return };
        s.proc = Proc::Ready;
        // the user's effort level (picked while the process was down or starting) is applied
        // now, before any prompt: a new process starts with the model's own default
        let effort_send = s.effort.clone().zip(s.child);
        if let Some((effort, child)) = effort_send {
            let ectl = next_ctl_id(&mut self.next_ctl);
            let s = self.sessions.get_mut(sid).expect("session");
            s.controls.insert(ectl.clone(), Ctl::SetEffort { req: None, effort: Some(effort.clone()), own: true });
            out.push(ClaudeOut::ToChild { child, line: effort_line(&ectl, Some(&effort)) });
        }
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if let Some(id) = s.pending_new.take() {
            out.push(rpc_result(&id, json!({ "sessionId": sid, "modes": modes, "configOptions": Self::config_options(s) })));
            for n in &s.notes {
                out.push(notice(sid, n));
            }
            if !s.commands.is_empty() {
                let cmds: Vec<Value> = s
                    .commands
                    .iter()
                    .map(|(n, d, h, builtin)| {
                        // Claude Code lists its own commands as `builtin`; everything else
                        // (skills, commands, plugins) is a skill to it ("an available skill
                        // (invoked via /command syntax)"); a project item says "(project)"
                        let meta = json!({ "ferrum": { "kind": if *builtin { "command" } else { "skill" }, "project": d.ends_with("(project)") } });
                        let mut c = json!({ "name": n, "description": d, "_meta": meta });
                        if !h.is_empty() {
                            c["input"] = json!({ "hint": h });
                        }
                        c
                    })
                    .collect();
                out.push(update(sid, json!({ "sessionUpdate": "available_commands_update", "availableCommands": cmds })));
            }
        }
        if let Some((req, blocks)) = s.queued.take() {
            self.send_prompt(sid, req, blocks, out);
        }
    }

    /// Deny a permission request without asking (it cannot be shown truthfully), say why.
    fn bridge_deny(&mut self, sid: &str, rid: &str, tool_use_id: &str, tool: &str, why: &str, out: &mut Vec<ClaudeOut>) {
        let Some(child) = self.sessions.get(sid).and_then(|s| s.child) else { return };
        self.counters.denied_by_bridge += 1;
        out.push(ClaudeOut::ToChild { child, line: control_answer(rid, deny(&format!("Ferrum denied this without asking the user: {why}."), false, tool_use_id)) });
        out.push(notice(sid, &format!("Ferrum denied Claude Code's {} request without asking: {why}.", one_line(tool, 80))));
    }

    /// An interactive tool Ferrum cannot present: the CLI is told the user declined (never
    /// an allow), the user is told to reply in the chat.
    fn cannot_show(&mut self, sid: &str, rid: &str, tool_use_id: &str, tool: &str, out: &mut Vec<ClaudeOut>) {
        let Some(child) = self.sessions.get(sid).and_then(|s| s.child) else { return };
        self.counters.denied_by_bridge += 1;
        out.push(ClaudeOut::ToChild {
            child,
            line: control_answer(rid, deny("The user declined: Ferrum cannot show this interaction. The user will reply in the chat instead.", false, tool_use_id)),
        });
        out.push(notice(
            sid,
            &format!("Claude Code asked for input Ferrum cannot show yet ('{}'). It was told you declined; reply in the chat instead.", one_line(&strip_ansi(tool), 80)),
        ));
    }

    /// `AskUserQuestion`: the questions go to the client as `_ferrum/ask_questions`; only
    /// the user's own selections ever become an answer.
    fn ask_user_question(&mut self, sid: &str, rid: &str, tool_use_id: &str, input: &Value, input_raw: String, out: &mut Vec<ClaudeOut>) {
        let questions = match ask::parse(input) {
            ask::Parsed::Ok(q) => q,
            ask::Parsed::Unparseable => return self.cannot_show(sid, rid, tool_use_id, "AskUserQuestion", out),
            ask::Parsed::TooLarge(why) => return self.bridge_deny(sid, rid, tool_use_id, "AskUserQuestion", &why, out),
        };
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let n = self.next_req;
        self.next_req += 1;
        let client_id = format!("claude-ask-{n}");
        s.perms.insert(
            rid.to_string(),
            Perm { client_id: client_id.clone(), tool_use_id: tool_use_id.to_string(), input_raw, remember: Vec::new(), remember_mode: None, allow_mode: None, held: Vec::new(), ask: Some(questions.clone()) },
        );
        self.client_reqs.insert(client_id.clone(), (sid.to_string(), rid.to_string()));
        out.push(ClaudeOut::ToClient(json!({
            "jsonrpc": "2.0",
            "id": client_id,
            "method": ask::METHOD,
            "params": {
                "sessionId": sid,
                "toolCall": { "toolCallId": tool_use_id, "title": "Claude Code is asking you a question" },
                "questions": ask::to_client(&questions),
            }
        })));
    }

    fn cli_control_request(&mut self, sid: &str, v: &Value, line: &str, out: &mut Vec<ClaudeOut>) {
        let Some(rid) = str_of(v, "request_id").filter(|r| !r.is_empty() && r.len() <= 256).map(str::to_string) else {
            self.counters.invalid_lines += 1;
            return;
        };
        let req = v.get("request").cloned().unwrap_or(Value::Null);
        let Some(child) = self.sessions.get(sid).and_then(|s| s.child) else { return };
        if str_of(&req, "subtype") == Some("mcp_message") {
            return self.hub_mcp_message(sid, &rid, &req, line, child, out);
        }
        if str_of(&req, "subtype") != Some("can_use_tool") {
            self.counters.unknown_control_requests += 1;
            let what = one_line(str_of(&req, "subtype").unwrap_or("?"), 60);
            out.push(ClaudeOut::ToChild { child, line: control_error(&rid, &format!("Ferrum does not support the control request `{what}`")) });
            self.note_unknown(sid, &what, out);
            return;
        }
        let tool_name = str_of(&req, "tool_name").unwrap_or("").to_string();
        let input = req.get("input").cloned().filter(Value::is_object).unwrap_or_else(|| json!({}));
        let tool_use_id = str_of(&req, "tool_use_id").map(|t| cap(t, 256)).unwrap_or_else(|| format!("perm-{rid}"));
        let Some(s) = self.sessions.get(sid) else { return };
        if s.perms.contains_key(&rid) {
            self.counters.duplicate_requests += 1;
            return;
        }
        if s.perms.len() >= MAX_PENDING_PERMS || s.turn.as_ref().is_some_and(|t| t.cancelling) {
            out.push(ClaudeOut::ToChild { child, line: control_answer(&rid, deny("The user stopped the turn.", true, &tool_use_id)) });
            return;
        }
        if let Some(m) = s.unattended.clone() {
            return self.bridge_deny(sid, &rid, &tool_use_id, &tool_name, &format!("Claude Code is in the unattended mode `{m}`, which Ferrum did not choose"), out);
        }
        // What is allowed is exactly what was shown: the input travels back byte for byte,
        // and only an input the client can show in full is ever asked about.
        let input_raw = match raw::raw_member(line, &["request", "input"]).filter(|r| r.starts_with('{')) {
            Some(r) => r.to_string(),
            None => {
                return self.bridge_deny(sid, &rid, &tool_use_id, &tool_name, "its input is missing, not an object, or repeats a key (it cannot be shown unambiguously)", out);
            }
        };
        if let Some(why) = tools::input_too_large(&tool_name, &input) {
            return self.bridge_deny(sid, &rid, &tool_use_id, &tool_name, &why, out);
        }
        if tool_name == "AskUserQuestion" {
            return self.ask_user_question(sid, &rid, &tool_use_id, &input, input_raw, out);
        }
        if req.get("requires_user_interaction").and_then(Value::as_bool) == Some(true) {
            // the approval card IS the interaction: Ferrum cannot present it, and never
            // answers it by itself
            return self.cannot_show(sid, &rid, &tool_use_id, &tool_name, out);
        }
        if self.hub_auto_allow(sid, &rid, &req, &input_raw, &tool_use_id, out) {
            return;
        }
        let Some(s) = self.sessions.get(sid) else { return };
        let agent = str_of(&req, "agent_id").map(|a| one_line(a, 80));
        // the subagent that asks, when its launching call is known already
        let parent = str_of(&req, "agent_id").and_then(|a| s.subs.launch_of_task(a));
        let mcp = req.get("mcp_server").map(|m| (one_line(str_of(m, "name").unwrap_or("?"), 80), one_line(str_of(m, "source").unwrap_or("unknown source"), 40)));
        let roots: Vec<PathBuf> = std::iter::once(s.cwd.clone()).chain(s.add_dirs.iter().cloned()).collect();
        let view = self.cfg.file_view.clone();
        // an edit a kept "Always" rule covers: allowed here, as the CLI would have (never
        // a control file, never outside the folders: those still ask)
        if req.get("matched_ask_rule").is_none() && req.get("default_to_no").and_then(Value::as_bool) != Some(true) && held_allows(&s.held_edits, &tool_name, &input, &s.cwd, &roots, &*view) {
            self.counters.allowed_by_held_rule += 1;
            let tuid = json!(tool_use_id).to_string();
            out.push(ClaudeOut::ToChild { child, line: control_answer_raw(&rid, &format!(r#"{{"behavior":"allow","updatedInput":{input_raw},"toolUseID":{tuid},"decisionClassification":"user_permanent"}}"#)) });
            return;
        }
        let reader = tools::Reader { view: &*view, roots: &roots };
        let mut mapped = tools::map_tool_use_with(&tool_use_id, &tool_name, &input, &s.cwd, None, Some(&reader));
        // a proposal's card, and the row it announces, show no argument
        if let Mapped::Call { fields, .. } = &mut mapped {
            hub::hide_input(&tool_name, fields);
            if let Some(p) = &parent {
                fields["_meta"] = json!({ "claudeCode": { "parentToolUseId": p } });
            }
        }
        let mut tool_call = match &mapped {
            Mapped::Call { fields, .. } => fields.clone(),
            Mapped::Plan(_) => json!({ "toolCallId": tool_use_id, "title": "Update the plan", "kind": "other", "rawInput": input }),
        };
        let request_kind = match &mapped {
            Mapped::Call { kind, .. } => *kind,
            Mapped::Plan(_) => "other",
        };
        // The tool call the card belongs to (announced first so the transcript has it).
        self.announce_mapped(sid, &tool_use_id, &tool_name, mapped, parent.clone(), out);
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let mut said: Vec<String> = Vec::new();
        for k in ["title", "decision_reason"] {
            if let Some(t) = str_of(&req, k).map(|t| one_line(&strip_ansi(t), 400)).filter(|t| !t.is_empty()) {
                said.push(t);
            }
        }
        let mut texts: Vec<String> = Vec::new();
        if !said.is_empty() {
            texts.push(format!("Claude Code: {}", said.join(" — ")));
        }
        if let Some(r) = req.get("matched_ask_rule") {
            let rule = match str_of(r, "rule_content") {
                Some(c) => format!("{}({})", one_line(str_of(r, "tool_name").unwrap_or("?"), 80), one_line(&strip_ansi(c), 200)),
                None => one_line(str_of(r, "tool_name").unwrap_or("?"), 80),
            };
            texts.push(format!("Asked because of the ask rule {rule} (from {}).", one_line(&strip_ansi(str_of(r, "source").unwrap_or("?")), 60)));
        }
        if req.get("default_to_no").and_then(Value::as_bool) == Some(true) {
            texts.push("Claude Code marks this as decline-by-default: do not approve it by a stray keystroke.".into());
        }
        let mut title = str_of(&tool_call, "title").unwrap_or("").to_string();
        let exit_plan = tool_name == "ExitPlanMode";
        if exit_plan {
            title = format!("Leave plan mode: Claude Code continues in {} ({})", Mode::Ask.name(), Mode::Ask.description());
        }
        if let Some(a) = &agent {
            title = format!("Subagent {a}: {title}");
        }
        if let Some((name, source)) = &mcp {
            title = format!("{title} (MCP server {name}, configured by: {source})");
        }
        tool_call["title"] = json!(title);
        let mut meta = json!({});
        if let Some(a) = &agent {
            meta["agentId"] = json!(a);
        }
        if let Some(p) = &parent {
            meta["parentToolUseId"] = json!(p);
        }
        if let Some((name, source)) = &mcp {
            meta["mcpServer"] = json!({ "name": name, "source": source });
        }
        if req.get("default_to_no").and_then(Value::as_bool) == Some(true) {
            meta["defaultToNo"] = json!(true);
        }
        if meta.as_object().is_some_and(|m| !m.is_empty()) {
            tool_call["_meta"] = json!({ "claudeCode": meta });
        }
        if !texts.is_empty() {
            let mut content = tool_call.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
            for t in texts {
                content.push(json!({ "type": "content", "content": { "type": "text", "text": t } }));
            }
            tool_call["content"] = json!(content);
        }
        if let Some(bp) = str_of(&req, "blocked_path") {
            let p = tools::abs_path(&s.cwd, bp);
            let mut locs = tool_call.get("locations").and_then(Value::as_array).cloned().unwrap_or_default();
            if !locs.iter().any(|l| str_of(l, "path") == Some(&*p.to_string_lossy())) {
                locs.push(json!({ "path": p.to_string_lossy() }));
            }
            tool_call["locations"] = json!(locs);
        }
        let suppress = req.get("suppress_always_allow_rule").and_then(Value::as_bool).unwrap_or(false);
        let _ = request_kind;
        let ctx = RememberCtx {
            request_tool: &tool_name,
            cwd: &s.cwd,
            roots: &roots,
            project_settings: !self.cfg.limits.user_settings_only,
            allow_persistent: self.cfg.allow_persistent_rules,
            view: Some(&*self.cfg.file_view),
        };
        let remembered = if suppress { None } else { remembered(req.get("permission_suggestions"), &ctx) };
        let mut options = vec![json!({ "optionId": "allow", "name": "Allow once", "kind": "allow_once" })];
        let (remember, held, label, remember_mode) = match remembered {
            Some(r) => (r.echo, r.held, Some(r.label), r.mode),
            None => (Vec::new(), Vec::new(), None, None),
        };
        if let Some(l) = label {
            options.push(json!({ "optionId": "allow_always", "name": l, "kind": "allow_always" }));
        }
        options.push(json!({ "optionId": "reject", "name": "Deny", "kind": "reject_once" }));
        let n = self.next_req;
        self.next_req += 1;
        let client_id = format!("claude-perm-{n}");
        let allow_mode = exit_plan.then_some(Mode::Ask);
        s.perms.insert(rid.clone(), Perm { client_id: client_id.clone(), tool_use_id, input_raw, remember, remember_mode, allow_mode, held, ask: None });
        self.client_reqs.insert(client_id.clone(), (sid.to_string(), rid));
        out.push(ClaudeOut::ToClient(json!({
            "jsonrpc": "2.0",
            "id": client_id,
            "method": "session/request_permission",
            "params": { "sessionId": sid, "toolCall": tool_call, "options": options }
        })));
    }

    fn cli_control_cancel(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(rid) = str_of(v, "request_id") else { return };
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if let Some(perm) = s.perms.remove(rid) {
            self.client_reqs.remove(&perm.client_id);
            out.push(notify("$/cancel_request", json!({ "requestId": perm.client_id })));
        } else {
            self.hub_cancel(sid, rid, out);
        }
    }

    /// The CLI reports its permission mode: shown as the current mode. A mode the user did
    /// not choose that acts without asking (`bypassPermissions`, `dontAsk`, unknown, or
    /// `auto` when the user's latest choice is not Auto) is shown AS the mode, with a danger notice;
    /// the bridge asks for Ask back at once, stops the running turn and holds new prompts
    /// until the CLI confirms. It cannot stop tool calls the CLI runs without asking before
    /// that (no permission request reaches Ferrum for them).
    fn cli_reports_mode(&mut self, sid: &str, pm: &str, out: &mut Vec<ClaudeOut>) {
        let ctl = self.ctl_id();
        let ctl2 = self.ctl_id();
        // A mode the user chose (Auto only when the user's latest choice is Auto); anything
        // else is the unattended case below.
        let chosen = |s: &Sess| Mode::parse(pm).filter(|m| *m != Mode::Auto || s.chosen_auto);
        if Mode::parse(pm) == Some(Mode::Auto)
            && self.sessions.get(sid).is_some_and(|s| s.mode == Mode::Auto && !s.chosen_auto && s.unattended.is_none() && s.controls.values().any(|c| matches!(c, Ctl::SetMode { req: Some(_), .. })))
        {
            // the user is leaving Auto and the CLI has not answered yet: its answer decides
            // (a refusal is the unattended case, `cli_control_response`)
            return;
        }
        if self.sessions.get(sid).is_some_and(|s| chosen(s).is_none() && s.unattended.as_deref() != Some(one_line(pm, 40).as_str()) && s.flips + 1 > MAX_UNATTENDED_FLIPS) {
            // flipping back and forth: stop the process (its session resumes in Ask)
            out.push(notice(
                sid,
                &format!("DANGER: Claude Code switched into a mode that acts WITHOUT asking {} times; Ferrum stopped its process. The next message starts it again in Manual (check Review for what it did).", MAX_UNATTENDED_FLIPS + 1),
            ));
            if let Some(mut s) = self.sessions.remove(sid) {
                self.end_session_waits(&mut s, "Claude Code kept switching into a mode that acts without asking; Ferrum stopped it. Send the message again to resume the conversation in Manual.", out);
                forget_unattended(&mut s, sid, out);
                s.danger_noted = true;
                self.sessions.insert(sid.to_string(), s);
            }
            self.close_session_child(sid, out);
            return;
        }
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match chosen(s) {
            Some(m) => {
                if m != s.mode || s.unattended.is_some() {
                    s.mode = m;
                    s.unattended = None;
                    out.push(update(sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": m.id() })));
                }
            }
            None => {
                let pm = one_line(pm, 40);
                if s.unattended.as_deref() == Some(pm.as_str()) {
                    return;
                }
                s.unattended = Some(pm.clone());
                s.flips += 1;
                out.push(update(sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": pm })));
                if !s.danger_noted {
                    s.danger_noted = true;
                    out.push(notice(
                        sid,
                        &format!(
                            "DANGER: Claude Code reports the permission mode `{pm}`, which acts WITHOUT asking. Ferrum did not choose it: it asked Claude Code to return to Manual, stopped the running turn, denied the requests that were waiting and holds new prompts until Manual is confirmed. Tool calls Claude Code ran without asking before that cannot be undone by Ferrum: check Review."
                        ),
                    ));
                }
                if let Some(child) = s.child {
                    // a request shown before the switch is not answered by an allow now
                    for (rid, perm) in s.perms.drain() {
                        self.client_reqs.remove(&perm.client_id);
                        out.push(notify("$/cancel_request", json!({ "requestId": perm.client_id })));
                        out.push(ClaudeOut::ToChild { child, line: control_answer(&rid, deny("Claude Code switched to a mode Ferrum did not choose.", true, &perm.tool_use_id)) });
                    }
                }
                // a call forwarded before the switch is not answered by an allow now; the
                // running CLI gets its answer (an error) at once
                self.hub.refuse_session(sid, s.child, out);
                let asking = s.controls.values().any(|c| matches!(c, Ctl::SetMode { req: None, mode: Mode::Ask }));
                if let (Some(child), true, false) = (s.child, s.proc == Proc::Ready, asking) {
                    s.controls.insert(ctl.clone(), Ctl::SetMode { req: None, mode: Mode::Ask });
                    out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "set_permission_mode", "mode": Mode::Ask.id() })) });
                    if let Some(t) = s.turn.as_mut()
                        && !t.cancelling
                    {
                        t.cancelling = true;
                        s.controls.insert(ctl2.clone(), Ctl::Interrupt);
                        out.push(ClaudeOut::ToChild { child, line: control_line(&ctl2, json!({ "subtype": "interrupt" })) });
                    }
                }
            }
        }
    }

    fn cli_system(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match str_of(v, "subtype").unwrap_or("") {
            "init" | "status" => {
                // the MCP servers the CLI connected (or failed to): shown live in the view
                if let Some(servers) = v.get("mcp_servers").and_then(Value::as_array) {
                    let list: Vec<Value> = servers
                        .iter()
                        .take(200)
                        .filter_map(|m| Some(json!({ "name": one_line(str_of(m, "name")?, 100), "status": one_line(str_of(m, "status").unwrap_or(""), 40), "error": one_line(str_of(m, "error").unwrap_or(""), 300) })))
                        .collect();
                    if !list.is_empty() {
                        out.push(update(sid, json!({ "sessionUpdate": "ferrum_mcp_status", "servers": list })));
                    }
                }
                if str_of(v, "subtype") == Some("init") && s.proc == Proc::Starting {
                    // A CLI that did not answer `initialize`: init means it runs.
                    self.became_ready(sid, out);
                }
                if let Some(v) = str_of(v, "claude_code_version").map(|x| one_line(x, 40))
                    && self.cfg.features.version.is_none()
                    && !self.version_noted
                    && crate::bridge::codex::parse_version(&v).is_some()
                    && !launch::version_tested(&v)
                {
                    self.version_noted = true;
                    out.push(notice(sid, &untested_note(&v)));
                }
                if let Some(cv) = str_of(v, "claude_code_version").filter(|x| crate::bridge::codex::parse_version(x).is_some()) {
                    self.note_program_version(sid, one_line(cv, 40), out);
                }
                if let Some(pm) = str_of(v, "permissionMode") {
                    self.cli_reports_mode(sid, pm, out);
                }
            }
            "permission_denied" => {
                if let Some(t) = str_of(v, "tool_use_id") {
                    let msg = one_line(&strip_ansi(str_of(v, "message").unwrap_or("denied")), 500);
                    out.push(update(
                        sid,
                        json!({ "sessionUpdate": "tool_call_update", "toolCallId": t, "status": "failed",
                                "content": [{ "type": "content", "content": { "type": "text", "text": msg } }] }),
                    ));
                }
            }
            "session_state_changed" => self.cli_session_state(sid, v, out),
            "task_started" | "task_progress" | "task_updated" | "task_notification" | "background_tasks_changed" => {
                let subtype = str_of(v, "subtype").unwrap_or("");
                self.cli_task(sid, subtype, v, out)
            }
            _ => self.counters.ignored_system += 1,
        }
    }

    /// A text chunk of `owner`: the main agent's message or thought; a known subagent's with
    /// its launching call in `_meta`; text of an unknown parent as a thought.
    fn chunk(sid: &str, owner: &Owner, thought: bool, msg: Option<&str>, text: &str) -> ClaudeOut {
        let thought = thought || matches!(owner, Owner::Flat(_));
        let mut u = json!({
            "sessionUpdate": if thought { "agent_thought_chunk" } else { "agent_message_chunk" },
            "content": { "type": "text", "text": cap(text, 1 << 20) }
        });
        if let Some(m) = msg {
            u["messageId"] = json!(m);
        }
        if let Some(p) = owner.sub() {
            u["_meta"] = json!({ "claudeCode": { "parentToolUseId": p } });
        }
        update(sid, u)
    }

    fn cli_stream_event(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let ev = v.get("event").cloned().unwrap_or(Value::Null);
        // each agent streams its own message: a subagent's never replaces the main agent's
        let owner = s.subs.owner(v);
        s.note_cycle(&owner);
        match str_of(&ev, "type").unwrap_or("") {
            "message_start" => s.stream_start(owner.key(), ev.get("message").and_then(|m| str_of(m, "id")).map(|m| cap(m, 200))),
            "content_block_delta" => {
                let d = ev.get("delta").cloned().unwrap_or(Value::Null);
                let (thought, text, k) = match str_of(&d, "type") {
                    Some("text_delta") => (false, str_of(&d, "text"), "t"),
                    Some("thinking_delta") => (true, str_of(&d, "thinking"), "th"),
                    _ => return,
                };
                let Some(text) = text.filter(|t| !t.is_empty()) else { return };
                let mid = s.stream_msg.get(owner.key()).cloned();
                s.note_streamed(owner.key(), mid.as_deref().unwrap_or(""), k);
                out.push(Self::chunk(sid, &owner, thought, mid.as_deref(), text));
            }
            _ => {}
        }
    }

    fn announce_tool(&mut self, sid: &str, id: &str, name: &str, input: &Value, owner: &Owner, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get(sid) else { return };
        let known = s.tools.get(id).map(|k| k.parent.is_none());
        // announced by its permission request before the subagent was known: the link to
        // its launching call follows now (the rest goes on as for any repeated tool use)
        if known == Some(true)
            && let Some(p) = owner.sub().map(str::to_string)
        {
            out.push(update(sid, json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "_meta": { "claudeCode": { "parentToolUseId": p } } })));
            if let Some(t) = self.sessions.get_mut(sid).and_then(|s| s.tools.get_mut(id)) {
                t.parent = Some(p);
            }
        }
        let Some(s) = self.sessions.get(sid) else { return };
        let mut m = map_tool_use(id, name, input, &s.cwd, match owner {
            Owner::Main => None,
            Owner::Sub(p) | Owner::Flat(p) => Some(p.as_str()),
        });
        let marker = if known.is_none() { self.launch_announced(sid, id, name, input) } else { None };
        if let Mapped::Call { fields, .. } = &mut m {
            if let Some(row) = self.hub.row_for(sid, id, name, input) {
                fields["title"] = json!(row);
            } else if let Some(row) = self.hub.editor_row_for(sid, id, name, input) {
                fields["title"] = json!(row);
            }
            // a proposal's row shows no argument, the hub attached or not
            hub::hide_input(name, fields);
            // a call of a known subagent is a step of it: the client lists it under its
            // launching call, so its title carries no mark of its own
            if owner.sub().is_some()
                && let Some(plain) = str_of(fields, "title").and_then(|t| t.strip_prefix(tools::SUB_MARK)).map(str::to_string)
            {
                fields["title"] = json!(plain);
            }
            if let Some(mk) = marker {
                fields["_meta"]["ferrum"] = json!({ "subagent": mk });
            }
        }
        self.announce_mapped(sid, id, name, m, owner.sub().map(str::to_string), out);
    }

    /// Announce a tool call (once) from its mapping. `parent`: the launching call of the
    /// subagent whose call it is.
    fn announce_mapped(&mut self, sid: &str, id: &str, name: &str, m: Mapped, parent: Option<String>, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if s.tools.contains_key(id) {
            return;
        }
        if s.tools.len() >= MAX_TOOLS {
            s.tools.clear();
        }
        match m {
            Mapped::Plan(entries) => {
                s.tools.insert(id.to_string(), ToolMeta { kind: "other", name: name.into(), plan: true, parent });
                out.push(update(sid, json!({ "sessionUpdate": "plan", "entries": entries })));
            }
            Mapped::Call { mut fields, kind } => {
                s.tools.insert(id.to_string(), ToolMeta { kind, name: name.into(), plan: false, parent });
                fields["sessionUpdate"] = json!("tool_call");
                out.push(update(sid, fields));
            }
        }
    }

    fn cli_assistant(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let msg = v.get("message").cloned().unwrap_or(Value::Null);
        let mid = str_of(&msg, "id").map(|m| cap(m, 200));
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let owner = s.subs.owner(v);
        s.note_cycle(&owner);
        if let Some(e) = str_of(v, "error")
            && let Some(t) = s.turn.as_mut()
            && (e == "authentication_failed" || e == "oauth_org_not_allowed")
        {
            t.auth_failed = true;
        }
        if owner == Owner::Main
            && let Some(t) = s.turn.as_mut()
            && let Some(u) = msg.get("usage")
        {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            t.used = Some(n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens") + n("output_tokens"));
        }
        let streamed = |s: &Sess, k: &str| s.was_streamed(owner.key(), mid.as_deref().unwrap_or(""), k) || s.was_streamed(owner.key(), "", k);
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else { return };
        for b in blocks.iter().take(512) {
            let Some(s) = self.sessions.get(sid) else { return };
            match str_of(b, "type").unwrap_or("") {
                "text" => {
                    if !streamed(s, "t")
                        && let Some(t) = str_of(b, "text").filter(|t| !t.is_empty())
                    {
                        out.push(Self::chunk(sid, &owner, false, mid.as_deref(), t));
                    }
                }
                "thinking" => {
                    if !streamed(s, "th")
                        && let Some(t) = str_of(b, "thinking").filter(|t| !t.is_empty())
                    {
                        out.push(Self::chunk(sid, &owner, true, mid.as_deref(), t));
                    }
                }
                "tool_use" => {
                    let Some(id) = str_of(b, "id").map(|i| cap(i, 256)) else { continue };
                    let name = str_of(b, "name").unwrap_or("").to_string();
                    let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                    self.announce_tool(sid, &id, &name, &input, &owner, out);
                }
                _ => {}
            }
        }
    }

    fn cli_user(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(blocks) = v.get("message").and_then(|m| m.get("content")).and_then(Value::as_array) else { return };
        let results = blocks.iter().filter(|b| str_of(b, "type") == Some("tool_result")).count();
        let structured = if results == 1 { v.get("tool_use_result").filter(|x| x.is_object()) } else { None };
        // results past the blocks read below end no tool use one by one: all of them end
        if blocks.len() > 512 {
            self.hub.drop_unpaired(sid);
        }
        for b in blocks.iter().take(512) {
            if str_of(b, "type") != Some("tool_result") {
                continue;
            }
            let Some(id) = str_of(b, "tool_use_id") else { continue };
            let Some(s) = self.sessions.get(sid) else { return };
            let meta = s.tools.get(id);
            if meta.is_some_and(|m| m.plan) {
                continue;
            }
            let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let text = result_text(b.get("content"));
            let mut u = map_tool_result(id, meta.map(|m| m.kind), meta.map(|m| m.name.as_str()), is_error, &text, structured, &s.cwd);
            u["sessionUpdate"] = json!("tool_call_update");
            hub::hide_result(meta.map(|m| m.name.as_str()), &mut u);
            // a step of a subagent keeps naming its launching call
            if let Some(p) = meta.and_then(|m| m.parent.as_ref()) {
                u["_meta"] = json!({ "claudeCode": { "parentToolUseId": p } });
            }
            if let Some(row) = self.hub.row_done(sid, id, &text) {
                u["title"] = json!(row);
            } else if let Some(row) = self.hub.editor_row_done(sid, id, is_error) {
                u["title"] = json!(row);
            }
            // the result of a call that started a subagent: its end, or (in the background)
            // not its end and nothing to show
            if s.subs.is_launch(id) {
                let parent = u.get("_meta").cloned();
                u = self.launch_result(sid, id, is_error, structured, u);
                if let Some(p) = parent.as_ref().and_then(|m| m.get("claudeCode")) {
                    u["_meta"]["claudeCode"] = p.clone();
                }
            }
            out.push(update(sid, u));
        }
    }

    fn cli_result(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let hint = sign_in_hint(&self.cfg.features);
        let Some(s) = self.sessions.get_mut(sid) else { return };
        // whatever the CLI ran before this result is over
        s.cycle_running = false;
        let Some(t) = s.turn.take() else {
            self.counters.results_without_turn += 1;
            return;
        };
        s.turn_streams_done();
        if t.cancelling {
            // the subagents the stopped turn waited for ended with it
            self.foreground_stopped(sid, out);
        }
        // usage: context use of the last call and the model's window, when reported
        let size = v.get("modelUsage").and_then(Value::as_object).map(|m| m.values().filter_map(|u| u.get("contextWindow").and_then(Value::as_u64)).max().unwrap_or(0)).unwrap_or(0);
        if let Some(used) = t.used
            && size > 0
        {
            let mut u = json!({ "sessionUpdate": "usage_update", "used": used, "size": size });
            if let Some(c) = v.get("total_cost_usd").and_then(Value::as_f64) {
                u["cost"] = json!({ "amount": c, "currency": "USD" });
            }
            out.push(update(sid, u));
        }
        let subtype = str_of(v, "subtype").unwrap_or("");
        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(subtype != "success");
        let text = {
            let mut parts: Vec<String> = Vec::new();
            if let Some(r) = str_of(v, "result").filter(|r| !r.is_empty()) {
                parts.push(r.to_string());
            }
            if let Some(es) = v.get("errors").and_then(Value::as_array) {
                parts.extend(es.iter().take(8).filter_map(Value::as_str).map(str::to_string));
            }
            if let Some(r) = str_of(v, "startup_failure_reason") {
                parts.push(format!("startup failure: {r}"));
            }
            one_line(&strip_ansi(&parts.join("; ")), 1000)
        };
        if t.cancelling {
            return out.push(rpc_result(&t.req, json!({ "stopReason": "cancelled" })));
        }
        if t.auth_failed || (is_error && looks_like_auth(&text)) {
            return out.push(rpc_error(&t.req, code::AUTH_REQUIRED, hint));
        }
        let stop = match (subtype, is_error) {
            ("success", false) => match str_of(v, "stop_reason") {
                Some("max_tokens") => "max_tokens",
                Some("refusal") => "refusal",
                _ => "end_turn",
            },
            ("error_max_turns", _) => "max_turn_requests",
            _ => {
                let msg = if text.is_empty() { format!("Claude Code ended the turn with an error ({})", one_line(subtype, 60)) } else { format!("Claude Code: {text}") };
                return out.push(rpc_error(&t.req, code::INTERNAL_ERROR, msg));
            }
        };
        out.push(rpc_result(&t.req, json!({ "stopReason": stop })));
    }

    /// Answer everything a session waits on (its process is gone).
    fn end_session_waits(&mut self, s: &mut Sess, why: &str, out: &mut Vec<ClaudeOut>) {
        if let Some(id) = s.pending_new.take() {
            out.push(rpc_error(&id, code::AGENT_EXITED, why.to_string()));
        }
        if let Some((id, _)) = s.queued.take() {
            out.push(rpc_error(&id, code::AGENT_EXITED, why.to_string()));
        }
        if let Some(t) = s.turn.take() {
            if t.cancelling {
                out.push(rpc_result(&t.req, json!({ "stopReason": "cancelled" })));
            } else {
                out.push(rpc_error(&t.req, code::AGENT_EXITED, why.to_string()));
            }
        }
        for (_, c) in s.controls.drain() {
            if let Ctl::SetMode { req: Some(id), .. } | Ctl::SetModel { req: Some(id), .. } | Ctl::SetEffort { req: Some(id), .. } | Ctl::Command { req: id, .. } | Ctl::StopTask { req: id } = c {
                out.push(rpc_error(&id, code::AGENT_EXITED, why.to_string()));
            }
        }
        // no process: no subagent of it runs any more
        self.subagents_gone(s, out);
        for (_, p) in s.perms.drain() {
            self.client_reqs.remove(&p.client_id);
            out.push(notify("$/cancel_request", json!({ "requestId": p.client_id })));
        }
        self.hub.end_session(&s.id, out);
    }

    fn child_gone(&mut self, child: ChildId, why: String) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        let Some(sid) = self.children.remove(&child) else { return out };
        self.hub.end_child(child, &sid, &mut out);
        if self.closing.remove(&child).is_some() {
            // a closed process is gone (expected): its slot is free, its session may resume
            self.start_waiting(&mut out);
            return out;
        }
        let Some(mut s) = self.sessions.remove(&sid) else { return out };
        if s.child == Some(child) {
            s.child = None;
            s.proc = Proc::Down;
            self.end_session_waits(&mut s, &why, &mut out);
            forget_unattended(&mut s, &sid, &mut out);
        }
        self.sessions.insert(sid, s);
        self.start_waiting(&mut out);
        out
    }

    /// The seam found the child's input queue full (it stopped reading): it is being
    /// killed. Its session fails visibly; the others carry on. The session resumes on its
    /// next prompt once the old process is gone.
    pub fn on_child_stalled(&mut self, child: ChildId) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        let Some(sid) = self.children.get(&child).cloned() else { return out };
        if self.closing.contains_key(&child) {
            return out;
        }
        self.closing.insert(child, sid.clone());
        let Some(mut s) = self.sessions.remove(&sid) else { return out };
        if s.child == Some(child) {
            s.child = None;
            s.proc = Proc::Down;
            self.end_session_waits(&mut s, "Claude Code stopped responding (it stopped reading its input); Ferrum stopped it. Send the message again to resume the conversation.", &mut out);
            forget_unattended(&mut s, &sid, &mut out);
            out.push(notice(&sid, "Claude Code stopped responding (it stopped reading its input); Ferrum stopped its process."));
        }
        self.sessions.insert(sid, s);
        out
    }
}

impl ClaudeBridge {
    /// One ACP JSON-RPC message from Ferrum's client.
    pub fn on_client(&mut self, msg: Value) -> Vec<ClaudeOut> {
        let method = str_of(&msg, "method").map(str::to_string);
        let id = msg.get("id").filter(|i| i.is_string() || i.is_number()).cloned();
        match (method, id) {
            (Some(m), Some(id)) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                self.on_client_request(id, &m, params)
            }
            (Some(m), None) => {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                match m.as_str() {
                    "session/cancel" => {
                        let mut out = Vec::new();
                        if let Some(sid) = self.sess_param(&params) {
                            self.cancel_turn(&sid, &mut out);
                        }
                        out
                    }
                    "$/cancel_request" => self.on_client_cancel_request(&params),
                    _ => {
                        self.counters.ignored_client += 1;
                        Vec::new()
                    }
                }
            }
            (None, Some(id)) => {
                let result = msg.get("result");
                self.on_client_response(&id, if msg.get("error").is_some() { None } else { result })
            }
            (None, None) => {
                self.counters.ignored_client += 1;
                Vec::new()
            }
        }
    }

    /// One stdout line of a child.
    pub fn on_child_line(&mut self, child: ChildId, line: &str) -> Vec<ClaudeOut> {
        let Some(sid) = self.children.get(&child).cloned() else {
            self.counters.stray_lines += 1;
            return Vec::new();
        };
        if self.sessions.get(&sid).is_none_or(|s| s.child != Some(child)) {
            self.counters.stray_lines += 1;
            return Vec::new();
        }
        self.on_line(&sid, line)
    }

    /// A child exited.
    pub fn on_child_exit(&mut self, child: ChildId, code: Option<i32>) -> Vec<ClaudeOut> {
        let hint = sign_in_hint(&self.cfg.features);
        let starting = self.children.get(&child).and_then(|sid| self.sessions.get(sid)).is_some_and(|s| s.proc == Proc::Starting);
        let code = code.map(|c| format!("exit code {c}")).unwrap_or_else(|| "killed".into());
        let why = if starting {
            format!("Claude Code exited while starting ({code}). Check that `claude` runs in a terminal. If it is not signed in: {hint}")
        } else {
            format!("Claude Code exited ({code}). Send the message again to resume the conversation.")
        };
        self.child_gone(child, why)
    }

    /// The seam could not start a child.
    pub fn on_child_spawn_failed(&mut self, child: ChildId, error: String) -> Vec<ClaudeOut> {
        self.child_gone(child, format!("Claude Code could not be started: {}", one_line(&error, 500)))
    }
}

/// A slash command Claude Code would run that changes its permission mode behind Ferrum's
/// mode picker: `/config permissionMode=...` (Claude Code 2.1.333
/// lists `permissionMode=default|plan|acceptEdits|auto|dontAsk` among its `/config` keys,
/// and writes them to its own settings). Refused; the mode picker is the way.
fn refused_command(p: &Value) -> Option<&'static str> {
    let text = p.pointer("/prompt/0/text").and_then(Value::as_str)?;
    let (name, rest) = crate::slash::parse(text)?;
    (name == "config" && rest.to_lowercase().contains("permissionmode"))
        .then_some("Not sent: change Claude Code's mode with the mode picker (`/config permissionMode` would switch it behind Ferrum's back).")
}
