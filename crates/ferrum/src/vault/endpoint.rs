//! The local endpoint in the app: a chat's agent reaches
//! a stored key through `$FERRUM_VAULT_URL/<name>/<path>`, and never holds the key.
//!
//! * **Who gets the address.** [`extras_for`] is asked right before the app asks the runtime for
//!   a chat session of a connection; it answers only when the local door is open for that
//!   connection (`hub::local_refusal`: Claude Code through Ferrum's bridge, in a local window or
//!   in a remote one whose server relays the address, with the hub's window conditions of
//!   `Door::Local`, never the hub's attachment). Then the
//!   listener starts if it does not run (never at app start: the first chat that gets the
//!   address starts it), the chat gets a slot and a token, and the request carries the address
//!   (the variable) and the note. The slot is bound to the session by the extras id the
//!   runtime's event names ([`bind`]), freed when that request failed ([`unbind`]); a request
//!   on a slot not bound yet is refused.
//! * **A request.** [`on_wake`] drains the listener. The slot gives the chat (connection and
//!   session: never the request); `translate::to_call` the hub's call; the runtime's
//!   `local_call` its checks (a running turn of that chat, the bounds, Pause) and an id of its
//!   own; its `McpRequest { local: true }` then reaches `hub::on_mcp_request`, which takes the
//!   call kept here and goes on as for any hub call (the folder, the window, the mode and the
//!   turn are the app's). The JSON-RPC id is this module's own counter.
//! * **The answer.** Every answer of a local call goes through `hub::answer`, which hands the
//!   tool's JSON-RPC answer here ([`answer_local`]): `translate::of_rpc` makes it the HTTP
//!   response. Every request handed on is answered exactly once, or ended by `remove_chat` /
//!   `stop` (the listener answers those itself).
//! * **Cards**. A local call that needs the user's card is parked as an MCP
//!   call is (`hub::park`, the turn's limit card); then its HTTP request is held ([`hold`]): open
//!   with nothing written, out of the listener's count of 8, watched by one blocked read. Its
//!   client going away arrives as `Incoming::Gone` and ends the call by its own id
//!   (`rt.cancel_local`: the card says "The agent stopped waiting"; an Allow then sends nothing,
//!   and an Allow also checks [`client_waits`]). The answer (Allow, Deny, Stop, the chat's end)
//!   comes through `hub::answer` as every answer does.
//! * **The token** is only in the variable: `Endpoint::url` makes it, the string moves into the
//!   session's extras and nothing here keeps, logs or dumps it. The dump has counts only.
//! * **Lifetime.** A chat that leaves the Chat tab or is deleted ([`chat_ended`]), its connection
//!   ending ([`conn_ended`]), every connection ending ([`all_ended`]): its token stops working at
//!   once. Vault turned off ([`stop`]): the listener stops (on a thread of its own: `stop` waits
//!   for the accept thread) and every slot goes.
//! * **The waker** is the window's own (`Workbench::waker`), called on the listener's handler
//!   threads: both of the app's wakers (the window's event-loop proxy and the scripted runner's
//!   condition variable) only set a flag and notify, and cannot panic or block (the release build
//!   aborts on a panic).
//! * **Codex**. Codex runs ONE `app-server`
//!   process per connection, serving every chat of it, so its address is the connection's:
//!   [`conn_address`] is asked when the connection's process is about to start (the token goes
//!   into the spawn's environment, `EnvSpec.set`, never on `session/new`), under the local door's
//!   rules (`hub::codex_door_refusal`: every condition of `Door::Local`; not in a remote window).
//!   Its slot is `shared`: a request is attributed to the connection's ONE chat whose prompt turn
//!   runs, from the runtime and never from the request ([`running_chat`]); none is the no-turn
//!   refusal, two or more [`TWO_CHATS`]. A chat of it gets the note only (no variable:
//!   [`extras_for`]). One chat ending ends that chat's waiting requests, never the connection's
//!   address; the connection ending, every connection ending and Vault off revoke it.
//! * **Remote windows** (WSL, SSH, containers). The
//!   agent runs on the remote host, where `127.0.0.1` is not this machine: `ferrum-server`
//!   listens on a loopback port there (its relay, capability `vault-relay`) and copies each
//!   accepted connection's bytes over the window's link; the stream is served here by the same
//!   listener ([`Endpoint::serve_stream`]). The relay is asked to listen (never on the UI
//!   thread's time: `vault_relay_listen` is a request whose answer is a `ConnEvent::Reply`,
//!   [`relay_reply`]) when a chat needs an address while it does not listen (never before: it
//!   listens only while a chat of the window holds an address or waits for one); that chat's
//!   session waits for the answer ([`relay_wait`], then [`settle`]), so that its address names
//!   the port the server reported.
//!   The streams are taken (`vault_relay_accept`, only once it listens) by one thread of the
//!   relay, `vault-relay-pump`, blocked in the receiver: the waker the link's reader thread calls
//!   does nothing. The tokens of a remote window are bound to its relay's door (the listener
//!   serves them on its streams only), and are revoked when the relay stops (no chat of the
//!   window holds a token: `listen(false)`), when Vault goes off, and when the link drops
//!   ([`relay_dropped`]), which also ends their running requests. An older server gives no
//!   address (`hub::why_not`: `OLD_SERVER`).

use crate::workbench::Workbench;
use ferrum_agent::bridge::claude::hub::RESERVED_SERVER;
use ferrum_agent::runtime::{McpReqId, SessionExtras};
use ferrum_vault::endpoint::http::{Method, Response};
use ferrum_agent::runtime::Purpose;
use ferrum_remote::{Connection, Msg, VaultRelayState, VaultRelayStream, VaultRelayWatch};
use ferrum_vault::endpoint::http::{Closer, Conn};
use ferrum_vault::endpoint::listener::{Door, Endpoint, Incoming, Request, Slot, UNKNOWN_CALLER_REFUSED};
use ferrum_vault::endpoint::translate;
use ferrum_vault::hub::ToolCall;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Receiver;

/// The one variable a chat's agent gets.
pub const VARIABLE: &str = "FERRUM_VAULT_URL";
/// The note (both shell forms, a change
/// waits for the user's card with a 10-minute timeout, PowerShell sends a JSON body from a file).
pub const NOTE: &str = ferrum_agent::runtime::VAULT_NOTE;
/// First in the note of a chat that also has the hub's tools.
pub const NOTE_PREFER_TOOLS: &str = ferrum_agent::runtime::VAULT_NOTE_PREFER_TOOLS;
/// Last in the note of a chat that has the address and not the hub's tools: how to propose a key
/// through the address.
pub const NOTE_PROPOSE: &str = ferrum_agent::runtime::VAULT_NOTE_PROPOSE;
/// The names line's start, and the most names it holds.
pub const NAMES_LINE: &str = "Connections on for this folder: ";
const MAX_NAMES: usize = 12;

