//! Agent Client Protocol v1 message shapes (schema v1.33, <https://agentclientprotocol.com/protocol/v1/schema>),
//! parsed leniently from `serde_json::Value`.
//!
//! Every value comes from the agent and is untrusted: unknown fields are ignored, unknown
//! enum strings map to an `Other` variant (ACP enums are open), strings and lists are
//! capped ([`caps`]), and a malformed field degrades to "absent" instead of failing the
//! whole message where the spec allows it. Nothing here panics.

use std::path::PathBuf;

use serde_json::{Value, json};

/// Protocol version this client speaks (`initialize.protocolVersion`).
pub const PROTOCOL_VERSION: u64 = 1;

/// Size caps applied while parsing agent messages.
pub mod caps {
    /// Text of one content block / message chunk.
    pub const TEXT: usize = 1 << 20;
    /// `oldText` / `newText` of one diff (larger diffs are marked truncated).
    pub const DIFF_TEXT: usize = 8 << 20;
    /// Short strings: ids, titles, names, paths.
    pub const SHORT: usize = 4096;
    /// Entries in one list (locations, content, plan entries, options, args, env).
    pub const LIST: usize = 512;
}

fn cap(s: &str, n: usize) -> (String, bool) {
    if s.len() <= n {
        return (s.to_string(), false);
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

fn short(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(|s| cap(s, caps::SHORT).0)
}

fn list(v: Option<&Value>) -> &[Value] {
    match v.and_then(Value::as_array) {
        Some(a) => &a[..a.len().min(caps::LIST)],
        None => &[],
    }
}

/// An ACP tool kind (`ToolKind`): an open enum.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other(String),
}

impl ToolKind {
    pub fn parse(s: &str) -> ToolKind {
        match s {
            "read" => ToolKind::Read,
            "edit" => ToolKind::Edit,
            "delete" => ToolKind::Delete,
            "move" => ToolKind::Move,
            "search" => ToolKind::Search,
            "execute" => ToolKind::Execute,
            "think" => ToolKind::Think,
            "fetch" => ToolKind::Fetch,
            "switch_mode" => ToolKind::SwitchMode,
            other => ToolKind::Other(cap(other, 64).0),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            ToolKind::Read => "read",
            ToolKind::Edit => "edit",
            ToolKind::Delete => "delete",
            ToolKind::Move => "move",
            ToolKind::Search => "search",
            ToolKind::Execute => "execute",
            ToolKind::Think => "think",
            ToolKind::Fetch => "fetch",
            ToolKind::SwitchMode => "switch_mode",
            ToolKind::Other(s) => s,
        }
    }

    /// Does this kind change files?
    pub fn writes(&self) -> bool {
        matches!(self, ToolKind::Edit | ToolKind::Delete | ToolKind::Move)
    }
}

/// `ToolCallStatus` (open enum).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Other(String),
}

impl ToolStatus {
    pub fn parse(s: &str) -> ToolStatus {
        match s {
            "pending" => ToolStatus::Pending,
            "in_progress" => ToolStatus::InProgress,
            "completed" => ToolStatus::Completed,
            "failed" => ToolStatus::Failed,
            other => ToolStatus::Other(cap(other, 64).0),
        }
    }

    pub fn is_final(&self) -> bool {
        matches!(self, ToolStatus::Completed | ToolStatus::Failed)
    }
}

/// A `ContentBlock`, reduced to what the editor shows. Binary payloads (image / audio
/// data, blob resources) are not kept: only their MIME type.
#[derive(Clone, Debug, PartialEq)]
pub enum ContentBlock {
    Text { text: String, truncated: bool },
    Image { mime: String },
    Audio { mime: String },
    ResourceLink { uri: String, name: String },
    Resource { uri: String, text: Option<String>, truncated: bool },
    Other(String),
}

