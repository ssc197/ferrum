//! Agent Client Protocol v1 message shapes (schema v1.33, <https://agentclientprotocol.com/protocol/v1/schema>),
//! parsed leniently from `serde_json::Value`.
//!
//! Every value comes from the agent and is untrusted: unknown fields are ignored, unknown
//! enum strings map to an `Other` variant (ACP enums are open), strings and lists are
//! capped ([`caps`]), and a malformed field degrades to "absent" instead of failing the
//! whole message where the spec allows it. Nothing here panics.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::subagent::SubagentInfo;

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

/// Longest suggested next message taken, in characters.
const SUGGESTION_MAX: usize = 200;

/// A suggested next message as it is shown and, if the user takes it, typed: exactly one
/// plain line. A longer one, one of several lines or one with hidden characters is not taken
/// (never cut or altered: what is shown is what would be sent).
fn suggestion(t: &str) -> Option<String> {
    let t = t.trim();
    (!t.is_empty() && t.chars().count() <= SUGGESTION_MAX && crate::policy::reveal(t) == t).then(|| t.to_string())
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

/// A string that decides what is allowed or what runs (a path, a command, an argument):
/// never cut. Longer than [`caps::SHORT`] = `Err` (the request is refused, not truncated).
fn exact(v: Option<&Value>, what: &str) -> Result<Option<String>, String> {
    match v.and_then(Value::as_str) {
        Some(s) if s.len() > caps::SHORT => Err(format!("{what} is longer than {} bytes ({} bytes)", caps::SHORT, s.len())),
        Some(s) => Ok(Some(s.to_string())),
        None => Ok(None),
    }
}

/// A list whose every entry matters to a decision: never cut. More than [`caps::LIST`]
/// entries = `Err` (refused).
fn list_all<'a>(v: Option<&'a Value>, what: &str) -> Result<&'a [Value], String> {
    match v.and_then(Value::as_array) {
        Some(a) if a.len() > caps::LIST => Err(format!("{} {what} (more than {} Ferrum checks)", a.len(), caps::LIST)),
        Some(a) => Ok(a),
        None => Ok(&[]),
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
    fn parse(v: &Value, refused: &mut Option<String>) -> Option<ToolLocation> {
        let path = match exact(v.get("path"), "a location's path") {
            Ok(p) => p?,
            Err(e) => {
                refused.get_or_insert(e);
                return None;
            }
        };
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
    fn parse(v: &Value, refused: &mut Option<String>) -> ToolContent {
        match v.get("type").and_then(Value::as_str).unwrap_or("") {
            "content" => ToolContent::Content(v.get("content").map(ContentBlock::parse).unwrap_or(ContentBlock::Other(String::new()))),
            "diff" => {
                let old = v.get("oldText").and_then(Value::as_str).map(|s| cap(s, caps::DIFF_TEXT));
                let new = cap(v.get("newText").and_then(Value::as_str).unwrap_or(""), caps::DIFF_TEXT);
                let path = exact(v.get("path"), "a diff's path").unwrap_or_else(|e| {
                    refused.get_or_insert(e);
                    None
                });
                let truncated = new.1 || old.as_ref().is_some_and(|o| o.1);
                if truncated {
                    refused.get_or_insert(format!("a diff is larger than {} MiB (Ferrum would show and check only part of it)", caps::DIFF_TEXT >> 20));
                }
                ToolContent::Diff {
                    path: PathBuf::from(path.unwrap_or_default()),
                    truncated,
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
    /// The tool call that started the subagent this call belongs to
    /// (`_meta.claudeCode.parentToolUseId`). Sticky across updates.
    pub parent: Option<String>,
    /// This call starts a subagent (`_meta.ferrum.subagent`); a later update patches it.
    pub subagent: Option<Box<SubagentInfo>>,
    /// Something that decides what the call does exceeded a parse bound (more than
    /// [`caps::LIST`] locations or content items, a path over [`caps::SHORT`] bytes, a diff
    /// over [`caps::DIFF_TEXT`], a `rawInput` over [`MAX_RAW_BYTES`]): Ferrum could not
    /// check all of it, so a permission request for this call is refused with this reason
    /// (never a card that shows a part). Sticky across updates.
    pub refused: Option<String>,
}

/// `rawInput` / `rawOutput` larger than this (serialized) are dropped.
pub const MAX_RAW_BYTES: usize = 64 * 1024;

/// `_meta.claudeCode.parentToolUseId` of an update: the launching call of the subagent the
/// update belongs to (`None`: the main agent's, or a malformed member).
fn parent_of(u: &Value) -> Option<String> {
    short(u.pointer("/_meta/claudeCode/parentToolUseId")).filter(|p| !p.is_empty())
}

fn raw(v: Option<&Value>) -> Option<Value> {
    let v = v.filter(|v| !v.is_null())?;
    let n = serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX);
    if n > MAX_RAW_BYTES { Some(json!({"_ferrum": "dropped: too large", "bytes": n})) } else { Some(v.clone()) }
}

impl ToolCallFields {
    pub fn parse(v: &Value) -> Option<ToolCallFields> {
        let id = short(v.get("toolCallId"))?;
        let mut refused = None;
        let mut all = |key: &str, what: &str| -> &[Value] {
            list_all(v.get(key), what).unwrap_or_else(|e| {
                refused.get_or_insert(e);
                &[]
            })
        };
        let content_v = all("content", "content items");
        let locations_v = all("locations", "locations");
        let mut refused2 = None;
        let content = v.get("content").and_then(Value::as_array).map(|_| content_v.iter().map(|c| ToolContent::parse(c, &mut refused2)).collect());
        let locations = v.get("locations").and_then(Value::as_array).map(|_| locations_v.iter().filter_map(|l| ToolLocation::parse(l, &mut refused2)).collect());
        let raw_input = raw(v.get("rawInput"));
        if raw_input.as_ref().is_some_and(|r| r.get("_ferrum").is_some()) {
            refused2.get_or_insert(format!("its input is larger than {} KiB (Ferrum would show and check only part of it)", MAX_RAW_BYTES >> 10));
        }
        Some(ToolCallFields {
            id,
            title: short(v.get("title")),
            name: short(v.get("name")),
            kind: v.get("kind").and_then(Value::as_str).map(ToolKind::parse),
            status: v.get("status").and_then(Value::as_str).map(ToolStatus::parse),
            content,
            locations,
            raw_input,
            raw_output: raw(v.get("rawOutput")),
            parent: parent_of(v),
            subagent: v.pointer("/_meta/ferrum/subagent").and_then(SubagentInfo::parse).map(Box::new),
            refused: refused.or(refused2),
        })
    }

    /// Apply an update onto a tool call (patch semantics: present fields replace).
    pub fn merge(&mut self, u: ToolCallFields) {
        macro_rules! take {
            ($($f:ident),*) => { $( if u.$f.is_some() { self.$f = u.$f; } )* };
        }
        if self.refused.is_none() {
            self.refused = u.refused.clone();
        }
        take!(title, name, kind, status, content, locations, raw_input, raw_output, parent);
        match (&mut self.subagent, u.subagent) {
            (Some(mine), Some(theirs)) => mine.merge(*theirs),
            (None, Some(theirs)) => self.subagent = Some(theirs),
            _ => {}
        }
    }

    pub fn cost(&self) -> usize {
        256 + self.content.as_ref().map_or(0, |c| c.iter().map(ToolContent::cost).sum())
            + self.title.as_ref().map_or(0, String::len)
            + self.locations.as_ref().map_or(0, |l| l.len() * 64)
            + self.subagent.as_deref().map_or(0, SubagentInfo::cost)
    }
}

/// `PlanEntry`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanEntry {
    pub content: String,
    pub priority: String,
    pub status: String,
}

/// A slash command an agent reports (`available_commands_update`). `skill` / `project`
/// come from Ferrum's own bridges (`_meta.ferrum.kind == "skill"`, `_meta.ferrum.project`:
/// a project-scope item, listed only while the folder's "Load this project's skills" is on).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentCommand {
    pub name: String,
    pub description: String,
    pub hint: String,
    pub skill: bool,
    pub project: bool,
}

/// A `session/update` payload.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionUpdate {
    UserMessageChunk { message_id: Option<String>, content: ContentBlock },
    /// `parent`: the launching tool call of the subagent whose text this is
    /// (`_meta.claudeCode.parentToolUseId`); `None`: the main agent's.
    AgentMessageChunk { message_id: Option<String>, parent: Option<String>, content: ContentBlock },
    AgentThoughtChunk { message_id: Option<String>, parent: Option<String>, content: ContentBlock },
    ToolCall(ToolCallFields),
    ToolCallUpdate(ToolCallFields),
    Plan(Vec<PlanEntry>),
    /// Each slash command / skill the agent reports (untrusted text: sanitise before use).
    AvailableCommands(Vec<AgentCommand>),
    /// Ferrum's own update from the bridges: the MCP servers the agent reports (name,
    /// status: connected / failed / pending / ..., error text).
    McpStatus(Vec<(String, String, String)>),
    CurrentMode(String),
    ConfigOptions(Value),
    SessionInfo { title: Option<String> },
    Usage { used: u64, size: u64 },
    /// Ferrum's own update from the Claude Code bridge: a suggested next message (untrusted
    /// text; `None`: not one plain line of a sensible length).
    PromptSuggestion(Option<String>),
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
            "agent_message_chunk" => SessionUpdate::AgentMessageChunk { message_id: mid(), parent: parent_of(u), content: content() },
            "agent_thought_chunk" => SessionUpdate::AgentThoughtChunk { message_id: mid(), parent: parent_of(u), content: content() },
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
                SessionUpdate::AvailableCommands(
                    list(u.get("availableCommands"))
                        .iter()
                        .filter_map(|c| {
                            Some(AgentCommand {
                                name: short(c.get("name"))?,
                                description: short(c.get("description")).unwrap_or_default(),
                                hint: short(c.pointer("/input/hint")).unwrap_or_default(),
                                skill: c.pointer("/_meta/ferrum/kind").and_then(Value::as_str) == Some("skill"),
                                project: c.pointer("/_meta/ferrum/project").and_then(Value::as_bool) == Some(true),
                            })
                        })
                        .collect(),
                )
            }
            "ferrum_mcp_status" => {
                SessionUpdate::McpStatus(
                    list(u.get("servers"))
                        .iter()
                        .filter_map(|c| Some((short(c.get("name"))?, short(c.get("status")).unwrap_or_default(), short(c.get("error")).unwrap_or_default())))
                        .collect(),
                )
            }
            "current_mode_update" => SessionUpdate::CurrentMode(short(u.get("currentModeId")).unwrap_or_default()),
            "config_option_update" => SessionUpdate::ConfigOptions(raw(u.get("configOptions")).unwrap_or(Value::Null)),
            "session_info_update" => SessionUpdate::SessionInfo { title: short(u.get("title")) },
            "usage_update" => SessionUpdate::Usage {
                used: u.get("used").and_then(Value::as_u64).unwrap_or(0),
                size: u.get("size").and_then(Value::as_u64).unwrap_or(0),
            },
            "ferrum_prompt_suggestion" => SessionUpdate::PromptSuggestion(u.get("text").and_then(Value::as_str).and_then(suggestion)),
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

/// One option of an [`AskedQuestion`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AskedOption {
    pub label: String,
    pub description: String,
}