/// A request while no prompt turn of its chat runs.
pub const NO_TURN: &str = "no turn of this chat is running; nothing was sent";
/// A request on a chat whose session has not started (its slot is not bound yet).
pub const NOT_STARTED: &str = "this chat has not started in Ferrum yet; nothing was sent";
/// The runtime's bound on a chat's waiting calls.
const TOO_MANY: &str = "too many requests of this chat are waiting; nothing was sent";
const NOT_ON: &str = "the local address is not switched on for this chat; nothing was sent";
const NOT_RUNNING: &str = "the agent of this chat is not running in Ferrum; nothing was sent";
const CANCELLED: &str = "the call was cancelled";
/// A request on a Codex connection's address while two or more of its chats run a turn
/// Ferrum cannot tell which one sent it, so it is refused.
pub const TWO_CHATS: &str = "two chats of this agent are running, so Ferrum cannot tell which one sent this request; nothing was sent";

/// A chat's slot: its connection, the extras id of the request it was made for, and the session
/// that request opened (None until the runtime's event names it).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotOf {
    conn: String,
    /// Where its token is served: this machine's listener, or the relay of this window's
    /// remote host (the door number of the relay that listened when the token was made).
    door: Door,
    /// The connection's one address (Codex: its one process serves every chat of it; quick keys
    /// Bound to no session, a request goes to the chat whose turn runs.
    shared: bool,
    extras: u64,
    session: Option<String>,
}

/// A request handed to the runtime as a local call: its listener id, whether a GET's headers
/// alone go back (`HEAD`), and the hub's call (taken by `hub::on_mcp_request`), or the
/// translator's refusal.
struct Local {
    id: u64,
    /// The chat the request was attributed to (a Codex chat's end ends its waiting requests).
    session: String,
    head_only: bool,
    call: Option<Result<ToolCall, Response>>,
}

/// Where a remote window's relay is.
#[derive(Default)]
enum Phase {
    /// Not listening (no chat of the window holds an address).
    #[default]
    Off,
    /// `listen(true)` was sent as request `id` on `conn`, the link of host generation
    /// `generation`.
    Asked { id: u64, generation: u64, conn: Connection },
    /// Listening on `port` of the remote host (the server's answer); its tokens are bound to
    /// `Door::Relay(door)`.
    Listening { door: u64, port: u16, generation: u64, conn: Connection },
}

/// A remote window's relay.
#[derive(Default)]
struct Relay {
    phase: Phase,
    next_door: u64,
    /// Chat sessions asked for while the relay's answer was awaited: asked for again once it
    /// came (or the link dropped), by connection.
    waiting: Vec<(String, Purpose)>,
    /// Set while the waiting sessions are asked for again: none waits a second time.
    settling: bool,
    /// The server's counts in its last answer (callers of another user, callers whose user it
    /// could not tell, over its limit).
    seen: Option<VaultRelayState>,
    /// `listen(true)` sent, in all.
    asked: u64,
    /// Late answers told to stop (`listen(false)` sent), and the last one's port (the dump's
    /// only: a test checks that the port stops listening).
    late: (u64, Option<u16>),
    /// `listen(true)` requests nobody waits for any more (the relay was turned off while one
    /// was in flight): a late answer that names a port gets `listen(false)`.
    orphans: Vec<(u64, Connection)>,
}

/// The section's endpoint state.
#[derive(Default)]
pub struct EndpointUi {
    ep: Option<Endpoint>,
    rx: Option<Receiver<Incoming>>,
    /// A remote window's relay (never used in a local window).
    relay: Relay,
    slots: BTreeMap<u64, SlotOf>,
    /// Local calls in the runtime, by (connection, the runtime's request id).
    calls: BTreeMap<(String, u64), Local>,
    /// The chat sessions each connection has had since its process started:
    /// only ever grows while that process runs (a closed chat still counts), so a Codex card can
    /// say that Ferrum cannot tell which chat sent it. Reset at the process's start and end.
    conn_chats: BTreeMap<String, BTreeSet<String>>,
    next_slot: u64,
    next_extras: u64,
    /// The JSON-RPC id of each local call: this counter, never a value of the request.
    next_rpc: u64,
    /// Listeners started, requests read, answered here, refused before the runtime, in all.
    starts: u64,
    requests: u64,
    answered: u64,
    refused: u64,
    /// Requests held on a card, in all.
    held: u64,
    /// The threads that stop a listener (Vault turned off); joined when the window goes away.
    stoppers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for EndpointUi {
    fn drop(&mut self) {
        // the window goes away: the listener stops (its own `Drop`), the stop threads end
        self.ep = None;
        for h in self.stoppers.drain(..) {
            let _ = h.join();
        }
    }
}

fn st(wb: &mut Workbench) -> &mut EndpointUi {
    &mut super::st(wb).endpoint
}

fn ui(wb: &Workbench) -> &EndpointUi {
    &super::ui(wb).endpoint
}

/// A refusal of Ferrum's own: `{"ferrum_error": {code, message}}`, `Ferrum-Vault: refused`.
fn refused(status: u16, code: &str, message: &str) -> Response {
    Response {
        status,
        content_type: Some("application/json".to_string()),
        extra: vec![("Ferrum-Vault", "refused".to_string())],
        body: serde_json::to_vec(&json!({"ferrum_error": {"code": code, "message": message}})).unwrap_or_default(),
    }
}

/// `local_call`'s refusal (a fixed sentence of the runtime) as the client's answer: no running
/// turn and the bounds have sentences of their own; anything else is `denied`.
fn runtime_refusal(why: &str) -> Response {
    match why {
        "no prompt turn is running" => refused(403, "denied", NO_TURN),
        w if w.starts_with("too many") => refused(429, "rate_limited", TOO_MANY),
        "the tool server is not switched on for this chat" => refused(403, "denied", NOT_ON),
        _ => refused(403, "denied", NOT_RUNNING),
    }
}

/// The extras of the chat session about to be asked for on connection `conn`: the variable and
/// the note, when the local door is open for it now (else None: nothing is given). Starts the
/// listener when it does not run.
pub fn extras_for(wb: &mut Workbench, conn: &str) -> Option<SessionExtras> {
    if !super::hub::local_door_open(wb, conn) {
        return None;
    }
    // a connection whose one process holds the address (Codex): its chat gets the note only,
    // never a variable or a token of its own
    if conn_address_lives(wb, conn) {
        let note = note_for(wb, conn);
        let s = st(wb);
        s.next_extras += 1;
        return Some(SessionExtras { id: s.next_extras, env: Vec::new(), note: Some(note) });
    }
    // a remote window: only while its relay listens, with the port its server reported
    let remote = crate::agent::hostfs::folder_is_remote(wb);
    let relay = match &ui(wb).relay.phase {
        Phase::Listening { door, port, generation, .. } if *generation == wb.host.generation() => Some((*door, *port)),
        _ => None,
    };
    if remote && relay.is_none() {
        return None;
    }
    if !ensure_ep(wb) {
        return None;
    }
    if let (Some((_, port)), Some(r)) = (relay, wb.agent.remote.as_ref()) {
        r.set_relay_port(Some(port));
    }
    let door = relay.map_or(Door::Local, |(d, _)| Door::Relay(d));
    let note = note_for(wb, conn);
    let s = st(wb);
    s.next_slot += 1;
    s.next_extras += 1;
    let (slot, extras) = (s.next_slot, s.next_extras);
    let url = {
        let ep = s.ep.as_ref()?;
        let token = match ep.add_chat_on(Slot(slot), door) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("vault endpoint: no token for a chat: {}", e.kind());
                return None;
            }
        };
        // the token's one use: the variable's value (it is wiped when dropped here)
        match relay {
            Some((_, port)) => ep.url_on(&token, port),
            None => ep.url(&token),
        }
    };
    s.slots.insert(slot, SlotOf { conn: conn.to_string(), door, shared: false, extras, session: None });
    Some(SessionExtras { id: extras, env: vec![(VARIABLE.to_string(), url)], note: Some(note) })
}

