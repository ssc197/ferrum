//! The app's side of the Vault hub: the `ferrum` MCP
//! server is attached to Claude Code native-bridge connections only, and the tool calls that
//! reach the app over `_ferrum/mcp` (`RuntimeEvent::McpRequest`) go to the vault service as
//! `Command::HubCall`, answered with `AgentRuntime::answer_mcp`.
//!
//! * **On because verified.** [`attachment_enabled`] is `VAULT_HUB_VERIFIED` (true since the
//!   live check against claude 2.1.337),
//!   except in a scripted run of a release build, which never attaches. There is no test
//!   override any more (the flip removed `FERRUM_TEST_VAULT_HUB`). It is checked where the
//!   bridge's `HubCell` is filled ([`servers_for`], called at each connection's start) and again
//!   at every call, together with every other condition of [`why_not`].
//! * **Claude Code only.** A custom ACP agent, Codex, an inline session and a routine get no
//!   server; a message from any of them that reaches the app anyway is refused with a JSON-RPC
//!   error and nothing goes to the service.
//! * **Everything from the agent is hostile.** The folder of a call is the window's own folder
//!   (the chat's), never anything the agent sent. Every string of a `list_connections` or
//!   `describe_connection` answer passes `reveal_text` (those tools run without a card). The
//!   facts of a request that needs a card and its call id are never given to the agent: such a
//!   call is parked as the runtime's connection card (`vault::cards::card_of`), at most
//!   [`MAX_CARDS_PER_CHAT`] waiting per chat, only in the chat on screen of its connection; any
//!   other is answered with a fixed sentence and dropped from the service at once. Nothing here
//!   sends the card decision: only the user's answer on the card does, in `vault::cards`.
//! * **A turn's 201st `fetch` asks first.** It is held on the limit card ([`TURN_LIMIT`])
//!   before it reaches the service; the card's answer is never a request decision.
//! * **No prompt, no key store.** An agent's call never starts the service (its `Load` is the
//!   user's) and never opens the vault: with the vault not open here the call is answered
//!   `vault_locked` with a sentence that is true for the state (no vault, locked, nothing on for
//!   the folder, could not be opened).
//! * **The row is Ferrum's account**. Every call the
//!   service answers comes with its [`CallRecord`] (`Event::HubRecord`); a call the app answers
//!   itself gets a record built from its own answer. The record is kept under the `tool_use` id
//!   the bridge paired the call with, and the tool row of that id is painted from it (the Vault
//!   mark in the status-glyph column), never from what the agent reported; a record no row
//!   can take gets a row of its own ([`crate::agent::Extra::VaultCall`]). Only for a connection
//!   Ferrum attached a door to: Claude Code through Ferrum's bridge ([`record_for`]).
//! * **Two doors**: the `ferrum` MCP server ([`Door::Sdk`])
//!   and the local address ([`Door::Local`], `vault::endpoint`). A local call enters
//!   [`on_mcp_request`] with `local: true` and the call the endpoint translated; from there it
//!   goes the way every call goes. Its door is judged by [`local_refusal`], which never reads the
//!   hub's attachment (`Attached.told`, `Attached.on`). A local call that needs a card (or is the
//!   turn's 201st) is parked exactly as an MCP call is ([`park`], [`hold`]: 4 a chat, only in the
//!   chat on screen), and its HTTP request is held open until the user answers
//!   (`vault::endpoint::hold`). Its client going away ends it as an agent's
//!   cancel would (`rt.cancel_local`: "The agent stopped waiting"; an Allow then sends nothing).
//! * **The hub off for a test** ([`attachment_enabled`]): a debug build's scripted test run can
//!   take the hub away (never add it), so the local door is tested alone.

use crate::workbench::Workbench;
use ferrum_agent::activity::TurnId;
use ferrum_agent::bridge::claude::hub::{HubCell, HubServer, RESERVED_SERVER, VAULT_HUB_VERIFIED};
use ferrum_agent::runtime::{McpEnd, McpReqId, PromptId};
use ferrum_vault::hub::{self as vhub, Notice, Route, ToolCall};
use ferrum_vault::service::{CallRecord, CardFacts, ChatMode, Command, Failure, HubCall, HubReply, HubWindow, Outcome, RecordTool, VaultState};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

/// The rule, pure: verified, and never in a scripted run of a release build. No variable or
/// test switch can turn it on.
pub fn enabled(verified: bool, debug: bool, test_mode: bool) -> bool {
    verified && (debug || !test_mode)
}

/// [`enabled`] for this window: `VAULT_HUB_VERIFIED`, this build and the command registry's
/// scripted test mode, AND not [`hub_off_for_tests`] (which can only take the hub away).
pub fn attachment_enabled(wb: &Workbench) -> bool {
    enabled(VAULT_HUB_VERIFIED, cfg!(debug_assertions), wb.commands.test_mode) && !hub_off_for_tests(wb)
}

/// The variable a scripted test sets (`1`) to run with the hub's server never attached: the local door alone, end to end. Compiled in debug
/// builds only (`#[cfg(debug_assertions)]`: a release binary holds neither the name nor the
/// switch).
#[cfg(debug_assertions)]
pub const TEST_HUB_OFF: &str = "FERRUM_TEST_VAULT_HUB_OFF";

/// The off-only test switch: honoured only in a debug build's scripted test mode, read once per
/// process (never per call), and only ever ANDed into [`attachment_enabled`]: it can take the
/// hub away and can never attach it, and the local door does not read it.
#[cfg(debug_assertions)]
fn hub_off_for_tests(wb: &Workbench) -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wb.commands.test_mode && *OFF.get_or_init(|| std::env::var_os(TEST_HUB_OFF).is_some_and(|v| v == "1"))
}

/// A release build has no test switch.
#[cfg(not(debug_assertions))]
fn hub_off_for_tests(_wb: &Workbench) -> bool {
    false
}

/// The `ferrum` server handed to the bridge, built from `ferrum_vault::hub` so the bridge's own
/// handshake answers are the hub's.
pub fn hub_server() -> HubServer {
    let init = vhub::initialize_result(None);
    HubServer {
        name: vhub::SERVER_NAME.to_string(),
        tools: vhub::tools_list(),
        // as `initialize_result` serves them (the propose sentence after the instructions)
        instructions: init["instructions"].as_str().unwrap_or(vhub::INSTRUCTIONS).to_string(),
        versions: vhub::PROTOCOL_VERSIONS.iter().map(|v| v.to_string()).collect(),
        server_version: init["serverInfo"]["version"].as_str().unwrap_or_default().to_string(),
    }
}

/// The id of Claude Code's registry entry (the one agent that gets the hub).
const CLAUDE: &str = "claude-code";
/// The built-in Codex entry (the local door's second agent kind).
const CODEX: &str = "codex";
/// [`CODEX`], for the view's Codex line.
pub const CODEX_ID: &str = CODEX;

/// The two doors to the vault's call path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Door {
    /// The `ferrum` MCP server attached to Claude Code.
    Sdk,
    /// The local address (`FERRUM_VAULT_URL`, `vault::endpoint`).
    Local,
}

/// Why `door` is closed in this window now (None: it is open). Each is a true sentence for the
/// agent. `Door::Local` has the same conditions without the hub's attachment rule, plus, in a
/// remote window, a server that relays the address (`vault-relay`:). Every condition of the local door lives here (the remote window's included),
/// so the address of a local and of a remote window obey the same rules (hosting a
/// collaboration session closes both).
pub fn why_not(wb: &Workbench, door: Door) -> Option<&'static str> {
    use crate::features::Feature;
    if door == Door::Sdk && !attachment_enabled(wb) {
        return Some(NOT_AVAILABLE);
    }
    if !wb.features.on(Feature::Vault) {
        return Some(VAULT_OFF);
    }
    if !wb.features.on(Feature::Agents) {
        return Some(NOT_AVAILABLE);
    }
    if super::unlock::guest(wb) || wb.collab.host.is_some() {
        return Some(NOT_AVAILABLE);
    }
    // Agent Mode: only while the user's Vault in Agent Mode is on, whatever the folder's trust
    // The service checks it again at every call.
    if crate::agent_mode::is_agent(wb) && !agent_mode_allowed(wb) {
        return Some(IN_AGENT_MODE);
    }
    // a chat without a project: never (connections are switched on per trusted folder, and a
    // scratch folder is never trusted)
    if wb.trust.scratch {
        return Some(IN_SCRATCH);
    }
    // no folder: nothing could be on for it
    if wb.workspace.is_none() {
        return Some(NOT_AVAILABLE);
    }
    if !wb.is_trusted() {
        return Some(NOT_TRUSTED);
    }
    // Claude Code's safe launch: the user's settings only, so no project file adds a server
    // or an allow rule (the bridge checks the CLI's flags at spawn too)
    if !safe_launch(wb) {
        return Some(NOT_AVAILABLE);
    }
    // The local address only: not while the folder loads the project's Claude settings
    // ("Load this project's skills": `--setting-sources user,project`), where a project file
    // could pre-allow `curl` and set the environment of the agent's commands (fail closed). Judged at every request too, so turning it on mid-chat closes
    // the door for the next one. The hub's tools are not closed by it.
    if door == Door::Local && crate::agent::customize::launch_ctx(wb).loads_project_skills() {
        return Some(PROJECT_SETTINGS);
    }
    // a remote window: the agent reaches the address through the server's relay only
    if door == Door::Local && crate::agent::hostfs::folder_is_remote(wb) && !relay_capable(wb) {
        return Some(OLD_SERVER);
    }
    None
}

/// This window's server can relay the local address (`vault-relay`; an older one cannot).
pub fn relay_capable(wb: &Workbench) -> bool {
    wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_VAULT_RELAY))
}

/// Claude Code's safe launch is in force for this window (the user's settings only: no
/// project file adds a server or an allow rule).
pub fn safe_launch(wb: &Workbench) -> bool {
    crate::agent::settings_here(wb).claude_options(CLAUDE).limits.user_settings_only
}

// The door refusals are `ferrum_vault::hub`'s constants, so the local endpoint passes them on
// as they are.
const NOT_AVAILABLE: &str = vhub::NOT_AVAILABLE;
/// Why a remote window has no local address: its server is older than the relay.
pub const OLD_SERVER: &str = vhub::OLD_SERVER;
/// Why the local address is closed while the folder loads the project's Claude settings.
pub const PROJECT_SETTINGS: &str = vhub::PROJECT_SETTINGS;
/// Why Codex's local address is closed while the folder has its own Codex configuration.
pub const CODEX_CONFIG: &str = vhub::CODEX_CONFIG;
/// Why an Agent Mode window has no hub while Vault in Agent Mode is not on.
pub const IN_AGENT_MODE: &str = vhub::IN_AGENT_MODE;
/// Why a chat without a project (its scratch folder) has no hub.
pub const IN_SCRATCH: &str = vhub::IN_SCRATCH;
const VAULT_OFF: &str = vhub::VAULT_OFF;
const NOT_TRUSTED: &str = vhub::NOT_TRUSTED;
const CHAT_ENDED: &str = vhub::CHAT_ENDED;
const NOT_ATTACHED: &str = vhub::NOT_ATTACHED;

/// Vault in Agent Mode is on for this window's judgement: the last value an
/// open vault gave in this run (`VaultUi::agent_mode_seen`) AND `connections.json` as the last
/// snapshot read it. Nothing before the vault was first opened in this run. The service decides
/// again at every call from the sealed copy and the file as they are then.
pub fn agent_mode_allowed(wb: &Workbench) -> bool {
    let c = super::ui(wb);
    c.agent_mode_seen == Some(true) && c.snap.as_deref().is_some_and(|s| s.connections.agent_mode)
}

/// The servers a new Claude Code process gets: the `ferrum` server when [`attachment_enabled`],
/// Vault on, Agents on, not a guest or collaboration window, not Agent Mode unless Vault in Agent
/// Mode is on, not a scratch folder, a folder open and trusted, and Claude Code's safe launch in
/// force; else none.
pub fn servers_for(wb: &Workbench) -> Vec<HubServer> {
    if why_not(wb, Door::Sdk).is_none() { vec![hub_server()] } else { Vec::new() }
}

/// The tool of a call (what its answer may need).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    List,
    Describe,
    Fetch,
}

impl Tool {
    /// None for a proposal: it is no service call and owes no record.
    fn of(c: &ToolCall) -> Option<Tool> {
        match c {
            ToolCall::List(_) => Some(Tool::List),
            ToolCall::Describe(_) => Some(Tool::Describe),
            ToolCall::Propose(_) => None,
            ToolCall::Fetch(_) => Some(Tool::Fetch),
        }
    }

    fn record(self) -> RecordTool {
        match self {
            Tool::List => RecordTool::List,
            Tool::Describe => RecordTool::Describe,
            Tool::Fetch => RecordTool::Fetch,
        }
    }
}

/// A call sent to the service and not answered yet.
struct Call {
    /// `<conn>/<session>`: the service's chat.
    chat: String,
    session: String,
    /// The MCP message's own JSON-RPC id, with its type (`7` is not `"7"`).
    rpc_id: Value,
    /// It came through the local address (`vault::endpoint`): its id is the endpoint's, so an
    /// agent's `notifications/cancelled` never names it, and its card never supersedes an MCP
    /// call's (or the reverse). Its HTTP request is held while its card waits.
    local: bool,
    /// The workbench clock when its `McpRequest` arrived (Claude Code's own wait began `held`
    /// earlier): an approval later than `TOOL_TIMEOUT_MS` after that sends nothing
    /// (`vault::cards`).
    arrived: Duration,
    /// How long the runtime held it (Pause) before it reached the app: counted in its age.
    held: Duration,
    /// The runtime's connection card shown for it, while it waits for the user.
    card: Option<PromptId>,
    /// Its request changes something (a write or a delete, as its card said): once allowed it
    /// may be on the wire, so a call ended in Ferrum then is told it may have been applied. False until its card is shown.
    write: bool,
    /// That card's whole request (`cards::request_text`: masked by the service, revealed),
    /// for Open Request; kept only while the card waits.
    request: Option<std::sync::Arc<str>>,
    /// The generation of the service it was sent to (`VaultUi::svc_epoch`): `svc` names a
    /// call only there.
    epoch: u64,
    /// The window's mode when it was sent (the service holds it as that): an editor window's call
    /// ends when the window enters Agent Mode.
    window: HubWindow,
    /// The `HubCall`'s command id (what `HubCancel` names).
    svc: u64,
}

/// A `fetch` the turn's limit holds back ([`TURN_LIMIT`]): never sent to the service. The
/// first one of a turn has the limit card; a later one of the same turn waits behind it with
/// no card of its own, and goes (or ends) with the card's answer.
struct Limited {
    session: String,
    /// The prompt turn it belongs to (the limit is per turn).
    turn: u64,
    rpc_id: Value,
    /// As [`Call::local`] (its HTTP request is held while it waits here).
    local: bool,
    /// As [`Call::arrived`] and [`Call::held`]: the age check of its request card counts from
    /// when it first arrived, not from the limit card's answer.
    arrived: Duration,
    held: Duration,
    /// The limit card, on the first held call of the turn only.
    card: Option<PromptId>,
    call: ToolCall,
}

/// A Claude Code connection (native bridge): the cell its bridge reads at each spawn, whether
/// the `ferrum` server is in it now, and the folder's key.
struct Attached {
    /// Read by the bridge at each new `claude` process: refilled by [`refresh_attachments`].
    cell: HubCell,
    /// The cell holds the `ferrum` server now.
    on: bool,
    /// The local door was given to this connection when it started (Claude Code through
    /// Ferrum's bridge in a local window: the runtime sends a chat's extras and takes local
    /// calls). What [`local_refusal`] reads, never `on` or `told`.
    local: bool,
    /// A process of this connection may have been told about the server (it was on at the
    /// start or since): the runtime keeps carrying that process's messages, so that the app
    /// answers each with what is true now (refused while off), never a stale yes.
    told: bool,
    /// The folder's key (`folders.json`'s), taken once when the connection started from the
    /// folder it was started in (a folder switch stops every connection): never from the agent,
    /// and no file-system call on the UI thread at a tool call.
    folder: Option<String>,
}

