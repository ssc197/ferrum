//! The attachment seam (the Vault): the only place that knows how Claude
//! Code reaches the servers Ferrum hosts. They are SDK-type MCP servers on Claude Code's
//! control channel: their names go into the `initialize` control request, each MCP message
//! arrives as a `mcp_message` control request and is answered with `{"mcp_response": …}`.
//!
//! The bridge answers the handshake itself (`initialize`, `ping`, `tools/list`, every
//! notification) from a [`HubServer`] description, before and after the session is ready,
//! so no order of messages can deadlock. Only `tools/call` and
//! `notifications/cancelled` reach the client, as `_ferrum/mcp` requests; a `tools/call`
//! before the session is ready, or while the CLI is in a mode Ferrum did not choose, is
//! refused. Everything in an `mcp_message` is the agent's and hostile: it is parsed once
//! (the line, by the bridge, with serde_json's default recursion limit), bounded in raw
//! size, depth and compact size, and only a parsed value is forwarded. Nothing an agent
//! sent is echoed into an error, a log line or `Debug` output; the tool rows show agent
//! text through `policy::reveal` only.
//!
//! The name `ferrum` is reserved: it never appears in the `--mcp-config` document
//! ([`strip_reserved`]), in a client's `mcp_set_servers` ([`filter_set_servers`]) or in a
//! reconnect ([`refuses_reconnect`]). The permission request for a hub tool is allowed by
//! the bridge only when Claude Code says the tool comes from the SDK server Ferrum
//! registered ([`auto_allow`]: keyed on `source`, never on the name): Ferrum's own card
//! inside the call decides.
//!
//! Wire shapes from the Agent SDK's type file (0.3.328, not committed
//! "Not verified"): `SDKControlInitializeRequest.sdkMcpServers` / `sdkMcpServerConfigs`,
//! `SDKControlMcpMessageRequest`, `McpSdkServerConfig`, `McpServerProvenance`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use super::launch::{CliFeatures, LaunchLimits};
use super::{ChildId, ClaudeBridge, ClaudeOut, Proc, code, control_answer, control_answer_raw, control_error, notify, rpc_error, str_of};
use crate::customize::is_reserved_mcp_name;
use crate::editor_tools;
use crate::protocol::{MAX_MCP_LINE, MAX_MCP_MESSAGE, MCP_METHOD, compact_len};

/// Claude Code reaches Ferrum's hub through SDK-type MCP servers on its control channel.
/// Verified against claude 2.1.337 (Linux/WSL) by the live check
/// (`tests/claude_live.rs`): both
/// tests ran in full, `sdk_server_on_the_control_channel` with L1, L2, L3 hub identity, L4, L6
/// and L7 PASS, `through_the_bridge` with B1 to B5 PASS, no timeout, ABORT or error line and no
/// panic. The commit that set it quotes those lines. The app still attaches the hub only where
/// every other condition holds (`vault::hub::why_not` in the app).
pub const VAULT_HUB_VERIFIED: bool = true;
/// The name of Ferrum's own tool server; no other server may use it (the name
/// `customize` reserves; [`crate::customize::is_reserved_mcp_name`] also covers `ferrum__*`).
pub const RESERVED_SERVER: &str = crate::customize::RESERVED_MCP_NAME;
/// The tools of the `ferrum` server as Claude Code names them (no `propose_plan`; propose
/// key: `propose_connection`). The bridge allows each by
/// its exact name only ([`auto_allow`]).
pub const HUB_TOOLS: [&str; 4] = ["mcp__ferrum__list_connections", "mcp__ferrum__describe_connection", "mcp__ferrum__fetch", PROPOSE_TOOL];
/// The hub tool by which an agent proposes a key setup. Its agent row
/// is the fixed [`PROPOSE_ROW`] and carries no argument text ([`hide_input`]): the row with the
/// facts is Ferrum's own, drawn from the checked proposal.
pub const PROPOSE_TOOL: &str = "mcp__ferrum__propose_connection";
/// The title of the agent's row of a [`PROPOSE_TOOL`] call: fixed, never built from the call.
pub const PROPOSE_ROW: &str = "Proposed a key setup";
/// The per-call timeout Ferrum asks Claude Code for (30 minutes).
pub const TOOL_TIMEOUT_MS: u64 = 1_800_000;
/// `tools/call`s of one session waiting for the client at once; over it a call is refused.
pub const MAX_WAITING: usize = 64;
/// Containers in an `mcp_message` nested deeper than this are refused (the parser's own
/// limit, 128, applies first).
pub const MAX_DEPTH: usize = 64;
/// Tool rows of one session remembered between a tool use and its result.
const MAX_ROWS: usize = 1024;
/// The longest tool row, in characters.
const ROW_CHARS: usize = 200;

