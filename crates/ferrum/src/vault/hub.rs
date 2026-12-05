//! The app's side of the Vault hub: the `ferrum` MCP
//! server is attached to Claude Code native-bridge connections only, and the tool calls that
//! reach the app over `_ferrum/mcp` (`RuntimeEvent::McpRequest`) go to the vault service as
//! `Command::HubCall`, answered with `AgentRuntime::answer_mcp`.
//!
//! * **Off unless verified.** [`attachment_enabled`] is `VAULT_HUB_VERIFIED`
//! or the test override, which needs a debug build, scripted test
//!   mode and `FERRUM_TEST_VAULT_HUB=1` together. It is checked where the bridge's `HubCell` is
//!   filled ([`servers_for`], called at each connection's start) and again at every call.
//! * **Claude Code only.** A custom ACP agent, Codex, an inline session and a routine get no
//!   server; a message from any of them that reaches the app anyway is refused with a JSON-RPC
//!   error and nothing goes to the service.
//! * **Everything from the agent is hostile.** The folder of a call is the window's own folder
//!   (the chat's), never anything the agent sent. Every string of a `list_connections` or
//!   `describe_connection` answer passes `reveal_text` (those tools run without a card). The
//!   facts of a request that needs a card and its call id are never given to the agent: until the
//!   cards exist such a call is answered `denied` and dropped from the service at once.
//!   Nothing here sends the card decision (`HubDecide`): only the user's click on a card may.
//! * **No prompt, no key store.** An agent's call never starts the service (its `Load` is the
//!   user's) and never opens the vault: with the vault not open here the call is answered
//!   `vault_locked` with a sentence that is true for the state (no vault, locked, nothing on for
//!   the folder, could not be opened).

use crate::workbench::Workbench;
use ferrum_agent::activity::TurnId;
use ferrum_agent::bridge::claude::hub::{HubCell, HubServer, RESERVED_SERVER, VAULT_HUB_VERIFIED};
use ferrum_agent::runtime::{McpEnd, McpReqId};
use ferrum_vault::hub::{self as vhub, Notice, Route, ToolCall};
use ferrum_vault::service::{ChatMode, Command, Failure, HubCall, HubReply, Outcome, VaultState};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The test-only switch: honoured only in a debug build in scripted test mode.
pub const TEST_OVERRIDE_ENV: &str = "FERRUM_TEST_VAULT_HUB";

/// The rule, pure: verified, or (debug && test_mode && env == Some("1")).
pub fn enabled(verified: bool, debug: bool, test_mode: bool, env: Option<&str>) -> bool {
    verified || (debug && test_mode && env == Some("1"))
}

/// [`enabled`] for this window: `VAULT_HUB_VERIFIED`, this build, the command registry's
/// scripted test mode and the variable [`TEST_OVERRIDE_ENV`].
pub fn attachment_enabled(wb: &Workbench) -> bool {
    let env = std::env::var(TEST_OVERRIDE_ENV).ok();
    enabled(VAULT_HUB_VERIFIED, cfg!(debug_assertions), wb.commands.test_mode, env.as_deref())
}

/// The `ferrum` server handed to the bridge, built from `ferrum_vault::hub` so the bridge's own
/// handshake answers are the hub's.
pub fn hub_server() -> HubServer {
    let init = vhub::initialize_result(None);
    HubServer {
        name: vhub::SERVER_NAME.to_string(),
        tools: vhub::tools_list(),
        instructions: vhub::INSTRUCTIONS.to_string(),
        versions: vhub::PROTOCOL_VERSIONS.iter().map(|v| v.to_string()).collect(),
        server_version: init["serverInfo"]["version"].as_str().unwrap_or_default().to_string(),
    }
}

/// The id of Claude Code's registry entry (the one agent that gets the hub).
const CLAUDE: &str = "claude-code";

/// Why no hub is attached in this window now (None: it is). Each is a true sentence for the
/// agent.
fn why_not(wb: &Workbench) -> Option<&'static str> {
    use crate::features::Feature;
    if !attachment_enabled(wb) {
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
    if !wb.is_trusted() {
        return Some(NOT_TRUSTED);
    }
    // Claude Code's safe launch: the user's settings only, so no project file adds a server
    // or an allow rule (the bridge checks the CLI's flags at spawn too)
    if !crate::agent::settings_here(wb).claude_options(CLAUDE).limits.user_settings_only {
        return Some(NOT_AVAILABLE);
    }
    None
}

const NOT_AVAILABLE: &str = "Ferrum's tools are not available in this window";
const VAULT_OFF: &str = "Vault is turned off in Ferrum; the user can turn it on in the Extensions view";
const NOT_TRUSTED: &str = "the folder is not trusted in Ferrum";
const NOT_ATTACHED: &str = "no tool server of this name is attached to this agent";