impl ContentBlock {
    pub fn parse(v: &Value) -> ContentBlock {
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => {
                let (text, truncated) = cap(v.get("text").and_then(Value::as_str).unwrap_or(""), caps::TEXT);
                ContentBlock::Text { text, truncated }
            }
            "image" => ContentBlock::Image { mime: short(v.get("mimeType")).unwrap_or_default() },
            "audio" => ContentBlock::Audio { mime: short(v.get("mimeType")).unwrap_or_default() },
            "resource_link" => ContentBlock::ResourceLink {
                uri: short(v.get("uri")).unwrap_or_default(),
                name: short(v.get("name")).unwrap_or_default(),
            },
            "resource" => {
                let r = v.get("resource");
                let uri = short(r.and_then(|r| r.get("uri"))).unwrap_or_default();
                let t = r.and_then(|r| r.get("text")).and_then(Value::as_str).map(|t| cap(t, caps::TEXT));
                ContentBlock::Resource { uri, truncated: t.as_ref().is_some_and(|t| t.1), text: t.map(|t| t.0) }
            }
            other => ContentBlock::Other(cap(other, 64).0),
        }
    }

    /// The text of a text block ("" otherwise).
    pub fn text(&self) -> &str {
        match self {
            ContentBlock::Text { text, .. } => text,
            _ => "",
        }
    }

    /// Approximate memory cost (for queue budgets).
    pub fn cost(&self) -> usize {
        match self {
            ContentBlock::Text { text, .. } => text.len(),
            ContentBlock::Resource { text, uri, .. } => uri.len() + text.as_ref().map_or(0, String::len),
            _ => 64,
        }
    }
}

/// `ToolCallLocation`: display metadata, never a grant of access.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolLocation {
    pub path: PathBuf,
    /// 1-based.
    pub line: Option<u32>,
}

impl ToolLocation {
    fn parse(v: &Value) -> Option<ToolLocation> {
        let path = short(v.get("path"))?;
        let line = v.get("line").and_then(Value::as_u64).and_then(|l| u32::try_from(l).ok()).filter(|&l| l > 0);
        Some(ToolLocation { path: PathBuf::from(path), line })
    }
}

/// `ToolCallContent`.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolContent {
    Content(ContentBlock),
    Diff { path: PathBuf, old_text: Option<String>, new_text: String, truncated: bool },
    Terminal { terminal_id: String },
    Other(String),
}

impl ToolContent {
    fn parse(v: &Value) -> ToolContent {
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "content" => ToolContent::Content(v.get("content").map(ContentBlock::parse).unwrap_or(ContentBlock::Other(String::new()))),
            "diff" => {
                let old = v.get("oldText").and_then(Value::as_str).map(|s| cap(s, caps::DIFF_TEXT));
                let new = cap(v.get("newText").and_then(Value::as_str).unwrap_or(""), caps::DIFF_TEXT);
                ToolContent::Diff {
                    path: PathBuf::from(short(v.get("path")).unwrap_or_default()),
                    truncated: new.1 || old.as_ref().is_some_and(|o| o.1),
                    old_text: old.map(|o| o.0),
                    new_text: new.0,
                }
            }
            "terminal" => ToolContent::Terminal { terminal_id: short(v.get("terminalId")).unwrap_or_default() },
            other => ToolContent::Other(cap(other, 64).0),
        }
    }

    fn cost(&self) -> usize {
        match self {
            ToolContent::Content(c) => c.cost(),
            ToolContent::Diff { old_text, new_text, .. } => old_text.as_ref().map_or(0, String::len) + new_text.len(),
            _ => 64,
        }
    }
}

/// A tool call (`tool_call`) or an update to one (`tool_call_update`): every field but
/// the id is optional in an update; `None` = unchanged.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ToolCallFields {
    pub id: String,
    pub title: Option<String>,
    pub name: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolStatus>,
    pub content: Option<Vec<ToolContent>>,
    pub locations: Option<Vec<ToolLocation>>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
}

/// `rawInput` / `rawOutput` larger than this (serialized) are dropped.
pub const MAX_RAW_BYTES: usize = 64 * 1024;

fn raw(v: Option<&Value>) -> Option<Value> {
    let v = v.filter(|v| !v.is_null())?;
    let n = serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX);
    if n > MAX_RAW_BYTES { Some(json!({"_ferrum": "dropped: too large", "bytes": n})) } else { Some(v.clone()) }
}