/// The address of Codex connection `conn`, whose one process is about to start (quick keys Task
/// 13): its value goes into that spawn's environment (`EnvSpec.set`) and nowhere else. Only when
/// the local door's rules allow it now (`hub::codex_door_refusal`); else None and the process
/// gets no address (a later change of those rules reaches it only when it is started again).
/// Starts the listener when it does not run. A slot of an earlier process of `conn` goes.
pub fn conn_address(wb: &mut Workbench, conn: &str) -> Option<String> {
    // a new process: no chat of it yet
    st(wb).conn_chats.remove(conn);
    if let Some(why) = super::hub::codex_door_refusal(wb, conn) {
        log::info!("vault endpoint: no local address for this connection: {why}");
        return None;
    }
    if !ensure_ep(wb) {
        return None;
    }
    remove_slots(wb, |s| s.conn == conn);
    let s = st(wb);
    s.next_slot += 1;
    let slot = s.next_slot;
    let url = {
        let ep = s.ep.as_ref()?;
        let token = match ep.add_chat_on(Slot(slot), Door::Local) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("vault endpoint: no token for a connection: {}", e.kind());
                return None;
            }
        };
        // the token's one use: the variable's value (it is wiped when dropped here)
        ep.url(&token)
    };
    // `extras` 0: no request's extras id is 0 (`next_extras` counts from 1), so nothing binds it
    s.slots.insert(slot, SlotOf { conn: conn.to_string(), door: Door::Local, shared: true, extras: 0, session: None });
    Some(url)
}

/// Connection `conn`'s own address (Codex) lives: given at its process's start and not revoked
/// since (the connection's end, every connection's end, Vault off).
pub fn conn_address_lives(wb: &Workbench, conn: &str) -> bool {
    let e = ui(wb);
    e.ep.is_some() && e.slots.values().any(|s| s.shared && s.conn == conn)
}

/// The listener runs (started now when it did not: never at app start). False: it could not be
/// opened.
fn ensure_ep(wb: &mut Workbench) -> bool {
    if ui(wb).ep.is_some() {
        return true;
    }
    let waker = wb.waker.clone();
    match Endpoint::start(waker) {
        Ok((ep, rx)) => {
            let s = st(wb);
            s.ep = Some(ep);
            s.rx = Some(rx);
            s.starts += 1;
            true
        }
        Err(e) => {
            log::warn!("vault endpoint: the local address could not be opened: {}", e.kind());
            false
        }
    }
}

/// The note of connection `conn`'s next chat: the prefer-tools sentence first when the hub's
/// server is attached to it, the [`NOTE`], the names line when this window holds a snapshot of
/// an open vault whose files are its sealed copy, and last, for a chat that has the address and
/// not the hub's tools (Codex; Claude Code with the hub not attached), [`NOTE_PROPOSE`]: no
/// agent is told two ways to propose a key.
fn note_for(wb: &Workbench, conn: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    // (never for a connection whose process holds the address: Codex has no hub)
    let tools = super::hub::hub_attached(wb, conn) && !conn_address_lives(wb, conn);
    if tools {
        parts.push(NOTE_PREFER_TOOLS.to_string());
    }
    parts.push(NOTE.to_string());
    if let Some(line) = names_line(wb, super::hub::folder_of(wb, conn).as_deref()) {
        parts.push(line);
    }
    if !tools {
        parts.push(NOTE_PROPOSE.to_string());
    }
    parts.join("\n\n")
}

/// "Connections on for this folder: a, b." from the last snapshot of an open vault with no
/// difference from its sealed copy (so the names are the copy's): single connections on for
/// `folder`, each a template name of the grammar that has no key's shape, at most
/// [`MAX_NAMES`]. None otherwise.
fn names_line(wb: &Workbench, folder: Option<&str>) -> Option<String> {
    let folder = folder?;
    let snap = super::ui(wb).snap.as_deref()?;
    if !matches!(snap.vault, ferrum_vault::service::VaultState::Open) || !snap.drift.is_empty() {
        return None;
    }
    let on = snap.folders.0.get(folder)?;
    let names: Vec<&str> = on
        .on
        .iter()
        .filter(|n| snap.connections.template(n).is_some_and(ferrum_vault::model::is_single))
        .map(String::as_str)
        .filter(|n| name_ok(n))
        .take(MAX_NAMES)
        .collect();
    (!names.is_empty()).then(|| format!("{NAMES_LINE}{}.", names.join(", ")))
}

/// A template name of the grammar (`[a-z][a-z0-9-]{0,31}`) with no key's shape.
fn name_ok(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty() && b.len() <= 32 && b[0].is_ascii_lowercase() && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-') && !ferrum_vault::model::looks_like_key(n)
}

/// The slots to remove when the request of extras `extras` on `conn` opened `session`: that
/// slot is bound to it (by the extras id, never by order), and any other slot of the same chat
/// goes (its token is replaced). Pure.
fn bind_slot(slots: &mut BTreeMap<u64, SlotOf>, conn: &str, extras: u64, session: &str) -> Vec<u64> {
    // (a connection's own address, Codex's, is never a chat's)
    let Some(slot) = slots.iter().find(|(_, s)| !s.shared && s.conn == conn && s.extras == extras).map(|(k, _)| *k) else { return Vec::new() };
    let old: Vec<u64> = slots.iter().filter(|(k, s)| **k != slot && s.conn == conn && s.session.as_deref() == Some(session)).map(|(k, _)| *k).collect();
    for k in &old {
        slots.remove(k);
    }
    if let Some(s) = slots.get_mut(&slot) {
        s.session = Some(session.to_string());
    }
    old
}

/// The session `session` of connection `conn` opened with extras `extras` (`SessionReady`).
pub fn bind(wb: &mut Workbench, conn: &str, extras: u64, session: &str) {
    let s = st(wb);
    let old = bind_slot(&mut s.slots, conn, extras, session);
    if let Some(ep) = s.ep.as_ref() {
        for k in old {
            ep.remove_chat(Slot(k));
        }
    }
}

/// The request with extras `extras` on `conn` failed (`SessionFailed`): its slot goes.
pub fn unbind(wb: &mut Workbench, conn: &str, extras: u64) {
    remove_slots(wb, |s| s.conn == conn && !s.shared && s.extras == extras && s.session.is_none());
}

