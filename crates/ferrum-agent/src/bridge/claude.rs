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

pub mod launch;
pub mod prompt;
pub mod seam;
pub mod tools;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde_json::{Value, json};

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
    /// resumed on their next prompt).
    pub max_live_children: usize,
}

impl ClaudeConfig {
    pub fn new(program: PathBuf, features: CliFeatures, seed: u64) -> ClaudeConfig {
        ClaudeConfig { program, features, limits: LaunchLimits::default(), initial_mode: Mode::Ask, model: None, seed, max_live_children: 3 }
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
}

/// Start a Claude Code connection from the registry's spawn spec for the user's own
/// `claude` (`spec.program`): the returned transport speaks ACP; one `claude` child per
/// session is started from `spec` (environment, cwd, reaper); the CLI's features are read
/// from `claude --help` on a short-lived thread first.
pub fn spawn(spec: &crate::transport::SpawnSpec, opts: &ClaudeOptions, max_line: usize) -> anyhow::Result<crate::transport::Transport> {
    if !spec.program.is_absolute() {
        anyhow::bail!("the claude program must be an absolute path: {}", spec.program.display());
    }
    let mut cfg = ClaudeConfig::new(spec.program.clone(), CliFeatures::default(), seam::seed());
    cfg.limits = opts.limits.clone();
    cfg.initial_mode = opts.mode.as_deref().and_then(Mode::parse).unwrap_or(Mode::Ask);
    cfg.model = opts.model.clone().filter(|m| !m.is_empty());
    let (t, _) = seam::transport(spec.clone(), cfg, true, max_line.max(seam::MAX_CHILD_LINE))?;
    Ok(t)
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
    pub stray_lines: u64,
    pub ignored_client: u64,
    pub unknown_control_responses: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Proc {
    /// No process (not started yet, exited, or closed to save memory).
    Down,
    /// Spawned; waiting for the answer to our `initialize` control request.
    Starting,
    Ready,
    /// Closed by the bridge; its exit is expected.
    Closing,
}

#[derive(Debug)]
struct Turn {
    req: Value,
    cancelling: bool,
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
}

#[derive(Debug)]
struct Perm {
    client_id: String,
    tool_use_id: String,
    input: Value,
    /// Filtered `permission_suggestions` (echoed back as `updatedPermissions`).
    remember: Vec<Value>,
}

#[derive(Debug)]
struct ToolMeta {
    kind: &'static str,
    name: String,
    plan: bool,
}

#[derive(Debug)]
struct Sess {
    id: String,
    cwd: PathBuf,
    add_dirs: Vec<PathBuf>,
    append: Option<String>,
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
    streamed: HashSet<String>,
    stream_msg: Option<String>,
    models: Vec<(String, String)>,
    commands: Vec<String>,
    notes: Vec<String>,
    last_used: u64,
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
    pub counters: Counters,
    /// `false` until the seam's `claude --help` probe answered ([`Self::set_features`]);
    /// `session/new` requests wait for it.
    features_known: bool,
    waiting_new: Vec<(Value, Value)>,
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
            counters: Counters::default(),
            features_known: true,
            waiting_new: Vec::new(),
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
        for (id, p) in std::mem::take(&mut self.waiting_new) {
            self.session_new(id, &p, &mut out);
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

    fn ctl_id(&mut self) -> String {
        let n = self.next_ctl;
        self.next_ctl += 1;
        format!("ferrum-{n}")
    }

    fn modes_value(&self, current: Mode) -> Value {
        let modes: Vec<Value> =
            offered_modes().into_iter().map(|m| json!({ "id": m.id(), "name": m.name(), "description": m.description() })).collect();
        json!({ "currentModeId": current.id(), "availableModes": modes })
    }

    fn config_options(s: &Sess) -> Value {
        if s.models.is_empty() {
            return json!([]);
        }
        let opts: Vec<Value> = s.models.iter().map(|(v, n)| json!({ "value": v, "name": n })).collect();
        json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": s.model.clone().unwrap_or_else(|| "default".into()),
            "options": opts,
        }])
    }

    // ------------------------------------------------------------------ processes