/// What the bridge needs to answer the handshake itself (built by the app from ferrum_vault::hub).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubServer {
    /// The server's name (`ferrum`): what `sdkMcpServers` lists and `server_name` carries.
    pub name: String,
    /// The `tools/list` result as served (`{"tools": [...]}`, `ferrum_vault::hub::tools_list()`).
    pub tools: Value,
    /// The `instructions` of the `initialize` result.
    pub instructions: String,
    /// MCP protocol versions the server speaks, preferred first.
    pub versions: Vec<String>,
    /// `serverInfo.version`.
    pub server_version: String,
}

/// The hub servers new `claude` processes get (empty: none). Read at every spawn, like `launch::McpCell`.
#[derive(Clone, Default)]
pub struct HubCell(pub Arc<Mutex<Vec<HubServer>>>);

impl HubCell {
    pub fn set(&self, servers: Vec<HubServer>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = servers;
    }
    pub fn get(&self) -> Vec<HubServer> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl std::fmt::Debug for HubCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HubCell({})", self.0.lock().map(|g| g.len()).unwrap_or(0))
    }
}

impl PartialEq for HubCell {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}
impl Eq for HubCell {}

/// Things the attachment refused, answered or dropped, counted (tests and diagnostics).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HubCounters {
    /// `mcp_message`s refused (unknown server, bad message, too many waiting).
    pub refused: u64,
    /// Answered by the bridge itself (the handshake, refusals as MCP errors).
    pub local: u64,
    /// Forwarded to the client as `_ferrum/mcp`.
    pub forwarded: u64,
    /// A `mcp_message` whose request id is already waiting.
    pub duplicate: u64,
    /// Client answers for no waiting call (withdrawn, answered, gone, unknown).
    pub late: u64,
    /// Permission requests for the hub's tools the bridge allowed itself.
    pub allowed: u64,
}

/// A `_ferrum/mcp` request the client has not answered yet.
struct Waiting {
    sid: String,
    /// The CLI's control request id (`None`: a forwarded notification; its answer is dropped).
    rid: Option<String>,
    /// The process that asked: the answer is written to it only.
    child: ChildId,
    /// The MCP message's own id (checked usable before it was stored).
    mcp_id: Value,
}

/// A hub tool's `tool_use` the CLI showed and no `tools/call` was paired with yet. Only a digest of the input is kept.
pub(super) struct Unpaired {
    pub(super) sid: String,
    /// `mcp__ferrum__<tool>`, as the CLI named it.
    pub(super) tool: String,
    /// SHA-256 of the input's compact JSON.
    pub(super) input_sha: [u8; 32],
    pub(super) tool_use_id: String,
}

/// Per-session state, held in one field `ClaudeBridge.hub`, keyed by session id (never in `Sess`).
#[derive(Default)]
pub struct State {
    /// Sessions that may be told the hub (not an inline-edit session).
    eligible: HashSet<String>,
    /// The servers the session's current process was told about.
    attached: HashMap<String, Vec<HubServer>>,
    /// Client id (`claude-mcp-<n>`) → the call.
    waiting: HashMap<String, Waiting>,
    /// (session, tool use id) → the display members of a hub tool's input.
    pub(super) rows: HashMap<(String, String), Value>,
    /// The hub tools' `tool_use`s not paired yet, oldest first: one per (session, id), at most
    /// [`MAX_ROWS`] (the oldest dropped).
    pub(super) unpaired: VecDeque<Unpaired>,
    /// (session, tool use id) → the `open_file` input's path (the editor tools' row), at most
    /// [`MAX_ROWS`].
    editor_rows: HashMap<(String, String), Value>,
    next: u64,
    pub counters: HubCounters,
}

/// Counts only: no agent text, no server description.
impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("eligible", &self.eligible.len())
            .field("attached", &self.attached.len())
            .field("waiting", &self.waiting.len())
            .field("rows", &self.rows.len())
            .field("counters", &self.counters)
            .finish()
    }
}

impl State {
    /// A new session: told the hub unless its `session/new` is marked
    /// `_meta.ferrum.purpose == "inline"`.
    pub(super) fn admit(&mut self, sid: &str, params: &Value) {
        if params.pointer("/_meta/ferrum/purpose").and_then(Value::as_str) != Some("inline") {
            self.eligible.insert(sid.to_string());
        }
    }

    /// The session is gone for good.
    pub(super) fn forget(&mut self, sid: &str) {
        self.eligible.remove(sid);
        self.attached.remove(sid);
        self.rows.retain(|(s, _), _| s != sid);
        self.editor_rows.retain(|(s, _), _| s != sid);
        self.unpaired.retain(|u| u.sid != sid);
    }

    /// The servers the session's process is told about at this spawn (and keeps until the
    /// next one).
    pub(super) fn attach(&mut self, sid: &str, servers: Vec<HubServer>) -> &[HubServer] {
        let servers = if self.eligible.contains(sid) { servers } else { Vec::new() };
        self.attached.insert(sid.to_string(), servers);
        self.attached.get(sid).map(Vec::as_slice).unwrap_or(&[])
    }