/// The section's hub state: calls in flight, the attached connections, per-turn counts.
#[derive(Default)]
pub struct HubUi {
    /// Calls in flight, by (connection, the runtime's request id).
    calls: BTreeMap<(String, u64), Call>,
    /// Claude Code's connections: the cell their bridge reads at each spawn (refilled when
    /// Vault, Agents, trust or collaboration hosting change) and their folder's key.
    attached: BTreeMap<String, Attached>,
    /// Codex's connections given the local address when they started (its
    /// one process per connection holds the address; no hub cell, no MCP server), each with its
    /// folder's key taken then as [`Attached::folder`] is.
    local_only: BTreeMap<String, Option<String>>,
    /// Codex connections of [`HubUi::local_only`] whose process ran while the folder had its own
    /// Codex configuration: their address is refused at every request
    /// until the process is started again, also after that configuration is gone (a program it
    /// made Codex start may still run). The token already in the process cannot be taken back.
    codex_closed: BTreeSet<String>,
    /// Chats ended in Ferrum (another chat took their place, deleted): every later call of
    /// one is refused, nothing goes to the service, until the user shows it again
    /// (`chat_shown`; the runtime keeps a chat's session, so showing it is the one way back;
    /// a new runtime clears its connection's entries in `conn_ended`).
    ended: BTreeSet<String>,
    /// The notice rows shown: (chat, kind), once per chat.
    noticed: BTreeSet<(String, NoticeKind)>,
    /// The (chat, turn) pairs told that a request held a stored key: once per turn.
    key_noticed: BTreeSet<(String, u64)>,
    /// Chats that sent a call (`<conn>/<session>`): each gets `HubChatClosed` when it ends.
    chats: BTreeSet<String>,
    /// Calls per (connection, turn).
    turn_calls: BTreeMap<(String, u64), u32>,
    /// `fetch` calls sent per (connection, turn), and how many the turn may send before the
    /// limit card asks again ([`TURN_LIMIT`], plus [`TURN_LIMIT`] per "Allow 200 More").
    turn_fetches: BTreeMap<(String, u64), (u32, u32)>,
    /// `fetch` calls the turn's limit holds back, by (connection, the runtime's request id).
    limits: BTreeMap<(String, u64), Limited>,
    /// Limit cards shown, and "Allow 200 More" answers, in all.
    limit_cards: u64,
    more_allowed: u64,
    /// Request cards shown, in all.
    cards: usize,
    /// `HubCancel` sent, in all.
    cancels: u64,
    /// `HubDecide` sent (the user's answers on cards), in all.
    decides: u64,
    /// Cards ended because the agent had stopped waiting (an approval after its wait, the age
    /// check, or its own cancel notification), in all.
    stale: u64,
    /// Cards whose call was cancelled in the service because the same request id came again.
    superseded: u64,
    /// Calls refused a card because their chat had [`MAX_CARDS_PER_CHAT`] waiting.
    over_limit: u64,
    /// `HubCall`s sent, in all (tests: a refused message sends none).
    sent: u64,
    /// Messages refused before the service (wrong agent or server, hub off).
    refused: u64,
    /// `HubChatClosed` sent, in all.
    chats_closed: u64,
    /// [`refresh_attachments`] runs, in all.
    refreshes: u64,
    /// The records of each chat (connection, session), at most [`MAX_RECORDS`] each: they die
    /// with the chat.
    records: BTreeMap<String, BTreeMap<String, ChatRecords>>,
    /// The hub calls not answered yet, by (connection, the runtime's request id): what their
    /// record needs (at most [`MAX_RECORDS`]).
    owners: BTreeMap<(String, u64), Owner>,
    /// The next [`Owner::seq`].
    owner_seq: u64,
    /// Records the service sent that named a call of this window, and records the app built
    /// from its own answer, in all.
    records_in: u64,
    app_records: u64,
    /// Records shown on a row of their own ([`crate::agent::Extra::VaultCall`]), in all.
    record_rows: u64,
    /// What the service's record said of the path rule a card's "Always Allow" asked for, by
    /// (the service's generation, its `HubCall`): added or not. Taken by the card when its
    /// decision is answered (at most [`MAX_RECORDS`], the oldest dropped).
    path_rules: BTreeMap<(u64, u64), bool>,
}

/// Records held per chat (oldest dropped), and rows of their own per chat (oldest dropped).
pub const MAX_RECORDS: usize = 1024;

/// A hub call whose record has not come yet: its chat and the `tool_use` id the bridge paired
/// it with (`McpRequest.tool_use`, never the CLI's own text), where its record is kept.
struct Owner {
    seq: u64,
    session: String,
    /// The prompt turn it came in (its Activity line's turn).
    turn: u64,
    tool_use: Option<String>,
    tool: Tool,
    /// The `HubCall` it was sent as, and the service's generation then (None: not sent).
    svc: Option<(u64, u64)>,
    /// Its request changes something (as its card said).
    write: bool,
}

/// What a record row ends with, drawn after the outcome (never a glyph of text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The service sent it and the server answered 2xx or 3xx (or a read tool answered).
    Check,
    /// A read the user allowed, on its way (a request card's mark until the service answers):
    /// the static dot, neither a check nor the warning of a write.
    Pending,
    /// Refused, failed, cancelled, or the server's answer was 4xx or 5xx.
    Cross,
    /// A write that may have been sent: Ferrum could not confirm it.
    Unsure,
}

/// The app's copy of the service's record of one hub call ([`CallRecord`]), or one the app
/// built from its own answer (`ferrum`): what its row paints, built once when it arrives.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub call: CallRecord,
    /// The prompt turn of the call (its Activity line's turn); set when it is kept.
    pub turn: u64,
    /// Built by the app from its own answer (the call never reached the service, or ended in
    /// Ferrum first).
    pub ferrum: bool,
    /// The facts, revealed, on one line ("POST catalogs/catalog/tst /prompts").
    pub facts: String,
    /// The outcome after them ("· 201 · 240 ms", "· denied").
    pub outcome: String,
    pub end: End,
    /// The fields of the expanded row, Ferrum's own, revealed.
    pub fields: Vec<String>,
    /// The row's own key for its expansion (`ferrum-record-<n>`): a row of its own has no tool id.
    pub key: String,
}

/// What a write that may have been sent says: the card's words for the same ending.
pub const NOT_CONFIRMED: &str = "Ferrum could not confirm whether it was sent or applied";
/// What a write that was sent but whose answer could not be used says.
pub const SENT_UNUSABLE: &str = "the request was sent; its answer could not be shown";
/// What a Vault row shows of the agent's own report under, and how a call only the agent
/// reports is labelled.
pub const REPORTED: &str = "Reported by the agent";

/// The codes that say a request never left Ferrum (a refusal before sending, a card not
/// allowed, a call ended before it was sent). Any other code of a write (a lost or timed-out
/// connection, an answer that could not be used, a code this build does not know) may mean
/// the write was applied.
const NOT_SENT_CODES: &[&str] = &[
    "unknown_connection", "off_in_this_folder", "no_keys", "vault_locked", "not_allowed", "bad_path", "bad_header", "bad_request", "secret_in_request", "denied",
    "read_only_mode", "rate_limited", "cancelled", "refused",
];

/// Whether a request left Ferrum, from its answer's code: the one classification behind both a
/// card's words and every surface's end mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    /// Answered: `ok`.
    Yes,
    /// Sent, but its answer could not be used (too large, an encoding Ferrum does not read).
    Unusable,
    /// Not known: lost, timed out, a failed connection, a code this build does not know.
    Maybe,
    /// Never left Ferrum (refused, not allowed, ended before it was sent).
    No,
}

/// [`Sent`] of an answer's code.
pub fn sent_of(outcome: &str) -> Sent {
    match outcome {
        "ok" => Sent::Yes,
        o if sent_unusable(o) => Sent::Unusable,
        o if NOT_SENT_CODES.contains(&o) => Sent::No,
        _ => Sent::Maybe,
    }
}

/// [`Sent`] of the service's answer to a card's decision (`code`, `message`): a `cancelled`
/// that is not the service's "no longer waiting" may have come while the request ran, so it is not known; every other code as [`sent_of`]. A card's words and its mark
/// both take this.
pub fn sent_of_answer(code: &str, message: &str) -> Sent {
    if code == "cancelled" && message != ferrum_vault::service::NOT_WAITING {
        return Sent::Maybe;
    }
    sent_of(code)
}

/// The end of the service's answer to a card's decision: [`end_of`] by [`sent_of_answer`].
pub fn end_of_answer(write: bool, code: &str, message: &str) -> End {
    match sent_of_answer(code, message) {
        Sent::Unusable | Sent::Maybe if write => End::Unsure,
        Sent::Yes => end_of(RecordTool::Fetch, write, "ok", None),
        _ => End::Cross,
    }
}

/// The one rule for the mark a call's account ends with, on every surface that shows one (the
/// tool row, the Activity list, the request card's ending line): Ferrum's check only for `ok`
/// and a 2xx or 3xx status (a read tool answered: `ok`); the warning for a write that may have
/// been applied (sent, or not known not to be sent, and no usable answer); the cross for
/// everything else (refused, not sent, a failed read, a 4xx or 5xx).
pub fn end_of(tool: RecordTool, write: bool, outcome: &str, status: Option<u16>) -> End {
    if outcome == "ok" {
        return match tool {
            RecordTool::Fetch if status.is_some_and(|s| (200..400).contains(&s)) => End::Check,
            RecordTool::Fetch => End::Cross,
            RecordTool::List | RecordTool::Describe => End::Check,
        };
    }
    match sent_of(outcome) {
        Sent::Unusable | Sent::Maybe if write => End::Unsure,
        _ => End::Cross,
    }
}

/// A write's answer that came but could not be used: the request was sent.
fn sent_unusable(outcome: &str) -> bool {
    matches!(outcome, "too_large" | "unsupported_encoding")
}

/// Facts at most this long on a row (the outcome is never cut).
const FACT_CHARS: usize = 200;

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

impl Record {
    /// The row of `call`: built once (revealed, one line); `ferrum`: the app built it.
    pub fn of(call: CallRecord, ferrum: bool) -> Record {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let one = |s: &str| super::cards::one_line(s);
        let (conn, path) = (cut(&one(&call.connection), FACT_CHARS), cut(&one(&call.path), FACT_CHARS));
        let method = cut(&one(&call.method), 16);
        let facts = match call.tool {
            RecordTool::Fetch => {
                // the service's own judgement of access: a read method it treated as a write says so
                let method = if call.write && matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS") { format!("{method} (as a write)") } else { method.clone() };
                let parts: Vec<&str> = [method.as_str(), conn.as_str(), path.as_str()].into_iter().filter(|p| !p.is_empty()).collect();
                if parts.is_empty() { "Request".to_string() } else { parts.join(" ") }
            }
            RecordTool::List if conn.is_empty() => "List connections".to_string(),
            RecordTool::List => format!("List connections ({conn})"),
            RecordTool::Describe if conn.is_empty() => "Describe a connection".to_string(),
            RecordTool::Describe => format!("Describe {conn}"),
        };
        let code = cut(&one(&call.outcome), 40);
        let end = end_of(call.tool, call.write, &call.outcome, call.status);
        let unsure = end == End::Unsure;
        // the warning's true sentence: sent with an answer that could not be shown, or not known
        let sentence = if sent_unusable(&call.outcome) { SENT_UNUSABLE } else { NOT_CONFIRMED };
        let mut said: Vec<String> = Vec::new();
        if unsure {
            said.push(format!("{sentence} ({code})"));
        } else if call.outcome != "ok" {
            said.push(code.clone());
        }
        if let Some(s) = call.status {
            said.push(s.to_string());
        }
        if let Some(ms) = call.ms {
            said.push(format!("{ms} ms"));
        }
        if let Some(n) = call.count {
            said.push(format!("{n} answered"));
        }
        let outcome = said.iter().map(|t| format!("\u{b7} {t}")).collect::<Vec<_>>().join(" ");
        let tool = match call.tool {
            RecordTool::Fetch => "fetch",
            RecordTool::List => "list_connections",
            RecordTool::Describe => "describe_connection",
        };
        let mut fields = vec![if ferrum { "Recorded by Ferrum from its own answer".to_string() } else { "Recorded by Ferrum's vault service".to_string() }, format!("Tool: {tool}")];
        if !conn.is_empty() {
            fields.push(format!("Connection: {conn}"));
        }
        if !method.is_empty() {
            fields.push(format!("Method: {method}"));
        }
        if call.tool == RecordTool::Fetch && !method.is_empty() {
            fields.push(format!("Access: {}", if call.write { "write" } else { "read" }));
        }
        if !path.is_empty() {
            fields.push(format!("Path: {path}"));
        }
        if let Some(s) = call.status {
            fields.push(format!("Status: {s}"));
        }
        if let Some(ms) = call.ms {
            fields.push(format!("Time: {ms} ms"));
        }
        if let Some(n) = call.count {
            fields.push(format!("Connections answered: {n}"));
        }
        if call.masked > 0 {
            fields.push(format!("Values masked: {}", call.masked));
        }
        fields.push(if unsure { format!("Outcome: {code}: {sentence}") } else { format!("Outcome: {code}") });
        let key = format!("ferrum-record-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        Record { call, turn: 0, ferrum, facts, outcome, end, fields, key }
    }

    /// The end as the dump names it.
    pub fn end_name(&self) -> &'static str {
        Record::end_label(self.end)
    }

    /// An end as the dump names it.
    pub fn end_label(end: End) -> &'static str {
        match end {
            End::Check => "check",
            End::Pending => "pending",
            End::Cross => "cross",
            End::Unsure => "unsure",
        }
    }
}

/// A record kept under its `tool_use` id: the first tool row painted with that id takes it
/// (`claimed`: that row's place in the transcript); any later row of the same id is a claim.
struct Held {
    record: Arc<Record>,
    claimed: Cell<Option<usize>>,
}

impl Held {
    /// The record for the tool row at transcript place `at`: the first row asking takes it. A
    /// row asking from an earlier place is the same row moved up (the transcript drops its
    /// oldest items), so it keeps it; a row from a later place is another row: none.
    fn claim(&self, at: usize) -> Option<Arc<Record>> {
        match self.claimed.get() {
            Some(c) if at > c => None,
            _ => {
                self.claimed.set(Some(at));
                Some(self.record.clone())
            }
        }
    }
}

/// One chat's records by `tool_use` id, oldest first in `order`.
#[derive(Default)]
struct ChatRecords {
    by_id: HashMap<String, Held>,
    order: VecDeque<String>,
    /// A record or a row of its own was dropped at the bound (the notice was shown).
    dropped: bool,
}

fn hub(wb: &mut Workbench) -> &mut HubUi {
    &mut super::st(wb).hub
}

/// A connection started: `cell` is its bridge's hub cell (Claude Code's native bridge only),
/// `servers` what it was given, `folder` the key of the folder it was started in (kept also
/// when the server is off: [`refresh_attachments`] may turn it on later).
pub fn started(wb: &mut Workbench, conn: &str, cell: Option<HubCell>, servers: &[HubServer], folder: Option<String>, local: bool) {
    // a scratch folder has no key of its own for the hub: nothing is ever on for it
    let folder = folder.filter(|_| !wb.trust.scratch);
    let h = hub(wb);
    match cell {
        Some(cell) => {
            let on = !servers.is_empty();
            h.attached.insert(conn.to_string(), Attached { cell, on, local, told: on, folder });
        }
        None => {
            h.attached.remove(conn);
        }
    }
}

/// The chat mode the service decides by: `plan` changes nothing, `auto` is Auto, every other
/// mode asks.
pub fn chat_mode(mode: Option<&str>) -> ChatMode {
    match mode {
        Some("plan") => ChatMode::ReadOnly,
        Some("auto") => ChatMode::Auto,
        _ => ChatMode::Asking,
    }
}

/// A JSON-RPC error for the agent's message (its id echoed when usable, else null).
fn rpc_error(message: &Value, why: &str) -> Value {
    let id = message.get("id").filter(|i| i.is_string() || i.as_i64().is_some() || i.as_u64().is_some()).cloned().unwrap_or(Value::Null);
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": why}})
}

/// Answer call `req`. A hub call the app answers itself (its record has not come from the
/// service) gets a record built from this answer.
fn answer(wb: &mut Workbench, conn: &str, req: McpReqId, message: Value) -> bool {
    if let Some(o) = hub(wb).owners.remove(&(conn.to_string(), req.0)) {
        let mut call = bare_record(o.tool.record());
        (call.outcome, call.write) = (code_of(&message), o.write);
        hub(wb).app_records += 1;
        store_record(wb, conn, &o.session, o.tool_use, Record::of(call, true), o.turn);
    }
    // a local call's client gets this answer as HTTP (`translate::of_rpc`: the one place); the
    // runtime then writes nothing to the agent for it
    super::endpoint::answer_local(wb, conn, req, &message);
    crate::agent::with_rt(wb, conn, |rt, _| rt.answer_mcp(req, message)).unwrap_or(false)
}

