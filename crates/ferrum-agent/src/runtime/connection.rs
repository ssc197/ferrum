//! `_ferrum/mcp` and connection cards.
//!
//! An agent connection reaches a server Ferrum hosts only when the app named that server in
//! [`RuntimeConfig::mcp_servers`](super::RuntimeConfig::mcp_servers); by default every
//! `_ferrum/mcp` is refused. Only `tools/call` (through the run control, during a turn) and
//! `notifications/cancelled` are carried; the bridge answers the handshake itself.
//!
//! A connection card is a [`PermissionPrompt`] of its own kind: the exact request, Deny
//! first, allowed only through [`AgentRuntime::answer_connection`] for the signature shown
//! (and, for a protected write, the environment's name typed). Stop, the agent withdrawing
//! the call, its exit, the connection dropping and switching the server off end the call
//! and its card; an answer after that reaches nobody.
//!
//! A **local call** ([`AgentRuntime::local_call`]) is a
//! request that came to Ferrum's local endpoint with a chat's token: it enters here as a
//! `tools/call` of that chat would, through the same checks and the same run control, and
//! reaches the app as [`RuntimeEvent::McpRequest`] with `local: true`. Nothing of it is ever
//! written to the agent: its answer, its end and its card concern the app alone.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use super::{AgentRuntime, Choice, Gated, Parked, PermissionPrompt, PromptId, PromptOption, Purpose, RunState, RuntimeEvent};
use crate::activity::{Kind, Provenance, Status, TurnId};
use crate::host::Host;
use crate::jsonrpc::{Id, RpcError, codes};
use crate::protocol::{MAX_MCP_MESSAGE, McpRequest, compact_len};

/// Pending `tools/call`s of one chat at once; over it a call is refused (the app's own
/// limit, four cards per chat, is lower).
pub const MAX_MCP_PENDING: usize = 8;
/// `tools/call`s held by Pause at once (all chats of the connection).
pub const MAX_MCP_HELD: usize = 16;
/// Bytes (compact messages) of the `tools/call`s held by Pause at once.
pub const MAX_MCP_HELD_BYTES: usize = 8 << 20;

/// A pending `tools/call` carried over `_ferrum/mcp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct McpReqId(pub u64);

/// Why a pending `tools/call` ended without the app's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpEnd {
    /// Stop, or the server was switched off for this connection.
    Stopped,
    /// The prompt turn the call belongs to ended (normally or with an error).
    TurnEnded,
    /// The agent withdrew the call (`$/cancel_request`): nothing is answered.
    AgentStoppedWaiting,
    /// The agent exited or the connection dropped.
    Exited,
    /// The agent sent the same JSON-RPC request again: the new one has its own card.
    Superseded,
}

impl McpEnd {
    /// What an ended card says.
    pub fn text(self) -> &'static str {
        match self {
            McpEnd::Stopped => "Stopped",
            McpEnd::TurnEnded => "The turn ended",
            McpEnd::AgentStoppedWaiting => "The agent stopped waiting",
            McpEnd::Exited => "The agent exited",
            McpEnd::Superseded => "The agent sent the same request again",
        }
    }
}

/// The request a connection card shows; the prompt's signature covers all of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConnectionCard {
    pub reference: String,
    /// What the card's title calls it: the key alone where it has one environment.
    pub name: String,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<String>,
    pub body_sha256: String,
    pub body_bytes: u64,
    /// Some(env) only for a protected **write**: the name the user types.
    pub typed_env: Option<String>,
    pub protected: bool,
    pub write: bool,
    pub deletes: bool,
    pub facts: Vec<String>,
    pub reason: Option<String>,
    pub reads_grant_label: Option<String>,
    /// The path rule the card offers to add to the key, as `(method, pattern)`: its choice is
    /// "Always Allow `<method> <pattern>`". Only on a read of an environment that is not
    /// protected.
    pub allow_path: Option<(String, String)>,
    /// The JSON-RPC id of the tool call, as the app shows it. Shown and signed only: the
    /// runtime supersedes on the id it read from the call itself (with its type), never on
    /// this text.
    pub rpc_id: String,
    /// The 201st-call card: "This turn made 200 requests. Continue?"
    pub limit: bool,
    /// A request card of a key whose budget (calls in 24 hours) is spent: its answers are Stop
    /// (the default) and "Allow `n` More", and it offers no reads grant.
    pub budget_more: Option<u32>,
}