    pub(super) fn attached(&self, sid: &str) -> &[HubServer] {
        self.attached.get(sid).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Calls of `sid` waiting for the client.
    pub fn waiting_count(&self, sid: &str) -> usize {
        self.waiting.values().filter(|w| w.sid == sid).count()
    }

    /// The session's process is gone or its waits end: its calls are withdrawn at the
    /// client (their answers then reach nobody).
    pub(super) fn end_session(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        self.withdraw(|w| w.sid == sid, out);
        self.unpaired.retain(|u| u.sid != sid);
    }

    /// A process of session `sid` is gone: the calls it made are withdrawn (also when the
    /// bridge had already let go of it), and the session's unpaired tool uses dropped.
    pub(super) fn end_child(&mut self, child: ChildId, sid: &str, out: &mut Vec<ClaudeOut>) {
        self.withdraw(|w| w.child == child, out);
        self.unpaired.retain(|u| u.sid != sid);
    }

    /// The session's CLI, still running (`live`: its current process), switched into a mode
    /// Ferrum did not choose: its calls are withdrawn at the client and each one that process
    /// asked is answered once, with an MCP error (the CLI would otherwise wait for it).
    pub(super) fn refuse_session(&mut self, sid: &str, live: Option<ChildId>, out: &mut Vec<ClaudeOut>) {
        for (_, w) in self.withdraw(|w| w.sid == sid, out) {
            if let (Some(rid), Some(child)) = (w.rid, live.filter(|c| *c == w.child)) {
                let error = mcp_error(&w.mcp_id, code::INTERNAL_ERROR, "Ferrum's tools are not available in a mode Ferrum did not choose.");
                out.push(ClaudeOut::ToChild { child, line: control_answer(&rid, json!({ "mcp_response": error })) });
            }
        }
    }

    /// Withdraw the calls `which` picks at the client; they are returned (by client id).
    fn withdraw(&mut self, which: impl Fn(&Waiting) -> bool, out: &mut Vec<ClaudeOut>) -> Vec<(String, Waiting)> {
        let mut gone: Vec<String> = self.waiting.iter().filter(|(_, w)| which(w)).map(|(k, _)| k.clone()).collect();
        gone.sort();
        let mut calls = Vec::new();
        for k in gone {
            if let Some(w) = self.waiting.remove(&k) {
                out.push(notify("$/cancel_request", json!({ "requestId": k })));
                calls.push((k, w));
            }
        }
        calls
    }

    /// The title of a hub tool's call, remembering what its result row needs and queueing
    /// the tool use for its `tools/call`. `None`: not a hub tool of an
    /// attached `ferrum`.
    pub(super) fn row_for(&mut self, sid: &str, tool_use_id: &str, name: &str, input: &Value) -> Option<String> {
        if !self.attached(sid).iter().any(|s| s.name == RESERVED_SERVER) {
            return None;
        }
        let row = tool_row(name, input)?;
        if self.rows.len() >= MAX_ROWS {
            self.rows.clear();
        }
        // a proposal's row keeps nothing of its arguments (its title never needs them)
        let shown = if name == PROPOSE_TOOL { json!({}) } else { row_input(input) };
        self.rows.insert((sid.to_string(), tool_use_id.to_string()), json!({ "name": name, "input": shown }));
        // the link: queued once per (session, id); a full queue drops its
        // oldest entry, never the rest. An id the runtime would refuse, or an input no
        // `tools/call` message can carry, is never queued (its call goes through unpaired).
        let usable = (1..=crate::protocol::caps::SHORT).contains(&tool_use_id.len()) && compact_len(input, MAX_MCP_MESSAGE).is_some_and(|n| n <= MAX_MCP_MESSAGE);
        if usable && !self.unpaired.iter().any(|u| u.sid == sid && u.tool_use_id == tool_use_id) {
            if self.unpaired.len() >= MAX_ROWS {
                self.unpaired.pop_front();
            }
            self.unpaired.push_back(Unpaired { sid: sid.to_string(), tool: name.to_string(), input_sha: canonical_digest(input), tool_use_id: tool_use_id.to_string() });
        }
        Some(row)
    }

    /// The title of a hub tool's result. A tool use answered without a call paired with it
    /// is never paired later.
    pub(super) fn row_done(&mut self, sid: &str, tool_use_id: &str, result_text: &str) -> Option<String> {
        self.unpaired.retain(|u| !(u.sid == sid && u.tool_use_id == tool_use_id));
        let v = self.rows.remove(&(sid.to_string(), tool_use_id.to_string()))?;
        tool_row_done(str_of(&v, "name")?, &v["input"], result_text)
    }

    /// The title of an `open_file` call of the attached editor tools' server (`Open <file>`),
    /// remembering its path for the result's row. `None`: not that tool, or the server is not
    /// attached to the session.
    pub(super) fn editor_row_for(&mut self, sid: &str, tool_use_id: &str, name: &str, input: &Value) -> Option<String> {
        if name != editor_tools::CLAUDE_OPEN_FILE || !self.attached(sid).iter().any(|s| s.name == editor_tools::SERVER_NAME) {
            return None;
        }
        if self.editor_rows.len() >= MAX_ROWS {
            self.editor_rows.clear();
        }
        let path = input.get("path").filter(|p| p.is_string()).map(|p| json!(shown(Some(p), ROW_CHARS))).unwrap_or(Value::Null);
        self.editor_rows.insert((sid.to_string(), tool_use_id.to_string()), json!({ "path": path }));
        Some(editor_tools::row_title(input))
    }

    /// The title of an `open_file` call's result: `Opened <file>` or `Could not open <file>`.
    pub(super) fn editor_row_done(&mut self, sid: &str, tool_use_id: &str, is_error: bool) -> Option<String> {
        let input = self.editor_rows.remove(&(sid.to_string(), tool_use_id.to_string()))?;
        Some(editor_tools::row_done(&input, is_error))
    }

    /// A user message with more blocks than the bridge reads: a result past them could answer
    /// any of the session's tool uses, so none of them is paired any more (fail closed).
    pub(super) fn drop_unpaired(&mut self, sid: &str) {
        self.unpaired.retain(|u| u.sid != sid);
    }

    /// The tool use a `tools/call` of `server` in session `sid` is paired with: the earliest
    /// unpaired one of the same session whose tool is `mcp__<server>__<params.name>` and whose
    /// input's digest is that of `params.arguments`; it leaves the queue. Only the name and the
    /// arguments are read from the message: nothing in it names a tool use.
    pub(super) fn pair(&mut self, sid: &str, server: &str, message: &Value) -> Option<String> {
        if message.get("method").and_then(Value::as_str) != Some("tools/call") {
            return None;
        }
        let params = message.get("params")?;
        let tool = format!("mcp__{server}__{}", params.get("name")?.as_str()?);
        let sha = canonical_digest(params.get("arguments")?);
        let at = self.unpaired.iter().position(|u| u.sid == sid && u.tool == tool && u.input_sha == sha)?;
        self.unpaired.remove(at).map(|u| u.tool_use_id)
    }
}

/// SHA-256 of `v`'s canonical JSON: compact, every object's members sorted by name at every
/// depth, arrays in their order, numbers and strings as serde_json writes them (`1` and `1.0`
/// differ). Member order then never matters, whatever serde_json's `Map` keeps. A member named
/// twice in the text was read once by serde_json (the last value), on both sides alike. Only
/// for inputs of at most [`MAX_MCP_MESSAGE`] compact bytes (`row_for` checks; a `tools/call`'s
/// message is bounded before it gets here): the work is O(n log n) in that size, the memory
/// one buffer of it.
pub(super) fn canonical_digest(v: &Value) -> [u8; 32] {
    fn write(v: &Value, out: &mut Vec<u8>) {
        match v {
            Value::Object(m) => {
                let mut members: Vec<(&String, &Value)> = m.iter().collect();
                members.sort_by(|a, b| a.0.cmp(b.0));
                out.push(b'{');
                for (i, (k, v)) in members.into_iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    let _ = serde_json::to_writer(&mut *out, k);
                    out.push(b':');
                    write(v, out);
                }
                out.push(b'}');
            }
            Value::Array(a) => {
                out.push(b'[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    write(v, out);
                }
                out.push(b']');
            }
            other => {
                let _ = serde_json::to_writer(&mut *out, other);
            }
        }
    }
    let mut out = Vec::new();
    write(v, &mut out);
    crate::sha256::sha256(&out)
}