/// The answer to a proposal call (`vault::propose::taken`): the one answer path of every call,
/// so a local call's client gets it as HTTP. A proposal owes no record, so none is made.
pub(super) fn answer_proposal(wb: &mut Workbench, conn: &str, req: McpReqId, message: Value) {
    answer(wb, conn, req, message);
}

/// The kind of agent of connection `conn`, from the connection (never from a call).
pub(super) fn proposer_of(wb: &Workbench, conn: &str) -> ferrum_vault::model::Proposer {
    use ferrum_vault::model::Proposer;
    if codex_native(wb, conn) {
        Proposer::Codex
    } else if claude_native(wb, conn) {
        Proposer::ClaudeCode
    } else {
        Proposer::Other
    }
}

/// A record with no facts (the app's own: nothing of the agent's arguments is in it).
fn bare_record(tool: RecordTool) -> CallRecord {
    CallRecord { tool, connection: String::new(), method: String::new(), write: false, path: String::new(), status: None, ms: None, masked: 0, outcome: String::new(), count: None, path_rule_added: None }
}

/// The code of an answer the app gives: `ok`, a tool error's code, or `refused` (a JSON-RPC
/// error: the call never reached a tool).
fn code_of(message: &Value) -> String {
    let r = &message["result"];
    if r.is_null() {
        return "refused".to_string();
    }
    if r.get("isError").and_then(Value::as_bool) != Some(true) {
        return "ok".to_string();
    }
    r["content"][0]["text"].as_str().and_then(|t| serde_json::from_str::<Value>(t).ok()).and_then(|v| v["error"]["code"].as_str().map(str::to_string)).unwrap_or_else(|| "refused".to_string())
}

/// A connection Ferrum attached a door to (Claude Code through Ferrum's bridge: the hub's cell,
/// and the local address when it was given): the one connection whose rows a record may paint.
fn has_hub(wb: &Workbench, conn: &str) -> bool {
    let h = &super::ui(wb).hub;
    (claude_native(wb, conn) && h.attached.contains_key(conn)) || (codex_native(wb, conn) && h.local_only.contains_key(conn))
}

/// Call `req` of chat `<conn>/<session>` is a hub tool call (`tool_use`: the id the bridge
/// paired it with): its record is owed from now on, by the service or by the app's answer.
fn owe_record(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, turn: u64, tool_use: Option<String>, tool: Tool) {
    if !has_hub(wb, conn) {
        return;
    }
    let h = hub(wb);
    if h.owners.len() >= MAX_RECORDS
        && let Some(k) = h.owners.iter().min_by_key(|(_, o)| o.seq).map(|(k, _)| k.clone())
    {
        h.owners.remove(&k);
    }
    h.owner_seq += 1;
    let seq = h.owner_seq;
    h.owners.insert((conn.to_string(), req.0), Owner { seq, session: session.to_string(), turn, tool_use, tool, svc: None, write: false });
}

/// The service's record of `HubCall` `call` (`Event::HubRecord`, before that call's answer): kept
/// for the row of the call's `tool_use` (a call the app ended already has its own record; one
/// of another service's generation names nothing here).
pub fn on_record(wb: &mut Workbench, call: u64, record: CallRecord) {
    let epoch = super::ui(wb).svc_epoch;
    // kept for the card whatever became of the call's row: the rule stays when it was added
    if let Some(added) = record.path_rule_added {
        let h = hub(wb);
        while h.path_rules.len() >= MAX_RECORDS {
            h.path_rules.pop_first();
        }
        h.path_rules.insert((epoch, call), added);
    }
    let key = hub(wb).owners.iter().find(|(_, o)| o.svc == Some((epoch, call))).map(|(k, _)| k.clone());
    let Some(o) = key.and_then(|k| hub(wb).owners.remove(&k).map(|o| (k.0, o))) else { return };
    let (conn, o) = o;
    hub(wb).records_in += 1;
    store_record(wb, &conn, &o.session, o.tool_use, Record::of(record, false), o.turn);
}

/// Keep `rec` for the tool row of `tool_use` in chat `<conn>/<session>`, or show it on a row of
/// its own: when the call had no `tool_use`, no tool row of the chat has that id, or the id
/// holds a record already. Nothing for a connection without the hub ([`has_hub`]).
fn store_record(wb: &mut Workbench, conn: &str, session: &str, tool_use: Option<String>, mut rec: Record, turn: u64) {
    if !has_hub(wb, conn) {
        return;
    }
    rec.turn = turn;
    let rec = Arc::new(rec);
    // a tool row of the chat now: in its transcript (an id the transcript dropped has no row,
    // whatever the runtime still keeps of it)
    let row = |id: &str| wb.agent.rt(conn).and_then(|rt| rt.session(session)).is_some_and(|s| has_row(s, id));
    let held = |id: &str| super::ui(wb).hub.records.get(conn).and_then(|c| c.get(session)).is_some_and(|c| c.by_id.contains_key(id));
    let mut dropped = false;
    match tool_use.filter(|id| row(id) && !held(id)) {
        Some(id) => {
            let c = hub(wb).records.entry(conn.to_string()).or_default().entry(session.to_string()).or_default();
            if c.order.len() >= MAX_RECORDS
                && let Some(i) = drop_choice(c.order.iter().map(|k| c.by_id.get(k).is_some_and(|h| h.record.call.write)))
                && let Some(old) = c.order.remove(i)
            {
                c.by_id.remove(&old);
                dropped = true;
            }
            c.order.push_back(id.clone());
            c.by_id.insert(id, Held { record: rec, claimed: Cell::new(None) });
            wb.agent.chat_dirty = true;
        }
        None => {
            hub(wb).record_rows += 1;
            // at most MAX_RECORDS of these rows per chat: the oldest read goes first
            let key = crate::agent::extras_key(conn, session);
            if let Some(list) = wb.agent.extras.get_mut(&key) {
                let rows: Vec<usize> = list.iter().enumerate().filter(|(_, (_, e))| matches!(e, crate::agent::Extra::VaultCall(_))).map(|(i, _)| i).collect();
                if rows.len() >= MAX_RECORDS
                    && let Some(i) = drop_choice(rows.iter().map(|i| matches!(&list[*i].1, crate::agent::Extra::VaultCall(r) if r.call.write)))
                {
                    list.remove(rows[i]);
                    dropped = true;
                }
            }
            crate::agent::push_extra_in(wb, conn, session, crate::agent::Extra::VaultCall(rec));
        }
    }
    // the first record a chat could not keep: said once, never silently
    if dropped {
        let c = hub(wb).records.entry(conn.to_string()).or_default().entry(session.to_string()).or_default();
        if !std::mem::replace(&mut c.dropped, true) {
            crate::agent::push_extra_in(wb, conn, session, crate::agent::Extra::Notice(DROPPED.to_string()));
        }
    }
}

/// The notice of a chat that could not keep every Vault call it showed (the oldest reads go
/// first, then the oldest writes).
pub const DROPPED: &str = "Some earlier Vault calls of this chat are no longer shown here (Ferrum keeps 1 024 of them per chat). The call log in the Vault view has every request Ferrum sent.";

/// Which of the kept items (oldest first; `writes`: each is a write) goes when the bound is
/// reached: the oldest read, else the oldest write.
fn drop_choice(writes: impl Iterator<Item = bool>) -> Option<usize> {
    let mut first = None;
    for (i, w) in writes.enumerate() {
        if !w {
            return Some(i);
        }
        first.get_or_insert(i);
    }
    first
}

/// Tool `id` has a row in the session's chat: a row of the transcript, or a step of a
/// subagent's run (shown under the row of the call that started it).
fn has_row(s: &ferrum_agent::runtime::SessionState, id: &str) -> bool {
    s.transcript.iter().any(|t| matches!(t, ferrum_agent::runtime::TranscriptItem::Tool(k) if k == id)) || s.subagents.values().any(|r| r.steps.iter().any(|k| k == id))
}

/// The tool ids that have a row in the session's chat ([`has_row`]).
fn shown_ids(s: &ferrum_agent::runtime::SessionState) -> std::collections::HashSet<&str> {
    let rows = s.transcript.iter().filter_map(|t| if let ferrum_agent::runtime::TranscriptItem::Tool(k) = t { Some(k.as_str()) } else { None });
    rows.chain(s.subagents.values().flat_map(|r| r.steps.iter().map(String::as_str))).collect()
}

/// The records held in chat `<conn>/<session>`.
pub fn held_count(wb: &Workbench, conn: &str, session: &str) -> usize {
    super::ui(wb).hub.records.get(conn).and_then(|c| c.get(session)).map_or(0, |c| c.by_id.len())
}

/// The held records of chat `<conn>/<session>` whose row is no longer (or not yet ever) in
/// `s`'s transcript, oldest first: each is shown on a row of its own, so a call that was made
/// never goes unseen.
pub fn unshown(wb: &Workbench, conn: &str, s: &ferrum_agent::runtime::SessionState) -> Vec<Arc<Record>> {
    if !has_hub(wb, conn) {
        return Vec::new();
    }
    let Some(c) = super::ui(wb).hub.records.get(conn).and_then(|c| c.get(&s.id)) else { return Vec::new() };
    // one pass over the transcript, then one lookup per record: O(items + records), never
    // items × records
    let ids = shown_ids(s);
    c.order.iter().filter(|id| !ids.contains(id.as_str())).filter_map(|id| c.by_id.get(id)).map(|h| h.record.clone()).collect()
}

/// Whose account a tool call is, on every surface that shows one (the tool row, the Activity
/// list, the catch-up popover, the Review replay): Ferrum's record of it, or the agent's claim
/// of a Vault call (a tool named like Ferrum's, `mcp__ferrum__*`, with no record).
#[derive(Clone, Debug)]
pub enum Account {
    Ferrum(Arc<Record>),
    Claim,
}

/// The account of the agent's tool call `tool_call_id` named `name` in chat `<conn>/<session>`
/// (None: neither: an ordinary tool call). Never claims a record (the tool row does).
pub fn account(wb: &Workbench, conn: &str, session: &str, tool_call_id: &str, name: Option<&str>) -> Option<Account> {
    if let Some(h) = held_for(wb, conn, session, tool_call_id) {
        return Some(Account::Ferrum(h.record.clone()));
    }
    name.is_some_and(|n| n.starts_with("mcp__ferrum__")).then_some(Account::Claim)
}

/// An account as one line of text: the record's facts and outcome, or the label and the
/// agent's title (revealed, on one line).
pub fn account_text(a: &Account, title: &str) -> String {
    match a {
        Account::Ferrum(r) => format!("{} {}", r.facts, r.outcome),
        Account::Claim => format!("{REPORTED}: {}", super::cards::one_line(title)),
    }
}

/// The record held for the tool row `tool_call_id` of chat `<conn>/<session>`: only for Claude
/// Code through Ferrum's bridge with the hub attached; any other connection has none, whatever
/// its rows are named.
pub fn record_for<'a>(wb: &'a Workbench, conn: &str, session: &str, tool_call_id: &str) -> Option<&'a Record> {
    held_for(wb, conn, session, tool_call_id).map(|h| &*h.record)
}

fn held_for<'a>(wb: &'a Workbench, conn: &str, session: &str, tool_call_id: &str) -> Option<&'a Held> {
    if !has_hub(wb, conn) {
        return None;
    }
    super::ui(wb).hub.records.get(conn)?.get(session)?.by_id.get(tool_call_id)
}

/// The record painted on the tool row `tool_call_id` at transcript place `at` ([`record_for`]):
/// the first row asking takes it, a later row of the same id gets none (it is the agent's claim).
pub fn claim(wb: &Workbench, conn: &str, session: &str, tool_call_id: &str, at: usize) -> Option<Arc<Record>> {
    held_for(wb, conn, session, tool_call_id)?.claim(at)
}

/// Chat `<conn>/<session>`'s records go with it.
fn drop_records(wb: &mut Workbench, conn: &str, session: &str) {
    let h = hub(wb);
    if let Some(c) = h.records.get_mut(conn) {
        c.remove(session);
        if c.is_empty() {
            h.records.remove(conn);
        }
    }
    h.owners.retain(|(c, _), o| !(c == conn && o.session == session));
}

/// The connection's agent is Claude Code through Ferrum's own bridge.
fn claude_native(wb: &Workbench, conn: &str) -> bool {
    use ferrum_agent::bridge::BridgeKind;
    use ferrum_agent::registry::AgentKind;
    wb.agent.entry(conn).is_some_and(|e| e.builtin && e.id == CLAUDE && matches!(e.kind, AgentKind::Native { bridge: BridgeKind::Claude, .. }))
}

/// The connection's agent is Codex through Ferrum's own bridge (`codex app-server`; never the
/// `codex-acp` adapter, never a custom ACP agent): the local door's second kind.
fn codex_native(wb: &Workbench, conn: &str) -> bool {
    use ferrum_agent::bridge::BridgeKind;
    use ferrum_agent::registry::AgentKind;
    wb.agent.entry(conn).is_some_and(|e| e.builtin && e.id == CODEX && matches!(e.kind, AgentKind::Native { bridge: BridgeKind::Codex, .. }))
}

/// Which agents the local door is for in this window (the view's sentences): Claude Code through Ferrum's bridge, and Codex through Ferrum's bridge in a local
/// window once a Codex connection of this window exists (its start gave it the
/// address or refused it; the built-in entry alone exists whether or not Codex is installed).
pub fn local_agents(wb: &Workbench) -> (bool, bool) {
    (claude_native(wb, CLAUDE), codex_native(wb, CODEX) && !crate::agent::hostfs::folder_is_remote(wb) && wb.agent.conns.contains_key(CODEX))
}

/// Ferrum's own fact on the card of a Codex request when the connection has had more than one
/// chat since its process started: its one address serves them all.
pub const CODEX_WHICH_CHAT: &str = "Ferrum cannot tell which of Codex's chats sent this.";

/// Why Codex in a remote window gets no local address: its one process
/// would need the relay's port when it starts, and a relay restart changes the port.
pub const CODEX_REMOTE: &str = "Codex in a remote window gets no local address yet; its one process would have to be restarted whenever the remote relay changes its port.";

/// Why connection `conn` (Codex through Ferrum's bridge) cannot be given the local address now,
/// when its process is about to start (None: it can): the local door's window conditions
/// ([`why_not`] for `Door::Local`, every rule of the door), and not in a remote window
/// ([`CODEX_REMOTE`]). Any other connection: [`NOT_ATTACHED`].
pub fn codex_door_refusal(wb: &Workbench, conn: &str) -> Option<&'static str> {
    if !codex_native(wb, conn) {
        return Some(NOT_ATTACHED);
    }
    codex_window_refusal(wb)
}

/// [`codex_door_refusal`]'s window conditions alone (the dump's `whyCodex`, the view's Codex
/// line): not in a remote window, every rule of the local door, and not while the folder has its
/// own Codex configuration ([`CODEX_CONFIG`]; a project `.codex`
/// configuration can define notification commands, MCP servers and the shell environment, so a
/// program it makes Codex start could inherit the address; fail closed until a run with
/// the real Codex shows what it passes on).
pub fn codex_window_refusal(wb: &Workbench) -> Option<&'static str> {
    if crate::agent::hostfs::folder_is_remote(wb) {
        return Some(CODEX_REMOTE);
    }
    if let Some(why) = why_not(wb, Door::Local) {
        return Some(why);
    }
    if wb.agent.project.codex_config {
        return Some(CODEX_CONFIG);
    }
    None
}

/// Codex connection `conn`'s address is closed because of the folder's own Codex configuration:
/// the folder has one now, or had one while its process ran.
pub fn codex_config_closed(wb: &Workbench, conn: &str) -> bool {
    wb.agent.project.codex_config || super::ui(wb).hub.codex_closed.contains(conn)
}

/// A start's scan found the folder's own Codex configuration (a Codex configuration item, or a
/// `.codex` entry in the folder or a parent up to the repository's root): the next Codex process
/// gets no address, and every running one is closed as [`codex_config_appeared`] closes it.
pub fn codex_config_seen(wb: &mut Workbench) {
    wb.agent.project.codex_config = true;
    codex_config_appeared(wb);
}

/// A `.codex` entry of the folder appeared, changed or went while Codex runs (the watcher): every
/// running Codex connection with the address is closed for the rest of its process (also if the
/// entry goes again: a program it made Codex start may still run), and its waiting requests end
/// now with [`CODEX_CONFIG`] (`local_doors_check`). The next start decides by its own scan. Cheap
/// when no Codex connection has the address.
pub fn codex_config_appeared(wb: &mut Workbench) {
    let conns: Vec<String> = hub(wb).local_only.keys().cloned().collect();
    if conns.is_empty() {
        return;
    }
    hub(wb).codex_closed.extend(conns);
    local_doors_check(wb);
}