/// One question of a `_ferrum/ask_questions` request (the agent's own words).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AskedQuestion {
    pub question: String,
    pub header: String,
    pub multi: bool,
    pub options: Vec<AskedOption>,
}

/// `_ferrum/ask_questions` params: an agent asks the user multiple-choice questions (an
/// ACP extension method; Claude Code's `AskUserQuestion`). The answer is
/// `{"outcome":{"outcome":"answered","answers":[{"selected":[<label>...],"other":<text>}...]}}`
/// (one entry per question, in order) or an outcome of `declined` / `cancelled`.
#[derive(Clone, Debug, PartialEq)]
pub struct QuestionRequest {
    pub session_id: String,
    pub tool_call_id: String,
    pub questions: Vec<AskedQuestion>,
}

pub const MAX_ASKED_QUESTIONS: usize = 8;
pub const MAX_ASKED_OPTIONS: usize = 16;
const MAX_ASKED_TEXT: usize = 4096;

impl QuestionRequest {
    /// Strict: a question that does not parse in full is not shown at all (the request is
    /// refused), never shown cut.
    pub fn parse(p: &Value) -> Option<QuestionRequest> {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| s.len() <= MAX_ASKED_TEXT).map(str::to_string);
        let qs = p.get("questions")?.as_array().filter(|a| !a.is_empty() && a.len() <= MAX_ASKED_QUESTIONS)?;
        let mut questions = Vec::new();
        for q in qs {
            let opts = q.get("options")?.as_array().filter(|a| !a.is_empty() && a.len() <= MAX_ASKED_OPTIONS)?;
            let mut options = Vec::new();
            for o in opts {
                let label = text(o.get("label")).filter(|l| !l.trim().is_empty())?;
                if options.iter().any(|x: &AskedOption| x.label == label) {
                    return None;
                }
                options.push(AskedOption { label, description: text(o.get("description")).unwrap_or_default() });
            }
            questions.push(AskedQuestion {
                question: text(q.get("question")).filter(|t| !t.trim().is_empty())?,
                header: text(q.get("header")).unwrap_or_default(),
                multi: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                options,
            });
        }
        Some(QuestionRequest { session_id: short(p.get("sessionId"))?, tool_call_id: short(p.pointer("/toolCall/toolCallId"))?, questions })
    }
}