/// The extras given to a request that could not even be sent go back (nothing names them).
pub fn not_sent(wb: &mut Workbench, conn: &str, extras: Option<u64>) {
    if let Some(x) = extras {
        unbind(wb, conn, x);
    }
}

fn remove_slots(wb: &mut Workbench, which: impl Fn(&SlotOf) -> bool) {
    let s = st(wb);
    let gone: Vec<u64> = s.slots.iter().filter(|(_, x)| which(x)).map(|(k, _)| *k).collect();
    for k in gone {
        s.slots.remove(&k);
        if let Some(ep) = s.ep.as_ref() {
            ep.remove_chat(Slot(k));
        }
    }
    relay_idle(wb);
}

/// Chat `<conn>/<session>` ended in Ferrum (it left the Chat tab, or was deleted): its token
/// stops working at once (its waiting requests get the unknown-token `404`). A connection's own
/// address (Codex) stays for its other chats; this chat's requests that still wait in Ferrum end
/// (`499 cancelled`; those held on a card were ended by the hub already).
pub fn chat_ended(wb: &mut Workbench, conn: &str, session: &str) {
    remove_slots(wb, |s| s.conn == conn && s.session.as_deref() == Some(session));
    if !ui(wb).slots.values().any(|s| s.shared && s.conn == conn) {
        return;
    }
    let s = st(wb);
    let gone = calls_of(&s.calls, conn, session);
    for k in &gone {
        if let Some(l) = s.calls.remove(k)
            && let Some(ep) = s.ep.as_ref()
        {
            ep.answer(l.id, refused(499, "cancelled", CANCELLED));
        }
    }
    // the runtime lets go of them too (held by Pause, or pending), as the other paths do
    for (_, req) in gone {
        crate::agent::with_rt(wb, conn, |rt, _| rt.cancel_local(McpReqId(req)));
    }
}

/// Connection `conn` ended: every token of it goes, and its local calls with it.
pub fn conn_ended(wb: &mut Workbench, conn: &str) {
    remove_slots(wb, |s| s.conn == conn);
    let s = st(wb);
    s.conn_chats.remove(conn);
    let gone: Vec<(String, u64)> = s.calls.keys().filter(|(c, _)| c == conn).cloned().collect();
    for k in gone {
        if let Some(l) = s.calls.remove(&k)
            && let Some(ep) = s.ep.as_ref()
        {
            ep.answer(l.id, refused(499, "cancelled", CANCELLED));
        }
    }
}

/// Every connection ended (a folder switch, trust, Agents off): every token goes.
pub fn all_ended(wb: &mut Workbench) {
    let conns: BTreeSet<String> = ui(wb).slots.values().map(|s| s.conn.clone()).chain(ui(wb).calls.keys().map(|(c, _)| c.clone())).collect();
    for c in conns {
        conn_ended(wb, &c);
    }
    st(wb).conn_chats.clear();
}

/// Chat session `session` of connection `conn` is ready (the runtime's `SessionReady`; a new or
/// resumed chat): it counts for [`chats_since_start`].
pub fn chat_ready(wb: &mut Workbench, conn: &str, session: &str) {
    st(wb).conn_chats.entry(conn.to_string()).or_default().insert(session.to_string());
}

/// How many chats connection `conn` has had since its process started, closed
/// ones included.
pub fn chats_since_start(wb: &Workbench, conn: &str) -> usize {
    ui(wb).conn_chats.get(conn).map_or(0, BTreeSet::len)
}

/// Vault turned off: every slot goes and the listener stops, on a thread of its own (the stop
/// wakes and joins the accept thread). The runtime's local calls still pending end there. A
/// remote window's relay stops.
pub fn stop(wb: &mut Workbench) {
    let calls: Vec<(String, u64)> = ui(wb).calls.keys().cloned().collect();
    relay_off(wb, true);
    let s = st(wb);
    s.slots.clear();
    s.calls.clear();
    s.rx = None;
    if let Some(ep) = s.ep.take() {
        s.stoppers.retain(|h| !h.is_finished());
        match std::thread::Builder::new().name("vault-endpoint-stop".into()).spawn(move || {
            for h in ep.stop() {
                let _ = h.join();
            }
        }) {
            Ok(h) => s.stoppers.push(h),
            Err(e) => log::warn!("vault endpoint: no thread to stop the listener: {}", e.kind()),
        }
    }
    for (conn, req) in calls {
        crate::agent::with_rt(wb, &conn, |rt, _| rt.cancel_local(McpReqId(req)));
        crate::agent::flush_events(wb, &conn);
    }
    settle(wb);
}

// ------------------------------------------------------------------ a remote window's relay

/// A relayed connection as the listener reads it: the stream's bytes, its read deadline (the
/// listener sets one before every read: 5 s for the head, 30 s for the body; the server sets
/// none), its write side and its closer.
struct Relayed(VaultRelayStream);

impl std::io::Read for Relayed {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
}

impl std::io::Write for Relayed {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl Conn for Relayed {
    fn limit_read(&mut self, within: Option<std::time::Duration>) -> std::io::Result<()> {
        self.0.set_read_timeout(within);
        Ok(())
    }

    fn limit_write(&mut self, within: Option<std::time::Duration>) -> std::io::Result<()> {
        self.0.set_write_timeout(within);
        Ok(())
    }

    fn shutdown_write(&mut self) -> std::io::Result<()> {
        self.0.shutdown_write();
        Ok(())
    }

    fn closer(&self) -> Option<Closer> {
        let c = self.0.closer();
        Some(Box::new(move || c.close()))
    }

    /// The watch of a held request: "the agent stopped waiting" on a relayed
    /// stream is its other side ending (the server's `VaultRelayEof` after the agent's client
    /// closed) or sending more; the watch blocks with no deadline until then.
    fn try_clone(&self) -> Option<Box<dyn Conn + Send>> {
        Some(Box::new(Watch(self.0.watch())))
    }

    /// After the answer: the stream ends (what was written still goes), so the watch returns.
    fn shutdown(&mut self) -> std::io::Result<()> {
        self.0.end();
        Ok(())
    }
}

/// [`Relayed::try_clone`]: a read blocks until the stream's other side sent or ended (or this
/// side ended), then returns 0. Nothing of the stream is read through it.
struct Watch(VaultRelayWatch);

impl std::io::Read for Watch {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        self.0.wait();
        Ok(0)
    }
}