/// Codex connection `conn` was started with the local address (its process holds it):
/// `folder` the key of the folder it was started in, as [`started`] takes it.
pub fn codex_started(wb: &mut Workbench, conn: &str, folder: Option<String>) {
    let folder = folder.filter(|_| !wb.trust.scratch);
    let h = hub(wb);
    h.local_only.insert(conn.to_string(), folder);
    // a new process: judged by the folder as its start found it
    h.codex_closed.remove(conn);
}

/// Why this message is refused before the service (None: it goes on). Re-evaluated now, at
/// every call: what held when the process started may not hold any more.
fn refusal(wb: &Workbench, conn: &str, server: &str, door: Door) -> Option<&'static str> {
    if door == Door::Local {
        return local_refusal(wb, conn, server);
    }
    // a connection whose processes were never told about the server (or that ended) has
    // none, whatever it sends
    let a = super::ui(wb).hub.attached.get(conn);
    if !claude_native(wb, conn) || server != RESERVED_SERVER || !a.is_some_and(|a| a.told) {
        return Some(NOT_ATTACHED);
    }
    // what holds now, in the words that are true (Vault off, not trusted, ...)
    if let Some(why) = why_not(wb, Door::Sdk) {
        return Some(why);
    }
    // the cell was not refilled for this state: nothing passes until it is
    if !a.is_some_and(|a| a.on) {
        return Some(NOT_AVAILABLE);
    }
    None
}

/// Why a local call of connection `conn` for `server` is refused before the service (None: it
/// goes on): Claude Code through Ferrum's bridge, given the local door when it started, or Codex
/// through Ferrum's bridge whose process was started with the address and whose address still
/// lives (the two kinds named, never another agent), and `Door::Local`'s
/// window conditions now. Nothing of the hub's attachment is read: the door works the same with
/// the `ferrum` server attached or not.
fn local_refusal(wb: &Workbench, conn: &str, server: &str) -> Option<&'static str> {
    let h = &super::ui(wb).hub;
    let given = if claude_native(wb, conn) {
        h.attached.get(conn).is_some_and(|a| a.local)
    } else if codex_native(wb, conn) {
        h.local_only.contains_key(conn) && super::endpoint::conn_address_lives(wb, conn)
    } else {
        false
    };
    if server != RESERVED_SERVER || !given {
        return Some(NOT_ATTACHED);
    }
    let why = why_not(wb, Door::Local);
    // Codex: not while the folder has (or had, during this process) its own Codex configuration;
    // Claude Code's door is not changed by it
    if why.is_none() && codex_native(wb, conn) && codex_config_closed(wb, conn) {
        return Some(CODEX_CONFIG);
    }
    why
}

/// The local door is open for connection `conn` now: its next chat gets the address.
pub fn local_door_open(wb: &Workbench, conn: &str) -> bool {
    local_refusal(wb, conn, RESERVED_SERVER).is_none()
}

/// The hub's `ferrum` server is in connection `conn`'s cell now (its next process is told it).
pub fn hub_attached(wb: &Workbench, conn: &str) -> bool {
    super::ui(wb).hub.attached.get(conn).is_some_and(|a| a.on)
}

/// The folder key connection `conn` was started in (never the agent's).
pub fn folder_of(wb: &Workbench, conn: &str) -> Option<String> {
    let h = &super::ui(wb).hub;
    h.attached.get(conn).and_then(|a| a.folder.clone()).or_else(|| h.local_only.get(conn).cloned().flatten()).filter(|_| !wb.trust.scratch)
}

/// A `tools/call` for a server Ferrum hosts passed the runtime's run control, `held` after the
/// runtime received it (Pause held it that long). `local`: a request of the local address
/// (`vault::endpoint`), whose call the endpoint keeps (its message has no params).
#[allow(clippy::too_many_arguments)]
pub fn on_mcp_request(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, held: Duration, turn: TurnId, server: &str, local: bool, tool_use: Option<String>, message: Value) {
    if local {
        return on_local_request(wb, conn, req, session, held, turn, server, message);
    }
    let route = vhub::route(&message);
    // a tool call: its record is owed from here (a refusal below is the app's answer); a
    // proposal owes none
    if let Route::Call { call, .. } = &route
        && let Some(tool) = Tool::of(call)
    {
        owe_record(wb, conn, req, session, turn.0, tool_use, tool);
    }
    let ended = super::ui(wb).hub.ended.contains(&format!("{conn}/{session}"));
    if let Some(why) = refusal(wb, conn, server, Door::Sdk).or(ended.then_some(CHAT_ENDED)) {
        hub(wb).refused += 1;
        answer(wb, conn, req, rpc_error(&message, why));
        return;
    }
    match route {
        Route::Reply(r) => {
            answer(wb, conn, req, r);
        }
        // the bridge's entry never lingers: a notification or an ignored message is acknowledged
        Route::Notification(_) | Route::Ignore => {
            answer(wb, conn, req, json!({"jsonrpc": "2.0", "result": {}, "id": 0}));
        }
        // a proposal: after the door, before any record, never to the
        // service; answered at once by the app
        Route::Call { id, call: ToolCall::Propose(p) } => super::propose::taken(wb, conn, req, session, turn, &id, p, false),
        Route::Call { id, call } => {
            let arrived = wb.clock.now();
            call_service(wb, conn, req, session, held, arrived, turn, id, call, false)
        }
    }
}

/// A local call: the call the endpoint translated, never anything
/// of the runtime's minimal message but its id (the endpoint's own counter). Its record is owed
/// from here (it has no `tool_use`: a row of its own); [`local_refusal`] and a closed chat
/// refuse it; then it goes on as any call.
#[allow(clippy::too_many_arguments)]
fn on_local_request(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, held: Duration, turn: TurnId, server: &str, message: Value) {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let Some(call) = super::endpoint::take_call(wb, conn, req) else {
        // no request of this window's endpoint waits for it (it ended): nothing to send
        hub(wb).refused += 1;
        answer(wb, conn, req, vhub::tool_error(&id, "cancelled", CANCELLED));
        return;
    };
    // the door first: a chat that could not have made the call gets no row of it,
    // whatever the request was
    let ended = super::ui(wb).hub.ended.contains(&format!("{conn}/{session}"));
    if let Some(why) = refusal(wb, conn, server, Door::Local).or(ended.then_some(CHAT_ENDED)) {
        hub(wb).refused += 1;
        answer(wb, conn, req, vhub::tool_error(&id, "denied", why));
        return;
    }
    let call = match call {
        // a proposal (its route's own refusals included: the translator never makes a response
        // of one): after the door, before any record, never to the service
        Ok(ToolCall::Propose(p)) => return super::propose::taken(wb, conn, req, session, turn, &id, p, true),
        Ok(c) => c,
        Err(refusal) => {
            // the translator's own refusal (a bare query name, an index address with a body):
            // answered as it is, with the app's record
            let mut c = bare_record(RecordTool::Fetch);
            c.outcome = super::endpoint::code_of(&refusal);
            hub(wb).app_records += 1;
            store_record(wb, conn, session, None, Record::of(c, true), turn.0);
            super::endpoint::answer_raw(wb, conn, req, refusal);
            crate::agent::with_rt(wb, conn, |rt, _| rt.answer_mcp(req, Value::Null));
            return;
        }
    };
    if let Some(tool) = Tool::of(&call) {
        owe_record(wb, conn, req, session, turn.0, None, tool);
    }
    let arrived = wb.clock.now();
    call_service(wb, conn, req, session, held, arrived, turn, id, call, true)
}

/// The `who` of a call: `Claude Code · chat "<title>"` (`Codex · chat "<title>"` for a Codex
/// connection), the title revealed, on one line, at most 80 characters.
fn who(wb: &Workbench, conn: &str, session: &str) -> String {
    let title = wb.agent.rt(conn).and_then(|rt| rt.session(session)).and_then(|s| s.title.clone()).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "New chat".into());
    let agent = if codex_native(wb, conn) { "Codex" } else { "Claude Code" };
    format!("{agent} \u{b7} chat \"{}\"", one_line(&title, 80))
}

/// `s` revealed, its line breaks and tabs made spaces, at most `max` characters ("..." added
/// when cut).
fn one_line(s: &str, max: usize) -> String {
    let shown: String = ferrum_agent::policy::reveal_text(s).chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }).collect();
    if shown.chars().count() <= max {
        return shown;
    }
    let mut out: String = shown.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

/// Calls one prompt turn may send to `fetch` before a card asks the user to continue:
/// the 201st waits on the limit card, before it reaches the service.
pub const TURN_LIMIT: u32 = 200;

/// Send call `req` to the service (`arrived`: the workbench clock when its `McpRequest` came;
/// a call the turn's limit held keeps its first time).
#[allow(clippy::too_many_arguments)]
fn call_service(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, held: Duration, arrived: Duration, turn: TurnId, id: Value, call: ToolCall, local: bool) {
    // a proposal never reaches the service (fail closed: no `HubCall` is built for one, and
    // nothing is sent)
    let Some(tool) = Tool::of(&call) else {
        let r = ferrum_vault::propose::Refused::Unreadable;
        answer(wb, conn, req, vhub::tool_error(&id, r.code(), r.sentence()));
        return;
    };
    // the key taken when the connection started (`started`), never the agent's; none in a
    // scratch folder
    // (a Codex connection's from when it started with the address)
    let folder = folder_of(wb, conn);
    // The vault is not open here: answered now, without starting the service (its `Load` is
    // the user's: an agent's call never reaches the key store) and without a prompt.
    let open = super::ui(wb).svc.is_some() && super::ui(wb).snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::Open));
    if !open {
        let kind = locked_kind(wb, folder.as_deref());
        answer(wb, conn, req, vhub::tool_error(&id, "vault_locked", kind.locked_text()));
        notice(wb, conn, session, kind);
        return;
    }
    // The turn's limit: the 201st `fetch` (and any later one of the turn while its card waits)
    // is held on the limit card and never reaches the service until the user allows more.
    if tool == Tool::Fetch {
        let k = (conn.to_string(), turn.0);
        let (sent, allowed) = hub(wb).turn_fetches.get(&k).copied().unwrap_or((0, TURN_LIMIT));
        let behind = hub(wb).limits.iter().any(|((c, _), l)| c == conn && l.turn == turn.0);
        if sent >= allowed || behind {
            // a local call too: held on the same card, its HTTP request open
            let l = Limited { session: session.to_string(), turn: turn.0, rpc_id: id, local, arrived, held, card: None, call };
            return hold(wb, conn, req, l, sent);
        }
    }
    let mode = wb.agent.rt(conn).and_then(|rt| rt.session(session)).and_then(|s| s.mode.clone());
    let chat = format!("{conn}/{session}");
    // The window's mode now, when the call is sent (the one place a `HubCall` is built; never
    // from the agent): the service refuses an Agent Mode window's call unless Vault in Agent Mode
    // is on at that moment.
    let window = if crate::agent_mode::is_agent(wb) { HubWindow::AgentMode } else { HubWindow::Editor };
    let hc = HubCall { chat: chat.clone(), who: who(wb, conn, session), turn: turn.0, folder: folder.clone(), window, mode: chat_mode(mode.as_deref()), tool: call };
    let (c, s, rpc) = (conn.to_string(), session.to_string(), id.clone());
    let svc = super::send(wb, Command::HubCall(Box::new(hc)), move |wb, _cx, r| finished(wb, &c, &s, req, &rpc, tool, folder.as_deref(), turn.0, r));
    if svc == 0 {
        answer(wb, conn, req, vhub::tool_error(&id, "vault_locked", LOCKED_NOT_OPEN));
        return;
    }
    let epoch = super::ui(wb).svc_epoch;
    let h = hub(wb);
    // its record now comes from this service (the `tool_use` stays with the owed record)
    if let Some(o) = h.owners.get_mut(&(conn.to_string(), req.0)) {
        o.svc = Some((epoch, svc));
    }
    h.sent += 1;
    *h.turn_calls.entry((conn.to_string(), turn.0)).or_default() += 1;
    if tool == Tool::Fetch {
        h.turn_fetches.entry((conn.to_string(), turn.0)).or_insert((0, TURN_LIMIT)).0 += 1;
    }
    h.chats.insert(chat.clone());
    h.calls.insert((conn.to_string(), req.0), Call { chat, session: session.to_string(), rpc_id: id, local, arrived, held, card: None, write: false, request: None, epoch, window, svc });
}

/// The chat's notice row when a request of the agent held a stored key: no
/// key and no request text.
pub const KEY_IN_REQUEST: &str = "A request from the agent held one of your stored keys and was refused.";

/// What the 201st call is answered when the user chose Stop on the limit card.
pub const LIMIT_STOPPED: &str = vhub::LIMIT_STOPPED;

/// Hold `l` (call `req`) behind the turn's limit: the turn's first held call gets the limit
/// card ("This turn made `made` requests. Continue?"), shown only in the chat on screen of its
/// connection (else it is refused, as a request card would be); a later one waits behind it.
fn hold(wb: &mut Workbench, conn: &str, req: McpReqId, mut l: Limited, made: u32) {
    let carded = hub(wb).limits.iter().any(|((c, _), x)| c == conn && x.turn == l.turn && x.card.is_some());
    if !carded {
        let chat = format!("{conn}/{}", l.session);
        if hub(wb).ended.contains(&chat) || !shown_here(wb, conn, &l.session) {
            answer(wb, conn, req, vhub::tool_error(&l.rpc_id, "denied", NOT_SHOWN));
            return;
        }
        let card = super::cards::limit_card(made, &l.rpc_id.to_string());
        let Some(pid) = crate::agent::with_rt(wb, conn, |rt, _| rt.park_connection(req, card)).flatten() else {
            answer(wb, conn, req, vhub::tool_error(&l.rpc_id, "denied", NOT_SHOWN));
            return;
        };
        l.card = Some(pid);
        hub(wb).limit_cards += 1;
    }
    let local = l.local;
    hub(wb).limits.insert((conn.to_string(), req.0), l);
    // its client waits with nothing written; it leaves the listener's count of 8
    if local {
        super::endpoint::hold(wb, conn, req);
    }
}

/// The held calls of connection `conn`'s turn `turn`, in the order they came.
fn held_of(wb: &mut Workbench, conn: &str, turn: u64) -> Vec<u64> {
    hub(wb).limits.iter().filter(|((c, _), l)| c == conn && l.turn == turn).map(|((_, r), _)| *r).collect()
}

/// The limit card's own call left without its answer (the agent stopped waiting, its cancel):
/// the next held call of the turn, if any, gets the card.
fn limit_card_gone(wb: &mut Workbench, conn: &str, turn: u64) {
    let carded = hub(wb).limits.iter().any(|((c, _), x)| c == conn && x.turn == turn && x.card.is_some());
    let Some(next) = held_of(wb, conn, turn).first().copied().filter(|_| !carded) else { return };
    let Some(l) = hub(wb).limits.remove(&(conn.to_string(), next)) else { return };
    let made = hub(wb).turn_fetches.get(&(conn.to_string(), turn)).map_or(TURN_LIMIT, |f| f.0);
    hold(wb, conn, McpReqId(next), l, made);
}

/// The user answered the limit card `prompt` of call `req` (only through `answer_connection`,
/// as every card; never a `HubDecide`: nothing of it goes to the service). "Allow 200 More"
/// adds [`TURN_LIMIT`] to the turn's allowance and lets its held calls go, in order, through
/// every check a call gets; "Stop" answers this call `denied` and stops the chat (its other
/// held calls end with the turn).
pub(super) fn limit_answered(wb: &mut Workbench, conn: &str, prompt: PromptId, req: McpReqId, choice: &ferrum_agent::runtime::Choice) {
    use ferrum_agent::runtime::Choice;
    let key = (conn.to_string(), req.0);
    if !hub(wb).limits.get(&key).is_some_and(|l| l.card == Some(prompt)) {
        return;
    }
    match choice {
        Choice::AllowOnce => {
            let Some(turn) = hub(wb).limits.get(&key).map(|l| l.turn) else { return };
            let h = hub(wb);
            h.more_allowed += 1;
            h.turn_fetches.entry((conn.to_string(), turn)).or_insert((0, TURN_LIMIT)).1 += TURN_LIMIT;
            // all of the turn's held calls leave the hold first (a call sent below is not
            // held again behind the ones still to go)
            let all: Vec<(u64, Limited)> = held_of(wb, conn, turn).into_iter().filter_map(|r| hub(wb).limits.remove(&(conn.to_string(), r)).map(|l| (r, l))).collect();
            for (r, l) in all {
                // what held when it came may not hold now (Vault off, the chat ended)
                // a local call's client must still wait (its going away may not
                // have reached this thread yet)
                if !still_served(wb, conn, &l.session, l.local) || (l.local && !super::endpoint::client_waits(wb, conn, McpReqId(r))) {
                    answer(wb, conn, McpReqId(r), cancelled(&l.rpc_id));
                    continue;
                }
                call_service(wb, conn, McpReqId(r), &l.session, l.held, l.arrived, TurnId(turn), l.rpc_id, l.call, l.local);
            }
        }
        Choice::Deny => {
            let Some(l) = hub(wb).limits.remove(&key) else { return };
            answer(wb, conn, req, vhub::tool_error(&l.rpc_id, "denied", LIMIT_STOPPED));
            crate::agent::stop_chat(wb, conn, &l.session);
        }
        _ => {}
    }
}