/// The user's answer to one question: the labels ticked and their own text.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct QuestionAnswer {
    pub selected: Vec<String>,
    pub other: Option<String>,
}

/// The ACP extension request that carries one MCP message between an agent and a server
/// Ferrum hosts: `{sessionId, server, message}`, answered
/// `{"message": <MCP response>}`.
pub const MCP_METHOD: &str = "_ferrum/mcp";

/// The largest MCP message carried, in its compact JSON form.
pub const MAX_MCP_MESSAGE: usize = 2 << 20;

/// The longest raw `_ferrum/mcp` line read: [`MAX_MCP_MESSAGE`] plus room for the envelope
/// (`sessionId`, `server`, the ids, escaped). A longer one is refused from its size, before
/// it is parsed ([`mcp_line_over`]).
pub const MAX_MCP_LINE: usize = MAX_MCP_MESSAGE + (32 << 10);

/// Is `line` a `_ferrum/mcp` request longer than [`MAX_MCP_LINE`]? `Some(id)` (the request's
/// id, if it has a usable one) when it is. Found by a scan of the top-level members that
/// builds nothing and recurses nowhere, so a line no parser would take is still answered.
/// Fail closed: any top-level `method` member naming [`MCP_METHOD`] counts.
pub(crate) fn mcp_line_over(line: &[u8]) -> Option<Option<crate::jsonrpc::Id>> {
    if line.len() <= MAX_MCP_LINE {
        return None;
    }
    let (mut mcp, mut id) = (false, None);
    scan_members(line, |key, value| {
        match small_string(key).as_deref() {
            Some("method") => mcp |= small_string(value).as_deref() == Some(MCP_METHOD),
            Some("id") if value.len() <= 8 * crate::jsonrpc::MAX_ID_LEN => {
                id = match serde_json::from_slice::<Value>(value) {
                    Ok(Value::Number(n)) => n.as_i64().map(crate::jsonrpc::Id::Num),
                    Ok(Value::String(s)) if s.len() <= crate::jsonrpc::MAX_ID_LEN => Some(crate::jsonrpc::Id::Str(s)),
                    _ => None,
                }
            }
            _ => {}
        }
    });
    mcp.then_some(id)
}