/// The servers a new Claude Code process gets: the `ferrum` server when [`attachment_enabled`],
/// Vault on, Agents on, not a guest or collaboration window, the folder trusted, and Claude
/// Code's safe launch in force; else none.
pub fn servers_for(wb: &Workbench) -> Vec<HubServer> {
    if why_not(wb).is_none() { vec![hub_server()] } else { Vec::new() }
}

/// The tool of a call (what its answer may need).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tool {
    List,
    Describe,
    Fetch,
}

impl Tool {
    fn of(c: &ToolCall) -> Tool {
        match c {
            ToolCall::List(_) => Tool::List,
            ToolCall::Describe(_) => Tool::Describe,
            ToolCall::Fetch(_) => Tool::Fetch,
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
    /// The `HubCall`'s command id (what `HubCancel` names).
    svc: u64,
}

/// A connection started with the `ferrum` server.
struct Attached {
    #[allow(dead_code)]
    cell: HubCell,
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
    /// The connections started with the `ferrum` server: the cell their bridge reads at each
    /// spawn and their folder's key.
    attached: BTreeMap<String, Attached>,
    /// Chats that sent a call (`<conn>/<session>`): each gets `HubChatClosed` when it ends.
    chats: BTreeSet<String>,
    /// Calls per (connection, turn).
    turn_calls: BTreeMap<(String, u64), u32>,
    /// Request cards shown.
    cards: usize,
    /// `HubCall`s sent, in all (tests: a refused message sends none).
    sent: u64,
    /// Messages refused before the service (wrong agent or server, hub off).
    refused: u64,
    /// `HubChatClosed` sent, in all.
    chats_closed: u64,
}

fn hub(wb: &mut Workbench) -> &mut HubUi {
    &mut super::st(wb).hub
}

/// A connection started: `cell` is its bridge's hub cell, `servers` what it was given,
/// `folder` the key of the folder it was started in.
pub fn started(wb: &mut Workbench, conn: &str, cell: Option<HubCell>, servers: &[HubServer], folder: Option<String>) {
    let h = hub(wb);
    match cell {
        Some(cell) if !servers.is_empty() => {
            h.attached.insert(conn.to_string(), Attached { cell, folder });
        }
        _ => {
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

fn answer(wb: &mut Workbench, conn: &str, req: McpReqId, message: Value) -> bool {
    crate::agent::with_rt(wb, conn, |rt, _| rt.answer_mcp(req, message)).unwrap_or(false)
}

/// The connection's agent is Claude Code through Ferrum's own bridge.
fn claude_native(wb: &Workbench, conn: &str) -> bool {
    use ferrum_agent::bridge::BridgeKind;
    use ferrum_agent::registry::AgentKind;
    wb.agent.entry(conn).is_some_and(|e| e.builtin && e.id == CLAUDE && matches!(e.kind, AgentKind::Native { bridge: BridgeKind::Claude, .. }))
}

/// Why this message is refused before the service (None: it goes on). Re-evaluated now, at
/// every call: what held when the process started may not hold any more.
fn refusal(wb: &Workbench, conn: &str, server: &str) -> Option<&'static str> {
    // a connection not started with the server (or ended) has none, whatever it sends
    if !claude_native(wb, conn) || server != RESERVED_SERVER || !super::ui(wb).hub.attached.contains_key(conn) {
        return Some(NOT_ATTACHED);
    }
    why_not(wb)
}

/// A `tools/call` for a server Ferrum hosts passed the runtime's run control.
pub fn on_mcp_request(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, turn: TurnId, server: &str, message: Value) {
    if let Some(why) = refusal(wb, conn, server) {
        hub(wb).refused += 1;
        answer(wb, conn, req, rpc_error(&message, why));
        return;
    }
    match vhub::route(&message) {
        Route::Reply(r) => {
            answer(wb, conn, req, r);
        }
        // the bridge's entry never lingers: a notification or an ignored message is acknowledged
        Route::Notification(_) | Route::Ignore => {
            answer(wb, conn, req, json!({"jsonrpc": "2.0", "result": {}, "id": 0}));
        }
        Route::Call { id, call } => call_service(wb, conn, req, session, turn, id, call),
    }
}

/// The `who` of a call: `Claude Code · chat "<title>"`, the title revealed, on one line, at most
/// 80 characters.
fn who(wb: &Workbench, conn: &str, session: &str) -> String {
    let title = wb.agent.rt(conn).and_then(|rt| rt.session(session)).and_then(|s| s.title.clone()).filter(|t| !t.trim().is_empty()).unwrap_or_else(|| "New chat".into());
    format!("Claude Code \u{b7} chat \"{}\"", one_line(&title, 80))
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

fn call_service(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, turn: TurnId, id: Value, call: ToolCall) {
    let tool = Tool::of(&call);
    // the key taken when the connection started (`started`), never the agent's
    let folder = hub(wb).attached.get(conn).and_then(|a| a.folder.clone());
    // The vault is not open here: answered now, without starting the service (its `Load` is
    // the user's: an agent's call never reaches the key store) and without a prompt.
    let open = super::ui(wb).svc.is_some() && super::ui(wb).snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::Open));
    if !open {
        let why = locked_text(wb, folder.as_deref());
        answer(wb, conn, req, vhub::tool_error(&id, "vault_locked", why));
        return;
    }
    let mode = wb.agent.rt(conn).and_then(|rt| rt.session(session)).and_then(|s| s.mode.clone());
    let chat = format!("{conn}/{session}");
    let hc = HubCall { chat: chat.clone(), who: who(wb, conn, session), folder: folder.clone(), mode: chat_mode(mode.as_deref()), tool: call };
    let (c, rpc) = (conn.to_string(), id.clone());
    let svc = super::send(wb, Command::HubCall(Box::new(hc)), move |wb, _cx, r| finished(wb, &c, req, &rpc, tool, folder.as_deref(), r));
    if svc == 0 {
        answer(wb, conn, req, vhub::tool_error(&id, "vault_locked", LOCKED_NOT_OPEN));
        return;
    }
    let h = hub(wb);
    h.sent += 1;
    *h.turn_calls.entry((conn.to_string(), turn.0)).or_default() += 1;
    h.chats.insert(chat.clone());
    h.calls.insert((conn.to_string(), req.0), Call { chat, session: session.to_string(), rpc_id: id, svc });
}

/// The service answered a call: the agent gets its answer (when the runtime still waits for
/// it), a call that needs a card is dropped from the service.
fn finished(wb: &mut Workbench, conn: &str, req: McpReqId, rpc_id: &Value, tool: Tool, folder: Option<&str>, r: Result<Outcome, Failure>) {
    hub(wb).calls.remove(&(conn.to_string(), req.0));
    let locked = locked_text(wb, folder);
    let (message, cancel) = answer_of(rpc_id, tool, r, locked);
    if let Some(call) = cancel {
        send_if_running(wb, Command::HubCancel { call });
    }
    answer(wb, conn, req, message);
}

/// Send `c` only to a service that runs (never starting one: its `Load` is the user's).
fn send_if_running(wb: &mut Workbench, c: Command) {
    if super::ui(wb).svc.is_some() {
        super::send(wb, c, |_, _, _| {});
    }
}

/// What a call that needs the user's card is answered until the cards exist.
pub const NO_CARDS: &str = "this request needs the user's approval, and Ferrum cannot ask for it in this build yet; nothing was sent";
const CANCELLED: &str = "the call was cancelled";
const LOCKED_NOT_OPEN: &str = "the vault is not open; the user can open it in Ferrum's Vault view";
const LOCKED_NONE: &str = "there is no vault yet; the user can create one in Ferrum's Vault view";
const LOCKED_FAILED: &str = "the vault could not be opened; the user can check it in Ferrum's Vault view";
const LOCKED_NOTHING_ON: &str = "no connection is turned on for this folder; the user can turn one on in Ferrum's Vault view";
const LOCKED: &str = "the vault is locked; the user can unlock it in Ferrum's Vault view";

/// The `vault_locked` sentence that is true now: no snapshot yet (the service not used in this
/// window), no vault, a vault that does not open, nothing on for the folder (as the files
/// say: the vault cannot be read), or locked.
fn locked_text(wb: &Workbench, folder: Option<&str>) -> &'static str {
    let Some(s) = super::ui(wb).snap.as_deref().filter(|_| super::ui(wb).svc.is_some()) else { return LOCKED_NOT_OPEN };
    match &s.vault {
        VaultState::None { .. } => LOCKED_NONE,
        VaultState::Failed(_) => LOCKED_FAILED,
        VaultState::Locked if !folder.is_some_and(|f| s.folders.0.get(f).is_some_and(|st| !st.on.is_empty())) => LOCKED_NOTHING_ON,
        VaultState::Locked | VaultState::Open => LOCKED,
    }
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
        Ok(Outcome::Hub(HubReply::NeedsCard(f))) => (vhub::tool_error(rpc_id, "denied", NO_CARDS), Some(f.call)),
        // the service stopped (Vault turned off) or answered something else: nothing was sent
        _ => (vhub::tool_error(rpc_id, "cancelled", CANCELLED), None),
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
/// its answer, `cancelled`, then reaches the agent. A raw id is never forwarded.
pub fn on_mcp_notification(wb: &mut Workbench, conn: &str, session: &str, message: &Value) {
    let Route::Notification(Notice::Cancelled { request_id }) = vhub::route(message) else { return };
    let hit: Vec<u64> = hub(wb).calls.iter().filter(|((c, _), call)| c == conn && call.session == session && call.rpc_id == request_id).map(|(_, call)| call.svc).collect();
    for call in hit {
        send_if_running(wb, Command::HubCancel { call });
    }
}

/// The runtime ended a pending call without the app's answer (Stop, the turn ended, the agent
/// withdrew it or exited): its service call is cancelled; the runtime answered the agent.
pub fn on_mcp_cancelled(wb: &mut Workbench, conn: &str, req: McpReqId, why: McpEnd) {
    let _ = why;
    if let Some(call) = hub(wb).calls.remove(&(conn.to_string(), req.0)) {
        send_if_running(wb, Command::HubCancel { call: call.svc });
    }
}

/// A prompt turn ended: its count goes.
pub fn turn_ended(wb: &mut Workbench, conn: &str, turn: TurnId) {
    hub(wb).turn_calls.remove(&(conn.to_string(), turn.0));
}

/// Chat `<conn>/<session>` ended (Stop): its calls leave, the service drops what it holds of it.
pub fn chat_closed(wb: &mut Workbench, conn: &str, session: &str) {
    let chat = format!("{conn}/{session}");
    let h = hub(wb);
    h.calls.retain(|_, c| c.chat != chat);
    if h.chats.remove(&chat) {
        close_chat(wb, chat);
    }
}

/// Connection `conn` ended (its agent exited, or it was stopped): every chat of it is closed.
pub fn conn_ended(wb: &mut Workbench, conn: &str) {
    let prefix = format!("{conn}/");
    let h = hub(wb);
    h.attached.remove(conn);
    h.calls.retain(|(c, _), _| c != conn);
    h.turn_calls.retain(|(c, _), _| c != conn);
    let gone: Vec<String> = h.chats.iter().filter(|c| c.starts_with(&prefix)).cloned().collect();
    for chat in gone {
        hub(wb).chats.remove(&chat);
        close_chat(wb, chat);
    }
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
        h.chats.iter().filter_map(|c| c.split_once('/').map(|(k, _)| k.to_string())).chain(h.attached.keys().cloned()).chain(h.calls.keys().map(|(c, _)| c.clone())).collect()
    };
    for c in conns {
        conn_ended(wb, &c);
    }
}

/// `/vault/hub`: switches and counts, never a value or an argument.
pub fn dump(wb: &Workbench) -> Value {
    let h = &super::ui(wb).hub;
    let turns: Map<String, Value> = h.turn_calls.iter().map(|((c, t), n)| (format!("{c}/{t}"), json!(n))).collect();
    json!({
        "enabled": attachment_enabled(wb),
        "servers": servers_for(wb).len(),
        "attached": h.attached.keys().collect::<Vec<_>>(),
        "calls": h.calls.len(),
        "cards": h.cards,
        "turnCalls": turns,
        "sent": h.sent,
        "refused": h.refused,
        "chatsClosed": h.chats_closed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_override_needs_debug_and_scripted_test_mode() {
        for verified in [false, true] {
            for debug in [false, true] {
                for test_mode in [false, true] {
                    for env in [Some("1"), None] {
                        let want = verified || (debug && test_mode && env == Some("1"));
                        assert_eq!(enabled(verified, debug, test_mode, env), want, "verified {verified}, debug {debug}, test mode {test_mode}, env {env:?}");
                    }
                }
            }
        }
        // other values of the variable never turn it on
        for v in ["0", "true", "yes", " 1", "1 ", ""] {
            assert!(!enabled(false, true, true, Some(v)), "{v:?}");
        }
    }

    /// While the live check has not passed nothing is attached outside the
    /// test switch; a release build never honours it.
    #[test]
    fn unverified_attaches_only_under_the_test_switch() {
        // (the commit that flips the constant, quoting the live check's PASS lines, changes this)
        let verified = std::hint::black_box(VAULT_HUB_VERIFIED);
        assert!(!verified, "flipped only by the commit that quotes the live check's PASS lines");
        assert!(!enabled(verified, false, true, Some("1")), "a release build");
        assert!(!enabled(verified, true, false, Some("1")), "an interactive debug window");
        assert!(!enabled(verified, true, true, None));
        assert!(enabled(verified, true, true, Some("1")));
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
            body: Some("zz-card-body".into()),
            body_sha256: "zz-card-sha".into(),
            body_bytes: 12,
            write: true,
            deletes: false,
            protected: false,
            treated_as_read: false,
            auth_fact: "zz-card-auth".into(),
            reason: Some("zz-card-reason".into()),
            offer_reads_grant: false,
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
    #[test]
    fn no_agent_message_can_decide_a_card() {
        let src = include_str!("hub.rs");
        let decide = concat!("Command::Hub", "Decide");
        assert!(!src.contains(decide), "only the user's click on a rendered card may send it");
    }
}