impl std::io::Write for Watch {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Conn for Watch {
    /// No deadline: the watch has none (the listener asks for none).
    fn limit_read(&mut self, _: Option<std::time::Duration>) -> std::io::Result<()> {
        Ok(())
    }
}

/// The relay of this window listens for its current host connection.
fn relay_listening(wb: &Workbench) -> bool {
    matches!(&ui(wb).relay.phase, Phase::Listening { generation, .. } if *generation == wb.host.generation())
}

/// `listen(true)` unless the relay listens or was asked already. False: not asked and not
/// awaited (no connection, an older server, no listener here).
fn ask_relay(wb: &mut Workbench) -> bool {
    let generation = wb.host.generation();
    match &ui(wb).relay.phase {
        Phase::Listening { generation: g, .. } | Phase::Asked { generation: g, .. } if *g == generation => return true,
        _ => {}
    }
    // an earlier link's relay is gone with it
    relay_off(wb, false);
    if !ensure_ep(wb) {
        return false;
    }
    let Some(c) = wb.host.conn().cloned() else { return false };
    // `None`: the server has no `vault-relay` (`hub::why_not` says so already)
    let Some(id) = c.vault_relay_listen(true) else { return false };
    let r = &mut st(wb).relay;
    r.phase = Phase::Asked { id, generation, conn: c };
    r.asked += 1;
    true
}

/// A chat session of connection `conn` is about to be asked for (`history::open_session`): in
/// a remote window whose relay does not listen yet, it waits for the relay's answer (true: the
/// caller asks for nothing now; [`settle`] asks again). Never waits twice.
pub fn relay_wait(wb: &mut Workbench, conn: &str, purpose: Purpose) -> bool {
    if purpose != Purpose::Chat || ui(wb).relay.settling || !crate::agent::hostfs::folder_is_remote(wb) || !super::hub::local_door_open(wb, conn) || relay_listening(wb) {
        return false;
    }
    if !ask_relay(wb) {
        return false;
    }
    let r = &mut st(wb).relay;
    if !r.waiting.iter().any(|(c, _)| c == conn) {
        r.waiting.push((conn.to_string(), purpose));
    }
    true
}

/// The sessions that waited for the relay are asked for now (with an address when it listens,
/// without one otherwise).
fn settle(wb: &mut Workbench) {
    let waiting = std::mem::take(&mut st(wb).relay.waiting);
    if waiting.is_empty() {
        return;
    }
    st(wb).relay.settling = true;
    for (conn, purpose) in waiting {
        crate::agent::guard::open_waited(wb, &conn, purpose);
    }
    st(wb).relay.settling = false;
    // none of them took an address: nothing holds the relay open
    relay_idle(wb);
}

/// A control answer of the window's link: the relay's, when `id` is the `listen(true)` awaited
/// (true: taken here). Listening: the streams are taken from now on, by a thread of the relay.
pub fn relay_reply(wb: &mut Workbench, id: u64, m: &Msg) -> bool {
    let mut asked = matches!(&ui(wb).relay.phase, Phase::Asked { id: a, generation, .. } if *a == id && *generation == wb.host.generation());
    // a scripted test of a debug build: the relay is turned off just before its answer arrives
    // As when Vault was turned off while `listen(true)` was in flight
    if asked && late_listen_for_tests(wb) {
        relay_off(wb, true);
        asked = false;
    }
    if !asked {
        // a late answer nobody waits for: a relay that listens anyway is told to stop
        let Some(i) = ui(wb).relay.orphans.iter().position(|(a, _)| *a == id) else { return false };
        let (_, conn) = st(wb).relay.orphans.remove(i);
        if let Some(port) = VaultRelayState::of(m).and_then(|s| s.port) {
            let r = &mut st(wb).relay;
            r.late = (r.late.0 + u64::from(conn.vault_relay_listen(false).is_some()), Some(port));
        }
        return true;
    }
    let state = VaultRelayState::of(m);
    st(wb).relay.phase = Phase::Off;
    match (state, state.and_then(|s| s.port), wb.host.conn().cloned(), ui(wb).ep.as_ref().map(Endpoint::streams)) {
        (Some(s), Some(port), Some(conn), Some(streams)) => {
            st(wb).relay.seen = Some(s);
            let r = &mut st(wb).relay;
            r.next_door += 1;
            let door = r.next_door;
            // the link's reader thread only queues: the waker has nothing to do (the pump
            // thread blocks in the receiver), so it cannot panic or block
            let rx = conn.vault_relay_accept(std::sync::Arc::new(|| {}));
            let host = format!("127.0.0.1:{port}");
            let spawned = std::thread::Builder::new().name("vault-relay-pump".into()).spawn(move || {
                // ends when the acceptor goes (`vault_relay_refuse`, a new acceptor, the link)
                while let Ok(stream) = rx.recv() {
                    streams.serve_stream(Box::new(Relayed(stream)), host.clone(), door);
                }
            });
            match spawned {
                Ok(_) => {
                    st(wb).relay.phase = Phase::Listening { door, port, generation: wb.host.generation(), conn };
                    if let Some(r) = wb.agent.remote.as_ref() {
                        r.set_relay_port(Some(port));
                    }
                }
                Err(e) => {
                    log::warn!("vault endpoint: no thread for the remote relay: {}", e.kind());
                    conn.vault_relay_refuse();
                    let _ = conn.vault_relay_listen(false);
                }
            }
        }
        _ => {
            // an error, an older server, no port: no address in this window for now (the
            // message's code only: the server's text is not shown)
            let why = match m {
                Msg::Error(e) => e.code.to_string(),
                other => other.name().to_string(),
            };
            log::warn!("vault endpoint: the remote relay does not listen ({why})");
        }
    }
    settle(wb);
    true
}

/// No chat of the window holds an address of the relay and none waits: it stops listening.
fn relay_idle(wb: &mut Workbench) {
    let r = &ui(wb).relay;
    if !matches!(r.phase, Phase::Listening { .. }) || !r.waiting.is_empty() || r.settling {
        return;
    }
    if ui(wb).slots.values().any(|s| s.door != Door::Local) {
        return;
    }
    relay_off(wb, true);
}

/// The relay stops: its acceptor goes (the pump ends), the tokens bound to it are revoked (their
/// waiting requests end), the remote spawns lose its port. `tell`: `listen(false)` to the server
/// (not when its link is gone).
fn relay_off(wb: &mut Workbench, tell: bool) {
    let phase = std::mem::take(&mut st(wb).relay.phase);
    if let (Phase::Asked { id, conn, .. }, true) = (&phase, tell) {
        st(wb).relay.orphans.push((*id, conn.clone()));
    }
    if let Phase::Listening { door, conn, .. } = phase {
        conn.vault_relay_refuse();
        if tell {
            let _ = conn.vault_relay_listen(false);
        }
        let s = st(wb);
        let gone: Vec<u64> = s.slots.iter().filter(|(_, x)| x.door == Door::Relay(door)).map(|(k, _)| *k).collect();
        for k in gone {
            s.slots.remove(&k);
            if let Some(ep) = s.ep.as_ref() {
                ep.remove_chat(Slot(k));
            }
        }
    }
    if let Some(r) = wb.agent.remote.as_ref() {
        r.set_relay_port(None);
    }
}

/// The window's link dropped (`ConnEvent::Disconnected`): the relay is gone with it, every
/// token of the window's remote host is revoked and their running requests end; sessions that
/// waited for it are asked for (without an address).
pub fn relay_dropped(wb: &mut Workbench) {
    relay_off(wb, false);
    // the late answers of that link never come
    st(wb).relay.orphans.clear();
    // the tokens of any earlier relay of this window too (none is served any more)
    remove_slots(wb, |s| s.door != Door::Local);
    settle(wb);
}

/// Drain the listener (never blocks). True when anything arrived.
pub fn on_wake(wb: &mut Workbench) -> bool {
    let mut touched: BTreeSet<String> = BTreeSet::new();
    let mut any = false;
    while let Some(msg) = ui(wb).rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
        any = true;
        match msg {
            Incoming::Request(r) => {
                if let Some(c) = request(wb, *r) {
                    touched.insert(c);
                }
            }
            // a scripted test of a debug build may hold the client's going away back, as if it had
            // not reached this thread yet, to test the check at the click
            Incoming::Gone { .. } if gone_held_for_tests(wb) => {}
            Incoming::Gone { id } => {
                let k = ui(wb).calls.iter().find(|(_, l)| l.id == id).map(|(k, _)| k.clone());
                if let Some((conn, req)) = k {
                    st(wb).calls.remove(&(conn.clone(), req));
                    crate::agent::with_rt(wb, &conn, |rt, _| rt.cancel_local(McpReqId(req)));
                    touched.insert(conn);
                }
            }
        }
    }
    // the runtime's events of these calls now, in this wake (nothing else would wake for them)
    for conn in touched {
        crate::agent::flush_events(wb, &conn);
    }
    any
}

