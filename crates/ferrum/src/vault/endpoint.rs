//! The local endpoint in the app: a chat's agent reaches
//! a stored key through `$FERRUM_VAULT_URL/<name>/<path>`, and never holds the key.
//!
//! * **Who gets the address.** [`extras_for`] is asked right before the app asks the runtime for
//!   a chat session of a connection; it answers only when the local door is open for that
//!   connection (`hub::local_refusal`: Claude Code through Ferrum's bridge in a local window,
//!   with the hub's window conditions of `Door::Local`, never the hub's attachment). Then the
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

use crate::workbench::Workbench;
use ferrum_agent::bridge::claude::hub::RESERVED_SERVER;
use ferrum_agent::runtime::{McpReqId, SessionExtras};
use ferrum_vault::endpoint::http::{Method, Response};
use ferrum_vault::endpoint::listener::{Endpoint, Incoming, Request, Slot, UNKNOWN_CALLER_REFUSED};
use ferrum_vault::endpoint::translate;
use ferrum_vault::hub::ToolCall;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Receiver;

/// The one variable a chat's agent gets.
pub const VARIABLE: &str = "FERRUM_VAULT_URL";
pub const NOTE_SLICE_1: &str = ferrum_agent::runtime::VAULT_NOTE_SLICE_1;
/// First in the note of a chat that also has the hub's tools.
pub const NOTE_PREFER_TOOLS: &str = ferrum_agent::runtime::VAULT_NOTE_PREFER_TOOLS;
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

/// A chat's slot: its connection, the extras id of the request it was made for, and the session
/// that request opened (None until the runtime's event names it).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SlotOf {
    conn: String,
    extras: u64,
    session: Option<String>,
}

/// A request handed to the runtime as a local call: its listener id, whether a GET's headers
/// alone go back (`HEAD`), and the hub's call (taken by `hub::on_mcp_request`), or the
/// translator's refusal.
struct Local {
    id: u64,
    head_only: bool,
    call: Option<Result<ToolCall, Response>>,
}

/// The section's endpoint state.
#[derive(Default)]
pub struct EndpointUi {
    ep: Option<Endpoint>,
    rx: Option<Receiver<Incoming>>,
    slots: BTreeMap<u64, SlotOf>,
    /// Local calls in the runtime, by (connection, the runtime's request id).
    calls: BTreeMap<(String, u64), Local>,
    next_slot: u64,
    next_extras: u64,
    /// The JSON-RPC id of each local call: this counter, never a value of the request.
    next_rpc: u64,
    /// Listeners started, requests read, answered here, refused before the runtime, in all.
    starts: u64,
    requests: u64,
    answered: u64,
    refused: u64,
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
    if ui(wb).ep.is_none() {
        let waker = wb.waker.clone();
        match Endpoint::start(waker) {
            Ok((ep, rx)) => {
                let s = st(wb);
                s.ep = Some(ep);
                s.rx = Some(rx);
                s.starts += 1;
            }
            Err(e) => {
                log::warn!("vault endpoint: the local address could not be opened: {}", e.kind());
                return None;
            }
        }
    }
    let note = note_for(wb, conn);
    let s = st(wb);
    s.next_slot += 1;
    s.next_extras += 1;
    let (slot, extras) = (s.next_slot, s.next_extras);
    let url = {
        let ep = s.ep.as_ref()?;
        let token = match ep.add_chat(Slot(slot)) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("vault endpoint: no token for a chat: {}", e.kind());
                return None;
            }
        };
        // the token's one use: the variable's value (it is wiped when dropped here)
        ep.url(&token)
    };
    s.slots.insert(slot, SlotOf { conn: conn.to_string(), extras, session: None });
    Some(SessionExtras { id: extras, env: vec![(VARIABLE.to_string(), url)], note: Some(note) })
}

/// The note of connection `conn`'s next chat: the prefer-tools sentence first when the hub's
/// snapshot of an open vault whose files are its sealed copy.
fn note_for(wb: &Workbench, conn: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if super::hub::hub_attached(wb, conn) {
        parts.push(NOTE_PREFER_TOOLS.to_string());
    }
    parts.push(NOTE_SLICE_1.to_string());
    if let Some(line) = names_line(wb, super::hub::folder_of(wb, conn).as_deref()) {
        parts.push(line);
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
    let Some(slot) = slots.iter().find(|(_, s)| s.conn == conn && s.extras == extras).map(|(k, _)| *k) else { return Vec::new() };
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
    remove_slots(wb, |s| s.conn == conn && s.extras == extras && s.session.is_none());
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
}

/// Chat `<conn>/<session>` ended in Ferrum (it left the Chat tab, or was deleted): its token
/// stops working at once (its waiting requests get the unknown-token `404`).
pub fn chat_ended(wb: &mut Workbench, conn: &str, session: &str) {
    remove_slots(wb, |s| s.conn == conn && s.session.as_deref() == Some(session));
}

/// Connection `conn` ended: every token of it goes, and its local calls with it.
pub fn conn_ended(wb: &mut Workbench, conn: &str) {
    remove_slots(wb, |s| s.conn == conn);
    let s = st(wb);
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
}

/// Vault turned off: every slot goes and the listener stops, on a thread of its own (the stop
/// wakes and joins the accept thread). The runtime's local calls still pending end there.
pub fn stop(wb: &mut Workbench) {
    let calls: Vec<(String, u64)> = ui(wb).calls.keys().cloned().collect();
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

/// One request: its chat from the slot, the hub's call from the translator, the runtime's
/// checks and id. Returns the connection when the runtime took it.
fn request(wb: &mut Workbench, r: Request) -> Option<String> {
    st(wb).requests += 1;
    let id = r.id;
    let bound = ui(wb).slots.get(&r.slot.0).and_then(|s| Some((s.conn.clone(), s.session.clone()?)));
    let Some((conn, session)) = bound else {
        return answer_now(wb, id, refused(403, "denied", NOT_STARTED));
    };
    let head_only = r.method == Method::Head;
    let call = translate::to_call(r.method, r.name.as_deref(), r.rest.as_deref(), r.raw_query.as_deref(), &r.headers, r.body);
    let s = st(wb);
    s.next_rpc += 1;
    let rpc = s.next_rpc;
    match crate::agent::with_rt(wb, &conn, |rt, _| rt.local_call(&session, RESERVED_SERVER, rpc)) {
        None => answer_now(wb, id, refused(403, "denied", NOT_RUNNING)),
        Some(Err(why)) => answer_now(wb, id, runtime_refusal(why)),
        Some(Ok(req)) => {
            st(wb).calls.insert((conn.clone(), req.0), Local { id, head_only, call: Some(call) });
            Some(conn)
        }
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
    count_lines(n.peer_unknown, n.bad_tokens, UNKNOWN_CALLER_REFUSED)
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
        "bound": e.slots.values().filter(|s| s.session.is_some()).count(),
        "calls": e.calls.len(),
        "starts": e.starts,
        "requests": e.requests,
        "answered": e.answered,
        "refused": e.refused,
        "acceptReturns": stats.accept_returns,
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
        v.iter().map(|(k, c, x, s)| (*k, SlotOf { conn: c.to_string(), extras: *x, session: s.map(str::to_string) })).collect()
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

    #[test]
    fn names_follow_the_grammar_and_never_a_key() {
        assert!(name_ok("stage-azure") && name_ok("a") && name_ok("x9"));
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