/// The service answered a call: the agent gets its answer (when the runtime still waits for
/// it), a call that needs a card waits for the user on one ([`park`]; one that cannot is
/// dropped from the service), and the chat gets its notice row when the answer says nothing is
/// on for the folder or the vault is locked.
#[allow(clippy::too_many_arguments)]
fn finished(wb: &mut Workbench, conn: &str, session: &str, req: McpReqId, rpc_id: &Value, tool: Tool, folder: Option<&str>, turn: u64, r: Result<Outcome, Failure>) {
    // a call ended by the app already (a closed chat, Vault off) was answered then
    let call = hub(wb).calls.remove(&(conn.to_string(), req.0));
    let live = call.is_some();
    // A request that held a stored key is never silent: one notice row per turn. The
    // service ends the turn's other fetches itself.
    if matches!(&r, Ok(Outcome::Hub(HubReply::Error { code, .. })) if code == "secret_in_request")
        && hub(wb).key_noticed.insert((format!("{conn}/{session}"), turn))
    {
        crate::agent::push_extra_in(wb, conn, session, crate::agent::Extra::Notice(KEY_IN_REQUEST.to_string()));
    }
    if let (Some(call), Ok(Outcome::Hub(HubReply::NeedsCard(f)))) = (call, &r)
        && f.call == call.svc
    {
        // a local call too: the same card, its HTTP request held
        park(wb, conn, req, call, f);
        return;
    }
    let kind = locked_kind(wb, folder);
    let shown = live.then(|| notice_for(&r, tool, kind, nothing_on(wb, folder))).flatten();
    let (message, cancel) = answer_of(rpc_id, tool, r, kind.locked_text());
    if let Some(call) = cancel {
        // (a `NeedsCard` comes only from the service that runs: a stopped one's commands end
        // with a failure)
        let epoch = super::ui(wb).svc_epoch;
        cancel_in_service(wb, call, epoch);
    }
    answer(wb, conn, req, message);
    if let Some(k) = shown {
        notice(wb, conn, session, k);
    }
}

/// Send `c` only to a service that runs (never starting one: its `Load` is the user's).
fn send_if_running(wb: &mut Workbench, c: Command) {
    if super::ui(wb).svc.is_some() {
        super::send(wb, c, |_, _, _| {});
    }
}

/// The service lets go of call `svc` (a waiting card is dropped, a running request cancelled),
/// when it is the service of generation `epoch` (the call was sent to it): a later service's
/// call of the same id is never named.
fn cancel_in_service(wb: &mut Workbench, svc: u64, epoch: u64) {
    if super::ui(wb).svc.is_none() || super::ui(wb).svc_epoch != epoch {
        return;
    }
    hub(wb).cancels += 1;
    send_if_running(wb, Command::HubCancel { call: svc });
}

/// Cards that may wait for the user at once in one chat (the
/// runtime allows 8 pending calls, the service 64 cards over all chats).
pub const MAX_CARDS_PER_CHAT: usize = 4;

/// What a call is answered when the user denied its card. A fixed sentence: never a fact of
/// the card or its call id.
pub const NO_CARDS: &str = vhub::NO_CARDS;
/// What a call that needed the user's card is answered when no card could be shown for it
/// (its chat ended, or is not the one on screen of its connection, or the runtime took no
/// card): the user never saw it, so it does not say the user decided.
pub const NOT_SHOWN: &str = vhub::NOT_SHOWN;
/// The fifth card of a chat (`rate_limited`).
pub const FOUR_WAITING: &str = vhub::FOUR_WAITING;
/// An approval the service refused to send (the request changed, a grant it cannot keep).
pub const NOT_SENT: &str = vhub::NOT_SENT;
/// An approval later than the agent's own wait (the age check in `vault::cards`).
pub const STOPPED_WAITING: &str = vhub::STOPPED_WAITING;
const CANCELLED: &str = "the call was cancelled";
const LOCKED_NOT_OPEN: &str = "the vault is not open; the user can open it in Ferrum's Vault view";
const LOCKED_NONE: &str = "there is no vault yet; the user can create one in Ferrum's Vault view";
const LOCKED_FAILED: &str = "the vault could not be opened; the user can check it in Ferrum's Vault view";
const LOCKED_NOTHING_ON: &str = "no connection is turned on for this folder; the user can turn one on in Ferrum's Vault view";
const LOCKED: &str = "the vault is locked; the user can unlock it in Ferrum's Vault view";

/// The state a `vault_locked` answer is about, true now: no snapshot yet (the service not used
/// in this window), no vault, a vault that does not open, nothing on for the folder (as the
/// files say: the vault cannot be read), or locked.
fn locked_kind(wb: &Workbench, folder: Option<&str>) -> NoticeKind {
    let Some(s) = super::ui(wb).snap.as_deref().filter(|_| super::ui(wb).svc.is_some()) else { return NoticeKind::NotOpen };
    match &s.vault {
        VaultState::None { .. } => NoticeKind::NoVault,
        VaultState::Failed(_) => NoticeKind::Failed,
        VaultState::Locked if nothing_on(wb, folder) => NoticeKind::NothingOn,
        VaultState::Locked | VaultState::Open => NoticeKind::Locked,
    }
}

/// No template is on for the folder (as the last snapshot says).
fn nothing_on(wb: &Workbench, folder: Option<&str>) -> bool {
    let snap = super::ui(wb).snap.as_deref();
    !folder.is_some_and(|f| snap.is_some_and(|s| s.folders.0.get(f).is_some_and(|st| !st.on.is_empty())))
}

/// A notice row of a chat: one per kind and chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoticeKind {
    /// Nothing is on for the folder.
    NothingOn,
    Locked,
    /// The vault is not open in this window (the service not used yet).
    NotOpen,
    NoVault,
    Failed,
}

/// Where a notice row's link goes: Ferrum's own commands, never anything the agent sent.
pub const OPEN_VAULT: &str = "vault.open";
pub const UNLOCK_VAULT: &str = "vault.unlock";

impl NoticeKind {
    /// The `vault_locked` sentence for the agent.
    fn locked_text(self) -> &'static str {
        match self {
            NoticeKind::NothingOn => LOCKED_NOTHING_ON,
            NoticeKind::Locked => LOCKED,
            NoticeKind::NotOpen => LOCKED_NOT_OPEN,
            NoticeKind::NoVault => LOCKED_NONE,
            NoticeKind::Failed => LOCKED_FAILED,
        }
    }

    /// The row the user sees: (text, link label, command). Each is true for its state; the
    /// command runs at the user's click only (the unlock prompt follows the click, never the
    /// agent's call).
    pub fn row(self) -> (&'static str, &'static str, &'static str) {
        match self {
            NoticeKind::NothingOn => ("Claude Code asked for your connections. None is turned on for this folder.", "Choose connections...", OPEN_VAULT),
            NoticeKind::Locked => ("Claude Code asked for your connections. The vault is locked.", "Unlock...", UNLOCK_VAULT),
            NoticeKind::NotOpen => ("Claude Code asked for your connections. The vault is not open in this window.", "Open the vault...", UNLOCK_VAULT),
            NoticeKind::NoVault => ("Claude Code asked for your connections. There is no vault yet.", "Set up the vault...", OPEN_VAULT),
            NoticeKind::Failed => ("Claude Code asked for your connections. The vault could not be opened.", "Show the vault...", OPEN_VAULT),
        }
    }
}

/// The notice a service answer calls for, if any. Pure. `list` with no template and some
/// off for the folder, or `unknown_connection` with nothing on: nothing is on; `vault_locked`:
/// the locked state `locked` (true now).
fn notice_for(r: &Result<Outcome, Failure>, tool: Tool, locked: NoticeKind, nothing_on: bool) -> Option<NoticeKind> {
    match r {
        Ok(Outcome::Hub(HubReply::Result(v))) if tool == Tool::List => {
            let none = v.get("templates").and_then(Value::as_array).is_some_and(|t| t.is_empty());
            let off = v.get("off_in_this_folder").and_then(Value::as_u64).unwrap_or(0);
            (none && off > 0).then_some(NoticeKind::NothingOn)
        }
        Ok(Outcome::Hub(HubReply::Error { code, .. })) if code == "unknown_connection" && nothing_on => Some(NoticeKind::NothingOn),
        Ok(Outcome::Hub(HubReply::Error { code, .. })) if code == "vault_locked" => Some(locked),
        _ => None,
    }
}

/// Show `kind`'s notice row in chat `<conn>/<session>`, once per chat.
fn notice(wb: &mut Workbench, conn: &str, session: &str, kind: NoticeKind) {
    if !hub(wb).noticed.insert((format!("{conn}/{session}"), kind)) {
        return;
    }
    let (text, label, command) = kind.row();
    crate::agent::push_extra_in(wb, conn, session, crate::agent::Extra::Link { text: text.to_string(), label, command });
}

/// The agent's answer to the service's reply, and the `HubCall` to drop from the service (a
/// call that waits for a card). Pure. A card's facts and its call id are never in the answer.
fn answer_of(rpc_id: &Value, tool: Tool, r: Result<Outcome, Failure>, locked: &str) -> (Value, Option<u64>) {
    match r {
        Ok(Outcome::Hub(HubReply::Result(v))) => {
            let v = if tool == Tool::Fetch { v } else { revealed(v) };
            (vhub::tool_result(rpc_id, &v), None)
        }
        Ok(Outcome::Hub(HubReply::Error { code, message })) if code == "vault_locked" => {
            let _ = message;
            (vhub::tool_error(rpc_id, &code, locked), None)
        }
        Ok(Outcome::Hub(HubReply::Error { code, message })) => (vhub::tool_error(rpc_id, &code, &message), None),
        Ok(Outcome::Hub(HubReply::NeedsCard(f))) => (vhub::tool_error(rpc_id, "denied", NOT_SHOWN), Some(f.call)),
        // the service stopped (Vault turned off) or answered something else: nothing was sent
        _ => (vhub::tool_error(rpc_id, "cancelled", CANCELLED), None),
    }
}

/// Answer call `req` of `call` (removed from `calls` already) with `code` and `message`, and
/// drop it from the service.
fn refuse_card(wb: &mut Workbench, conn: &str, req: McpReqId, call: &Call, code: &str, message: &str) {
    cancel_in_service(wb, call.svc, call.epoch);
    answer(wb, conn, req, vhub::tool_error(&call.rpc_id, code, message));
}

/// The chat of `session` is the one on screen of connection `conn` (its card can be shown:
/// in the chat, or behind the toast while the chat is hidden).
fn shown_here(wb: &Workbench, conn: &str, session: &str) -> bool {
    wb.agent.conns.get(conn).and_then(|c| c.session.as_deref()) == Some(session)
}

/// A call that needs the user's card ([`HubReply::NeedsCard`] naming `call.svc`): parked as
/// the runtime's connection card, unless its chat is not the one on screen of its connection
/// or already has [`MAX_CARDS_PER_CHAT`] waiting (then refused and dropped from the service).
/// A waiting card of the same chat with the same JSON-RPC id (type included) AND the same door
/// is superseded: its call is dropped from the service before the new card is shown (the
/// runtime then ends that card and answers its call `cancelled`). A local call's id is the
/// endpoint's own counter, so local id N and the agent's id N never supersede each other
/// (as the runtime's own "the same door only"). A local call's HTTP
/// request is then held (`vault::endpoint::hold`).
fn park(wb: &mut Workbench, conn: &str, req: McpReqId, mut call: Call, f: &CardFacts) {
    let key = (conn.to_string(), req.0);
    let ended = hub(wb).ended.contains(&call.chat);
    if ended || !shown_here(wb, conn, &call.session) {
        return refuse_card(wb, conn, req, &call, "denied", NOT_SHOWN);
    }
    let waiting = hub(wb).calls.values().filter(|c| c.chat == call.chat && c.card.is_some()).count();
    let older: Vec<(String, u64)> = hub(wb).calls.iter().filter(|((c, _), x)| c == conn && x.session == call.session && x.local == call.local && x.rpc_id == call.rpc_id && x.card.is_some()).map(|(k, _)| k.clone()).collect();
    if waiting - older.len() >= MAX_CARDS_PER_CHAT {
        hub(wb).over_limit += 1;
        return refuse_card(wb, conn, req, &call, "rate_limited", FOUR_WAITING);
    }
    for k in older {
        if let Some(old) = hub(wb).calls.remove(&k) {
            hub(wb).superseded += 1;
            cancel_in_service(wb, old.svc, old.epoch);
        }
    }
    let name = wb.agent.display_name(conn);
    let mut card = super::cards::card_of(f, &name, &call.rpc_id.to_string());
    // a request through a Codex connection's one address: its chat is the one whose turn ran,
    // which need not be the one whose command sent it once the connection HAS HAD two chats since
    // its process started (a count that only grows, a closed chat included)
    if call.local && codex_native(wb, conn) && super::endpoint::chats_since_start(wb, conn) > 1 {
        card.facts.push(CODEX_WHICH_CHAT.to_string());
    }
    let Some(pid) = crate::agent::with_rt(wb, conn, |rt, _| rt.park_connection(req, card)).flatten() else {
        return refuse_card(wb, conn, req, &call, "denied", NOT_SHOWN);
    };
    call.card = Some(pid);
    call.write = f.write || f.deletes;
    if let Some(o) = hub(wb).owners.get_mut(&key) {
        o.write = call.write;
    }
    call.request = Some(std::sync::Arc::from(super::cards::request_text(f)));
    let local = call.local;
    let h = hub(wb);
    h.cards += 1;
    h.calls.insert(key, call);
    // its client waits with nothing written; it leaves the listener's count of 8
    if local {
        super::endpoint::hold(wb, conn, req);
    }
}

/// The whole request of connection `conn`'s waiting card `prompt` (Open Request), while it
/// waits: never anything another card or the agent names.
pub(super) fn request_of(wb: &Workbench, conn: &str, prompt: PromptId) -> Option<std::sync::Arc<str>> {
    super::ui(wb).hub.calls.iter().find(|((c, _), call)| c == conn && call.card == Some(prompt)).and_then(|(_, call)| call.request.clone())
}

/// Did the service add the path rule the card of its call `svc` (of generation `epoch`) asked
/// for? The service's own word, from the call's record; None: no record of it came (the
/// service ended first).
pub(super) fn take_path_rule(wb: &mut Workbench, epoch: u64, svc: u64) -> Option<bool> {
    hub(wb).path_rules.remove(&(epoch, svc))
}

/// A parked card's call, for the user's decision on it (`vault::cards`).
pub(super) struct CardCall {
    /// The `HubCall`'s command id, stored when the card was parked: what `HubDecide` names.
    pub svc: u64,
    /// The generation of the service `svc` belongs to.
    pub epoch: u64,
    pub rpc_id: Value,
    pub arrived: Duration,
    /// How long Pause held it before it reached the app.
    pub held: Duration,
    /// It came through the local address: its door is `Door::Local`, and its client must still
    /// wait for an Allow to send anything.
    pub local: bool,
    pub session: String,
}

/// The call of connection `conn`'s runtime call `req` whose live card is `prompt` (None: no
/// such card waits: it ended, was decided, or was never parked by the app; or its service is
/// not the one that runs now: a new service's call of the same id is never decided).
pub(super) fn card_call(wb: &Workbench, conn: &str, req: McpReqId, prompt: PromptId) -> Option<CardCall> {
    let epoch = super::ui(wb).svc_epoch;
    let c = super::ui(wb).hub.calls.get(&(conn.to_string(), req.0)).filter(|c| c.card == Some(prompt) && c.epoch == epoch)?;
    Some(CardCall { svc: c.svc, epoch: c.epoch, rpc_id: c.rpc_id.clone(), arrived: c.arrived, held: c.held, local: c.local, session: c.session.clone() })
}

