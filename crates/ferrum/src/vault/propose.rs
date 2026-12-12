//! A key proposed by the agent, in the app (plan "Vault: a key proposed by
//! the agent"): the answer, the row's state and the turn's limits. The chat paints the
//! row (`agent::Extra::KeyProposal`, `agent/chat.rs`) from [`row`]; its buttons call
//! [`review`], [`dismiss`] and [`open_again`].
//!
//! * **One fixed answer, at once, and nothing after**. [`taken`] answers every taken
//!   proposal with `propose::TAKEN` (the same bytes whether it is shown, dropped, later opened,
//!   dismissed or saved) and every refused one with its refusal's fixed sentence, through
//!   `vault::hub`'s one answer path (so both doors, the tool and the local address, give the same
//!   result). Nothing here ever sends the agent anything else: [`review`], [`open_again`] and
//!   [`dismiss`] answer nobody.
//! * **A proposal reaches no vault code**. [`taken`] reads no snapshot, starts no service,
//!   sends no `Command` and makes no call record: its answer cannot depend on what the vault
//!   holds. Only the user's click ([`review`]) opens the form (`quick::open_proposed`).
//! * **The limits**, each counted on demand, no timer: every proposal call of a turn counts
//!   (taken or refused), the 11th and later are `rate_limited`; a chat shows at most one waiting
//!   row (later ones are counted on it); a turn shows at most three, and none after a Dismiss of
//!   that turn. No refusal leaves a row; a key's shape gives the chat the notice row once
//!   ([`HELD_KEY`], P3), never for a long word alone.
//! * **Nothing of a proposal is written anywhere**: rows live here, in memory, with their chat;
//!   not in its history, an export, a log or the call log. The dump has a row's plain facts
//!   (what its row shows), never anything of a refused proposal.
//! * **The agent's kind from the connection**, never from the call, and no chat title.

use crate::workbench::Workbench;
use ferrum_agent::activity::TurnId;
use ferrum_agent::runtime::McpReqId;
use ferrum_gfx::Cx;
use ferrum_vault::hub as vhub;
use ferrum_vault::model::Proposer;
use ferrum_vault::propose::{self as vpropose, Checked, Refused};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// A turn shows at most this many proposals.
pub const MAX_SHOWN_PER_TURN: u8 = 3;
/// From the 11th proposal call of a turn the answer is [`RATE_LIMITED`].
pub const MAX_CALLS_PER_TURN: u8 = 10;
/// The user's switch for key proposals (title "Agents may propose
/// keys"). A **user** setting: read from the user's settings only ([`proposals_on`]); a workspace
/// or project file never sets it, and the Workspace scope does not list it.
pub const PROPOSE_SETTING: &str = "ferrum.vault.agentsProposeKeys";
/// On unless the user turned it off.
pub const PROPOSE_DEFAULT: bool = true;
/// The answer to the turn's 11th proposal call and every later one.
pub const RATE_LIMITED: &str = vpropose::RATE_LIMITED;

/// The row's title (`{agent}`: "Claude Code" or "Codex", from the connection).
pub const ROW_TITLE: &str = "{agent} proposes a key";
pub const ROW_WARNING: &str = "The agent wrote this. Your key will be sent to this address: check it.";
pub const REVIEW: &str = "Review in Add key\u{2026}";
pub const DISMISS: &str = "Dismiss";
pub const ONE_MORE: &str = "1 more proposal was not shown.";
/// `{n}`: two or more.
pub const MORE: &str = "{n} more proposals were not shown.";
pub const OPENED: &str = "Opened in Add key";
pub const OPEN_AGAIN: &str = "Open again";
pub const DISMISSED: &str = "Dismissed";
/// The row when the door closed since the proposal came (its click opens nothing).
pub const NO_DOOR: &str = "Vault cannot be used in this window now.";
/// The notice row of a proposal refused for a key's shape (P3; once a chat; `{agent}` as in
/// [`ROW_TITLE`]). Its link: [`HELD_KEY_LINK`], running [`HELD_KEY_COMMAND`].
pub const HELD_KEY: &str = "{agent} proposed a key setup that Ferrum did not show: part of it looked like a key. If you typed a key in the chat, the model has read it, so replace that key. Keys go in Add key, never in the chat.";
pub const HELD_KEY_LINK: &str = "Add key\u{2026}";
pub const HELD_KEY_COMMAND: &str = "vault.addKey";

/// Where a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    Waiting,
    Opened,
    Dismissed,
}