/// The source of every [`McpReqId`]: one per process, so an answer meant for a call of a
/// runtime that is gone (an agent restarted) never names a call of another.
static NEXT_REQ: AtomicU64 = AtomicU64::new(1);

/// Who waits for a `tools/call`'s answer.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum McpFrom {
    /// The agent: its `_ferrum/mcp` request, answered once.
    Agent(Id),
    /// Ferrum's local endpoint: the call's id was given when it was accepted; nothing is
    /// written to the agent for it.
    Local(McpReqId),
}

impl McpFrom {
    pub(super) fn agent(&self) -> Option<&Id> {
        match self {
            McpFrom::Agent(id) => Some(id),
            McpFrom::Local(_) => None,
        }
    }
}

/// The pending `tools/call`s of one runtime.
#[derive(Default)]
pub(super) struct McpState {
    calls: BTreeMap<McpReqId, Call>,
}

struct Call {
    /// The `_ferrum/mcp` request: answered once, by the app or cancelled. `None`: a local
    /// call (the app answers its endpoint; the agent is never written to).
    id: Option<Id>,
    /// The MCP message's own JSON-RPC id, with its type (`7` is not `"7"`): the supersede key.
    key: Id,
    session: String,
    server: String,
    turn: TurnId,
    /// The live card, if any.
    card: Option<PromptId>,
}

fn refuse(code: i64, why: &str) -> Result<Value, RpcError> {
    Err(RpcError::new(code, why))
}

/// The MCP message's JSON-RPC id: a string (bounded) or an integer that fits an `i64`.
fn rpc_key(message: &Value) -> Option<Id> {
    Id::from_value(message.get("id")?)
}

impl AgentRuntime {
    /// The `_ferrum/mcp` arm of `on_request`.
    pub(super) fn on_mcp(&mut self, id: Id, params: &Value, host: &mut dyn Host) {
        let closed = "no tool server of this name is attached to this agent";
        // a connection given no server answers every message alike (no oracle)
        if self.cfg.mcp_servers.is_empty() {
            return self.conn.respond(&id, refuse(codes::METHOD_NOT_FOUND, closed));
        }
        let Some(req) = McpRequest::parse(params) else {
            return self.conn.respond(&id, refuse(codes::INVALID_PARAMS, "invalid _ferrum/mcp params"));
        };
        if !self.cfg.mcp_servers.contains(&req.server) {
            return self.conn.respond(&id, refuse(codes::METHOD_NOT_FOUND, closed));
        }
        let Some(s) = self.sessions.get(&req.session_id) else {
            return self.conn.respond(&id, refuse(codes::RESOURCE_NOT_FOUND, "unknown session"));
        };
        if s.purpose == Some(Purpose::InlineEdit) {
            return self.conn.respond(&id, refuse(codes::DENIED_BY_EDITOR, "inline sessions have no tools"));
        }
        let notification = req.message.get("id").is_none();
        match req.message.get("method").and_then(Value::as_str) {
            Some("notifications/cancelled") if notification => {
                self.conn.respond(&id, Ok(json!({})));
                self.out.push(RuntimeEvent::McpNotification { session: req.session_id, server: req.server, message: req.message });
            }
            Some("tools/call") => {
                if rpc_key(&req.message).is_none() {
                    return self.conn.respond(&id, refuse(codes::INVALID_PARAMS, "a tools/call needs a JSON-RPC id"));
                }
                let Some(turn) = self.turn_of(&req.session_id) else {
                    return self.conn.respond(&id, refuse(codes::REQUEST_CANCELLED, "no prompt turn is running"));
                };
                // what Pause holds is bounded in number and bytes
                let mut bytes = 0;
                if self.run == RunState::Paused {
                    bytes = compact_len(&req.message, MAX_MCP_MESSAGE).unwrap_or(usize::MAX);
                    let (n, b) = self.held.iter().fold((0usize, 0usize), |(n, b), g| match g {
                        Gated::Mcp { bytes, .. } => (n + 1, b.saturating_add(*bytes)),
                        _ => (n, b),
                    });
                    if n >= MAX_MCP_HELD || b.saturating_add(bytes) > MAX_MCP_HELD_BYTES {
                        return self.conn.respond(&id, refuse(codes::DENIED_BY_EDITOR, "too many tool calls are waiting while the agent is paused"));
                    }
                }
                // the agent's wait starts now, whatever Pause holds it for
                let received = self.now();
                self.gate(Gated::Mcp { id: McpFrom::Agent(id), req, received, turn, bytes }, host);
            }
            _ => self.conn.respond(&id, refuse(codes::METHOD_NOT_FOUND, "only tools/call and notifications/cancelled are carried")),
        }
    }