/// The hub still serves chat `<conn>/<session>` now through the call's door (re-checked at the
/// user's answer): `local`, the local address's ([`local_refusal`]: the hub's attachment is not
/// read), else the `ferrum` server's.
pub(super) fn still_served(wb: &Workbench, conn: &str, session: &str, local: bool) -> bool {
    let door = if local { Door::Local } else { Door::Sdk };
    refusal(wb, conn, RESERVED_SERVER, door).is_none() && !super::ui(wb).hub.ended.contains(&format!("{conn}/{session}"))
}

/// The vault service runs (a decision is never what starts it).
pub(super) fn service_runs(wb: &Workbench) -> bool {
    super::ui(wb).svc.is_some()
}

/// A card's call ends without a decision sent: the agent is answered `cancelled` (with
/// `stopped`: the agent had stopped waiting), the service drops the call.
pub(super) fn drop_card_call(wb: &mut Workbench, conn: &str, req: McpReqId, call: &CardCall, stopped: Option<&str>) {
    hub(wb).calls.remove(&(conn.to_string(), req.0));
    if stopped.is_some() {
        hub(wb).stale += 1;
    }
    cancel_in_service(wb, call.svc, call.epoch);
    answer(wb, conn, req, vhub::tool_error(&call.rpc_id, "cancelled", if stopped.is_some() { STOPPED_WAITING } else { CANCELLED }));
}

/// What a write is answered when the user allows its card while the chat's mode changes nothing
/// (the service's own sentence for a write that arrives then).
pub const READ_ONLY_NOW: &str = "the chat is in a mode that changes nothing";

/// The chat `<conn>/<session>` is in a mode that changes nothing now (Plan): checked at the
/// click, as the door is, beside `mode_changed`, which ends the write cards.
pub(super) fn read_only_now(wb: &Workbench, conn: &str, session: &str) -> bool {
    let mode = wb.agent.rt(conn).and_then(|rt| rt.session(session)).and_then(|s| s.mode.clone());
    chat_mode(mode.as_deref()) == ChatMode::ReadOnly
}

/// A card's call is refused at the user's click (its write may not run in the chat's mode
/// now): it leaves, the service drops it, the agent gets `code` with `message`. Nothing is sent.
pub(super) fn refuse_at_click(wb: &mut Workbench, conn: &str, req: McpReqId, call: &CardCall, code: &str, message: &str) {
    hub(wb).calls.remove(&(conn.to_string(), req.0));
    cancel_in_service(wb, call.svc, call.epoch);
    answer(wb, conn, req, vhub::tool_error(&call.rpc_id, code, message));
}

/// The user denied a card: its call leaves, the agent is told with the fixed sentence.
pub(super) fn denied_by_user(wb: &mut Workbench, conn: &str, req: McpReqId, call: &CardCall) {
    hub(wb).calls.remove(&(conn.to_string(), req.0));
    answer(wb, conn, req, vhub::tool_error(&call.rpc_id, "denied", NO_CARDS));
}

/// A `HubDecide` goes to the service (counted).
pub(super) fn decide_sent(wb: &mut Workbench) {
    hub(wb).decides += 1;
}

/// The user allowed a card: the call waits for the service's answer to the decision (no card
/// any more; an end of its chat still cancels it there).
pub(super) fn deciding(wb: &mut Workbench, conn: &str, req: McpReqId) {
    if let Some(c) = hub(wb).calls.get_mut(&(conn.to_string(), req.0)) {
        c.card = None;
        c.request = None;
    }
}

/// The service answered a decision: the agent gets the result (when the call was not ended
/// by the app meanwhile: that answered it and cancelled it in the service).
pub(super) fn decided(wb: &mut Workbench, conn: &str, req: McpReqId, rpc_id: &Value, r: Result<Outcome, Failure>) {
    if hub(wb).calls.remove(&(conn.to_string(), req.0)).is_none() {
        return;
    }
    let locked = locked_kind(wb, None).locked_text();
    answer(wb, conn, req, decided_answer(rpc_id, r, locked));
}

/// The agent's answer to the service's reply to a decision. Pure. `denied` and `cancelled`
/// get fixed sentences; nothing of the card is in it.
fn decided_answer(rpc_id: &Value, r: Result<Outcome, Failure>, locked: &str) -> Value {
    match r {
        Ok(Outcome::Hub(HubReply::Result(v))) => vhub::tool_result(rpc_id, &v),
        Ok(Outcome::Hub(HubReply::Error { code, .. })) if code == "denied" => vhub::tool_error(rpc_id, "denied", NOT_SENT),
        Ok(Outcome::Hub(HubReply::Error { code, .. })) if code == "vault_locked" => vhub::tool_error(rpc_id, "vault_locked", locked),
        Ok(Outcome::Hub(HubReply::Error { code, message })) if code != "cancelled" => vhub::tool_error(rpc_id, &code, &message),
        _ => vhub::tool_error(rpc_id, "cancelled", CANCELLED),
    }
}

/// Every string of `v` (keys included) through `reveal_text`: one walk for both tools whose
/// answers carry the user's text without a card.
fn revealed(v: Value) -> Value {
    match v {
        Value::String(s) => Value::String(ferrum_agent::policy::reveal_text(&s)),
        Value::Array(a) => Value::Array(a.into_iter().map(revealed).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, x)| (ferrum_agent::policy::reveal_text(&k), revealed(x))).collect::<Map<String, Value>>()),
        other => other,
    }
}

/// An MCP notification of a chat (only `notifications/cancelled` is carried): the call of
/// THIS chat whose JSON-RPC id (type included) is the one named is cancelled in the service;
/// its answer, `cancelled`, then reaches the agent. A call waiting on a card ends here: the
/// card says the agent stopped waiting, its place among the chat's
/// [`MAX_CARDS_PER_CHAT`] is free. A raw id is never forwarded.
pub fn on_mcp_notification(wb: &mut Workbench, conn: &str, session: &str, message: &Value) {
    let Route::Notification(Notice::Cancelled { request_id }) = vhub::route(message) else { return };
    // a call the turn's limit holds: it ends here (nothing was sent); its card, if it had it,
    // goes to the next held call of the turn
    // an agent's call only: a local call's id is the endpoint's, never the agent's
    let held: Vec<(String, u64)> = hub(wb).limits.iter().filter(|((c, _), l)| c == conn && !l.local && l.session == session && l.rpc_id == request_id).map(|(k, _)| k.clone()).collect();
    for key in held {
        let Some(l) = hub(wb).limits.remove(&key) else { continue };
        hub(wb).stale += 1;
        if let Some(pid) = l.card {
            card_ends(wb, conn, pid, super::cards::STOPPED_WAITING);
        }
        answer(wb, conn, McpReqId(key.1), vhub::tool_error(&l.rpc_id, "cancelled", STOPPED_WAITING));
        limit_card_gone(wb, conn, l.turn);
    }
    let hit: Vec<(String, u64)> = hub(wb).calls.iter().filter(|((c, _), call)| c == conn && !call.local && call.session == session && call.rpc_id == request_id).map(|(k, _)| k.clone()).collect();
    for key in hit {
        let Some(call) = hub(wb).calls.get(&key) else { continue };
        let (svc, epoch, card) = (call.svc, call.epoch, call.card);
        let Some(pid) = card else {
            cancel_in_service(wb, svc, epoch);
            continue;
        };
        let Some(call) = hub(wb).calls.remove(&key) else { continue };
        hub(wb).stale += 1;
        card_ends(wb, conn, pid, super::cards::STOPPED_WAITING);
        cancel_in_service(wb, svc, epoch);
        answer(wb, conn, McpReqId(key.1), vhub::tool_error(&call.rpc_id, "cancelled", STOPPED_WAITING));
    }
}

/// The runtime ended a pending call without the app's answer (Stop, the turn ended, the agent
/// withdrew it or exited): its service call is cancelled; the runtime answered the agent.
///
/// The card of the call ended too: the runtime's generic "withdrawn" becomes what happened
/// (`why`: "The agent stopped waiting", "Stopped", "The turn ended", "The agent exited"). A
/// held call's limit card passes to the next held call of its turn.
pub fn on_mcp_cancelled(wb: &mut Workbench, conn: &str, req: McpReqId, why: McpEnd) {
    let key = (conn.to_string(), req.0);
    let mut card = None;
    // a request the service runs (or decides) sends its own record when it ends; anything else
    // (a waiting card, a held call, one never sent) is recorded here as cancelled
    let mut running = false;
    if let Some(call) = hub(wb).calls.remove(&key) {
        card = call.card;
        running = call.card.is_none() && call.epoch == super::ui(wb).svc_epoch && service_runs(wb);
        cancel_in_service(wb, call.svc, call.epoch);
    }
    if !running && let Some(o) = hub(wb).owners.remove(&key) {
        let mut c = bare_record(o.tool.record());
        (c.outcome, c.write) = ("cancelled".to_string(), o.write);
        hub(wb).app_records += 1;
        store_record(wb, conn, &o.session, o.tool_use, Record::of(c, true), o.turn);
    }
    // a local call's client is told it was cancelled (the runtime answered nobody)
    super::endpoint::cancelled(wb, conn, req);
    if let Some(l) = hub(wb).limits.remove(&key) {
        card = l.card;
        if card.is_some() {
            limit_card_gone(wb, conn, l.turn);
        }
    }
    let Some(pid) = card else { return };
    let label = if why == McpEnd::AgentStoppedWaiting { super::cards::STOPPED_WAITING } else { why.text() };
    let id = crate::agent::card_id(wb, conn, pid);
    if let Some(c) = wb.agent.cards.get_mut(&id)
        && c.answer.as_deref().is_none_or(|a| a == crate::agent::WITHDRAWN)
    {
        c.answer = Some(label.into());
    }
    wb.agent.chat_dirty = true;
}

/// A prompt turn ended: its counts go (the next turn starts at 0 with [`TURN_LIMIT`]).
pub fn turn_ended(wb: &mut Workbench, conn: &str, turn: TurnId) {
    let h = hub(wb);
    h.turn_calls.remove(&(conn.to_string(), turn.0));
    h.turn_fetches.remove(&(conn.to_string(), turn.0));
    super::propose::turn_ended(wb, conn, turn);
}

/// The agent's answer to a call the app ends (a closed chat, Vault off).
fn cancelled(rpc_id: &Value) -> Value {
    vhub::tool_error(rpc_id, "cancelled", CANCELLED)
}

/// What a card ended by Ferrum (its chat ended, Vault or the hub went off) says.
pub const CARD_ENDED: &str = "Cancelled (the request ended in Ferrum)";

/// What a waiting card says when the user stopped its chat, and what its call is answered.
pub const STOPPED_LABEL: &str = "Stopped";
pub const STOPPED_BY_USER: &str = vhub::STOPPED_BY_USER;
/// What a waiting card says when the vault was locked.
pub const LOCKED_LABEL: &str = "Cancelled (the vault was locked)";
/// A write that was allowed and may be on the wire when its call ended in Ferrum: the agent is never told nothing was sent.
pub const MAY_HAVE_BEEN_SENT: &str = vhub::MAY_HAVE_BEEN_SENT;

/// How calls ended by Ferrum are told: what a waiting card (and a call held by the turn's
/// limit) says, and what its call is answered. Nothing of these was sent.
#[derive(Clone, Copy)]
struct Ending {
    label: &'static str,
    code: &'static str,
    message: &'static str,
}

/// A chat closed, Vault or the hub off, the service or the session gone.
const ENDED: Ending = Ending { label: CARD_ENDED, code: "cancelled", message: CANCELLED };
/// What a waiting card says when the window switched to Agent Mode.
pub const AGENT_MODE_LABEL: &str = "Cancelled (the window switched to Agent Mode)";
/// The window switched to Agent Mode: nothing of its card was sent.
const AGENT_MODE_ENDING: Ending = Ending { label: AGENT_MODE_LABEL, code: "cancelled", message: "the window switched to Agent Mode in Ferrum; nothing was sent" };
/// What a waiting card of an Agent Mode window says when Vault in Agent Mode went off.
pub const AGENT_MODE_OFF_LABEL: &str = "Cancelled (Vault was turned off for Agent Mode)";
/// Vault in Agent Mode went off: nothing of its card was sent.
const AGENT_MODE_OFF_ENDING: Ending = Ending { label: AGENT_MODE_OFF_LABEL, code: "cancelled", message: "Vault was turned off for Agent Mode in Ferrum; nothing was sent" };
/// The user's Stop.
const STOPPED: Ending = Ending { label: STOPPED_LABEL, code: "denied", message: STOPPED_BY_USER };
/// The vault locked.
const LOCKED_ENDING: Ending = Ending { label: LOCKED_LABEL, code: "vault_locked", message: LOCKED };
/// What a waiting write card says when its chat is confirmed in Plan.
pub const PLAN_LABEL: &str = "Cancelled: the chat switched to Plan";
/// What its call is answered: Plan refuses writes, as a write arriving in Plan is.
pub const SWITCHED_TO_PLAN: &str = vhub::SWITCHED_TO_PLAN;
/// The chat confirmed in Plan.
const PLAN_ENDING: Ending = Ending { label: PLAN_LABEL, code: "read_only_mode", message: SWITCHED_TO_PLAN };

/// End the app's calls that `hit` (connection, chat, waits on a card or the turn's limit):
/// each leaves and is answered (when the runtime still waits for it). A waiting card ends
/// saying `how.label` and its call is answered `how`; a call being decided or running is
/// answered for what may have happened: an allowed write `connection_lost` (it may have been
/// applied), anything else `cancelled`. The service lets go of each call; a closed chat is
/// the caller's business.
fn end_calls(wb: &mut Workbench, how: Ending, hit: impl Fn(&str, &str, bool) -> bool) {
    let gone: Vec<((String, u64), Call)> = {
        let h = hub(wb);
        let keys: Vec<(String, u64)> = h.calls.iter().filter(|((c, _), call)| hit(c, &call.chat, call.card.is_some())).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| h.calls.remove(&k).map(|c| (k, c))).collect()
    };
    for ((conn, req), call) in gone {
        // (also when the chat was never recorded: the service lets go of this call)
        cancel_in_service(wb, call.svc, call.epoch);
        end_one(wb, &conn, req, &call, how);
    }
    // the calls the turn's limit holds (never sent to the service)
    let held: Vec<((String, u64), Limited)> = {
        let h = hub(wb);
        let keys: Vec<(String, u64)> = h.limits.iter().filter(|((c, _), l)| hit(c, &format!("{c}/{}", l.session), true)).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| h.limits.remove(&k).map(|l| (k, l))).collect()
    };
    for ((conn, req), l) in held {
        if let Some(pid) = l.card {
            card_ends(wb, &conn, pid, how.label);
        }
        answer(wb, &conn, McpReqId(req), vhub::tool_error(&l.rpc_id, how.code, how.message));
    }
}

/// A change closed the local door of a connection while some of its local calls wait (on a card
/// or behind the limit card): each ends now, its card saying it ended and its client answered
/// `403` with the door's own sentence, nothing sent (the project-settings rule,
/// hosting, Claude Code's safe launch, a remote server without the relay; the hub's own loss
/// ends calls in [`refresh`] already). Cheap: nothing unless a local call waits. Called by
/// [`refresh`] and when the agent's settings change.
pub fn local_doors_check(wb: &mut Workbench) {
    // the Vault terminals' addresses obey the same changes of the window
    super::terminals::check(wb);
    let h = hub(wb);
    let conns: BTreeSet<String> = h.calls.iter().filter(|(_, c)| c.local && c.card.is_some()).map(|((c, _), _)| c.clone()).chain(h.limits.iter().filter(|(_, l)| l.local).map(|((c, _), _)| c.clone())).collect();
    for conn in conns {
        let Some(why) = local_refusal(wb, &conn, RESERVED_SERVER) else { continue };
        let how = Ending { label: CARD_ENDED, code: "denied", message: why };
        let gone: Vec<((String, u64), Call)> = {
            let h = hub(wb);
            let keys: Vec<(String, u64)> = h.calls.iter().filter(|((c, _), x)| *c == conn && x.local && x.card.is_some()).map(|(k, _)| k.clone()).collect();
            keys.into_iter().filter_map(|k| h.calls.remove(&k).map(|c| (k, c))).collect()
        };
        for ((conn, req), call) in gone {
            cancel_in_service(wb, call.svc, call.epoch);
            end_one(wb, &conn, req, &call, how);
        }
        let held: Vec<((String, u64), Limited)> = {
            let h = hub(wb);
            let keys: Vec<(String, u64)> = h.limits.iter().filter(|((c, _), l)| *c == conn && l.local).map(|(k, _)| k.clone()).collect();
            keys.into_iter().filter_map(|k| h.limits.remove(&k).map(|l| (k, l))).collect()
        };
        for ((conn, req), l) in held {
            if let Some(pid) = l.card {
                card_ends(wb, &conn, pid, how.label);
            }
            answer(wb, &conn, McpReqId(req), vhub::tool_error(&l.rpc_id, how.code, how.message));
        }
    }
}