/// A JSON string token of at most a few hundred bytes, decoded (escapes included).
fn small_string(raw: &[u8]) -> Option<String> {
    (raw.len() <= 512 && raw.first() == Some(&b'"')).then(|| serde_json::from_slice::<String>(raw).ok()).flatten()
}

/// Call `f(key, value)` with the raw bytes of each member of the top-level object in `b`;
/// stops at the first thing that is not well formed.
fn scan_members(b: &[u8], mut f: impl FnMut(&[u8], &[u8])) {
    let ws = |mut i: usize| {
        while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        }
        i
    };
    let mut i = ws(0);
    if b.get(i) != Some(&b'{') {
        return;
    }
    i += 1;
    loop {
        i = ws(i);
        if b.get(i) != Some(&b'"') {
            return;
        }
        let Some(k) = skip_string(b, i) else { return };
        let key = &b[i..k];
        i = ws(k);
        if b.get(i) != Some(&b':') {
            return;
        }
        let v = ws(i + 1);
        let Some(e) = skip_value(b, v) else { return };
        f(key, &b[v..e]);
        i = ws(e);
        match b.get(i) {
            Some(b',') => i += 1,
            _ => return,
        }
    }
}

/// The end of the string token starting at `b[i] == '"'`.
fn skip_string(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// The end of the value starting at `b[i]` (nesting counted, not recursed).
fn skip_value(b: &[u8], i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => skip_string(b, i),
        b'{' | b'[' => {
            let (mut depth, mut j) = (0usize, i);
            while j < b.len() {
                match b[j] {
                    b'"' => {
                        j = skip_string(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            None
        }
        _ => {
            let mut j = i;
            while j < b.len() && !matches!(b[j], b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                j += 1;
            }
            (j > i).then_some(j)
        }
    }
}

/// `_ferrum/mcp` params. Strict: anything over a bound or of the wrong shape is refused,
/// never cut.
#[derive(Clone, Debug, PartialEq)]
pub struct McpRequest {
    pub session_id: String,
    pub server: String,
    /// `toolUseId`: the Claude bridge's pairing of this call with the
    /// CLI's `tool_use` (never the CLI's own word). Optional: absent from an older bridge and
    /// for a call the bridge could not pair.
    pub tool_use: Option<String>,
    pub message: Value,
}

impl McpRequest {
    /// `server` is `[a-z0-9_-]{1,64}`; `message` is an object of at most
    /// [`MAX_MCP_MESSAGE`] bytes in compact JSON; `toolUseId`, when present, a non-empty string
    /// of at most [`caps::SHORT`] bytes.
    pub fn parse(p: &Value) -> Option<McpRequest> {
        let session_id = p.get("sessionId")?.as_str().filter(|s| !s.is_empty() && s.len() <= caps::SHORT)?;
        let server = p.get("server")?.as_str().filter(|s| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-'))?;
        let message = p.get("message").filter(|m| m.is_object())?;
        if compact_len(message, MAX_MCP_MESSAGE)? > MAX_MCP_MESSAGE {
            return None;
        }
        // absent: an older bridge, or no pairing; anything but a short non-empty string refuses
        let tool_use = match p.get("toolUseId") {
            None => None,
            Some(v) => Some(v.as_str().filter(|s| !s.is_empty() && s.len() <= caps::SHORT)?.to_string()),
        };
        Some(McpRequest { session_id: session_id.into(), server: server.into(), tool_use, message: message.clone() })
    }
}

/// The length of `v` in compact JSON, counted without building it; stops counting (and
/// answers more than `max`) once past `max`. `None` if it cannot be written.
pub(crate) fn compact_len(v: &Value, max: usize) -> Option<usize> {
    struct Count(usize, usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            if self.0 > self.1 {
                return Err(std::io::Error::other("over"));
            }
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0, max);
    match serde_json::to_writer(&mut c, v) {
        Ok(()) => Some(c.0),
        Err(_) if c.0 > max => Some(c.0),
        Err(_) => None,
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
            path: PathBuf::from(exact(p.get("path"), "path").ok()??),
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
            path: PathBuf::from(exact(p.get("path"), "path").ok()??),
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
    /// The exact argv / environment or nothing: an argument, variable or path over the
    /// bounds, more than [`caps::LIST`] of them, or a non-string entry makes the request
    /// invalid (it is refused, never run with a part of it).
    pub fn parse(p: &Value) -> Option<TerminalCreateParams> {
        let args = list_all(p.get("args"), "arguments").ok()?.iter().map(|a| a.as_str().filter(|s| s.len() <= caps::SHORT).map(str::to_string)).collect::<Option<Vec<_>>>()?;
        let env = list_all(p.get("env"), "environment variables")
            .ok()?
            .iter()
            .map(|e| Some((exact(e.get("name"), "name").ok()??, exact(e.get("value"), "value").ok()?.unwrap_or_default())))
            .collect::<Option<Vec<_>>>()?;
        Some(TerminalCreateParams {
            session_id: short(p.get("sessionId"))?,
            command: exact(p.get("command"), "command").ok()??,
            args,
            env,
            cwd: exact(p.get("cwd"), "cwd").ok()?.map(PathBuf::from),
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
    /// The version of the program that listed the values (`_meta.ferrum.programVersion`, from
    /// Ferrum's own bridges).
    pub program_version: Option<String>,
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
            program_version: short(o.pointer("/_meta/ferrum/programVersion")),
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

    /// Nothing that decides a permission or what runs is cut at parse time.
    #[test]
    fn deciding_lists_and_strings_over_the_bounds_refuse_instead_of_truncating() {
        let locs: Vec<Value> = (0..=caps::LIST).map(|i| json!({"path": format!("/w/f{i}")})).collect();
        let t = ToolCallFields::parse(&json!({"toolCallId": "t", "locations": locs})).unwrap();
        assert!(t.refused.as_deref().is_some_and(|r| r.contains("513 locations")), "{:?}", t.refused);
        let ok: Vec<Value> = (0..caps::LIST).map(|i| json!({"path": format!("/w/f{i}")})).collect();
        assert!(ToolCallFields::parse(&json!({"toolCallId": "t", "locations": ok})).unwrap().refused.is_none());
        let long = "x".repeat(caps::SHORT + 1);
        assert!(ToolCallFields::parse(&json!({"toolCallId": "t", "content": [{"type": "diff", "path": long, "newText": "y"}]})).unwrap().refused.is_some());
        assert!(ToolCallFields::parse(&json!({"toolCallId": "t", "rawInput": {"command": "y".repeat(MAX_RAW_BYTES)}})).unwrap().refused.is_some());
        // sticky across updates
        let mut base = ToolCallFields::parse(&json!({"toolCallId": "t", "locations": locs})).unwrap();
        base.merge(ToolCallFields::parse(&json!({"toolCallId": "t", "title": "x"})).unwrap());
        assert!(base.refused.is_some());
        // a terminal is run with its exact argv or not at all
        let args: Vec<Value> = (0..=caps::LIST).map(|i| json!(format!("a{i}"))).collect();
        assert!(TerminalCreateParams::parse(&json!({"sessionId": "s", "command": "ls", "args": args})).is_none());
        assert!(TerminalCreateParams::parse(&json!({"sessionId": "s", "command": "ls", "args": ["-l", 3]})).is_none());
        assert!(TerminalCreateParams::parse(&json!({"sessionId": "s", "command": long.clone()})).is_none());
        assert!(TerminalCreateParams::parse(&json!({"sessionId": "s", "command": "ls", "env": [{"name": "A", "value": long}]})).is_none());
        assert_eq!(TerminalCreateParams::parse(&json!({"sessionId": "s", "command": "ls", "args": ["-l"]})).unwrap().args, vec!["-l".to_string()]);
        assert!(FsWriteParams::parse(&json!({"sessionId": "s", "path": "x".repeat(caps::SHORT + 1), "content": ""})).is_none());
    }

    /// The subagent members of `_meta`: the parent link on tool calls and chunks, the marker
    /// on a launching call; both stay when a later update does not name them, and anything
    /// malformed is as if absent.
    #[test]
    fn subagent_members_are_read_from_meta_and_stay_on_merge() {
        use crate::subagent::SubagentState;
        let mut launch = ToolCallFields::parse(&json!({"toolCallId":"task1","title":"Subagent: look","_meta":{"ferrum":{"subagent":{"state":"running","description":"look","startedMs":7}}}})).unwrap();
        assert_eq!(launch.parent, None);
        assert_eq!(launch.subagent.as_ref().unwrap().state, Some(SubagentState::Running));
        launch.merge(ToolCallFields::parse(&json!({"toolCallId":"task1","status":"completed"})).unwrap());
        assert_eq!(launch.subagent.as_ref().unwrap().description.as_deref(), Some("look"), "an update without the marker keeps it");
        launch.merge(ToolCallFields::parse(&json!({"toolCallId":"task1","_meta":{"ferrum":{"subagent":{"state":"done","endedMs":9}}}})).unwrap());
        let i = launch.subagent.as_ref().unwrap();
        assert_eq!((i.state, i.started_ms, i.ended_ms, i.description.as_deref()), (Some(SubagentState::Done), Some(7), Some(9), Some("look")));
        let mut child = ToolCallFields::parse(&json!({"toolCallId":"c1","title":"Read a","_meta":{"claudeCode":{"parentToolUseId":"task1"}}})).unwrap();
        assert_eq!(child.parent.as_deref(), Some("task1"));
        assert_eq!(child.subagent, None);
        child.merge(ToolCallFields::parse(&json!({"toolCallId":"c1","status":"completed"})).unwrap());
        assert_eq!(child.parent.as_deref(), Some("task1"), "sticky");
        // a link added by a later update
        let mut late = ToolCallFields::parse(&json!({"toolCallId":"c2","title":"Edit b"})).unwrap();
        late.merge(ToolCallFields::parse(&json!({"toolCallId":"c2","_meta":{"claudeCode":{"parentToolUseId":"task1"}}})).unwrap());
        assert_eq!(late.parent.as_deref(), Some("task1"));
        for bad in [json!({"claudeCode":{"parentToolUseId":7}}), json!({"claudeCode":"x","ferrum":{"subagent":"running"}}), json!([1]), json!({"claudeCode":{"parentToolUseId":""}})] {
            let t = ToolCallFields::parse(&json!({"toolCallId":"x","_meta":bad})).unwrap();
            assert_eq!((t.parent, t.subagent), (None, None));
        }
        let chunk = |kind: &str, meta: Value| SessionUpdate::parse(&json!({"sessionId":"s","update":{"sessionUpdate":kind,"messageId":"m","content":{"type":"text","text":"hi"},"_meta":meta}})).unwrap().1;
        assert!(matches!(chunk("agent_message_chunk", json!({"claudeCode":{"parentToolUseId":"task1"}})), SessionUpdate::AgentMessageChunk { parent: Some(p), .. } if p == "task1"));
        assert!(matches!(chunk("agent_thought_chunk", json!({"claudeCode":{"parentToolUseId":"task1"}})), SessionUpdate::AgentThoughtChunk { parent: Some(p), .. } if p == "task1"));
        assert!(matches!(chunk("agent_message_chunk", json!(null)), SessionUpdate::AgentMessageChunk { parent: None, .. }));
    }

    #[test]
    fn merge_is_patch() {
        let mut a = ToolCallFields::parse(&json!({"toolCallId":"x","title":"A","kind":"edit"})).unwrap();
        a.merge(ToolCallFields::parse(&json!({"toolCallId":"x","status":"completed"})).unwrap());
        assert_eq!(a.title.as_deref(), Some("A"));
        assert_eq!(a.status, Some(ToolStatus::Completed));
    }
}