    /// A `tools/call` of prompt turn `turn` passed the run control: it reaches the app.
    pub(super) fn mcp_pass(&mut self, from: McpFrom, req: McpRequest, received: u64, turn: TurnId) {
        let id = match from {
            McpFrom::Agent(id) => id,
            McpFrom::Local(r) => return self.local_pass(r, req, received, turn),
        };
        // checked again: the turn may have ended (a call held in one turn never passes in
        // the next), or the server been removed, while held
        if self.turn_of(&req.session_id) != Some(turn) {
            return self.conn.respond(&id, refuse(codes::REQUEST_CANCELLED, "the prompt turn of this tool call ended"));
        }
        if !self.cfg.mcp_servers.contains(&req.server) {
            return self.conn.respond(&id, refuse(codes::REQUEST_CANCELLED, "the tool server was switched off"));
        }
        let Some(key) = rpc_key(&req.message) else {
            return self.conn.respond(&id, refuse(codes::INVALID_PARAMS, "a tools/call needs a JSON-RPC id"));
        };
        if self.mcp_pending(&req.session_id) >= MAX_MCP_PENDING {
            return self.conn.respond(&id, refuse(codes::DENIED_BY_EDITOR, "too many tool calls of this chat are waiting"));
        }
        let r = McpReqId(NEXT_REQ.fetch_add(1, Ordering::Relaxed));
        self.mcp.calls.insert(r, Call { id: Some(id), key, session: req.session_id.clone(), server: req.server.clone(), turn, card: None });
        self.out.push(RuntimeEvent::McpRequest { req: r, session: req.session_id, received, turn, server: req.server, local: false, tool_use: req.tool_use, message: req.message });
    }