/// Are the hub's servers given to this launch? Only with Claude Code's safe launch:
/// the user's settings only, `--strict-mcp-config` and `--mcp-config`.
pub fn safe_launch(features: &CliFeatures, limits: &LaunchLimits) -> bool {
    limits.user_settings_only && features.strict_mcp_config && features.mcp_config
}

/// The `initialize` control request: `{"subtype":"initialize"}`, or with `sdkMcpServers`
/// and `sdkMcpServerConfigs` `{name: {"timeout": TOOL_TIMEOUT_MS}}`.
pub fn initialize_request(attached: &[HubServer]) -> Value {
    if attached.is_empty() {
        return json!({ "subtype": "initialize" });
    }
    let names: Vec<&str> = attached.iter().map(|s| s.name.as_str()).collect();
    let configs: Map<String, Value> = attached.iter().map(|s| (s.name.clone(), json!({ "timeout": TOOL_TIMEOUT_MS }))).collect();
    json!({ "subtype": "initialize", "sdkMcpServers": names, "sdkMcpServerConfigs": configs })
}

/// A JSON-RPC id that can be echoed: a string of at most 256 bytes or an integer that fits
/// an `i64` (`1.0` and `u64::MAX` cannot).
fn usable_id(v: &Value) -> Option<&Value> {
    crate::jsonrpc::Id::from_value(v).map(|_| v)
}