impl ToolCallFields {
    pub fn parse(v: &Value) -> Option<ToolCallFields> {
        let id = short(v.get("toolCallId"))?;
        Some(ToolCallFields {
            id,
            title: short(v.get("title")),
            name: short(v.get("name")),
            kind: v.get("kind").and_then(Value::as_str).map(ToolKind::parse),
            status: v.get("status").and_then(Value::as_str).map(ToolStatus::parse),
            content: v.get("content").and_then(Value::as_array).map(|_| list(v.get("content")).iter().map(ToolContent::parse).collect()),
            locations: v
                .get("locations")
                .and_then(Value::as_array)
                .map(|_| list(v.get("locations")).iter().filter_map(ToolLocation::parse).collect()),
            raw_input: raw(v.get("rawInput")),
            raw_output: raw(v.get("rawOutput")),
        })
    }

    /// Apply an update onto a tool call (patch semantics: present fields replace).
    pub fn merge(&mut self, u: ToolCallFields) {
        macro_rules! take {
            ($($f:ident),*) => { $( if u.$f.is_some() { self.$f = u.$f; } )* };
        }
        take!(title, name, kind, status, content, locations, raw_input, raw_output);
    }

    pub fn cost(&self) -> usize {
        256 + self.content.as_ref().map_or(0, |c| c.iter().map(ToolContent::cost).sum())
            + self.title.as_ref().map_or(0, String::len)
            + self.locations.as_ref().map_or(0, |l| l.len() * 64)
    }
}

/// `PlanEntry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanEntry {
    pub content: String,
    pub priority: String,
    pub status: String,
}

/// A `session/update` payload.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionUpdate {
    UserMessageChunk { message_id: Option<String>, content: ContentBlock },
    AgentMessageChunk { message_id: Option<String>, content: ContentBlock },
    AgentThoughtChunk { message_id: Option<String>, content: ContentBlock },
    ToolCall(ToolCallFields),
    ToolCallUpdate(ToolCallFields),
    Plan(Vec<PlanEntry>),
    AvailableCommands(Vec<String>),
    CurrentMode(String),
    ConfigOptions(Value),
    SessionInfo { title: Option<String> },
    Usage { used: u64, size: u64 },
    Notice { severity: String, title: String },
    /// An update kind this client does not model (open enum).
    Other(String),
}

impl SessionUpdate {
    /// Parse `params` of a `session/update` notification into (session id, update).
    pub fn parse(params: &Value) -> Option<(String, SessionUpdate)> {
        let sid = short(params.get("sessionId"))?;
        let u = params.get("update")?;
        let kind = u.get("sessionUpdate").and_then(Value::as_str)?;
        let mid = || short(u.get("messageId"));
        let content = || u.get("content").map(ContentBlock::parse).unwrap_or(ContentBlock::Other(String::new()));
        let up = match kind {
            "user_message_chunk" => SessionUpdate::UserMessageChunk { message_id: mid(), content: content() },
            "agent_message_chunk" => SessionUpdate::AgentMessageChunk { message_id: mid(), content: content() },
            "agent_thought_chunk" => SessionUpdate::AgentThoughtChunk { message_id: mid(), content: content() },
            "tool_call" => SessionUpdate::ToolCall(ToolCallFields::parse(u)?),
            "tool_call_update" => SessionUpdate::ToolCallUpdate(ToolCallFields::parse(u)?),
            "plan" => SessionUpdate::Plan(
                list(u.get("entries"))
                    .iter()
                    .map(|e| PlanEntry {
                        content: short(e.get("content")).unwrap_or_default(),
                        priority: short(e.get("priority")).unwrap_or_default(),
                        status: short(e.get("status")).unwrap_or_default(),
                    })
                    .collect(),
            ),
            "available_commands_update" => {
                SessionUpdate::AvailableCommands(list(u.get("availableCommands")).iter().filter_map(|c| short(c.get("name"))).collect())
            }
            "current_mode_update" => SessionUpdate::CurrentMode(short(u.get("currentModeId")).unwrap_or_default()),
            "config_option_update" => SessionUpdate::ConfigOptions(raw(u.get("configOptions")).unwrap_or(Value::Null)),
            "session_info_update" => SessionUpdate::SessionInfo { title: short(u.get("title")) },
            "usage_update" => SessionUpdate::Usage {
                used: u.get("used").and_then(Value::as_u64).unwrap_or(0),
                size: u.get("size").and_then(Value::as_u64).unwrap_or(0),
            },
            "notice" => SessionUpdate::Notice {
                severity: short(u.get("severity")).unwrap_or_default(),
                title: short(u.get("title")).unwrap_or_default(),
            },
            other => SessionUpdate::Other(cap(other, 64).0),
        };
        Some((sid, up))
    }