    /// A request of Ferrum's local endpoint for `session`, carrying that chat's token: a
    /// `tools/call` of the hub's server `server` with the endpoint's id `rpc_id`.
    /// Accepted only while a prompt turn of the session runs (from the user's send to
    /// the turn's end, a waiting card included; not while idle, not after Stop), for a server
    /// the app switched on ([`super::RuntimeConfig::local_servers`]) and within the bounds of a
    /// chat's pending calls and of what Pause holds; then it goes through the run control as
    /// an agent's `tools/call` does and reaches the app as [`RuntimeEvent::McpRequest`] with
    /// `local: true` (held by Pause: when released). Its end comes as for an MCP call
    /// ([`RuntimeEvent::McpCancelled`]: Stop, the turn's end, the server switched off, the
    /// agent gone). Nothing is ever written to the agent for it. The refusal is a sentence for
    /// the endpoint's client.
    pub fn local_call(&mut self, session: &str, server: &str, rpc_id: u64) -> Result<McpReqId, &'static str> {
        if !self.alive {
            return Err("the agent is not running");
        }
        // only a connection the app marked for the chat's environment, and a server it named
        // (or one whose one process got the address at its start: Codex, `local_calls`)
        if !(self.cfg.session_env || self.cfg.local_calls) || !self.cfg.local_servers.iter().any(|s| s == server) {
            return Err("the tool server is not switched on for this chat");
        }
        let Some(s) = self.sessions.get(session) else { return Err("no prompt turn is running") };
        if s.purpose != Some(Purpose::Chat) {
            return Err("no prompt turn is running");
        }
        // a turn is running: between the user's send and the turn's end, and not stopped
        let Some(turn) = self.turn_of(session).filter(|t| self.turn(*t).is_some_and(|x| !x.cancelling)) else {
            return Err("no prompt turn is running");
        };
        // bounded: the chat's local calls (pending and held), and everything Pause holds
        let held_local = self.held.iter().filter(|g| matches!(g, Gated::Mcp { id: McpFrom::Local(_), req, .. } if req.session_id == session)).count();
        let pending_local = self.mcp.calls.values().filter(|c| c.id.is_none() && c.session == session).count();
        if held_local + pending_local >= MAX_MCP_PENDING {
            return Err("too many tool calls of this chat are waiting");
        }
        let message = json!({ "jsonrpc": "2.0", "id": rpc_id, "method": "tools/call" });
        let mut bytes = 0;
        if self.run == RunState::Paused {
            bytes = compact_len(&message, MAX_MCP_MESSAGE).unwrap_or(usize::MAX);
            let (n, b) = self.held.iter().fold((0usize, 0usize), |(n, b), g| match g {
                Gated::Mcp { bytes, .. } => (n + 1, b.saturating_add(*bytes)),
                _ => (n, b),
            });
            if n >= MAX_MCP_HELD || b.saturating_add(bytes) > MAX_MCP_HELD_BYTES {
                return Err("too many tool calls are waiting while the agent is paused");
            }
        }
        let r = McpReqId(NEXT_REQ.fetch_add(1, Ordering::Relaxed));
        let req = McpRequest { session_id: session.to_string(), server: server.to_string(), tool_use: None, message };
        let g = Gated::Mcp { id: McpFrom::Local(r), req, received: self.now(), turn, bytes };
        // the run control (`gate`'s for a tools/call: no host is needed)
        match self.run {
            RunState::Paused => self.held.push_back(g),
            RunState::Step => {
                self.run = RunState::Paused;
                self.release(g);
            }
            RunState::Running => self.release(g),
        }
        Ok(r)
    }

    /// A local call let through by the run control.
    fn release(&mut self, g: Gated) {
        if let Gated::Mcp { id, req, received, turn, .. } = g {
            self.mcp_pass(id, req, received, turn);
        }
    }

    /// [`Self::mcp_pass`] for a local call `r`: the same checks again, ending it for the app
    /// (never answering the agent) when one fails.
    fn local_pass(&mut self, r: McpReqId, req: McpRequest, received: u64, turn: TurnId) {
        // defence in depth, unreachable as built: `local_call` checks the turn when it accepts
        // a call, and a held local call is ended at its turn's end (`mcp_turn_ended`) and on
        // Stop (`mcp_end_session`), so none is released into another or a stopped turn
        if self.turn_of(&req.session_id) != Some(turn) || self.turn(turn).is_some_and(|t| t.cancelling) {
            debug_assert!(false, "a local call reached the run control outside its running turn");
            return self.out.push(RuntimeEvent::McpCancelled { req: r, why: McpEnd::TurnEnded });
        }
        if !self.cfg.local_servers.contains(&req.server) {
            return self.out.push(RuntimeEvent::McpCancelled { req: r, why: McpEnd::Stopped });
        }
        let Some(key) = rpc_key(&req.message) else {
            return self.out.push(RuntimeEvent::McpCancelled { req: r, why: McpEnd::Stopped });
        };
        self.mcp.calls.insert(r, Call { id: None, key, session: req.session_id.clone(), server: req.server.clone(), turn, card: None });
        self.out.push(RuntimeEvent::McpRequest { req: r, session: req.session_id, received, turn, server: req.server, local: true, tool_use: None, message: req.message });
    }

    /// The endpoint's client of local call `req` went away: the call ends by its own id
    /// ([`RuntimeEvent::McpCancelled`] [`McpEnd::AgentStoppedWaiting`]; its card ends; the app
    /// cancels its service call), held by Pause or pending. Never a session-wide
    /// `notifications/cancelled`: that matches by JSON-RPC id, which the agent's own calls of
    /// the chat may share. `false`: no such local call.
    pub fn cancel_local(&mut self, req: McpReqId) -> bool {
        if let Some(i) = self.held.iter().position(|g| matches!(g, Gated::Mcp { id: McpFrom::Local(r), .. } if *r == req)) {
            self.held.remove(i);
            self.out.push(RuntimeEvent::McpCancelled { req, why: McpEnd::AgentStoppedWaiting });
            return true;
        }
        if !self.mcp.calls.get(&req).is_some_and(|c| c.id.is_none()) {
            return false;
        }
        self.end_call(req, McpEnd::AgentStoppedWaiting, false);
        true
    }

    /// Replace the servers local calls may reach (the app switched the local door on or off
    /// for this connection). Local calls of a removed server end as on Stop.
    pub fn set_local_servers(&mut self, names: Vec<String>) {
        self.cfg.local_servers = names;
        let gone: Vec<McpReqId> = self.mcp.calls.iter().filter(|(_, c)| c.id.is_none() && !self.cfg.local_servers.contains(&c.server)).map(|(k, _)| *k).collect();
        for r in gone {
            self.end_call(r, McpEnd::Stopped, true);
        }
        let servers = self.cfg.local_servers.clone();
        self.end_held_local(|req, _| !servers.contains(&req.server), McpEnd::Stopped);
    }

    /// Local calls Pause holds that `which` names end ([`RuntimeEvent::McpCancelled`] `why`).
    fn end_held_local(&mut self, which: impl Fn(&McpRequest, TurnId) -> bool, why: McpEnd) {
        let mut ended = Vec::new();
        self.held.retain(|g| match g {
            Gated::Mcp { id: McpFrom::Local(r), req, turn, .. } if which(req, *turn) => {
                ended.push(*r);
                false
            }
            _ => true,
        });
        for r in ended {
            self.out.push(RuntimeEvent::McpCancelled { req: r, why });
        }
    }

    /// Answer the pending `tools/call` `req` with the server's `message` (once). A card
    /// still shown for it ends. `false`: no such pending call (answered, cancelled, gone).
    pub fn answer_mcp(&mut self, req: McpReqId, message: Value) -> bool {
        let Some(c) = self.mcp.calls.remove(&req) else { return false };
        if let Some(pid) = c.card {
            self.end_card(pid, None);
        }
        // a local call answers nobody here: the app answers its endpoint
        if let Some(id) = &c.id {
            self.conn.respond(id, Ok(json!({ "message": message })));
        }
        true
    }

    /// Show a connection card for the pending call `req`. `None` (nothing shown): no such
    /// call, it already has a live card, or the card is inconsistent (a protected write
    /// without the name to type). A live card of another call of the same session whose
    /// message had the same JSON-RPC id (type included; `card.rpc_id` is not consulted) is
    /// superseded and its call ends.
    pub fn park_connection(&mut self, req: McpReqId, card: ConnectionCard) -> Option<PromptId> {
        let c = self.mcp.calls.get(&req)?;
        if c.card.is_some() {
            return None;
        }
        let needs_name = card.protected && (card.write || card.deletes) && !card.limit;
        if (needs_name && card.typed_env.is_none()) || card.typed_env.as_ref().is_some_and(|e| e.trim().is_empty()) {
            return None;
        }
        let (session, turn, rid, key) = (c.session.clone(), c.turn, c.id.clone(), c.key.clone());
        // the same door only: a local call never supersedes an agent's call, nor the other way
        let older: Vec<(McpReqId, PromptId)> = self
            .mcp
            .calls
            .iter()
            .filter(|(k, x)| **k != req && x.session == session && x.key == key && x.id.is_some() == rid.is_some())
            .filter_map(|(k, x)| x.card.filter(|pid| self.parked.contains_key(pid)).map(|pid| (*k, pid)))
            .collect();
        let title = if card.limit { "Continue sending requests?".to_string() } else { format!("Send a request to {}?", card.reference) };
        let mut options = if card.limit {
            vec![PromptOption { label: "Stop".into(), choice: Choice::Deny }, PromptOption { label: "Allow 200 More".into(), choice: Choice::AllowOnce }]
        } else if let Some(n) = card.budget_more {
            vec![PromptOption { label: "Stop".into(), choice: Choice::Deny }, PromptOption { label: format!("Allow {n} More"), choice: Choice::AllowOnce }]
        } else {
            vec![PromptOption { label: "Deny".into(), choice: Choice::Deny }, PromptOption { label: "Allow Once".into(), choice: Choice::AllowOnce }]
        };
        // the reads grant: reads of an unprotected environment only
        if let Some(label) = &card.reads_grant_label
            && !card.limit
            && card.budget_more.is_none()
            && !card.protected
            && !card.write
            && !card.deletes
        {
            options.push(PromptOption { label: label.clone(), choice: Choice::AllowReadsInFolder });
        }
        // a path rule for the key: reads of an unprotected environment only, as the grant
        if let Some((method, pattern)) = &card.allow_path
            && !card.limit
            && card.budget_more.is_none()
            && !card.protected
            && !card.write
            && !card.deletes
        {
            options.push(PromptOption { label: allow_path_label(method, pattern), choice: Choice::AllowPathAlways });
        }
        let now = self.now();
        let entry = self.activity.push(turn, now, Status::Pending, Provenance::Observed, Kind::Permission { what: title.clone(), answer: None, allowed: None }, None, None);
        let pid = PromptId::fresh();
        let prompt = PermissionPrompt {
            id: pid,
            session: session.clone(),
            turn: Some(turn),
            title,
            facts: card.facts.clone(),
            claims: card.reason.iter().cloned().collect(),
            options,
            default_option: 0,
            dangerous: true,
            agent_side: false,
            tool_call: None,
            questions: Vec::new(),
            connection: Some(Box::new(card)),
            diff: Vec::new(),
            diff_source: super::DiffSource::None,
            sig: 0,
        }
        .seal();
        for (oreq, opid) in older {
            if let Some(p) = self.parked.remove(&opid) {
                self.cancel_entry(p.entry, McpEnd::Superseded);
                self.out.push(RuntimeEvent::PermissionSuperseded { old: opid, new: Some(pid), why: McpEnd::Superseded.text().into() });
            }
            if let Some(c) = self.mcp.calls.get_mut(&oreq) {
                c.card = None;
            }
            self.end_call(oreq, McpEnd::Superseded, true);
        }
        if let Some(c) = self.mcp.calls.get_mut(&req) {
            c.card = Some(pid);
        }
        self.out.push(RuntimeEvent::PermissionNeeded(prompt.clone()));
        self.parked.insert(pid, Parked { prompt, gated: Gated::Connection { id: rid, session, req }, entry, sources: Vec::new() });
        Some(pid)
    }

    /// Decide connection card `id`. An allow needs the signature shown (`shown`), the
    /// environment's name typed exactly when the card asks for it, the call still pending
    /// and its prompt turn still the session's running turn; a Deny is always accepted. Emits [`RuntimeEvent::ConnectionAnswered`]; the
    /// app answers the agent. `false`: nothing changed.
    pub fn answer_connection(&mut self, id: PromptId, choice: &Choice, shown: u64, typed: &str) -> bool {
        let Some(p) = self.parked.get(&id) else { return false };
        let Gated::Connection { req, .. } = p.gated else { return false };
        let Some(card) = p.prompt.connection.clone() else { return false };
        let Some(opt) = p.prompt.options.iter().find(|o| o.choice == *choice).cloned() else { return false };
        let Some(call) = self.mcp.calls.get(&req).filter(|c| c.card == Some(id)) else { return false };
        if choice.allows() {
            // defence in depth: a call ends with its turn (`mcp_turn_ended`), Stop and exit,
            // and an open session's turn cannot be replaced (a reused session id is
            // refused), so no known path reaches this with another turn running
            if self.turn_of(&call.session) != Some(call.turn) {
                return false;
            }
            if shown != p.prompt.sig {
                return false;
            }
            if let Some(env) = &card.typed_env
                && typed != env
            {
                return false;
            }
        }
        let Some(p) = self.parked.remove(&id) else { return false };
        if let Some(c) = self.mcp.calls.get_mut(&req) {
            c.card = None;
        }
        let allowed = opt.choice.allows();
        if let Some(e) = self.activity.get_mut(p.entry) {
            if let Kind::Permission { answer, allowed: a, .. } = &mut e.kind {
                *answer = Some(decision_text(&opt.choice, card.limit).into());
                *a = Some(allowed);
            }
            e.status = if allowed { Status::Done } else { Status::Denied };
        }
        self.out.push(RuntimeEvent::PermissionResolved { id });
        self.out.push(RuntimeEvent::ConnectionAnswered { prompt: id, card, req, choice: opt.choice });
        true
    }

    /// `answer()` on a connection card: only a Deny (`None`: not a connection card).
    pub(super) fn answer_card(&mut self, id: PromptId, choice: &Choice) -> Option<bool> {
        let p = self.parked.get(&id)?;
        if !matches!(p.gated, Gated::Connection { .. }) {
            return None;
        }
        if *choice != Choice::Deny {
            return Some(false);
        }
        let sig = p.prompt.sig;
        Some(self.answer_connection(id, &Choice::Deny, sig, ""))
    }

    /// Pending `tools/call`s of `session`.
    pub fn mcp_pending(&self, session: &str) -> usize {
        self.mcp.calls.values().filter(|c| c.session == session).count()
    }

    /// Replace the servers this connection accepts (Vault, Agents or trust changed). Pending calls of a removed server end as on Stop.
    pub fn set_mcp_servers(&mut self, names: Vec<String>) {
        self.cfg.mcp_servers = names;
        let gone: Vec<McpReqId> = self.mcp.calls.iter().filter(|(_, c)| c.id.is_some() && !self.cfg.mcp_servers.contains(&c.server)).map(|(k, _)| *k).collect();
        for r in gone {
            self.end_call(r, McpEnd::Stopped, true);
        }
        let servers = &self.cfg.mcp_servers;
        let held: Vec<Gated> = self.held.iter().filter(|g| matches!(g, Gated::Mcp { id: McpFrom::Agent(_), req, .. } if !servers.contains(&req.server))).cloned().collect();
        self.held.retain(|g| !matches!(g, Gated::Mcp { id: McpFrom::Agent(_), req, .. } if !servers.contains(&req.server)));
        for g in held {
            self.reply_cancelled(&g);
        }
    }

    /// Prompt turn `turn` ended (normally, with an error or cancelled; `why` is `Exited` when
    /// the agent's exit ended it): each of its pending calls ends, answered cancelled once,
    /// and its card closes. A call Pause still holds is ended when it is released
    /// (`mcp_pass`) or on Stop.
    pub(super) fn mcp_turn_ended(&mut self, turn: TurnId, why: McpEnd) {
        let mine: Vec<McpReqId> = self.mcp.calls.iter().filter(|(_, c)| c.turn == turn).map(|(k, _)| *k).collect();
        for r in mine {
            self.end_call(r, why, true);
        }
        // a local call Pause holds ends with its turn too (its client is waiting)
        self.end_held_local(|_, t| t == turn, why);
    }

    /// Stop (`cancel`): every pending call of `session` ends, answered cancelled.
    pub(super) fn mcp_end_session(&mut self, session: &str) {
        let mine: Vec<McpReqId> = self.mcp.calls.iter().filter(|(_, c)| c.session == session).map(|(k, _)| *k).collect();
        for r in mine {
            self.end_call(r, McpEnd::Stopped, true);
        }
        let held: Vec<Gated> = self.held.iter().filter(|g| matches!(g, Gated::Mcp { req, .. } if req.session_id == session)).cloned().collect();
        self.held.retain(|g| !matches!(g, Gated::Mcp { req, .. } if req.session_id == session));
        for g in held {
            self.reply_cancelled(&g);
        }
    }

    /// The agent withdrew request `id` (`$/cancel_request`): a pending call ends unanswered.
    pub(super) fn mcp_withdrawn(&mut self, id: &Id) {
        let mine: Vec<McpReqId> = self.mcp.calls.iter().filter(|(_, c)| c.id.as_ref() == Some(id)).map(|(k, _)| *k).collect();
        for r in mine {
            self.end_call(r, McpEnd::AgentStoppedWaiting, false);
        }
        self.held.retain(|g| !matches!(g, Gated::Mcp { id: McpFrom::Agent(h), .. } if h == id));
    }

    /// The agent exited: every pending call ends, and every local call Pause holds.
    pub(super) fn mcp_exited(&mut self) {
        let all: Vec<McpReqId> = self.mcp.calls.keys().copied().collect();
        for r in all {
            self.end_call(r, McpEnd::Exited, true);
        }
        self.end_held_local(|_, _| true, McpEnd::Exited);
    }

    /// End pending call `req`: its card ends, the agent is answered cancelled (unless it
    /// withdrew the call), the app is told.
    fn end_call(&mut self, req: McpReqId, why: McpEnd, respond: bool) {
        let Some(c) = self.mcp.calls.remove(&req) else { return };
        if let Some(pid) = c.card {
            self.end_card(pid, Some(why));
        }
        if respond && let Some(id) = &c.id {
            self.conn.respond(id, Err(RpcError::new(codes::REQUEST_CANCELLED, format!("the tool call was cancelled: {}", why.text()))));
        }
        self.out.push(RuntimeEvent::McpCancelled { req, why });
    }

    fn end_card(&mut self, pid: PromptId, why: Option<McpEnd>) {
        if let Some(p) = self.parked.remove(&pid) {
            match why {
                Some(w) => self.cancel_entry(p.entry, w),
                None => {
                    if let Some(e) = self.activity.get_mut(p.entry) {
                        e.status = Status::Cancelled;
                    }
                }
            }
            self.out.push(RuntimeEvent::PermissionResolved { id: pid });
        }
    }

    fn cancel_entry(&mut self, entry: crate::activity::EntryId, why: McpEnd) {
        if let Some(e) = self.activity.get_mut(entry) {
            if let Kind::Permission { answer, allowed, .. } = &mut e.kind {
                *answer = Some(why.text().into());
                *allowed = Some(false);
            }
            e.status = Status::Cancelled;
        }
    }
}