fn mcp_result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn mcp_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// The bridge's own answer to an MCP message for `server`: `initialize`, `ping`,
/// `tools/list`, every notification (acknowledged), and an error for anything else it
/// cannot carry. `None` only for what goes to the client: a `tools/call` with a usable id
/// and the notification `notifications/cancelled`.
pub fn local_answer(server: &HubServer, message: &Value) -> Option<Value> {
    let null = Value::Null;
    let id = message.get("id");
    let echo = id.and_then(usable_id).unwrap_or(&null);
    let Some(obj) = message.as_object() else { return Some(mcp_error(&null, -32600, "invalid request")) };
    let method = obj.get("method").and_then(Value::as_str);
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || method.is_none() {
        return Some(mcp_error(echo, -32600, "invalid request"));
    }
    let method = method.unwrap_or("");
    if id.is_none() {
        return match method {
            "notifications/cancelled" => None,
            // every other notification (and a request without an id) is acknowledged
            _ => Some(json!({ "jsonrpc": "2.0", "result": {}, "id": 0 })),
        };
    }
    let Some(id) = id.and_then(usable_id) else { return Some(mcp_error(&null, -32600, "the request id cannot be answered")) };
    match method {
        "tools/call" => None,
        "initialize" => {
            let asked = obj.get("params").and_then(|p| p.get("protocolVersion")).and_then(Value::as_str);
            let version = match asked {
                Some(a) if server.versions.iter().any(|v| v == a) => a.to_string(),
                _ => server.versions.first().cloned().unwrap_or_default(),
            };
            Some(mcp_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": server.name, "version": server.server_version },
                    "instructions": server.instructions,
                }),
            ))
        }
        "ping" => Some(mcp_result(id, json!({}))),
        "tools/list" => Some(mcp_result(id, server.tools.clone())),
        _ => Some(mcp_error(id, -32601, "method not found")),
    }
}

/// True when the permission request is for one of the hub's tools, from the SDK server
/// Ferrum registered (`mcp_server {name: "ferrum", source: "sdk"}`: only the host can
/// register an sdk server, so a configured server of the same name never reads `sdk`),
/// with `ferrum` attached, nothing asking for an interaction or a decline by default, and
/// no ask rule of the user's matched. Everything else asks as any tool does.
pub fn auto_allow(req: &Value, attached: &[HubServer]) -> bool {
    let Some(server) = req.get("mcp_server").and_then(Value::as_object) else { return false };
    str_of(req, "subtype") == Some("can_use_tool")
        && str_of(req, "tool_name").is_some_and(|t| HUB_TOOLS.contains(&t))
        && server.get("name").and_then(Value::as_str) == Some(RESERVED_SERVER)
        && server.get("source").and_then(Value::as_str) == Some("sdk")
        && attached.iter().any(|s| s.name == RESERVED_SERVER)
        && req.get("requires_user_interaction").and_then(Value::as_bool) != Some(true)
        && req.get("default_to_no").and_then(Value::as_bool) != Some(true)
        && req.get("matched_ask_rule").is_none()
}

/// True when the permission request is for the editor tools' `open_file`, from the SDK server
/// Ferrum registered under [`editor_tools::SERVER_NAME`] (`source: "sdk"`), with that server
/// attached, nothing asking for an interaction or a decline by default, and no ask rule of the
/// user's matched. The tool only shows a file; the app checks every call.
pub fn editor_auto_allow(req: &Value, attached: &[HubServer]) -> bool {
    let Some(server) = req.get("mcp_server").and_then(Value::as_object) else { return false };
    str_of(req, "subtype") == Some("can_use_tool")
        && str_of(req, "tool_name") == Some(editor_tools::CLAUDE_OPEN_FILE)
        && server.get("name").and_then(Value::as_str) == Some(editor_tools::SERVER_NAME)
        && server.get("source").and_then(Value::as_str) == Some("sdk")
        && attached.iter().any(|s| s.name == editor_tools::SERVER_NAME)
        && req.get("requires_user_interaction").and_then(Value::as_bool) != Some(true)
        && req.get("default_to_no").and_then(Value::as_bool) != Some(true)
        && req.get("matched_ask_rule").is_none()
}

/// An SDK-type entry (`"type": "sdk"`, any case): only Ferrum registers those.
fn is_sdk_entry(v: &Value) -> bool {
    str_of(v, "type").is_some_and(|t| t.eq_ignore_ascii_case("sdk"))
}