impl RowState {
    fn name(self) -> &'static str {
        match self {
            RowState::Waiting => "waiting",
            RowState::Opened => "opened",
            RowState::Dismissed => "dismissed",
        }
    }
}

/// A proposal shown in its chat: its id (`Extra::KeyProposal`), its chat, the turn it came in,
/// the agent's kind (from the connection), the checked facts (`None` after Dismiss), and how
/// many later proposals were counted on it while it waited.
#[derive(Clone, Debug)]
pub struct Row {
    pub id: u64,
    pub conn: String,
    pub session: String,
    pub turn: u64,
    pub agent: Proposer,
    pub checked: Option<Checked>,
    pub state: RowState,
    /// The last click found the door closed: the row says [`NO_DOOR`] (cleared by a click that
    /// opens the form).
    pub no_door: bool,
    pub more: u32,
}

/// A turn's counts (dropped with the turn: [`turn_ended`]).
#[derive(Clone, Copy, Debug, Default)]
struct TurnCount {
    /// Proposal calls, taken or refused (the door's refusals never reach here).
    calls: u8,
    /// Rows made.
    shown: u8,
    /// A row of this turn was dismissed: later proposals of it are counted, not shown.
    dismissed: bool,
}

/// The section's proposal state.
#[derive(Default)]
pub struct ProposeUi {
    rows: BTreeMap<u64, Row>,
    next: u64,
    /// By (connection, turn).
    turns: BTreeMap<(String, u64), TurnCount>,
    /// Chats (`<conn>/<session>`) that got the [`HELD_KEY`] notice.
    noticed: BTreeSet<String>,
    /// In all: proposals taken (answered `TAKEN`), rows made, taken ones not shown, refused,
    /// answered `rate_limited`, through the local address, notices shown.
    taken: u64,
    shown: u64,
    dropped: u64,
    refused: u64,
    limited: u64,
    local: u64,
    notices: u64,
}

fn st(wb: &mut Workbench) -> &mut ProposeUi {
    &mut super::st(wb).propose
}

fn ui(wb: &Workbench) -> &ProposeUi {
    &super::ui(wb).propose
}

/// `ROW_TITLE` / `HELD_KEY` with the agent's kind ("an agent" for a kind Ferrum does not know).
pub fn with_agent(text: &str, agent: Proposer) -> String {
    text.replace("{agent}", agent.label().unwrap_or("An agent"))
}

/// Whether the user lets agents propose keys: [`PROPOSE_SETTING`] in the user's settings only
/// (a workspace layer is never read, so nothing an agent can write turns it on or off); anything
/// but a plain `false` leaves it on.
fn proposals_on(wb: &Workbench) -> bool {
    debug_assert!(crate::trust::USER_ONLY_KEYS.iter().any(|p| PROPOSE_SETTING.starts_with(p)));
    ferrum_workspace::settings::lookup(wb.settings.user_layer(), PROPOSE_SETTING).and_then(|v| v.as_bool()).unwrap_or(PROPOSE_DEFAULT)
}

/// [`ONE_MORE`] or [`MORE`] for `more` (None for 0).
pub fn more_text(more: u32) -> Option<String> {
    match more {
        0 => None,
        1 => Some(ONE_MORE.to_string()),
        n => Some(MORE.replace("{n}", &n.to_string())),
    }
}