/// Test only: `FERRUM_TEST_VAULT_HOLD_GONE=1` in a debug build's scripted
/// run drops `Incoming::Gone`, so the check at the click (`client_waits`) is what stands. Read
/// once; compiled in debug builds only.
#[cfg(debug_assertions)]
fn gone_held_for_tests(wb: &Workbench) -> bool {
    static HOLD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wb.commands.test_mode && *HOLD.get_or_init(|| std::env::var_os("FERRUM_TEST_VAULT_HOLD_GONE").is_some_and(|v| v == "1"))
}

#[cfg(not(debug_assertions))]
fn gone_held_for_tests(_wb: &Workbench) -> bool {
    false
}

/// Test only: `FERRUM_TEST_VAULT_LATE_LISTEN=1` in a debug build's scripted
/// run turns the relay off right before its `listen(true)` answer is taken, so that answer is a
/// late one. Read once; compiled in debug builds only.
#[cfg(debug_assertions)]
fn late_listen_for_tests(wb: &Workbench) -> bool {
    static LATE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    wb.commands.test_mode && *LATE.get_or_init(|| std::env::var_os("FERRUM_TEST_VAULT_LATE_LISTEN").is_some_and(|v| v == "1"))
}

#[cfg(not(debug_assertions))]
fn late_listen_for_tests(_wb: &Workbench) -> bool {
    false
}

/// One request: its chat from the slot, the hub's call from the translator, the runtime's
/// checks and id. Returns the connection when the runtime took it.
fn request(wb: &mut Workbench, r: Request) -> Option<String> {
    st(wb).requests += 1;
    let id = r.id;
    // a token is served on its own door only (the listener's rule, checked again here)
    if ui(wb).slots.get(&r.slot.0).is_some_and(|s| s.door != r.door) {
        return answer_now(wb, id, ferrum_vault::endpoint::listener::not_found());
    }
    let bound = match ui(wb).slots.get(&r.slot.0) {
        // a connection's own address (Codex): the chat whose turn runs, from the runtime
        Some(s) if s.shared => {
            let conn = s.conn.clone();
            match running_chat(wb, &conn) {
                Ok(session) => Some((conn, session)),
                Err(refusal) => return answer_now(wb, id, refusal),
            }
        }
        Some(s) => s.session.clone().map(|x| (s.conn.clone(), x)),
        None => None,
    };
    let Some((conn, session)) = bound else {
        return answer_now(wb, id, refused(403, "denied", NOT_STARTED));
    };
    let head_only = r.method == Method::Head;
    // the listener's mark: a key in a credential-named header of a proposal
    // request gives the user's key notice, with the agent's answer unchanged
    let call = translate::to_call_flagged(r.method, r.name.as_deref(), r.rest.as_deref(), r.raw_query.as_deref(), &r.headers, r.body, r.key_in_header);
    let s = st(wb);
    s.next_rpc += 1;
    let rpc = s.next_rpc;
    match crate::agent::with_rt(wb, &conn, |rt, _| rt.local_call(&session, RESERVED_SERVER, rpc)) {
        None => answer_now(wb, id, refused(403, "denied", NOT_RUNNING)),
        Some(Err(why)) => answer_now(wb, id, runtime_refusal(why)),
        Some(Ok(req)) => {
            st(wb).calls.insert((conn.clone(), req.0), Local { id, session, head_only, call: Some(call) });
            Some(conn)
        }
    }
}

/// The local calls of chat `<conn>/<session>` (never another chat's of the same connection). Pure.
fn calls_of(calls: &BTreeMap<(String, u64), Local>, conn: &str, session: &str) -> Vec<(String, u64)> {
    calls.iter().filter(|((c, _), l)| c == conn && l.session == session).map(|(k, _)| k.clone()).collect()
}

/// The one chat of connection `conn` whose prompt turn runs now (a request on the connection's
/// own address belongs to it): from the runtime's sessions and turns, never from the request.
/// Inline sessions are not chats (their policy refuses every command).
fn running_chat(wb: &Workbench, conn: &str) -> Result<String, Response> {
    let Some(rt) = wb.agent.rt(conn) else { return Err(refused(403, "denied", NOT_RUNNING)) };
    let sessions = rt.sessions().map(|s| (s.id.clone(), s.purpose, s.current_turn.and_then(|t| rt.turn(t)).is_some_and(ferrum_agent::runtime::TurnInfo::is_running)));
    one_running(running_chats(sessions)).map_err(|why| refused(403, "denied", why))
}

/// The sessions of `(id, purpose, a turn runs)` that are chats with a running turn: an inline
/// session never counts. Pure.
fn running_chats(sessions: impl Iterator<Item = (String, Option<Purpose>, bool)>) -> Vec<String> {
    sessions.filter(|(_, p, running)| *p == Some(Purpose::Chat) && *running).map(|(id, _, _)| id).collect()
}

/// The one running chat of `running`, or the refusal: none, or two and more (Ferrum cannot tell
/// which one sent the request). Pure.
fn one_running(mut running: Vec<String>) -> Result<String, &'static str> {
    match running.len() {
        1 => Ok(running.remove(0)),
        0 => Err(NO_TURN),
        _ => Err(TWO_CHATS),
    }
}

fn answer_now(wb: &mut Workbench, id: u64, r: Response) -> Option<String> {
    let s = st(wb);
    s.refused += 1;
    if let Some(ep) = s.ep.as_ref() {
        ep.answer(id, r);
    }
    None
}

/// The hub's call of local call `req` of `conn` (taken once), or the translator's refusal. None:
/// no such local call (it ended).
pub fn take_call(wb: &mut Workbench, conn: &str, req: McpReqId) -> Option<Result<ToolCall, Response>> {
    st(wb).calls.get_mut(&(conn.to_string(), req.0))?.call.take()
}