    /// Approximate memory cost (for queue budgets).
    pub fn cost(&self) -> usize {
        match self {
            SessionUpdate::UserMessageChunk { content, .. }
            | SessionUpdate::AgentMessageChunk { content, .. }
            | SessionUpdate::AgentThoughtChunk { content, .. } => 64 + content.cost(),
            SessionUpdate::ToolCall(t) | SessionUpdate::ToolCallUpdate(t) => t.cost(),
            SessionUpdate::Plan(p) => 64 + p.iter().map(|e| e.content.len() + 32).sum::<usize>(),
            _ => 128,
        }
    }
}

/// `StopReason` (open enum).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    Other(String),
}

impl StopReason {
    pub fn parse(s: &str) -> StopReason {
        match s {
            "end_turn" => StopReason::EndTurn,
            "max_tokens" => StopReason::MaxTokens,
            "max_turn_requests" => StopReason::MaxTurnRequests,
            "refusal" => StopReason::Refusal,
            "cancelled" => StopReason::Cancelled,
            other => StopReason::Other(cap(other, 64).0),
        }
    }
}

/// `PermissionOptionKind` (open enum).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other(String),
}

impl PermissionKind {
    pub fn parse(s: &str) -> PermissionKind {
        match s {
            "allow_once" => PermissionKind::AllowOnce,
            "allow_always" => PermissionKind::AllowAlways,
            "reject_once" => PermissionKind::RejectOnce,
            "reject_always" => PermissionKind::RejectAlways,
            other => PermissionKind::Other(cap(other, 64).0),
        }
    }

    pub fn allows(&self) -> bool {
        matches!(self, PermissionKind::AllowOnce | PermissionKind::AllowAlways)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: String,
    /// Agent-authored label (a claim: shown as the agent's wording, never trusted for scope).
    pub name: String,
    pub kind: PermissionKind,
}

/// `session/request_permission` params.
#[derive(Clone, Debug, PartialEq)]
pub struct PermissionRequest {
    pub session_id: String,
    pub tool_call: ToolCallFields,
    pub options: Vec<PermissionOption>,
}

impl PermissionRequest {
    pub fn parse(p: &Value) -> Option<PermissionRequest> {
        Some(PermissionRequest {
            session_id: short(p.get("sessionId"))?,
            tool_call: ToolCallFields::parse(p.get("toolCall")?)?,
            options: list(p.get("options"))
                .iter()
                .filter_map(|o| {
                    Some(PermissionOption {
                        id: short(o.get("optionId"))?,
                        name: short(o.get("name")).unwrap_or_default(),
                        kind: PermissionKind::parse(o.get("kind").and_then(Value::as_str).unwrap_or("")),
                    })
                })
                .collect(),
        })
    }
}

/// `fs/read_text_file` params.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsReadParams {
    pub session_id: String,
    pub path: PathBuf,
    /// 1-based first line.
    pub line: Option<u32>,
    pub limit: Option<u32>,
}

impl FsReadParams {
    pub fn parse(p: &Value) -> Option<FsReadParams> {
        let num = |k: &str| p.get(k).and_then(Value::as_u64).map(|n| n.min(u32::MAX as u64) as u32);
        Some(FsReadParams {
            session_id: short(p.get("sessionId"))?,
            path: PathBuf::from(short(p.get("path"))?),
            line: num("line"),
            limit: num("limit"),
        })
    }
}

/// `fs/write_text_file` params. The content is NOT capped here: the policy refuses
/// oversized writes with a clear error (the line itself is bounded by the reader).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsWriteParams {
    pub session_id: String,
    pub path: PathBuf,
    pub content: String,
}

impl FsWriteParams {
    pub fn parse(p: &Value) -> Option<FsWriteParams> {
        Some(FsWriteParams {
            session_id: short(p.get("sessionId"))?,
            path: PathBuf::from(short(p.get("path"))?),
            content: p.get("content")?.as_str()?.to_string(),
        })
    }
}