/// A proposal call of chat `<conn>/<session>` (`req`, JSON-RPC id `rpc_id`, prompt turn `turn`)
/// that passed the door: `p` is the checked proposal or its refusal. The turn's call is counted
/// first, whatever it is; the 11th and later are answered `rate_limited`. A refusal is answered
/// with its fixed sentence, counted, and leaves no row and no record (the chat gets the key
/// notice once, only when the refusal is a key's). A taken one is answered `TAKEN` first, then
/// shown as a row unless the chat has one waiting, the turn showed three, or a proposal of the
/// turn was dismissed (then counted on the waiting row, or counted only). With the user's switch
/// off ([`PROPOSE_SETTING`]) every call after the count and its limit is refused `TurnedOff`: no
/// row, no notice. `local`: it came
/// through the local address (its answer goes there through the same path). Reads no snapshot,
/// starts no service, sends no `Command`.
#[allow(clippy::too_many_arguments)]
pub(super) fn taken(wb: &mut Workbench, conn: &str, req: McpReqId, session: &str, turn: TurnId, rpc_id: &Value, p: Result<Box<Checked>, Refused>, local: bool) {
    let s = st(wb);
    if local {
        s.local += 1;
    }
    let count = s.turns.entry((conn.to_string(), turn.0)).or_default();
    count.calls = count.calls.saturating_add(1);
    if count.calls > MAX_CALLS_PER_TURN {
        s.limited += 1;
        let r = Refused::RateLimited;
        super::hub::answer_proposal(wb, conn, req, vhub::tool_error(rpc_id, r.code(), r.sentence()));
        return;
    }
    // the user's switch, after the turn's count and its limit and before
    // anything else: the proposal is refused whole, with no row, no notice and no key notice
    if !proposals_on(wb) {
        st(wb).refused += 1;
        let r = Refused::TurnedOff;
        super::hub::answer_proposal(wb, conn, req, vhub::tool_error(rpc_id, r.code(), r.sentence()));
        return;
    }
    let s = st(wb);
    let checked = match p {
        Err(r) => {
            s.refused += 1;
            super::hub::answer_proposal(wb, conn, req, vhub::tool_error(rpc_id, r.code(), r.sentence()));
            if r.key_notice() {
                held_key_notice(wb, conn, session);
            }
            return;
        }
        Ok(c) => c,
    };
    s.taken += 1;
    // the answer first: nothing below can change a byte of it
    super::hub::answer_proposal(wb, conn, req, vhub::tool_result(rpc_id, &json!({"proposal": "taken", "message": vpropose::TAKEN})));
    let agent = super::hub::proposer_of(wb, conn);
    let s = st(wb);
    // one waiting row a chat: a later proposal is counted on it
    if let Some(w) = s.rows.values_mut().find(|r| r.conn == conn && r.session == session && r.state == RowState::Waiting) {
        w.more = w.more.saturating_add(1);
        s.dropped += 1;
        wb.agent.chat_dirty = true;
        return;
    }
    let count = s.turns.entry((conn.to_string(), turn.0)).or_default();
    if count.dismissed || count.shown >= MAX_SHOWN_PER_TURN {
        s.dropped += 1;
        return;
    }
    count.shown += 1;
    s.shown += 1;
    s.next += 1;
    let id = s.next;
    s.rows.insert(id, Row { id, conn: conn.to_string(), session: session.to_string(), turn: turn.0, agent, checked: Some(*checked), state: RowState::Waiting, no_door: false, more: 0 });
    // a transcript row and nothing else: no focus, no view, no toast
    crate::agent::push_extra_in(wb, conn, session, crate::agent::Extra::KeyProposal(id));
}

/// The key notice row of chat `<conn>/<session>`, once a chat: fixed text, nothing of the
/// proposal; its link runs Ferrum's own `vault.addKey` at the user's click.
fn held_key_notice(wb: &mut Workbench, conn: &str, session: &str) {
    if !st(wb).noticed.insert(format!("{conn}/{session}")) {
        return;
    }
    st(wb).notices += 1;
    let agent = super::hub::proposer_of(wb, conn);
    crate::agent::push_extra_in(wb, conn, session, crate::agent::Extra::Link { text: with_agent(HELD_KEY, agent), label: HELD_KEY_LINK, command: HELD_KEY_COMMAND });
}

/// The door of a click: Vault on, a trusted folder open, not a collaboration guest or host.
pub(super) fn door_open(wb: &Workbench) -> bool {
    wb.features.on(crate::features::Feature::Vault) && wb.workspace.is_some() && wb.is_trusted() && !super::unlock::guest(wb) && wb.collab.host.is_none()
}

/// The user's "Review in Add key…" on row `id`: the door checked again (closed: the row says
/// [`NO_DOOR`] and nothing opens), then Add key filled from the proposal; the row becomes
/// `Opened` when the form opens ([`opened`]: not when a "Replace…?" question was cancelled).
/// Sends the agent nothing.
pub fn review(wb: &mut Workbench, cx: &mut Cx, id: u64) {
    if ui(wb).rows.get(&id).is_none_or(|r| r.state != RowState::Waiting) {
        return;
    }
    open_row(wb, cx, id);
}

/// "Open again" on row `id` (Opened): the same door check, then `quick::open_proposed` with the
/// same row id, which shows the row's own form, asks before replacing typed text, or replaces a
/// proposed form the user has not touched. Never wipes typed text by itself.
pub fn open_again(wb: &mut Workbench, cx: &mut Cx, id: u64) {
    if ui(wb).rows.get(&id).is_none_or(|r| r.state != RowState::Opened) {
        return;
    }
    open_row(wb, cx, id);
}