/// The words of the choice that adds a path rule: the rule's method and pattern, whole.
pub fn allow_path_label(method: &str, pattern: &str) -> String {
    format!("Always Allow {method} {pattern}")
}

/// What the activity log records as a connection card's answer: the user's decision in its
/// own words, never a button's (an "Allow Once" that was never sent) and never whether the
/// request was sent (the app tells that on the card). A limit card's answer is what it did
/// to the chat.
fn decision_text(choice: &Choice, limit: bool) -> &'static str {
    match (choice, limit) {
        (Choice::Deny, true) => "Stopped",
        (_, true) => "Allowed 200 more calls",
        (Choice::Deny, false) => "Denied",
        (Choice::AllowReadsInFolder, false) => "Asked to allow reads in this folder",
        (Choice::AllowPathAlways, false) => "Asked to always allow this path",
        (_, false) => "Allowed once",
    }
}

/// The connection drops (the app lets the runtime go): every pending call is answered
/// cancelled before the agent's input closes.
impl Drop for AgentRuntime {
    fn drop(&mut self) {
        let why = Err(RpcError::new(codes::REQUEST_CANCELLED, "the tool call was cancelled: the connection closed"));
        for c in std::mem::take(&mut self.mcp.calls).into_values() {
            if let Some(id) = &c.id {
                self.conn.respond(id, why.clone());
            }
        }
        for g in &self.held {
            if let Gated::Mcp { id: McpFrom::Agent(id), .. } = g {
                self.conn.respond(id, why.clone());
            }
        }
    }
}