    /// Start (or restart) the session's process.
    fn spawn(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        self.evict_idle(sid, out);
        let child = self.next_child;
        self.next_child = self.next_child.wrapping_add(1).max(1);
        let ctl = self.ctl_id();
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
        let Some(s) = self.sessions.get_mut(sid) else { return };
        s.child = Some(child);
        s.proc = Proc::Starting;
        s.stream_msg = None;
        s.streamed.clear();
        s.controls.insert(ctl.clone(), Ctl::Init);
        for n in plan.notes {
            if !s.notes.contains(&n) {
                s.notes.push(n);
            }
        }
        self.children.insert(child, sid.to_string());
        out.push(ClaudeOut::Spawn { child, spec: plan.spec });
        out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "initialize" })) });
    }

    /// Close least-recently-used idle processes so at most `max_live_children` run.
    fn evict_idle(&mut self, keep: &str, out: &mut Vec<ClaudeOut>) {
        loop {
            let live = self.sessions.values().filter(|s| s.child.is_some() && s.proc != Proc::Closing).count();
            if live < self.cfg.max_live_children.max(1) {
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
                        && s.controls.is_empty()
                })
                .min_by_key(|s| s.last_used)
                .map(|s| s.id.clone());
            let Some(v) = victim else { return };
            if let Some(s) = self.sessions.get_mut(&v)
                && let Some(c) = s.child
            {
                s.proc = Proc::Closing;
                out.push(ClaudeOut::CloseChild { child: c });
            }
        }
    }

    fn send_prompt(&mut self, sid: &str, req: Value, content: Vec<Value>, out: &mut Vec<ClaudeOut>) {
        self.tick += 1;
        let tick = self.tick;
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let Some(child) = s.child else { return };
        s.turn = Some(Turn { req, cancelling: false, auth_failed: false, used: None });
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
                            "sessionCapabilities": { "close": {}, "additionalDirectories": {}, "systemPrompt": {} }
                        },
                        "agentInfo": { "name": "ferrum-claude-bridge", "title": "Claude Code", "version": env!("CARGO_PKG_VERSION") },
                        "authMethods": []
                    }),
                ));
            }
            "session/new" => self.session_new(id, &params, &mut out),
            "session/prompt" => self.session_prompt(id, &params, &mut out),
            "session/set_mode" => self.session_set_mode(id, &params, &mut out),
            "session/set_config_option" => self.session_set_config(id, &params, &mut out),
            "session/close" => self.session_close(id, &params, &mut out),
            _ => out.push(rpc_error(&id, code::METHOD_NOT_FOUND, format!("`{}` is not supported by the Claude Code bridge", one_line(method, 80)))),
        }
        out
    }

    fn session_new(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        if !self.features_known {
            if self.waiting_new.len() < MAX_SESSIONS {
                self.waiting_new.push((id, p.clone()));
            } else {
                out.push(rpc_error(&id, code::INTERNAL_ERROR, "too many Claude Code sessions on this connection"));
            }
            return;
        }
        let Some(cwd) = str_of(p, "cwd").map(PathBuf::from).filter(|c| c.is_absolute()) else {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "session/new needs an absolute cwd"));
        };
        if self.sessions.len() >= MAX_SESSIONS {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, "too many Claude Code sessions on this connection"));
        }
        let add_dirs: Vec<PathBuf> = p
            .get("additionalDirectories")
            .and_then(Value::as_array)
            .map(|a| a.iter().take(32).filter_map(Value::as_str).map(PathBuf::from).filter(|d| d.is_absolute()).collect())
            .unwrap_or_default();
        let append = p.get("systemPrompt").and_then(|sp| {
            let text: String = sp.get("content").and_then(Value::as_array)?.iter().filter_map(|b| str_of(b, "text")).collect::<Vec<_>>().join("\n");
            (!text.trim().is_empty()).then(|| cap(&text, 64 * 1024))
        });
        let mut notes = Vec::new();
        if !self.cfg.features.detected {
            notes.push("Ferrum could not read `claude --help`; it assumed the options of Claude Code 2.1.329. If this Claude Code is much older, some launch limits may not apply.".to_string());
        }
        if p.get("mcpServers").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
            notes.push("MCP servers passed by the editor are not forwarded to Claude Code yet.".to_string());
        }
        let sid = self.uuid_v4();
        self.tick += 1;
        let mode = if offered_modes().contains(&self.cfg.initial_mode) { self.cfg.initial_mode } else { Mode::Ask };
        self.sessions.insert(
            sid.clone(),
            Sess {
                id: sid.clone(),
                cwd,
                add_dirs,
                append,
                mode,
                model: self.cfg.model.clone(),
                child: None,
                proc: Proc::Down,
                has_conversation: false,
                pending_new: Some(id),
                queued: None,
                turn: None,
                controls: HashMap::new(),
                perms: HashMap::new(),
                tools: HashMap::new(),
                streamed: HashSet::new(),
                stream_msg: None,
                models: Vec::new(),
                commands: Vec::new(),
                notes,
                last_used: self.tick,
            },
        );
        self.spawn(&sid, out);
    }

    fn sess_param(&self, p: &Value) -> Option<String> {
        str_of(p, "sessionId").filter(|s| self.sessions.contains_key(*s)).map(str::to_string)
    }

    fn session_prompt(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        let blocks = p.get("prompt").and_then(Value::as_array).map(|a| prompt::to_claude_content(a)).unwrap_or_default();
        if blocks.is_empty() {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "the prompt is empty"));
        }
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        if s.turn.is_some() || s.queued.is_some() {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, "Claude Code is still working on the previous prompt"));
        }
        match s.proc {
            Proc::Ready => self.send_prompt(&sid, id, blocks, out),
            Proc::Starting => s.queued = Some((id, blocks)),
            Proc::Down | Proc::Closing => {
                // A Closing child is replaced: its exit is expected and ignored.
                if s.proc == Proc::Closing
                    && let Some(c) = s.child.take()
                {
                    self.children.remove(&c);
                }
                s.queued = Some((id, blocks));
                self.spawn(&sid, out);
            }
        }
    }

    fn session_set_mode(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        let modes = offered_modes();
        let Some(mode) = str_of(p, "modeId").and_then(Mode::parse).filter(|m| modes.contains(m)) else {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "Ferrum offers only the modes Plan, Ask and Auto-edit for Claude Code"));
        };
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        match (s.proc == Proc::Ready, s.child) {
            (true, Some(child)) => {
                s.controls.insert(ctl.clone(), Ctl::SetMode { req: Some(id), mode });
                out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "set_permission_mode", "mode": mode.id() })) });
            }
            (false, _) if s.proc == Proc::Down || s.proc == Proc::Closing => {
                // Applies at the next launch (a launch argument).
                s.mode = mode;
                out.push(rpc_result(&id, json!({})));
            }
            _ => out.push(rpc_error(&id, code::INTERNAL_ERROR, "Claude Code is still starting; try again in a moment")),
        }
    }

    fn session_set_config(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        if str_of(p, "configId") != Some("model") {
            return out.push(rpc_error(&id, code::INVALID_PARAMS, "unknown config option"));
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
                out.push(rpc_result(&id, json!({ "configOptions": Self::config_options(s) })));
            }
        }
    }

    fn session_close(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        self.cancel_turn(&sid, out);
        if let Some(mut s) = self.sessions.remove(&sid) {
            self.end_session_waits(&mut s, "the session was closed", out);
            if let Some(c) = s.child {
                out.push(ClaudeOut::CloseChild { child: c });
            }
        }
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
        let answer = match selected {
            Some("allow") => json!({ "behavior": "allow", "updatedInput": perm.input, "toolUseID": perm.tool_use_id, "decisionClassification": "user_temporary" }),
            Some("allow_always") if !perm.remember.is_empty() => json!({
                "behavior": "allow",
                "updatedInput": perm.input,
                "updatedPermissions": perm.remember,
                "toolUseID": perm.tool_use_id,
                "decisionClassification": "user_permanent"
            }),
            Some("reject") => deny("The user denied this in the editor.", false, &perm.tool_use_id),
            _ => deny("The request was not approved.", false, &perm.tool_use_id),
        };
        out.push(ClaudeOut::ToChild { child, line: control_answer(&rid, answer) });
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
                if let Some(mut s) = self.sessions.remove(&sid) {
                    s.pending_new = None;
                    self.end_session_waits(&mut s, "cancelled", &mut out);
                    if let Some(c) = s.child {
                        out.push(ClaudeOut::CloseChild { child: c });
                    }
                }
                return out;
            }
            for c in s.controls.values_mut() {
                if let Ctl::SetMode { req, .. } | Ctl::SetModel { req, .. } = c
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
            "control_request" => self.cli_control_request(sid, &v, &mut out),
            "control_cancel_request" => self.cli_control_cancel(sid, &v, &mut out),
            "system" => self.cli_system(sid, &v, &mut out),
            "stream_event" => self.cli_stream_event(sid, &v, &mut out),
            "assistant" => self.cli_assistant(sid, &v, &mut out),
            "user" => self.cli_user(sid, &v, &mut out),
            "result" => self.cli_result(sid, &v, &mut out),
            // Known and deliberately ignored (auth_status can carry account details).
            "keep_alive" | "auth_status" | "rate_limit_event" | "tool_progress" | "tool_use_summary" | "prompt_suggestion" => {}
            _ => self.counters.unknown_messages += 1,
        }
        out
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
                s.commands = body
                    .get("commands")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().take(MAX_COMMANDS).filter_map(|c| str_of(c, "name")).map(|n| one_line(n, 100)).collect())
                    .unwrap_or_default();
                self.became_ready(sid, out);
            }
            Ctl::Interrupt => {}
            Ctl::SetMode { req, mode } => {
                if ok {
                    s.mode = mode;
                    match req {
                        Some(id) => out.push(rpc_result(&id, json!({}))),
                        // the client gave up waiting; keep it in sync anyway
                        None => out.push(update(sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode.id() }))),
                    }
                } else if let Some(id) = req {
                    out.push(rpc_error(&id, code::INTERNAL_ERROR, format!("Claude Code did not switch to {}: {}", mode.name(), err())));
                }
            }
            Ctl::SetModel { req, model } => {
                if ok {
                    s.model = Some(model);
                    let opts = Self::config_options(s);
                    match req {
                        Some(id) => out.push(rpc_result(&id, json!({ "configOptions": opts }))),
                        None => out.push(update(sid, json!({ "sessionUpdate": "config_option_update", "configOptions": opts }))),
                    }
                } else if let Some(id) = req {
                    out.push(rpc_error(&id, code::INTERNAL_ERROR, format!("Claude Code did not switch the model: {}", err())));
                }
            }
        }
    }

    fn became_ready(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        let modes = {
            let Some(s) = self.sessions.get(sid) else { return };
            self.modes_value(s.mode)
        };
        let Some(s) = self.sessions.get_mut(sid) else { return };
        s.proc = Proc::Ready;
        if let Some(id) = s.pending_new.take() {
            out.push(rpc_result(&id, json!({ "sessionId": sid, "modes": modes, "configOptions": Self::config_options(s) })));
            for n in &s.notes {
                out.push(notice(sid, n));
            }
            if !s.commands.is_empty() {
                let cmds: Vec<Value> = s.commands.iter().map(|c| json!({ "name": c, "description": "" })).collect();
                out.push(update(sid, json!({ "sessionUpdate": "available_commands_update", "availableCommands": cmds })));
            }
        }
        if let Some((req, blocks)) = s.queued.take() {
            self.send_prompt(sid, req, blocks, out);
        }
    }

    fn cli_control_request(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(rid) = str_of(v, "request_id").filter(|r| !r.is_empty() && r.len() <= 256).map(str::to_string) else {
            self.counters.invalid_lines += 1;
            return;
        };
        let req = v.get("request").cloned().unwrap_or(Value::Null);
        let Some(child) = self.sessions.get(sid).and_then(|s| s.child) else { return };
        if str_of(&req, "subtype") != Some("can_use_tool") {
            self.counters.unknown_control_requests += 1;
            let what = one_line(str_of(&req, "subtype").unwrap_or("?"), 60);
            out.push(ClaudeOut::ToChild { child, line: control_error(&rid, &format!("Ferrum does not support the control request `{what}`")) });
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
        // The tool call the card belongs to (announced first so the transcript has it).
        let parent = None;
        self.announce_tool(sid, &tool_use_id, &tool_name, &input, parent, out);
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let mut tool_call = match map_tool_use(&tool_use_id, &tool_name, &input, &s.cwd, parent) {
            Mapped::Call { fields, .. } => fields,
            Mapped::Plan(_) => json!({ "toolCallId": tool_use_id, "title": "Update the plan", "kind": "other", "rawInput": input }),
        };
        let mut said: Vec<String> = Vec::new();
        for k in ["title", "decision_reason"] {
            if let Some(t) = str_of(&req, k).map(|t| one_line(&strip_ansi(t), 400)).filter(|t| !t.is_empty()) {
                said.push(t);
            }
        }
        if !said.is_empty() {
            let mut content = tool_call.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
            content.push(json!({ "type": "content", "content": { "type": "text", "text": format!("Claude Code: {}", said.join(" — ")) } }));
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
        let (remember, label) = if suppress {
            (Vec::new(), None)
        } else {
            remembered(req.get("permission_suggestions"), !self.cfg.limits.user_settings_only)
        };
        let mut options = vec![json!({ "optionId": "allow", "name": "Allow once", "kind": "allow_once" })];
        if let Some(l) = label {
            options.push(json!({ "optionId": "allow_always", "name": l, "kind": "allow_always" }));
        }
        options.push(json!({ "optionId": "reject", "name": "Deny", "kind": "reject_once" }));
        let n = self.next_req;
        self.next_req += 1;
        let client_id = format!("claude-perm-{n}");
        s.perms.insert(rid.clone(), Perm { client_id: client_id.clone(), tool_use_id, input, remember });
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
        }
    }

    fn cli_system(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match str_of(v, "subtype").unwrap_or("") {
            "init" | "status" => {
                if str_of(v, "subtype") == Some("init") && s.proc == Proc::Starting {
                    // A CLI that did not answer `initialize`: init means it runs.
                    self.became_ready(sid, out);
                }
                let Some(s) = self.sessions.get_mut(sid) else { return };
                if let Some(pm) = str_of(v, "permissionMode") {
                    match Mode::parse(pm) {
                        Some(m) if m != s.mode => {
                            s.mode = m;
                            out.push(update(sid, json!({ "sessionUpdate": "current_mode_update", "currentModeId": m.id() })));
                        }
                        Some(_) => {}
                        None => out.push(notice(
                            sid,
                            &format!("Claude Code reports permission mode `{}`, which can act without asking. Ferrum did not choose it; stop the turn if that is not what you want.", one_line(pm, 40)),
                        )),
                    }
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
            _ => self.counters.ignored_system += 1,
        }
    }

    fn chunk(sid: &str, thought: bool, msg: Option<&str>, text: &str) -> ClaudeOut {
        let mut u = json!({
            "sessionUpdate": if thought { "agent_thought_chunk" } else { "agent_message_chunk" },
            "content": { "type": "text", "text": cap(text, 1 << 20) }
        });
        if let Some(m) = msg {
            u["messageId"] = json!(m);
        }
        update(sid, u)
    }

    fn cli_stream_event(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let ev = v.get("event").cloned().unwrap_or(Value::Null);
        let sub = str_of(v, "parent_tool_use_id").is_some();
        match str_of(&ev, "type").unwrap_or("") {
            "message_start" => s.stream_msg = ev.get("message").and_then(|m| str_of(m, "id")).map(|m| cap(m, 200)),
            "content_block_delta" => {
                let d = ev.get("delta").cloned().unwrap_or(Value::Null);
                let (thought, text, k) = match str_of(&d, "type") {
                    Some("text_delta") => (sub, str_of(&d, "text"), "t"),
                    Some("thinking_delta") => (true, str_of(&d, "thinking"), "th"),
                    _ => return,
                };
                let Some(text) = text.filter(|t| !t.is_empty()) else { return };
                let mid = s.stream_msg.clone();
                if s.streamed.len() < MAX_STREAMED_KEYS {
                    s.streamed.insert(format!("{}:{k}", mid.as_deref().unwrap_or("")));
                }
                out.push(Self::chunk(sid, thought, mid.as_deref(), text));
            }
            _ => {}
        }
    }

    fn announce_tool(&mut self, sid: &str, id: &str, name: &str, input: &Value, parent: Option<&str>, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if s.tools.contains_key(id) {
            return;
        }
        if s.tools.len() >= MAX_TOOLS {
            s.tools.clear();
        }
        match map_tool_use(id, name, input, &s.cwd, parent) {
            Mapped::Plan(entries) => {
                s.tools.insert(id.to_string(), ToolMeta { kind: "other", name: name.into(), plan: true });
                out.push(update(sid, json!({ "sessionUpdate": "plan", "entries": entries })));
            }
            Mapped::Call { mut fields, kind } => {
                s.tools.insert(id.to_string(), ToolMeta { kind, name: name.into(), plan: false });
                fields["sessionUpdate"] = json!("tool_call");
                out.push(update(sid, fields));
            }
        }
    }

    fn cli_assistant(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let msg = v.get("message").cloned().unwrap_or(Value::Null);
        let mid = str_of(&msg, "id").map(|m| cap(m, 200));
        let parent = str_of(v, "parent_tool_use_id").map(|p| cap(p, 256));
        let Some(s) = self.sessions.get_mut(sid) else { return };
        if let Some(e) = str_of(v, "error")
            && let Some(t) = s.turn.as_mut()
            && (e == "authentication_failed" || e == "oauth_org_not_allowed")
        {
            t.auth_failed = true;
        }
        if parent.is_none()
            && let Some(t) = s.turn.as_mut()
            && let Some(u) = msg.get("usage")
        {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            t.used = Some(n("input_tokens") + n("cache_creation_input_tokens") + n("cache_read_input_tokens") + n("output_tokens"));
        }
        let key = |k: &str| format!("{}:{k}", mid.as_deref().unwrap_or(""));
        let streamed = |s: &Sess, k: &str| s.streamed.contains(&key(k)) || s.streamed.contains(&format!(":{k}"));
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else { return };
        for b in blocks.iter().take(512) {
            let Some(s) = self.sessions.get(sid) else { return };
            match str_of(b, "type").unwrap_or("") {
                "text" => {
                    if !streamed(s, "t")
                        && let Some(t) = str_of(b, "text").filter(|t| !t.is_empty())
                    {
                        out.push(Self::chunk(sid, parent.is_some(), mid.as_deref(), t));
                    }
                }
                "thinking" => {
                    if !streamed(s, "th")
                        && let Some(t) = str_of(b, "thinking").filter(|t| !t.is_empty())
                    {
                        out.push(Self::chunk(sid, true, mid.as_deref(), t));
                    }
                }
                "tool_use" => {
                    let Some(id) = str_of(b, "id").map(|i| cap(i, 256)) else { continue };
                    let name = str_of(b, "name").unwrap_or("").to_string();
                    let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                    self.announce_tool(sid, &id, &name, &input, parent.as_deref(), out);
                }
                _ => {}
            }
        }
    }

    fn cli_user(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(blocks) = v.get("message").and_then(|m| m.get("content")).and_then(Value::as_array) else { return };
        let results = blocks.iter().filter(|b| str_of(b, "type") == Some("tool_result")).count();
        let structured = if results == 1 { v.get("tool_use_result").filter(|x| x.is_object()) } else { None };
        let Some(s) = self.sessions.get(sid) else { return };
        for b in blocks.iter().take(512) {
            if str_of(b, "type") != Some("tool_result") {
                continue;
            }
            let Some(id) = str_of(b, "tool_use_id") else { continue };
            let meta = s.tools.get(id);
            if meta.is_some_and(|m| m.plan) {
                continue;
            }
            let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
            let text = result_text(b.get("content"));
            let mut u = map_tool_result(id, meta.map(|m| m.kind), meta.map(|m| m.name.as_str()), is_error, &text, structured, &s.cwd);
            u["sessionUpdate"] = json!("tool_call_update");
            out.push(update(sid, u));
        }
    }

    fn cli_result(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let hint = sign_in_hint(&self.cfg.features);
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let Some(t) = s.turn.take() else {
            self.counters.results_without_turn += 1;
            return;
        };
        s.stream_msg = None;
        s.streamed.clear();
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
            if let Ctl::SetMode { req: Some(id), .. } | Ctl::SetModel { req: Some(id), .. } = c {
                out.push(rpc_error(&id, code::AGENT_EXITED, why.to_string()));
            }
        }
        for (_, p) in s.perms.drain() {
            self.client_reqs.remove(&p.client_id);
            out.push(notify("$/cancel_request", json!({ "requestId": p.client_id })));
        }
    }

    fn child_gone(&mut self, child: ChildId, why: String) -> Vec<ClaudeOut> {
        let mut out = Vec::new();
        let Some(sid) = self.children.remove(&child) else { return out };
        let Some(mut s) = self.sessions.remove(&sid) else { return out };
        if s.child == Some(child) {
            s.child = None;
            let expected = s.proc == Proc::Closing;
            s.proc = Proc::Down;
            if !expected {
                self.end_session_waits(&mut s, &why, &mut out);
            }
        }
        self.sessions.insert(sid, s);
        out
    }
}

/// Filter the CLI's `permission_suggestions` to what Ferrum lets the user remember, and
/// say in plain words what is remembered and for how long. With project settings off,
/// rules Claude Code would save into the repository are kept for the session instead
/// (the repository's settings are not loaded, so a saved rule would be dead weight in
/// the user's checkout).
fn remembered(suggestions: Option<&Value>, project_settings: bool) -> (Vec<Value>, Option<String>) {
    let Some(list) = suggestions.and_then(Value::as_array) else { return (Vec::new(), None) };
    let mut keep = Vec::new();
    let mut what: Vec<String> = Vec::new();
    let mut wheres: Vec<&'static str> = Vec::new();
    for sug in list.iter().take(16) {
        let mut sug = sug.clone();
        let dest = str_of(&sug, "destination").unwrap_or("session").to_string();
        let dest = match dest.as_str() {
            "localSettings" | "projectSettings" if !project_settings => "session".to_string(),
            "session" | "cliArg" | "localSettings" | "projectSettings" | "userSettings" => dest,
            _ => continue,
        };
        sug["destination"] = json!(dest);
        match str_of(&sug, "type") {
            Some("addRules") if str_of(&sug, "behavior") == Some("allow") => {
                let rules: Vec<String> = sug
                    .get("rules")
                    .and_then(Value::as_array)
                    .map(|r| {
                        r.iter()
                            .take(16)
                            .filter_map(|x| {
                                let t = str_of(x, "toolName")?;
                                Some(match str_of(x, "ruleContent") {
                                    Some(c) => format!("{}({})", one_line(t, 60), one_line(c, 120)),
                                    None => one_line(t, 60),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if rules.is_empty() {
                    continue;
                }
                what.push(rules.join(", "));
            }
            Some("setMode") if str_of(&sug, "mode") == Some("acceptEdits") => what.push("edits without asking (Auto-edit)".into()),
            Some("addDirectories") => {
                let dirs: Vec<String> = sug.get("directories").and_then(Value::as_array).map(|d| d.iter().take(8).filter_map(Value::as_str).map(|d| one_line(d, 200)).collect()).unwrap_or_default();
                if dirs.is_empty() {
                    continue;
                }
                what.push(format!("access to {}", dirs.join(", ")));
            }
            _ => continue,
        }
        let w = match str_of(&sug, "destination") {
            Some("userSettings") => "in all your projects (saved in your Claude Code user settings)",
            Some("localSettings") => "in this project (saved in .claude/settings.local.json)",
            Some("projectSettings") => "in this project (saved in .claude/settings.json, shared with the repository)",
            _ => "for this session",
        };
        if !wheres.contains(&w) {
            wheres.push(w);
        }
        keep.push(sug);
    }
    if keep.is_empty() {
        return (keep, None);
    }
    (keep, Some(format!("Always allow {} {}", what.join("; "), wheres.join(" and "))))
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