/// The client's `mcp_set_servers` for a session: without its `ferrum` key and without any
/// entry of `"type": "sdk"`, with `{"type":"sdk","name":n,"timeout":TOOL_TIMEOUT_MS}` for
/// each attached server (re-sent so the set never drops it).
pub fn filter_set_servers(servers: &Value, attached: &[HubServer]) -> Value {
    let mut out: Map<String, Value> = servers.as_object().map(|o| o.iter().filter(|(k, v)| !is_reserved_mcp_name(k) && !is_sdk_entry(v)).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    for s in attached {
        out.insert(s.name.clone(), json!({ "type": "sdk", "name": s.name, "timeout": TOOL_TIMEOUT_MS }));
    }
    Value::Object(out)
}

/// The `--mcp-config` document without `mcpServers.ferrum` and without any entry whose
/// `type` is `sdk`. A document with nothing to remove is returned as it is; one that cannot
/// be read becomes a document with no server (fail closed).
pub fn strip_reserved(doc: &str) -> String {
    const NONE: &str = r#"{"mcpServers":{}}"#;
    let Ok(mut v) = serde_json::from_str::<Value>(doc) else { return NONE.to_string() };
    let Some(servers) = v.get_mut("mcpServers").and_then(Value::as_object_mut) else { return NONE.to_string() };
    let before = servers.len();
    servers.retain(|k, e| !is_reserved_mcp_name(k) && !is_sdk_entry(e));
    if servers.len() == before {
        return doc.to_string();
    }
    serde_json::to_string(&v).unwrap_or_else(|_| NONE.to_string())
}

/// A reconnect of this server is refused (the name is Ferrum's own).
pub fn refuses_reconnect(server: &str) -> bool {
    is_reserved_mcp_name(server)
}

/// The `_ferrum/mcp` params for one message, with `toolUseId` when the bridge paired it with
/// a tool use (never from the message).
pub fn to_client(sid: &str, server: &str, message: &Value, tool_use: Option<&str>) -> Value {
    let mut p = json!({ "sessionId": sid, "server": server, "message": message });
    if let Some(t) = tool_use {
        p["toolUseId"] = json!(t);
    }
    p
}

/// The control response body for a forwarded call: `{"mcp_response": message}` when the
/// client gave a JSON-RPC 2.0 response for `orig`'s id (type included: `1`, `1.0` and `"1"`
/// differ); anything else (none, an error, garbage) is an MCP error for `orig`'s id.
pub fn mcp_reply(message: Option<&Value>, orig: &Value) -> Value {
    let id = orig.get("id").cloned().unwrap_or(Value::Null);
    let good = message.filter(|m| {
        str_of(m, "jsonrpc") == Some("2.0") && m.get("id") == Some(&id) && (m.get("result").is_some() != m.get("error").is_some()) && m.get("method").is_none()
    });
    match good {
        Some(m) => json!({ "mcp_response": m }),
        None => json!({ "mcp_response": mcp_error(&id, code::INTERNAL_ERROR, "Ferrum could not answer") }),
    }
}

/// The acknowledgement of a notification.
pub fn notification_ack() -> Value {
    json!({ "mcp_response": { "jsonrpc": "2.0", "result": {}, "id": 0 } })
}

/// True when a container in `v` nests deeper than `max` (iterative: no recursion).
fn too_deep(v: &Value, max: usize) -> bool {
    let mut stack: Vec<(&Value, usize)> = vec![(v, 0)];
    while let Some((v, depth)) = stack.pop() {
        match v {
            Value::Array(_) | Value::Object(_) if depth + 1 > max => return true,
            Value::Array(a) => stack.extend(a.iter().map(|c| (c, depth + 1))),
            Value::Object(o) => stack.extend(o.values().map(|c| (c, depth + 1))),
            _ => {}
        }
    }
    false
}

// ---------------------------------------------------------------- tool rows

/// Agent text for a row: the first `n` characters, every hidden character made visible.
fn shown(v: Option<&Value>, n: usize) -> String {
    let s = match v {
        Some(Value::String(s)) => s.chars().take(n).collect::<String>(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string().chars().take(n).collect(),
    };
    crate::policy::reveal(&s)
}

/// At most `n` characters.
fn fit(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// The members of a hub tool's input a row shows, each cut short (what is remembered).
fn row_input(input: &Value) -> Value {
    let mut m = Map::new();
    for k in ["connection", "method", "path", "template", "project", "environment", "query", "search", "operation"] {
        if let Some(v) = input.get(k) {
            m.insert(k.into(), json!(shown(Some(v), ROW_CHARS)));
        }
    }
    Value::Object(m)
}

/// Display only: the row of a hub tool's call, built from the agent's UNCHECKED arguments
/// (`"GET catalogs/catalog/stage /prompts"`). One line of at most 200 characters, every
/// hidden character shown. `None`: not a hub tool.
pub fn tool_row(tool_name: &str, input: &Value) -> Option<String> {
    let g = |k: &str| shown(input.get(k), ROW_CHARS);
    let row = match tool_name.strip_prefix("mcp__ferrum__").filter(|_| HUB_TOOLS.contains(&tool_name))? {
        "list_connections" => {
            let parts: Vec<String> = ["template", "project", "environment", "query"].iter().filter(|k| input.get(**k).is_some()).map(|k| format!("{k} {}", g(k))).collect();
            if parts.is_empty() { "List connections".to_string() } else { format!("List connections ({})", parts.join(", ")) }
        }
        "describe_connection" => {
            let mut r = format!("Describe {}", g("template"));
            if input.get("operation").is_some() {
                r = format!("{r} · {}", g("operation"));
            } else if input.get("search").is_some() {
                r = format!("{r} · search {}", g("search"));
            }
            r
        }
        // fixed: no member of the agent's arguments, checked or not, is in it
        "propose_connection" => PROPOSE_ROW.to_string(),
        _ => format!("{} {} {}", g("method"), g("connection"), g("path")),
    };
    Some(fit(row.trim(), ROW_CHARS))
}

/// The agent's row (or permission card) of a [`PROPOSE_TOOL`] call shows no argument text: its
/// title is [`PROPOSE_ROW`], its `content` (the arguments as text) is dropped and its
/// `rawInput` emptied, whether the hub is attached or not. Other tools' rows are unchanged.
pub(super) fn hide_input(tool_name: &str, fields: &mut Value) {
    if tool_name != PROPOSE_TOOL {
        return;
    }
    if let Some(f) = fields.as_object_mut() {
        f.insert("title".into(), json!(PROPOSE_ROW));
        f.remove("content");
        f.insert("rawInput".into(), json!({}));
    }
}

/// The result row of a [`PROPOSE_TOOL`] call carries no result text (an error text could quote
/// the arguments): only its status, and the title [`State::row_done`] gives (the fixed title
/// and an error code). Other tools' results are unchanged.
pub(super) fn hide_result(tool_name: Option<&str>, update: &mut Value) {
    if tool_name != Some(PROPOSE_TOOL) {
        return;
    }
    if let Some(u) = update.as_object_mut() {
        u.remove("content");
        u.remove("rawOutput");
    }
}

/// A small JSON member of the result text, read without parsing the whole text.
fn member<'a>(text: &'a str, path: &[&str]) -> Option<&'a str> {
    super::raw::raw_member(text, path).filter(|r| r.len() <= 512)
}

/// Display only: the row of a hub tool's result (`"GET … · 200 · 240 ms"`, `"… · denied"`),
/// from the hub's compact JSON as the agent passed it on (`status`, `elapsed_ms`, or
/// `error.code`). No check or cross: those are Ferrum's, drawn only from the service's record.
/// At most 200 characters; the outcome is never cut off.
pub fn tool_row_done(tool_name: &str, input: &Value, result_text: &str) -> Option<String> {
    let row = tool_row(tool_name, input)?;
    let code = member(result_text, &["error", "code"]).and_then(|r| serde_json::from_str::<String>(r).ok());
    let tail = match code {
        Some(c) => vec![shown(Some(&json!(c)), 40)],
        None => {
            let num = |k: &str| member(result_text, &[k]).and_then(|r| r.parse::<u64>().ok());
            let mut t = Vec::new();
            if let Some(s) = num("status") {
                t.push(s.to_string());
            }
            if let Some(ms) = num("elapsed_ms") {
                t.push(format!("{ms} ms"));
            }
            t
        }
    };
    let suffix: String = tail.iter().map(|t| format!(" · {t}")).collect();
    let room = ROW_CHARS.saturating_sub(suffix.chars().count());
    Some(format!("{}{suffix}", fit(&row, room)))
}

// ---------------------------------------------------------------- the bridge's call sites

impl ClaudeBridge {
    /// The `initialize` control request of the session's new process; the hub servers it is
    /// told about are read now (the cell is read at every spawn).
    pub(super) fn hub_initialize(&mut self, sid: &str) -> Value {
        let servers = if safe_launch(&self.cfg.features, &self.cfg.limits) { self.cfg.hub.get() } else { Vec::new() };
        initialize_request(self.hub.attach(sid, servers))
    }

    /// A `mcp_message` control request from the session's CLI. Every path answers `rid`
    /// once, at once or when the client answers (or never, if the CLI withdraws it).
    pub(super) fn hub_mcp_message(&mut self, sid: &str, rid: &str, req: &Value, line: &str, child: ChildId, out: &mut Vec<ClaudeOut>) {
        let server = str_of(req, "server_name").and_then(|n| self.hub.attached(sid).iter().find(|s| s.name == n)).cloned();
        let Some(server) = server else {
            self.hub.counters.refused += 1;
            return out.push(ClaudeOut::ToChild { child, line: control_error(rid, "no tool server of this name is attached") });
        };
        let message = req.get("message").filter(|m| m.is_object());
        let fits = |m: &&Value| line.len() <= MAX_MCP_LINE && !too_deep(m, MAX_DEPTH) && compact_len(m, MAX_MCP_MESSAGE).is_some_and(|n| n <= MAX_MCP_MESSAGE);
        let Some(message) = message.filter(fits) else {
            self.hub.counters.refused += 1;
            return out.push(ClaudeOut::ToChild { child, line: control_error(rid, "the MCP message is not an object, too large or too deep") });
        };
        if let Some(reply) = local_answer(&server, message) {
            self.hub.counters.local += 1;
            return out.push(ClaudeOut::ToChild { child, line: control_answer(rid, json!({ "mcp_response": reply })) });
        }
        let Some(s) = self.sessions.get(sid) else { return };
        let ready = s.pending_new.is_none() && s.proc == Proc::Ready;
        if message.get("id").is_none() {
            // notifications/cancelled: acknowledged, and passed on once the session exists
            self.hub.counters.local += 1;
            out.push(ClaudeOut::ToChild { child, line: control_answer(rid, notification_ack()) });
            if ready {
                self.hub_forward(Waiting { sid: sid.to_string(), rid: None, child, mcp_id: Value::Null }, &server.name, message, None, out);
            }
            return;
        }
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let refusal = if !ready {
            Some("the chat is not ready for tool calls yet")
        } else if s.unattended.is_some() {
            Some("Claude Code is in a mode Ferrum did not choose; tool calls are refused")
        } else {
            None
        };
        if let Some(why) = refusal {
            self.hub.counters.local += 1;
            return out.push(ClaudeOut::ToChild { child, line: control_answer(rid, json!({ "mcp_response": mcp_error(&id, code::INTERNAL_ERROR, why) })) });
        }
        if self.hub.waiting.values().any(|w| w.sid == sid && w.rid.as_deref() == Some(rid)) {
            self.hub.counters.duplicate += 1;
            return;
        }
        if self.hub.waiting_count(sid) >= MAX_WAITING {
            self.hub.counters.refused += 1;
            return out.push(ClaudeOut::ToChild { child, line: control_error(rid, "too many tool calls are waiting") });
        }
        // the link: paired only once the call is forwarded
        let tool_use = self.hub.pair(sid, &server.name, message);
        self.hub_forward(Waiting { sid: sid.to_string(), rid: Some(rid.to_string()), child, mcp_id: id }, &server.name, message, tool_use.as_deref(), out);
    }

    fn hub_forward(&mut self, w: Waiting, server: &str, message: &Value, tool_use: Option<&str>, out: &mut Vec<ClaudeOut>) {
        self.hub.next += 1;
        let client_id = format!("claude-mcp-{}", self.hub.next);
        let params = to_client(&w.sid, server, message, tool_use);
        self.hub.waiting.insert(client_id.clone(), w);
        self.hub.counters.forwarded += 1;
        out.push(ClaudeOut::ToClient(json!({ "jsonrpc": "2.0", "id": client_id, "method": MCP_METHOD, "params": params })));
    }

    /// `control_cancel_request` for a forwarded call: withdrawn at the client. `false`: not
    /// one of the hub's.
    pub(super) fn hub_cancel(&mut self, sid: &str, rid: &str, out: &mut Vec<ClaudeOut>) -> bool {
        let Some(k) = self.hub.waiting.iter().find(|(_, w)| w.sid == sid && w.rid.as_deref() == Some(rid)).map(|(k, _)| k.clone()) else { return false };
        self.hub.waiting.remove(&k);
        out.push(notify("$/cancel_request", json!({ "requestId": k })));
        true
    }

    /// The client answered a `_ferrum/mcp` request (`result`: `None` for an error).
    /// `None`: not one of the hub's ids.
    pub(super) fn hub_client_response(&mut self, id: &Value, result: Option<&Value>) -> Option<Vec<ClaudeOut>> {
        let key = id.as_str().filter(|k| k.starts_with("claude-mcp-"))?;
        let mut out = Vec::new();
        let Some(w) = self.hub.waiting.remove(key) else {
            self.hub.counters.late += 1;
            return Some(out);
        };
        let Some(rid) = w.rid else { return Some(out) };
        // only to the process that asked: a resumed one never issued this id
        if self.sessions.get(&w.sid).and_then(|s| s.child) != Some(w.child) {
            self.hub.counters.late += 1;
            return Some(out);
        }
        let child = w.child;
        let body = mcp_reply(result.and_then(|r| r.get("message")), &json!({ "id": w.mcp_id }));
        out.push(ClaudeOut::ToChild { child, line: control_answer(&rid, body) });
        Some(out)
    }

    /// `can_use_tool` for a hub tool of the attached SDK server: allowed with the input
    /// byte for byte; nothing is shown (Ferrum's card inside the call decides).
    pub(super) fn hub_auto_allow(&mut self, sid: &str, rid: &str, req: &Value, input_raw: &str, tool_use_id: &str, out: &mut Vec<ClaudeOut>) -> bool {
        let Some(child) = self.sessions.get(sid).and_then(|s| s.child) else { return false };
        if !auto_allow(req, self.hub.attached(sid)) && !editor_auto_allow(req, self.hub.attached(sid)) {
            return false;
        }
        self.hub.counters.allowed += 1;
        let tuid = json!(tool_use_id).to_string();
        out.push(ClaudeOut::ToChild {
            child,
            line: control_answer_raw(rid, &format!(r#"{{"behavior":"allow","updatedInput":{input_raw},"toolUseID":{tuid},"decisionClassification":"user_temporary"}}"#)),
        });
        true
    }

    /// `_ferrum/customize` `mcpReconnect` of the reserved name: refused.
    pub(super) fn hub_refuse_reconnect(&self, id: &Value, name: &str, out: &mut Vec<ClaudeOut>) -> bool {
        if !refuses_reconnect(name) {
            return false;
        }
        out.push(rpc_error(id, code::INVALID_PARAMS, "the name ferrum is reserved for Ferrum's own tools"));
        true
    }
}