/// Local call `req` of `conn` is answered with the tool's JSON-RPC `message` (from
/// `hub::answer`, the one place): its client gets `translate::of_rpc` of it. False: not a local
/// call of this window (or answered already).
pub fn answer_local(wb: &mut Workbench, conn: &str, req: McpReqId, message: &Value) -> bool {
    let s = st(wb);
    let Some(l) = s.calls.remove(&(conn.to_string(), req.0)) else { return false };
    s.answered += 1;
    if let Some(ep) = s.ep.as_ref() {
        ep.answer(l.id, translate::of_rpc(message, l.head_only));
    }
    true
}

/// Local call `req` of `conn` is answered with a response made before the hub (the
/// translator's refusal).
pub fn answer_raw(wb: &mut Workbench, conn: &str, req: McpReqId, r: Response) {
    let s = st(wb);
    if let Some(l) = s.calls.remove(&(conn.to_string(), req.0)) {
        s.answered += 1;
        if let Some(ep) = s.ep.as_ref() {
            ep.answer(l.id, r);
        }
    }
}

/// The runtime ended local call `req` of `conn` without the app's answer (the turn ended, Stop,
/// the agent gone): its client is told it was cancelled.
pub fn cancelled(wb: &mut Workbench, conn: &str, req: McpReqId) {
    answer_raw(wb, conn, req, refused(499, "cancelled", CANCELLED));
}

/// Local call `req` of `conn` waits on a card (`vault::hub::park` / the turn's limit card): its
/// HTTP request is held open with nothing written, out of the listener's count of 8, and its
/// client's going away is reported (`Incoming::Gone`, then `rt.cancel_local`).
pub fn hold(wb: &mut Workbench, conn: &str, req: McpReqId) {
    let s = st(wb);
    let Some(l) = s.calls.get(&(conn.to_string(), req.0)) else { return };
    if let Some(ep) = s.ep.as_ref() {
        ep.hold(l.id);
    }
    s.held += 1;
}

/// The client of local call `req` of `conn` still waits for its answer (checked at an Allow: its
/// going away may be on its way to this thread). False when it is not a local call of this
/// window any more, or the listener no longer waits for it.
pub fn client_waits(wb: &Workbench, conn: &str, req: McpReqId) -> bool {
    let e = ui(wb);
    let Some(l) = e.calls.get(&(conn.to_string(), req.0)) else { return false };
    e.ep.as_ref().is_some_and(|ep| ep.waiting(l.id))
}

/// Runtime call `req` of `conn` is a local call of this window.
pub fn is_local(wb: &Workbench, conn: &str, req: McpReqId) -> bool {
    ui(wb).calls.contains_key(&(conn.to_string(), req.0))
}

/// The code of a refusal made here or by the translator (`ferrum_error.code`).
pub fn code_of(r: &Response) -> String {
    serde_json::from_slice::<Value>(&r.body).ok().and_then(|v| v["ferrum_error"]["code"].as_str().map(str::to_string)).unwrap_or_else(|| "refused".to_string())
}

/// The listener's counts the Vault view shows:
/// callers whose user could not be told, where they are refused (Linux), and requests with an
/// unknown address. Where an unknown caller is served the count is in the dump only
pub fn view_lines(wb: &Workbench) -> Vec<String> {
    let Some(ep) = ui(wb).ep.as_ref() else { return Vec::new() };
    let n = ep.stats();
    let mut out = count_lines(n.peer_unknown, n.bad_tokens, UNKNOWN_CALLER_REFUSED);
    // the remote host's relay: what its server refused there (its last answer's counts)
    if let Some(r) = ui(wb).relay.seen {
        out.extend(relay_lines(r.other, r.unknown, r.busy));
    }
    out
}

/// The relay server's counts as lines (none for a zero). Pure.
pub fn relay_lines(other: u64, unknown: u64, busy: u64) -> Vec<String> {
    let mut out = Vec::new();
    if other > 0 {
        out.push(format!("Another user of the remote host called the address; refused ({other})."));
    }
    if unknown > 0 {
        out.push(format!("Ferrum's server could not tell who called the address on the remote host; requests were refused ({unknown})."));
    }
    if busy > 0 {
        out.push(format!("Ferrum's server on the remote host was answering 8 requests already; later ones were refused ({busy})."));
    }
    out
}

/// [`view_lines`] from the two counts (none for a zero); `unknown_refused`: the listener refuses
/// a caller whose user it cannot tell (else those callers were served and are not shown). Pure.
pub fn count_lines(peer_unknown: u64, bad_tokens: u64, unknown_refused: bool) -> Vec<String> {
    let mut out = Vec::new();
    if unknown_refused && peer_unknown > 0 {
        out.push(format!("Ferrum could not tell who called the local address; requests were refused ({peer_unknown})."));
    }
    if bad_tokens > 0 {
        out.push(format!("{bad_tokens} requests with an unknown address."));
    }
    out
}