/// Answer call `req` of `call` (removed from `calls` already) as ended in Ferrum by `how`: its
/// waiting card ends saying `how.label`; a call being decided or running is answered for what may
/// have happened (an allowed write `connection_lost`, anything else `cancelled`).
fn end_one(wb: &mut Workbench, conn: &str, req: u64, call: &Call, how: Ending) {
    let message = match call.card {
        // a waiting card ends with its call: answered here, never answerable again
        Some(pid) => {
            card_ends(wb, conn, pid, how.label);
            vhub::tool_error(&call.rpc_id, how.code, how.message)
        }
        None if call.write => vhub::tool_error(&call.rpc_id, "connection_lost", MAY_HAVE_BEEN_SENT),
        None => cancelled(&call.rpc_id),
    };
    answer(wb, conn, McpReqId(req), message);
}

/// The window is in Agent Mode: every call it sent while it was an editor window ends (a waiting
/// card says the window switched to Agent Mode) and the service lets go of each (it holds them as
/// an editor window's, and would judge them so). Its Agent Mode calls stay.
fn end_editor_calls(wb: &mut Workbench) {
    let gone: Vec<((String, u64), Call)> = {
        let h = hub(wb);
        let keys: Vec<(String, u64)> = h.calls.iter().filter(|(_, call)| call.window == HubWindow::Editor).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| h.calls.remove(&k).map(|c| (k, c))).collect()
    };
    for ((conn, req), call) in gone {
        cancel_in_service(wb, call.svc, call.epoch);
        end_one(wb, &conn, req, &call, AGENT_MODE_ENDING);
    }
}

/// The agent confirmed chat `<conn>/<session>` in `mode` (`RuntimeEvent::ModeChanged`: the
/// mode the service decides by). In Plan every waiting WRITE card of that chat ends (Plan refuses writes, so a write card does not outlive the switch): it says
/// [`PLAN_LABEL`], its call is answered `read_only_mode`, nothing was sent, and switching back
/// brings nothing back. Read cards, calls being decided or running and calls held by the
/// turn's limit are untouched. Between the user picking Plan and the agent confirming it a
/// write still gets a card (never a send without the click).
pub fn mode_changed(wb: &mut Workbench, conn: &str, session: &str, mode: &str) {
    if chat_mode(Some(mode)) != ChatMode::ReadOnly || plan_keeps_cards_for_tests(wb) {
        return;
    }
    let chat = format!("{conn}/{session}");
    let gone: Vec<((String, u64), Call)> = {
        let h = hub(wb);
        let keys: Vec<(String, u64)> = h.calls.iter().filter(|((c, _), call)| c == conn && call.chat == chat && call.card.is_some() && call.write).map(|(k, _)| k.clone()).collect();
        keys.into_iter().filter_map(|k| h.calls.remove(&k).map(|c| (k, c))).collect()
    };
    for ((conn, req), call) in gone {
        let Some(pid) = call.card else { continue };
        card_ends(wb, &conn, pid, PLAN_ENDING.label);
        cancel_in_service(wb, call.svc, call.epoch);
        answer(wb, &conn, McpReqId(req), vhub::tool_error(&call.rpc_id, PLAN_ENDING.code, PLAN_ENDING.message));
    }
}

/// Test only (the second guard): `FERRUM_TEST_VAULT_PLAN_KEEPS_CARDS=1` in a
/// debug build's scripted run keeps [`mode_changed`] from ending the write cards, so the mode
/// check at the click is what stands. Read once; compiled in debug builds only.
#[cfg(debug_assertions)]
fn plan_keeps_cards_for_tests(wb: &Workbench) -> bool {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wb.commands.test_mode && *KEEP.get_or_init(|| std::env::var_os("FERRUM_TEST_VAULT_PLAN_KEEPS_CARDS").is_some_and(|v| v == "1"))
}

#[cfg(not(debug_assertions))]
fn plan_keeps_cards_for_tests(_wb: &Workbench) -> bool {
    false
}

/// The app's card `pid` of connection `conn` says `text` as its answer (unless answered).
fn card_ends(wb: &mut Workbench, conn: &str, pid: PromptId, text: &str) {
    let id = crate::agent::card_id(wb, conn, pid);
    if let Some(c) = wb.agent.cards.get_mut(&id)
        && c.answer.is_none()
    {
        c.answer = Some(text.into());
    }
    wb.agent.chat_dirty = true;
}

/// The service's thread ended (or Vault stopped it): every call still recorded ends (a
/// waiting card says it ended in Ferrum, the agent is answered `cancelled`). Nothing goes to
/// a service: the one that held these calls is gone, and the next one numbers its commands
/// from 1 again (a call id of the old one may name another call there). Its chats are
/// forgotten with it.
pub fn service_gone(wb: &mut Workbench) {
    end_calls(wb, ENDED, |_, _, _| true);
    hub(wb).chats.clear();
    // no record comes from a service that is gone
    hub(wb).owners.retain(|_, o| o.svc.is_none());
}

/// One chat ended in Ferrum (another chat took its place on the connection, or it was
/// deleted): its waiting calls are answered `cancelled`, the service lets go of every call and
/// card of it, and it stays ended: its later calls are refused until [`chat_shown`]. Other
/// chats are untouched.
pub fn end_session(wb: &mut Workbench, conn: &str, session: &str) {
    hub(wb).ended.insert(format!("{conn}/{session}"));
    close_session(wb, conn, session);
    drop_records(wb, conn, session);
    // (its proposals' rows stay with the chat, which History can show again: they go only when
    // the chat is deleted, `propose::chat_gone`)
    // its local address stops working at once
    super::endpoint::chat_ended(wb, conn, session);
}

/// The chat's own process is gone ([`session_lost`]): what it waited for ends, but the chat
/// is not ended (its next message starts the session again).
pub fn session_gone(wb: &mut Workbench, conn: &str, session: &str) {
    close_session(wb, conn, session);
}

/// The user shows chat `<conn>/<session>` again: its calls are served again.
pub fn chat_shown(wb: &mut Workbench, conn: &str, session: &str) {
    hub(wb).ended.remove(&format!("{conn}/{session}"));
}

fn close_session(wb: &mut Workbench, conn: &str, session: &str) {
    let chat = format!("{conn}/{session}");
    end_calls(wb, ENDED, |c, ch, _| c == conn && ch == chat);
    if hub(wb).chats.remove(&chat) {
        close_chat(wb, chat);
    }
}

/// Every chat's calls end (Vault, Agents or trust going off): each waiting call is answered
/// `cancelled`, every chat is closed in the service. The connections stay (their cells are
/// [`refresh_attachments`]' business).
pub fn end_all(wb: &mut Workbench, why: &str) {
    log::info!("vault hub: every call ends ({why})");
    end_calls(wb, ENDED, |_, _, _| true);
    let chats: Vec<String> = std::mem::take(&mut hub(wb).chats).into_iter().collect();
    for chat in chats {
        close_chat(wb, chat);
    }
}

/// The vault is no longer open here (Lock, or it closed): every waiting card ends saying so
/// and its call is answered `vault_locked`, and the service lets go of it (it would keep it
/// over a lock); a call held by the turn's limit ends too. Unlocking brings none back: a call
/// after it gets a new card. A request allowed and running is the service's to answer (its
/// lock cancels it, a write as `connection_lost`).
pub fn vault_closed(wb: &mut Workbench) {
    end_calls(wb, LOCKED_ENDING, |_, _, waiting| waiting);
}

/// What holds now goes to every Claude Code connection: its cell (what its next `claude`
/// process is told) and the runtime's list of servers. A connection that loses the server has
/// every waiting call ended: the app's are answered `cancelled` and cancelled in the service,
/// then the runtime ends the rest (the ones Pause holds); a process told about it before keeps
/// its messages carried to the app, which refuses each with the sentence that is true now.
/// Runs on the UI thread before any later message is handled, so no call is answered under
/// the old state. In Agent Mode no call the window sent as an editor window stays
/// ([`end_editor_calls`]).
pub fn refresh_attachments(wb: &mut Workbench) {
    refresh(wb, false);
}

/// What agents get of Vault in Agent Mode changed ([`agent_mode_allowed`], from the snapshot hook
/// of `vault::on_wake`): [`refresh_attachments`], and an Agent Mode window that loses the server
/// because it went off ends its calls saying so. The service ends its own
/// Agent Mode calls too; its waiting cards it drops silently, so the app's end them here.
pub fn agent_mode_changed(wb: &mut Workbench) {
    refresh(wb, true);
}

fn refresh(wb: &mut Workbench, choice: bool) {
    let agent = crate::agent_mode::is_agent(wb);
    if agent {
        end_editor_calls(wb);
    }
    let servers = servers_for(wb);
    let conns: Vec<String> = hub(wb).attached.keys().cloned().collect();
    for conn in conns {
        // the editor tools' server (`agent::open_file`) stays after the Vault's in the cell
        let cell = crate::agent::open_file::with_editor(wb, &conn, servers.clone());
        let (lost, told) = {
            let Some(a) = hub(wb).attached.get_mut(&conn) else { continue };
            a.cell.set(cell);
            let lost = a.on && servers.is_empty();
            a.on = !servers.is_empty();
            a.told |= a.on;
            (lost, a.told)
        };
        let names: Vec<String> = if told { vec![RESERVED_SERVER.to_string()] } else { Vec::new() };
        let names = crate::agent::open_file::names_with_editor(wb, &conn, names);
        if lost {
            // Vault in Agent Mode went off: said so; the window switched to Agent Mode: said so;
            // anything else as Vault off
            let how = match (agent, choice && !agent_mode_allowed(wb)) {
                (true, true) => AGENT_MODE_OFF_ENDING,
                (true, false) => AGENT_MODE_ENDING,
                (false, _) => ENDED,
            };
            end_calls(wb, how, |c, _, _| c == conn);
        }
        crate::agent::with_rt(wb, &conn, |rt, _| {
            if lost {
                // every pending and held call of the server ends now, answered cancelled
                rt.set_mcp_servers(Vec::new());
            }
            rt.set_mcp_servers(names);
        });
    }
    // a change that closed only the local door ends its waiting local calls
    local_doors_check(wb);
    hub(wb).refreshes += 1;
}

/// A turn ended with this error: true when it says the session's own process is gone (the
/// bridge's "agent exited" code, at the end of the text where the runtime puts it; an agent's
/// text ends with its own code).
pub fn session_lost(error: &str) -> bool {
    error.ends_with(&format!("({})", ferrum_agent::jsonrpc::codes::AGENT_EXITED))
}

/// Chat `<conn>/<session>` was stopped by the user (Stop): its calls leave (a waiting card says
/// Stopped, its call is answered `denied`: the user did not let it go), the service drops what
/// it holds of it. Runs before the runtime ends the turn, so the agent gets these answers.
pub fn chat_closed(wb: &mut Workbench, conn: &str, session: &str) {
    let chat = format!("{conn}/{session}");
    end_calls(wb, STOPPED, |c, ch, _| c == conn && ch == chat);
    if hub(wb).chats.remove(&chat) {
        close_chat(wb, chat);
    }
}

/// Connection `conn` ended (its agent exited, or it was stopped): every chat of it is closed.
pub fn conn_ended(wb: &mut Workbench, conn: &str) {
    let prefix = format!("{conn}/");
    // its calls and cards end: answered (while the runtime is still there) and dropped from
    // the service
    end_calls(wb, ENDED, |c, _, _| c == conn);
    let h = hub(wb);
    h.attached.remove(conn);
    h.local_only.remove(conn);
    h.codex_closed.remove(conn);
    h.ended.retain(|c| !c.starts_with(&prefix));
    h.calls.retain(|(c, _), _| c != conn);
    h.turn_calls.retain(|(c, _), _| c != conn);
    h.key_noticed.retain(|(chat, _)| !chat.starts_with(&prefix));
    h.turn_fetches.retain(|(c, _), _| c != conn);
    h.limits.retain(|(c, _), _| c != conn);
    // its chats' records go with them
    h.records.remove(conn);
    h.owners.retain(|(c, _), _| c != conn);
    let gone: Vec<String> = h.chats.iter().filter(|c| c.starts_with(&prefix)).cloned().collect();
    for chat in gone {
        hub(wb).chats.remove(&chat);
        close_chat(wb, chat);
    }
    // its chats' local addresses go with it
    super::endpoint::conn_ended(wb, conn);
    super::propose::conn_ended(wb, conn);
}

/// The service lets go of everything of `chat` (a service that does not run holds nothing).
fn close_chat(wb: &mut Workbench, chat: String) {
    hub(wb).chats_closed += 1;
    send_if_running(wb, Command::HubChatClosed { chat });
}

/// Every connection ended (folder switch, trust change, Agents off): every chat is closed.
pub fn all_ended(wb: &mut Workbench) {
    let conns: BTreeSet<String> = {
        let h = hub(wb);
        h.chats.iter().filter_map(|c| c.split_once('/').map(|(k, _)| k.to_string())).chain(h.attached.keys().cloned()).chain(h.local_only.keys().cloned()).chain(h.calls.keys().map(|(c, _)| c.clone())).collect()
    };
    for c in conns {
        conn_ended(wb, &c);
    }
    hub(wb).ended.clear();
    super::endpoint::all_ended(wb);
    super::propose::all_ended(wb);
}