fn open_row(wb: &mut Workbench, cx: &mut Cx, id: u64) {
    if !door_open(wb) {
        if let Some(r) = st(wb).rows.get_mut(&id) {
            r.no_door = true;
        }
        wb.agent.chat_dirty = true;
        cx.request_redraw();
        return;
    }
    let Some((checked, agent)) = ui(wb).rows.get(&id).and_then(|r| r.checked.clone().map(|c| (c, r.agent))) else { return };
    // the row says Opened when the form opens (`quick::open_proposed` calls [`may_open`] and
    // [`opened`] where it fills the form, after any question)
    super::quick::open_proposed(wb, cx, &checked, agent, id);
}

/// The form of row `id` is about to be filled (after any "Replace…?" question): the door is
/// checked again (closed: the row says [`NO_DOOR`]) and the row must still hold its proposal
/// (a Dismiss meanwhile dropped it). False: nothing is filled or wiped.
pub(super) fn may_open(wb: &mut Workbench, id: u64) -> bool {
    if !door_open(wb) {
        if let Some(r) = st(wb).rows.get_mut(&id) {
            r.no_door = true;
        }
        wb.agent.chat_dirty = true;
        return false;
    }
    ui(wb).rows.get(&id).is_some_and(|r| r.checked.is_some())
}

/// The form of row `id` opened: the row says [`OPENED`].
pub(super) fn opened(wb: &mut Workbench, id: u64) {
    if let Some(r) = st(wb).rows.get_mut(&id).filter(|r| r.state != RowState::Dismissed) {
        r.state = RowState::Opened;
        r.no_door = false;
    }
    wb.agent.chat_dirty = true;
}

/// "Dismiss" on row `id`: its proposal's data is dropped, and later proposals of its turn are
/// counted and not shown. Sends the agent nothing.
pub fn dismiss(wb: &mut Workbench, id: u64) {
    let s = st(wb);
    let Some(r) = s.rows.get_mut(&id).filter(|r| r.state != RowState::Dismissed) else { return };
    r.state = RowState::Dismissed;
    r.checked = None;
    r.no_door = false;
    let k = (r.conn.clone(), r.turn);
    // only while its turn's counts live (an ended turn takes no more proposals)
    if let Some(c) = s.turns.get_mut(&k) {
        c.dismissed = true;
    }
    wb.agent.chat_dirty = true;
}

/// Chat `<conn>/<session>` was deleted: its rows and its notice go with it. (A chat that only
/// left the Chat tab keeps them: it can be shown again through History.)
pub fn chat_gone(wb: &mut Workbench, conn: &str, session: &str) {
    let s = st(wb);
    s.rows.retain(|_, r| !(r.conn == conn && r.session == session));
    s.noticed.remove(&format!("{conn}/{session}"));
}

/// A prompt turn of `conn` ended: its counts go.
pub fn turn_ended(wb: &mut Workbench, conn: &str, turn: TurnId) {
    st(wb).turns.remove(&(conn.to_string(), turn.0));
}

/// Connection `conn` ended: its turns' counts go (its chats' rows stay with the chats).
pub fn conn_ended(wb: &mut Workbench, conn: &str) {
    st(wb).turns.retain(|(c, _), _| c != conn);
}

/// Every connection ended (a folder switch, trust or Agents off): every row, count and notice
/// goes.
pub fn all_ended(wb: &mut Workbench) {
    let s = st(wb);
    s.rows.clear();
    s.turns.clear();
    s.noticed.clear();
}

/// Row `id` (for its paint).
pub fn row(wb: &Workbench, id: u64) -> Option<&Row> {
    ui(wb).rows.get(&id)
}

/// `/vault/propose`: counts, and each row's plain facts (what the row shows); never anything of
/// a refused proposal.
pub fn dump(wb: &Workbench) -> Value {
    let s = ui(wb);
    let rows: Vec<Value> = s
        .rows
        .values()
        .map(|r| {
            let facts = r.checked.as_ref().map(|c| json!({"name": c.name(), "host": c.host(), "port": c.port(), "prefix": c.prefix(), "baseUrl": c.base_url()}));
            json!({
                "id": r.id,
                "conn": r.conn,
                "turn": r.turn,
                "agent": r.agent.label(),
                "title": with_agent(ROW_TITLE, r.agent),
                "state": r.state.name(),
                "noDoor": r.no_door,
                "more": r.more,
                "moreText": more_text(r.more),
                "facts": facts,
            })
        })
        .collect();
    json!({
        "taken": s.taken,
        "shown": s.shown,
        "dropped": s.dropped,
        "refused": s.refused,
        "rateLimited": s.limited,
        "local": s.local,
        "notices": s.notices,
        "turns": s.turns.len(),
        "rows": rows,
    })
}