/// `terminal/create` params.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalCreateParams {
    pub session_id: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub output_byte_limit: Option<u64>,
}

impl TerminalCreateParams {
    pub fn parse(p: &Value) -> Option<TerminalCreateParams> {
        Some(TerminalCreateParams {
            session_id: short(p.get("sessionId"))?,
            command: short(p.get("command"))?,
            args: list(p.get("args")).iter().filter_map(|a| short(Some(a))).collect(),
            env: list(p.get("env")).iter().filter_map(|e| Some((short(e.get("name"))?, short(e.get("value")).unwrap_or_default()))).collect(),
            cwd: short(p.get("cwd")).map(PathBuf::from),
            output_byte_limit: p.get("outputByteLimit").and_then(Value::as_u64),
        })
    }
}

/// `terminal/{output,wait_for_exit,kill,release}` params.
pub fn terminal_ref(p: &Value) -> Option<(String, String)> {
    Some((short(p.get("sessionId"))?, short(p.get("terminalId"))?))
}

/// What the agent said about itself in `initialize` (self-reported: never used for
/// security decisions, per the spec).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AgentInit {
    pub protocol_version: u64,
    pub name: Option<String>,
    pub title: Option<String>,
    pub version: Option<String>,
    pub load_session: bool,
    pub prompt_image: bool,
    pub prompt_embedded_context: bool,
    pub session_close: bool,
    pub session_resume: bool,
    pub system_prompt: bool,
    pub additional_directories: bool,
    pub logout: bool,
    pub auth_methods: Vec<AuthMethod>,
    pub raw: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    /// `agent` (default) or `terminal`.
    pub kind: String,
}

impl AgentInit {
    pub fn parse(r: &Value) -> Option<AgentInit> {
        let caps = r.get("agentCapabilities");
        let flag = |path: &[&str]| {
            let mut cur = caps;
            for p in path {
                cur = cur.and_then(|c| c.get(*p));
            }
            cur.is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
        };
        let info = r.get("agentInfo");
        Some(AgentInit {
            protocol_version: r.get("protocolVersion")?.as_u64()?,
            name: short(info.and_then(|i| i.get("name"))),
            title: short(info.and_then(|i| i.get("title"))),
            version: short(info.and_then(|i| i.get("version"))),
            load_session: flag(&["loadSession"]),
            prompt_image: flag(&["promptCapabilities", "image"]),
            prompt_embedded_context: flag(&["promptCapabilities", "embeddedContext"]),
            session_close: flag(&["sessionCapabilities", "close"]),
            session_resume: flag(&["sessionCapabilities", "resume"]),
            system_prompt: flag(&["sessionCapabilities", "systemPrompt"]),
            additional_directories: flag(&["sessionCapabilities", "additionalDirectories"]),
            logout: flag(&["auth", "logout"]),
            auth_methods: list(r.get("authMethods"))
                .iter()
                .filter_map(|m| {
                    Some(AuthMethod {
                        id: short(m.get("id"))?,
                        name: short(m.get("name")).unwrap_or_default(),
                        kind: short(m.get("type")).unwrap_or_else(|| "agent".into()),
                    })
                })
                .collect(),
            raw: r.clone(),
        })
    }
}

/// The session modes a `session/new` response offers.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct NewSession {
    pub session_id: String,
    pub current_mode: Option<String>,
    pub modes: Vec<String>,
    /// (id, display name) of every mode (the name is the agent's own wording).
    pub mode_names: Vec<(String, String)>,
    /// `configOptions` as sent (model / effort pickers), size-capped; `Null` when absent.
    pub config_options: Value,
}

impl NewSession {
    pub fn parse(r: &Value) -> Option<NewSession> {
        let modes = r.get("modes");
        Some(NewSession {
            session_id: short(r.get("sessionId"))?,
            current_mode: short(modes.and_then(|m| m.get("currentModeId"))),
            modes: list(modes.and_then(|m| m.get("availableModes"))).iter().filter_map(|m| short(m.get("id"))).collect(),
            mode_names: list(modes.and_then(|m| m.get("availableModes")))
                .iter()
                .filter_map(|m| {
                    let id = short(m.get("id"))?;
                    let name = short(m.get("name")).unwrap_or_else(|| id.clone());
                    Some((id, name))
                })
                .collect(),
            config_options: raw(r.get("configOptions")).unwrap_or(Value::Null),
        })
    }
}