/// `/vault/hub`: switches and counts, never a value or an argument.
pub fn dump(wb: &Workbench) -> Value {
    let h = &super::ui(wb).hub;
    let turns: Map<String, Value> = h.turn_calls.iter().map(|((c, t), n)| (format!("{c}/{t}"), json!(n))).collect();
    json!({
        "enabled": attachment_enabled(wb),
        "servers": servers_for(wb).len(),
        // why none is attached now (a fixed sentence; null: it is)
        "why": why_not(wb, Door::Sdk),
        // why the local address is closed now (null: open), and the connections given it
        "whyLocal": why_not(wb, Door::Local),
        "local": h.attached.iter().filter(|(_, a)| a.local).map(|(k, _)| k).chain(h.local_only.keys()).collect::<Vec<_>>(),
        // Codex's connections given the address at their start, and why one starting now would
        // not get it (null: it would)
        "codexLocal": h.local_only.keys().collect::<Vec<_>>(),
        "whyCodex": codex_window_refusal(wb),
        // the folder has its own Codex configuration, and the Codex connections closed by it
        "codexConfig": wb.agent.project.codex_config,
        "codexClosed": h.codex_closed.iter().collect::<Vec<_>>(),
        "attached": h.attached.iter().filter(|(_, a)| a.on).map(|(k, _)| k).collect::<Vec<_>>(),
        "told": h.attached.iter().filter(|(_, a)| a.told).map(|(k, _)| k).collect::<Vec<_>>(),
        "notices": h.noticed.len(),
        "ended": h.ended.len(),
        "refreshes": h.refreshes,
        "calls": h.calls.len(),
        "cards": h.cards,
        "waiting": h.calls.values().filter(|c| c.card.is_some()).count(),
        "cancels": h.cancels,
        "decides": h.decides,
        "stale": h.stale,
        "superseded": h.superseded,
        "overLimit": h.over_limit,
        "limitWaiting": h.limits.values().filter(|l| l.card.is_some()).count(),
        "limitHeld": h.limits.len(),
        "limitCards": h.limit_cards,
        "moreAllowed": h.more_allowed,
        "turnCalls": turns,
        "sent": h.sent,
        "refused": h.refused,
        "chatsClosed": h.chats_closed,
        "records": h.records.values().flat_map(|c| c.values()).map(|c| c.by_id.len()).sum::<usize>(),
        "recordsIn": h.records_in,
        "appRecords": h.app_records,
        "recordRows": h.record_rows,
        "owed": h.owners.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a release build run with `--script` fails closed: no hub even once the
    /// attachment is verified, and no OS key store.
    #[test]
    fn a_scripted_release_run_never_attaches_or_reads_the_key_store() {
        assert!(!enabled(true, false, true));
        assert!(enabled(true, false, false) && enabled(true, true, true));
        assert!(!crate::vault::os_keystore_allowed(true, false));
        assert!(crate::vault::os_keystore_allowed(false, false) && crate::vault::os_keystore_allowed(false, true));
        assert!(!crate::vault::os_keystore_allowed(true, true));
    }

    /// Unverified never attaches, in any build or mode; verified attaches except in
    /// a scripted run of a release build.
    #[test]
    fn only_verification_turns_it_on_and_a_scripted_release_run_never() {
        for verified in [false, true] {
            for debug in [false, true] {
                for test_mode in [false, true] {
                    // A release build under --script never attaches
                    let want = verified && (debug || !test_mode);
                    assert_eq!(enabled(verified, debug, test_mode), want, "verified {verified}, debug {debug}, test mode {test_mode}");
                }
            }
        }
        // No value of any variable can turn it on: an unverified build never attaches
        assert!(!enabled(false, true, true) && !enabled(false, true, false) && !enabled(false, false, false));
    }

    /// The live check (claude 2.1.337) passed: the attachment is verified.
    #[test]
    fn verified_attaches_in_every_window_except_a_scripted_release_run() {
        let verified = std::hint::black_box(VAULT_HUB_VERIFIED);
        assert!(verified, "set by the commit that quotes the live check's PASS lines");
        assert!(!enabled(verified, false, true), "a scripted run of a release build");
        assert!(enabled(verified, false, false), "a release build, interactive");
        assert!(enabled(verified, true, false), "an interactive debug window");
        assert!(enabled(verified, true, true), "a debug build in scripted test mode, no variable");
    }

    /// A subagent's tool call is shown as a step under its launching row: a record of it
    /// belongs there, not on a row of its own.
    #[test]
    fn a_subagents_step_is_a_row_of_the_chat() {
        use ferrum_agent::runtime::{SessionState, TranscriptItem};
        let mut s = SessionState::default();
        s.transcript.push(TranscriptItem::Tool("task1".into()));
        let mut run = ferrum_agent::subagent::SubagentRun::default();
        run.steps.push_back("step1".into());
        s.subagents.insert("task1".into(), run);
        assert!(has_row(&s, "task1") && has_row(&s, "step1"));
        assert!(!has_row(&s, "other"));
        assert!(shown_ids(&s).contains("step1"));
    }

    #[test]
    fn chat_modes() {
        assert_eq!(chat_mode(Some("plan")), ChatMode::ReadOnly);
        assert_eq!(chat_mode(Some("auto")), ChatMode::Auto);
        for m in [Some("default"), Some("acceptEdits"), Some("bypassPermissions"), Some("Plan"), Some("dontAsk"), None] {
            assert_eq!(chat_mode(m), ChatMode::Asking, "{m:?}");
        }
    }

    #[test]
    fn the_hub_server_is_the_reserved_name() {
        let s = hub_server();
        assert_eq!(s.name, RESERVED_SERVER);
        assert!(ferrum_agent::customize::is_reserved_mcp_name(&s.name));
        assert_eq!(s.tools, vhub::tools_list());
        assert_eq!(s.versions.first().map(String::as_str), Some(vhub::PROTOCOL_VERSIONS[0]));
    }

    fn card(call: u64) -> ferrum_vault::service::CardFacts {
        ferrum_vault::service::CardFacts {
            call,
            reference: "catalogs/catalog/stage".into(),
            template: "catalogs".into(),
            environment: "stage".into(),
            method: "POST".into(),
            url: "http://127.0.0.1:9/p/catalog/stage/zz-card-url".into(),
            agent_headers: vec![("x-trace".into(), "zz-card-header".into())],
            dropped: Vec::new(), // (the new field)
            body: Some("zz-card-body".into()),
            body_sha256: "zz-card-sha".into(),
            body_bytes: 12,
            write: true,
            deletes: false,
            protected: false,
            treated_as_read: false,
            auth_fact: "zz-card-auth".into(),
            proposed: None, // (the new CardFacts member proposed, before reason)
            reason: Some("zz-card-reason".into()),
            added_after_grant: false, // (the new CardFacts member added_after_grant, before offer_reads_grant)
            budget: None,
            offer_reads_grant: false,
            path_rule: None,
            allow_path: None,
        }
    }

    /// A call that needs a card is answered `denied` with a fixed sentence:
    /// no fact of the card and not its call id; the service's call is dropped.
    #[test]
    fn a_card_is_answered_denied_without_its_facts() {
        let id = json!(7);
        let (m, cancel) = answer_of(&id, Tool::Fetch, Ok(Outcome::Hub(HubReply::NeedsCard(Box::new(card(48_131))))), LOCKED);
        assert_eq!(cancel, Some(48_131), "the service lets go of the waiting call");
        let text = m.to_string();
        assert!(text.contains("denied") && m["result"]["isError"] == json!(true), "{text}");
        assert!(!text.contains("zz-card") && !text.contains("48131"), "{text}");
        assert_eq!(m["id"], id);
    }

    #[test]
    fn list_and_describe_answers_are_revealed_and_fetch_is_not() {
        let v = json!({"templates": [{"name": "a\u{202e}b", "description": "x\u{200b}y", "n": 1}], "k\u{202e}": "v"});
        for tool in [Tool::List, Tool::Describe] {
            let (m, _) = answer_of(&json!("r"), tool, Ok(Outcome::Hub(HubReply::Result(v.clone()))), LOCKED);
            let text = m["result"]["content"][0]["text"].as_str().unwrap().to_string();
            assert!(!text.contains('\u{202e}') && !text.contains('\u{200b}'), "{text}");
            assert!(text.contains("\\\\u{202e}") || text.contains("\\u{202e}"), "{text}");
        }
        let (m, _) = answer_of(&json!("r"), Tool::Fetch, Ok(Outcome::Hub(HubReply::Result(json!({"body": "a\u{202e}b"})))), LOCKED);
        assert!(m["result"]["content"][0]["text"].as_str().unwrap().contains('\u{202e}'), "fetch results are the service's (masked, labelled as data)");
    }

    #[test]
    fn vault_locked_takes_the_true_sentence() {
        let (m, _) = answer_of(&json!(1), Tool::List, Ok(Outcome::Hub(HubReply::Error { code: "vault_locked".into(), message: "the vault is locked; x".into() })), LOCKED_NONE);
        assert!(m.to_string().contains(LOCKED_NONE), "{m}");
        let (m, _) = answer_of(&json!(1), Tool::List, Ok(Outcome::Hub(HubReply::Error { code: "unknown_connection".into(), message: "nope".into() })), LOCKED_NONE);
        assert!(m.to_string().contains("nope") && !m.to_string().contains(LOCKED_NONE), "{m}");
        let f = Failure { code: ferrum_vault::service::FailureCode::Io, message: super::super::STOPPED.into() };
        let (m, cancel) = answer_of(&json!(1), Tool::Fetch, Err(f), LOCKED);
        assert!(m.to_string().contains("cancelled") && cancel.is_none(), "{m}");
    }

    #[test]
    fn the_title_is_one_revealed_line_of_at_most_80_characters() {
        assert_eq!(one_line("a\nb\tc", 80), "a b c");
        assert_eq!(one_line("x\u{202e}y", 80), "x\\u{202e}y");
        let long = "t".repeat(200);
        let s = one_line(&long, 80);
        assert_eq!(s.chars().count(), 80);
        assert!(s.ends_with("..."));
    }

    /// Nothing in this module builds the user's decision on a card.
    /// (`vault::cards`' `only_the_answered_card_sends_a_decision` checks the whole crate: the
    /// one sender is the runtime's `ConnectionAnswered` arm.)
    #[test]
    fn no_agent_message_can_decide_a_card() {
        let src = include_str!("hub.rs");
        let decide = concat!("Command::Hub", "Decide");
        assert!(!src.contains(decide), "only the user's click on a rendered card may send it");
        // not under another name either: no code line here names the decision or its command
        let code: Vec<&str> = src.lines().map(str::trim).filter(|l| !l.starts_with("//")).collect();
        for word in [concat!("Hub", "Decide"), concat!("Card", "Decision")] {
            assert!(!code.iter().any(|l| l.contains(word)), "{word} named in hub.rs");
        }
    }

    /// A decision's answer is the result, or a fixed sentence for
    /// `denied` and `cancelled`; never a fact of the card.
    #[test]
    fn a_decisions_answer_has_fixed_sentences() {
        let id = json!(7);
        let e = |code: &str, message: &str| Ok(Outcome::Hub(HubReply::Error { code: code.into(), message: message.into() }));
        let m = decided_answer(&id, e("denied", "zz-card the request changed"), LOCKED);
        assert_eq!(m["result"]["isError"], json!(true));
        assert!(m.to_string().contains(NOT_SENT) && !m.to_string().contains("zz-card"), "{m}");
        let m = decided_answer(&id, e("cancelled", "zz-card not waiting"), LOCKED);
        assert!(m.to_string().contains(CANCELLED) && !m.to_string().contains("zz-card"), "{m}");
        let m = decided_answer(&id, e("vault_locked", "zz-card"), LOCKED_NONE);
        assert!(m.to_string().contains(LOCKED_NONE), "{m}");
        let m = decided_answer(&id, Ok(Outcome::Hub(HubReply::NeedsCard(Box::new(card(48_131))))), LOCKED);
        assert!(m.to_string().contains("cancelled") && !m.to_string().contains("zz-card") && !m.to_string().contains("48131"), "{m}");
        let m = decided_answer(&id, Ok(Outcome::Hub(HubReply::Result(json!({"status": 201})))), LOCKED);
        assert!(m["result"].get("isError").is_none(), "{m}");
        assert_eq!(m["id"], id);
    }

    fn fetched(method: &str, write: bool, status: Option<u16>, outcome: &str) -> CallRecord {
        CallRecord { method: method.into(), write, status, ms: Some(240), outcome: outcome.into(), connection: "catalogs/catalog/tst".into(), path: "/prompts".into(), ..bare_record(RecordTool::Fetch) }
    }

    /// A record is used once. The first tool row asking takes it; a row of
    /// the same id from a later place in the transcript is the agent's claim; the same row moved
    /// up (the transcript drops its oldest items) keeps it.
    #[test]
    fn a_record_is_claimed_by_its_first_row_only() {
        let h = Held { record: Arc::new(Record::of(fetched("GET", false, Some(200), "ok"), false)), claimed: Cell::new(None) };
        assert!(h.claim(5).is_some(), "the first row asking");
        assert!(h.claim(5).is_some(), "the same row, painted again");
        assert!(h.claim(9).is_none(), "a later row of the same id is a claim");
        assert!(h.claim(3).is_some(), "the row, moved up");
        assert!(h.claim(5).is_none(), "now later than the row");
    }

    /// The check only for `ok` with a 2xx or 3xx status; `ok` with a
    /// 4xx or 5xx is a cross; a write ended `connection_lost` may have been sent (the card's
    /// sentence, never a cross); the access is the service's own judgement, never the method's.
    #[test]
    fn a_record_row_says_what_the_service_saw() {
        let r = Record::of(fetched("POST", true, Some(201), "ok"), false);
        assert_eq!((r.facts.as_str(), r.outcome.as_str(), r.end), ("POST catalogs/catalog/tst /prompts", "\u{b7} 201 \u{b7} 240 ms", End::Check));
        for s in [302, 399] {
            assert_eq!(Record::of(fetched("GET", false, Some(s), "ok"), false).end, End::Check, "{s}");
        }
        for s in [400, 404, 500, 503] {
            assert_eq!(Record::of(fetched("GET", false, Some(s), "ok"), false).end, End::Cross, "{s}");
        }
        assert_eq!(Record::of(fetched("GET", false, None, "ok"), false).end, End::Cross, "a fetch answered without a status");
        let lost = Record::of(fetched("POST", true, None, "connection_lost"), false);
        assert_eq!(lost.end, End::Unsure);
        assert_eq!(lost.outcome, format!("\u{b7} {NOT_CONFIRMED} (connection_lost) \u{b7} 240 ms"));
        assert_eq!(Record::of(fetched("GET", false, None, "connection_lost"), false).end, End::Cross, "a read that was lost changed nothing");
        let d = Record::of(fetched("POST", false, None, "denied"), true);
        assert_eq!((d.outcome.as_str(), d.end), ("\u{b7} denied \u{b7} 240 ms", End::Cross));
        assert_eq!(d.fields[0], "Recorded by Ferrum from its own answer");
        // a GET the service judged a write (a method-override header) says so
        let o = Record::of(fetched("GET", true, Some(200), "ok"), false);
        assert!(o.facts.starts_with("GET (as a write) ") && o.fields.contains(&"Access: write".to_string()), "{o:?}");
        // the read tools: answered is a check
        let l = Record::of(CallRecord { count: Some(3), outcome: "ok".into(), ..bare_record(RecordTool::List) }, false);
        assert_eq!((l.facts.as_str(), l.outcome.as_str(), l.end), ("List connections", "\u{b7} 3 answered", End::Check));
        // every string revealed on one line
        let h = Record::of(CallRecord { path: "/a\u{202e}b\nc".into(), connection: "x\u{200b}y".into(), ..fetched("GET", false, Some(200), "ok") }, false);
        assert!(!h.facts.contains('\u{202e}') && !h.facts.contains('\u{200b}') && !h.facts.contains('\n'), "{}", h.facts);
        assert!(h.fields.iter().all(|f| !f.contains('\u{202e}') && !f.contains('\n')), "{:?}", h.fields);
    }

    /// One rule for the end of every surface. A write that was sent but whose
    /// answer could not be used, or that may have been sent, is the warning with a true sentence;
    /// a write the server answered 5xx stays a cross; a code that says nothing left Ferrum is a
    /// cross; a code this build does not know, for a write, is the warning.
    #[test]
    fn the_end_rule_is_one_for_every_surface() {
        use RecordTool::Fetch;
        assert_eq!(end_of(Fetch, true, "ok", Some(201)), End::Check);
        assert_eq!(end_of(Fetch, true, "ok", Some(500)), End::Cross);
        for code in ["too_large", "unsupported_encoding", "connection_lost", "timeout", "connect_failed", "tls_failed", "zz-new-code"] {
            assert_eq!(end_of(Fetch, true, code, None), End::Unsure, "{code}");
            assert_eq!(end_of(Fetch, false, code, None), End::Cross, "a read: {code}");
        }
        for code in ["denied", "cancelled", "vault_locked", "read_only_mode", "rate_limited", "refused", "secret_in_request"] {
            assert_eq!(end_of(Fetch, true, code, None), End::Cross, "not sent: {code}");
        }
        let r = Record::of(fetched("POST", true, Some(201), "too_large"), false);
        assert_eq!(r.end, End::Unsure);
        assert!(r.outcome.starts_with(&format!("\u{b7} {SENT_UNUSABLE} (too_large)")), "{}", r.outcome);
    }

    /// At the bound the oldest read goes first; only when every kept one is a
    /// write does the oldest write go.
    #[test]
    fn at_the_bound_the_oldest_read_goes_first() {
        assert_eq!(drop_choice([true, true, false, true, false].into_iter()), Some(2));
        assert_eq!(drop_choice([false, true].into_iter()), Some(0));
        assert_eq!(drop_choice([true, true].into_iter()), Some(0));
        assert_eq!(drop_choice(std::iter::empty()), None);
        // The log holds the requests sent, not every call
        assert!(DROPPED.ends_with("The call log in the Vault view has every request Ferrum sent."), "{DROPPED}");
    }

    /// "the user did not approve" is said only after the user's
    /// Deny; a call whose card could not be shown gets its own sentence.
    #[test]
    fn only_a_deny_says_the_user_did_not_approve() {
        assert_ne!(NO_CARDS, NOT_SHOWN);
        let src = include_str!("hub.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap()];
        let uses: Vec<usize> = code.match_indices("NO_CARDS)").map(|(i, _)| i).collect();
        assert_eq!(uses.len(), 1, "NO_CARDS answers one path");
        let deny = code.find("pub(super) fn denied_by_user").unwrap();
        let next = deny + code[deny..].find("\n}\n").unwrap();
        assert!(uses[0] > deny && uses[0] < next, "only in denied_by_user");
        assert_eq!(code.matches("NOT_SHOWN)").count(), 5, "the card that could not be shown: {}", code.matches("NOT_SHOWN)").count()); // 3 to 5, the limit card that could not be shown
        let (m, _) = answer_of(&json!(7), Tool::Fetch, Ok(Outcome::Hub(HubReply::NeedsCard(Box::new(card(48_131))))), LOCKED);
        assert!(m.to_string().contains(NOT_SHOWN) && !m.to_string().contains("48131"), "{m}");
    }
}