/// `/vault/endpoint`: on or off and counts; never a token, a port or a request's text.
pub fn dump(wb: &Workbench) -> Value {
    let e = ui(wb);
    let stats = e.ep.as_ref().map(Endpoint::stats).unwrap_or_default();
    json!({
        "listening": e.ep.is_some(),
        "chats": e.slots.len(),
        // connections whose one process holds the address (Codex)
        "connections": e.slots.values().filter(|s| s.shared).count(),
        "bound": e.slots.values().filter(|s| s.session.is_some()).count(),
        // the chats each connection has had since its process started (counts only)
        "connChats": e.conn_chats.iter().map(|(c, x)| (c.clone(), json!(x.len()))).collect::<serde_json::Map<String, Value>>(),
        "calls": e.calls.len(),
        "starts": e.starts,
        "requests": e.requests,
        "answered": e.answered,
        "refused": e.refused,
        "held": e.held,
        "heldNow": stats.held,
        "watchReads": stats.watch_reads,
        // the listener's calls of the waker that returned (one per request or end it hands on)
        "wakerCalls": stats.waker_calls,
        "acceptReturns": stats.accept_returns,
        "relayed": stats.relayed,
        "relayedBusy": stats.relayed_busy,
        "relay": {
            "listening": matches!(e.relay.phase, Phase::Listening { .. }),
            "asking": matches!(e.relay.phase, Phase::Asked { .. }),
            "asked": e.relay.asked,
            "waiting": e.relay.waiting.len(),
            "lateStops": e.relay.late.0,
            "latePort": e.relay.late.1,
        },
        "peerUnknown": stats.peer_unknown,
        "peerOther": stats.peer_other,
        "badTokens": stats.bad_tokens,
        "served": stats.served,
        "endedUnanswered": stats.ended_unanswered,
        "open": stats.connections_open,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(v: &[(u64, &str, u64, Option<&str>)]) -> BTreeMap<u64, SlotOf> {
        v.iter().map(|(k, c, x, s)| (*k, SlotOf { conn: c.to_string(), door: Door::Local, shared: false, extras: *x, session: s.map(str::to_string) })).collect()
    }

    /// A slot is bound by the extras id the runtime's event names, never by order:
    /// with two requests outstanding, the later one's event binds the later slot.
    #[test]
    fn a_slot_is_bound_by_its_extras_id_not_by_order() {
        let mut s = slots(&[(1, "claude-code", 10, None), (2, "claude-code", 11, None)]);
        assert!(bind_slot(&mut s, "claude-code", 11, "sess-b").is_empty());
        assert_eq!(s[&2].session.as_deref(), Some("sess-b"));
        assert_eq!(s[&1].session, None, "the earlier request's slot is untouched");
        // another connection's extras of the same id bind nothing here
        assert!(bind_slot(&mut s, "codex", 10, "x").is_empty());
        assert_eq!(s[&1].session, None);
    }

    /// A slot is bound to the session its request opened, and a chat that gets a
    /// new token loses the old one.
    #[test]
    fn a_new_token_of_the_same_chat_replaces_the_old() {
        let mut s = slots(&[(1, "claude-code", 10, Some("sess-a")), (2, "claude-code", 11, None)]);
        assert_eq!(bind_slot(&mut s, "claude-code", 11, "sess-a"), vec![1]);
        assert_eq!(s.len(), 1);
        assert_eq!(s[&2].session.as_deref(), Some("sess-a"));
    }

    /// A request on a Codex connection's address belongs to its
    /// ONE running chat; with two running it is refused, never given to the first.
    #[test]
    fn a_connection_s_request_goes_to_its_one_running_chat() {
        assert_eq!(one_running(vec!["a".into()]), Ok("a".to_string()));
        assert_eq!(one_running(Vec::new()), Err(NO_TURN));
        assert_eq!(one_running(vec!["a".into(), "b".into()]), Err(TWO_CHATS));
        assert_eq!(one_running(vec!["a".into(), "b".into(), "c".into()]), Err(TWO_CHATS));
        assert_eq!(TWO_CHATS, "two chats of this agent are running, so Ferrum cannot tell which one sent this request; nothing was sent");
    }

    /// An inline session with a running turn is never a chat; a chat whose turn
    /// ended is not running.
    #[test]
    fn only_chats_with_a_running_turn_count() {
        let s = |id: &str, p: Option<Purpose>, r: bool| (id.to_string(), p, r);
        let got = running_chats(vec![s("inl", Some(Purpose::InlineEdit), true), s("a", Some(Purpose::Chat), true), s("b", Some(Purpose::Chat), false), s("x", None, true)].into_iter());
        assert_eq!(got, vec!["a".to_string()]);
        assert_eq!(one_running(got), Ok("a".to_string()), "the inline edit beside the chat changes nothing");
    }

    /// One chat's end takes its own waiting requests, never another chat's of
    /// the same connection.
    #[test]
    fn a_chat_s_end_takes_only_its_own_requests() {
        let l = |id: u64, session: &str| Local { id, session: session.to_string(), head_only: false, call: None };
        let mut calls = BTreeMap::new();
        calls.insert(("codex".to_string(), 1), l(10, "a"));
        calls.insert(("codex".to_string(), 2), l(11, "b"));
        calls.insert(("claude-code".to_string(), 3), l(12, "a"));
        assert_eq!(calls_of(&calls, "codex", "a"), vec![("codex".to_string(), 1)]);
        assert_eq!(calls_of(&calls, "codex", "b"), vec![("codex".to_string(), 2)]);
    }

    /// A connection's own address is never bound to a chat, never replaced by
    /// a chat's new token, and never removed with a failed session request.
    #[test]
    fn a_shared_slot_is_never_bound_to_a_chat() {
        let mut s = slots(&[(2, "codex", 11, None)]);
        s.insert(1, SlotOf { conn: "codex".into(), door: Door::Local, shared: true, extras: 0, session: None });
        assert!(bind_slot(&mut s, "codex", 11, "sess-a").is_empty());
        assert_eq!(s[&1].session, None, "the shared slot is untouched");
        assert!(bind_slot(&mut s, "codex", 0, "sess-b").is_empty());
        assert_eq!(s[&1].session, None, "not by its extras id 0 either");
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn names_follow_the_grammar_and_never_a_key() {
        assert!(name_ok("staging-api") && name_ok("a") && name_ok("x9"));
        for bad in ["", "Stage", "9a", "a_b", "a b", &"a".repeat(33), "sk-live-0123456789abcdefABCDEF0123"] {
            assert!(!name_ok(bad), "{bad}");
        }
        // Names the grammar accepts that have a key's shape (the `looks_like_key`
        // clause, not the grammar, refuses these)
        for keyish in ["sk-proj-abc", "a1b2c3d4e5f6a7b8c9d0e1f2a3"] {
            assert!(ferrum_vault::model::looks_like_key(keyish), "{keyish}: the fixture is key-shaped");
            assert!(!name_ok(keyish), "{keyish}");
        }
    }

    /// Review minor: the view's count lines, from the listener's counts only.
    #[test]
    fn the_listener_counts_become_two_plain_lines() {
        // (`count_lines` takes whether an unknown caller is refused here; these
        // four lines are the refusing platform's, Linux, as before)
        assert!(count_lines(0, 0, true).is_empty());
        assert_eq!(count_lines(3, 0, true), vec!["Ferrum could not tell who called the local address; requests were refused (3).".to_string()]);
        assert_eq!(count_lines(0, 2, true), vec!["2 requests with an unknown address.".to_string()]);
        assert_eq!(count_lines(1, 1, true).len(), 2);
    }

    /// Outside Linux a caller whose user is unknown is SERVED, so it is neither
    /// counted nor shown as refused (the count stays in the dump only).
    #[test]
    fn an_unknown_caller_is_shown_as_refused_only_where_it_is_refused() {
        assert!(count_lines(3, 0, false).is_empty(), "served, not refused");
        assert_eq!(count_lines(3, 2, false), vec!["2 requests with an unknown address.".to_string()]);
        assert_eq!(count_lines(3, 0, true), vec!["Ferrum could not tell who called the local address; requests were refused (3).".to_string()]);
        assert_eq!(UNKNOWN_CALLER_REFUSED, cfg!(target_os = "linux"), "the listener refuses an unknown caller on Linux only");
    }

    /// What the remote host's server refused (its last answer's counts)
    /// as plain lines, none for a zero.
    #[test]
    fn the_relay_server_s_counts_become_plain_lines() {
        assert!(relay_lines(0, 0, 0).is_empty());
        assert_eq!(relay_lines(2, 0, 0), vec!["Another user of the remote host called the address; refused (2).".to_string()]);
        assert_eq!(relay_lines(0, 1, 0), vec!["Ferrum's server could not tell who called the address on the remote host; requests were refused (1).".to_string()]);
        assert_eq!(relay_lines(1, 1, 3).len(), 3);
    }

    #[test]
    fn the_runtimes_refusals_have_fixed_answers() {
        assert_eq!(code_of(&runtime_refusal("no prompt turn is running")), "denied");
        assert_eq!(runtime_refusal("no prompt turn is running").status, 403);
        assert_eq!(runtime_refusal("too many tool calls of this chat are waiting").status, 429);
        assert_eq!(runtime_refusal("anything else").status, 403);
        let body = String::from_utf8(runtime_refusal("no prompt turn is running").body).unwrap();
        assert!(body.contains(NO_TURN), "{body}");
    }
}