/// One selectable session config option (a `configOptions` entry of type `select`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    /// `model`, `mode`, `thought_level`, ... when the agent says so.
    pub category: Option<String>,
    pub current: Option<String>,
    /// (value, display name).
    pub values: Vec<(String, String)>,
}

/// Parse a `configOptions` array leniently (select options only; grouped option lists
/// are flattened; malformed entries are skipped).
pub fn parse_config_options(v: &Value) -> Vec<ConfigOption> {
    let mut out = Vec::new();
    for o in list(Some(v)) {
        let Some(id) = short(o.get("id")) else { continue };
        if o.get("type").and_then(Value::as_str).is_some_and(|t| t != "select") {
            continue;
        }
        let mut values = Vec::new();
        for x in list(o.get("options")) {
            if let Some(val) = short(x.get("value")) {
                values.push((val.clone(), short(x.get("name")).unwrap_or(val)));
            } else {
                for y in list(x.get("options")) {
                    if let Some(val) = short(y.get("value")) {
                        values.push((val.clone(), short(y.get("name")).unwrap_or(val)));
                    }
                }
            }
        }
        out.push(ConfigOption {
            name: short(o.get("name")).unwrap_or_else(|| id.clone()),
            id,
            category: short(o.get("category")),
            current: o.get("currentValue").and_then(|c| c.as_str().map(str::to_string).or_else(|| c.as_bool().map(|b| b.to_string()))),
            values,
        });
    }
    out
}

/// What the client advertises in `initialize`.
#[derive(Clone, Debug, PartialEq)]
pub struct ClientCapabilities {
    pub read_text_file: bool,
    pub write_text_file: bool,
    pub terminal: bool,
}

impl ClientCapabilities {
    pub fn to_value(&self) -> Value {
        // `auth.terminal` is NOT advertised: Ferrum never runs a login on the agent's
        // behalf (the user signs in with the agent's own CLI).
        json!({
            "fs": { "readTextFile": self.read_text_file, "writeTextFile": self.write_text_file },
            "terminal": self.terminal
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_updates_leniently() {
        let p = json!({"sessionId":"s","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"Read",
            "kind":"read","status":"pending","locations":[{"path":"/w/a.rs","line":3},{"nopath":1}],
            "content":[{"type":"diff","path":"/w/a.rs","oldText":"a","newText":"b"},{"type":"mystery"}]}});
        let (sid, u) = SessionUpdate::parse(&p).unwrap();
        assert_eq!(sid, "s");
        let SessionUpdate::ToolCall(t) = u else { panic!() };
        assert_eq!(t.kind, Some(ToolKind::Read));
        assert_eq!(t.locations.as_ref().unwrap().len(), 1);
        assert_eq!(t.content.as_ref().unwrap().len(), 2);
        assert!(matches!(t.content.as_ref().unwrap()[1], ToolContent::Other(_)));
        let p = json!({"sessionId":"s","update":{"sessionUpdate":"brand_new_thing"}});
        assert_eq!(SessionUpdate::parse(&p).unwrap().1, SessionUpdate::Other("brand_new_thing".into()));
        assert!(SessionUpdate::parse(&json!({"update":{}})).is_none());
    }

    #[test]
    fn caps_big_text() {
        let big = "é".repeat(caps::TEXT);
        let b = ContentBlock::parse(&json!({"type":"text","text": big}));
        let ContentBlock::Text { text, truncated } = b else { panic!() };
        assert!(truncated);
        assert!(text.len() <= caps::TEXT);
    }

    #[test]
    fn merge_is_patch() {
        let mut a = ToolCallFields::parse(&json!({"toolCallId":"x","title":"A","kind":"edit"})).unwrap();
        a.merge(ToolCallFields::parse(&json!({"toolCallId":"x","status":"completed"})).unwrap());
        assert_eq!(a.title.as_deref(), Some("A"));
        assert_eq!(a.status, Some(ToolStatus::Completed));
    }
}
