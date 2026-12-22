//! Vault terminals: a terminal whose programs reach a stored key at a local address and never
//! hold the key ("New Terminal with Vault").
//!
//! * **The address.** [`grant`] is asked by the terminal panel right before it starts the shell of
//!   such a terminal, and only for that one: it gives the shell's variables, `FERRUM_VAULT_URL`
//!   (`http://127.0.0.1:<port>/k/<token>`) and, for each key the user named one for ("Use in Dev
//!   Server..."), that key's address and a fake key ([`FAKE_KEY`]). No other terminal, task, chat
//!   or agent gets any of it. The token is in the variables only: nothing here keeps, logs or
//!   dumps it.
//! * **The listener** is the terminals' own (`Endpoint::start_for_terminals`), apart from the
//!   agents': it starts with the first Vault terminal and stops with the last. After the token
//!   it asks whether the caller is a program of that terminal, from the shell given in
//!   [`started`].
//! * **A remote window** (WSL, SSH, a container): the shell runs on the host, and so does the
//!   port. [`grant`] gives the token and the names, the host's Ferrum server opens a port for
//!   this one terminal, puts the address in the shell's environment, and lets in only programs
//!   of that shell, enforced on every host. What they send comes over the window's link, for
//!   this terminal only, to a thread of the terminal (`vault-terminal-pump`, blocked in its
//!   receiver) and into the same listener, at a door of its own. The key is added here: it is in
//!   nothing that goes to the host. A server without `vault-terminals` gets no such terminal.
//! * **Lifetime.** The tab holds a [`Lease`]; when it is dropped (the tab closed, the shell
//!   ended, the app quits) the token dies. [`check`] looks at that, and at the window: another
//!   folder, trust removed, Vault off, a collaboration session, the connection to the host gone
//!   or another one: every token dies, and none comes back. It runs on every wake while a Vault terminal is open, and before every
//!   request.
//! * **A request** ([`on_wake`]) is judged by the vault service as a `HubWindow::Terminal`: by the
//!   terminals' own switch, reads only, never with a card. A locked vault answers `423`, and the
//!   user is offered Unlock once until it was open again; nothing here ever opens the vault.
//! * **A stored key in a request** ends the address of that terminal for good ([`key_sent`]):
//!   the answer to such a request says that a text is a stored key, and a program that got more
//!   than one could guess.

use super::actions::{Reviewed, send_reviewed};
use super::{fail, st, ui};
use crate::modal::Modal;
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_platform::peer_process;
use ferrum_vault::endpoint::http::Method;
use ferrum_remote::{RemoteTermVault, VaultTermCloser};
use ferrum_vault::endpoint::listener::{CALLER_CHECK, CallerCheck, Door, Endpoint, Incoming, Request, Slot, not_found};
use ferrum_vault::endpoint::translate;
use ferrum_vault::hub::{self as vhub, ToolCall};
use ferrum_vault::service::{ChatMode, Command, Failure, HubCall, HubReply, HubWindow, Outcome, Snapshot, VaultState};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::{Rc, Weak};
use std::sync::mpsc::Receiver;

pub const VARIABLE: &str = "FERRUM_VAULT_URL";
/// "New Terminal with Vault": registered while the Vault is on, so the menus and buttons that run it
/// are there only then.
pub const NEW_COMMAND: &str = "workbench.action.terminal.newWithVault";
/// The value of a key's fake-key variable: a program that insists on a key gets this, and Ferrum
/// drops it from the request.
pub const FAKE_KEY: &str = "not-a-real-key-ferrum-vault-adds-it";
/// Who the call log and the vault's records name.
const WHO: &str = "Vault terminal";
const LOCKED_TOAST: &str = "vault.terminal.locked";
const LOCKED_TEXT: &str = "A program in a Vault terminal asked for a key. The vault is locked.";
const KEY_SENT_TOAST: &str = "vault.terminal.key";
/// The program sent a key it should not have. It names no key: nor does the call log's line.
pub const KEY_SENT_TEXT: &str = "A program in a Vault terminal sent a stored key itself. Nothing was sent to the service, and the address of that terminal is off now. Remove the key from .env or the app's settings, then open a new Vault terminal.";
/// Said when a Vault terminal opens and no key may be used in it.
pub const NO_KEY_ALLOWED: &str = "No key is allowed in Vault terminals for this folder yet. In the Vault view, open the key's ... menu and choose Allow in Vault Terminals...";
/// Said wherever the variables change.
pub const OPEN_ONES_KEEP: &str = "Terminals already open keep their old variables.";

/// Held by the terminal tab for as long as its shell may use the address.
#[derive(Debug)]
pub struct Lease {
    pub slot: u64,
    live: Rc<Cell<bool>>,
}

impl Lease {
    /// Whether the address still works.
    pub fn live(&self) -> bool {
        self.live.get()
    }

    /// The shell ended: [`check`] takes the token away. True, for the caller to run it.
    pub fn end(&mut self) -> bool {
        self.live = Rc::new(Cell::new(false));
        true
    }
}

/// What a new Vault terminal starts with. No `Debug`: the variables hold the token.
pub struct Grant {
    pub env: Vec<(String, String)>,
    /// In a remote window: what the host's server makes the address of. `env` has none of it.
    pub remote: Option<RemoteTermVault>,
    pub lease: Lease,
}

/// One open Vault terminal.
struct Open {
    /// The folder's key when it was opened.
    folder: String,
    /// The window's root then: [`check`] compares it on every wake, without touching the disk.
    root: Option<crate::host::HostPath>,
    live: Weak<Cell<bool>>,
    /// The connection it was opened on (0: a local window); no later one brings it back.
    generation: u64,
    /// Tells a remote host's server that the address is over.
    closer: Option<VaultTermCloser>,
    /// Its token is gone already ([`key_sent`]); the listener stays until the terminal closes, so
    /// the last answer is written whole and the old address answers as an unknown one.
    over: bool,
}

#[derive(Default)]
pub struct TerminalsUi {
    ep: Option<Endpoint>,
    rx: Option<Receiver<Incoming>>,
    /// Which listener runs: a late answer goes to the one its request came from only.
    epoch: u64,
    slots: BTreeMap<u64, Open>,
    next_slot: u64,
    next_rpc: u64,
    /// The user was told that the vault is locked, and it was not open since.
    told_locked: bool,
    requests: u64,
    /// The service's calls of the terminals still to be answered ([`own_call`]).
    calls: BTreeSet<u64>,
    /// Something on the screen changed since the last wake.
    shows: bool,
    stoppers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for TerminalsUi {
    fn drop(&mut self) {
        self.ep = None;
        for h in self.stoppers.drain(..) {
            let _ = h.join();
        }
    }
}

fn tui(wb: &mut Workbench) -> &mut TerminalsUi {
    &mut st(wb).terminals
}

/// The names in an inherited environment that hold a Vault address, or the fake key that goes
/// with one: `FERRUM_VAULT_URL` whatever it holds, and what a Vault terminal added.
pub fn inherited(vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>) -> Vec<std::ffi::OsString> {
    let vars: Vec<_> = vars.collect();
    let url = vars.iter().find(|(n, _)| n == VARIABLE).and_then(|(_, v)| v.to_str()).filter(|v| v.contains("/k/")).map(|v| format!("{v}/"));
    let ours = |v: &std::ffi::OsStr| v.to_str().is_some_and(|v| v == FAKE_KEY || url.as_ref().is_some_and(|u| v.starts_with(u.as_str())));
    vars.into_iter().filter(|(n, v)| n == VARIABLE || ours(v)).map(|(n, _)| n).collect()
}

// ------------------------------------------------------------------ who may have one

/// Why this window has no Vault terminals (None: it may).
pub fn why_not(wb: &Workbench) -> Option<&'static str> {
    if !wb.features.on(crate::features::Feature::Vault) {
        return Some("Vault is turned off.");
    }
    if super::unlock::guest(wb) {
        return Some("The vault belongs to the host of this collaboration session.");
    }
    if wb.collab.host.is_some() {
        return Some("Vault terminals are off while you share this window.");
    }
    if (crate::agent::hostfs::folder_is_remote(wb) || wb.host.is_remote())
        && let Some(why) = remote_why_not(wb)
    {
        return Some(why);
    }
    if wb.trust.scratch || wb.workspace.is_none() {
        return Some("Open a folder first: a Vault terminal uses the keys turned on for its folder.");
    }
    if !wb.is_trusted() {
        return Some("This folder is in Restricted Mode. Trust it to open a Vault terminal.");
    }
    None
}

/// Why this remote window's host gives none. There is no other way than the server's own check of
/// the callers: an older server gets no terminal with an address at all.
fn remote_why_not(wb: &Workbench) -> Option<&'static str> {
    match wb.host.conn().filter(|c| c.is_connected()) {
        None => Some("There is no connection to this window's host. Reconnect, then open a new Vault terminal."),
        Some(c) if !c.server_has(ferrum_remote::version::CAP_VAULT_TERMINALS) => Some(ferrum_remote::term::NO_VAULT_CAPABILITY),
        Some(_) => None,
    }
}

/// What is done about a caller from outside a terminal of this window: a remote host's server
/// refuses it, whatever this system can do.
fn callers(wb: &Workbench) -> CallerCheck {
    if wb.host.is_remote() { CallerCheck::Enforced } else { CALLER_CHECK }
}

/// Why no new one can be opened now.
fn why_not_new(wb: &Workbench) -> Option<&'static str> {
    if crate::agent_mode::is_agent(wb) {
        return Some("Switch to the editor to open a terminal.");
    }
    why_not(wb)
}

/// The names of a folder's keys as the open vault holds them.
fn used<'a>(snap: &'a Snapshot, folder: &str, template: &str) -> Option<&'a ferrum_vault::seal::TerminalUse> {
    snap.terminals.get(folder)?.get(template)
}

/// Whether the terminals of this folder may use `template` (None: the vault is not open).
pub fn is_on(wb: &Workbench, template: &str) -> Option<bool> {
    let snap = ui(wb).snap.as_deref().filter(|s| matches!(s.vault, VaultState::Open))?;
    let folder = super::folder_key(wb)?;
    Some(used(snap, &folder, template).is_some_and(|u| u.on))
}

// ------------------------------------------------------------------ a terminal's life

/// A token and the variables of a terminal about to start. An error says why there is none.
pub fn grant(wb: &mut Workbench) -> Result<Grant, String> {
    if let Some(why) = why_not_new(wb) {
        return Err(why.into());
    }
    let folder = super::folder_key(wb).ok_or("Open a folder first.")?;
    let Some(snap) = ui(wb).snap.clone().filter(|s| matches!(s.vault, VaultState::Open)) else {
        return Err("The vault is locked. Unlock it, then open the terminal again.".into());
    };
    check(wb);
    if ui(wb).terminals.ep.is_none() {
        let (ep, rx) = Endpoint::start_for_terminals(wb.waker.clone()).map_err(|e| format!("The local address could not be opened: {}", e.kind()))?;
        let t = tui(wb);
        (t.ep, t.rx) = (Some(ep), Some(rx));
        t.epoch += 1;
    }
    let root = root_of(wb);
    let (remote, generation) = (wb.host.is_remote(), wb.host.generation());
    let t = tui(wb);
    t.next_slot += 1;
    let slot = t.next_slot;
    let ep = t.ep.as_ref().ok_or("The local address could not be opened.")?;
    let door = if remote { Door::Relay(slot) } else { Door::Local };
    let token = ep.add_chat_on(Slot(slot), door).map_err(|e| e.to_string())?;
    // the variables with an address: each with its path after the token
    let mut names = vec![(VARIABLE.to_string(), String::new())];
    let mut env = vec![];
    for (name, u) in snap.terminals.get(&folder).into_iter().flatten() {
        // names saved by another build, or edited since the rules changed, are checked again
        let ok = |n: &&String| name_problem(n).is_none();
        if let Some(a) = u.address.as_ref().filter(ok) {
            names.push((a.clone(), format!("/{name}")));
            if let Some(d) = u.dummy.as_ref().filter(ok) {
                env.push((d.clone(), FAKE_KEY.to_string()));
            }
        }
    }
    let remote = if remote {
        // (its own end, when no sender is left: the address over, the terminal or the link gone)
        let (tx, rx) = crossbeam_channel::unbounded::<ferrum_remote::TermStream>();
        let streams = ep.streams();
        let pump = std::thread::Builder::new().name("vault-terminal-pump".into()).spawn(move || {
            while let Ok((stream, port)) = rx.recv() {
                streams.serve_stream(Box::new(super::endpoint::Relayed(stream)), format!("127.0.0.1:{port}"), slot);
            }
        });
        if let Err(e) = pump {
            ep.remove_chat(Slot(slot));
            if t.slots.is_empty() {
                stop_listener(wb);
            }
            return Err(format!("The address could not be opened: {}", e.kind()));
        }
        Some(RemoteTermVault { token: ep.token_text(&token), names, streams: tx })
    } else {
        let url = ep.url(&token);
        env.extend(names.into_iter().map(|(n, path)| (n, format!("{url}{path}"))));
        None
    };
    let live = Rc::new(Cell::new(true));
    t.slots.insert(slot, Open { folder, root, live: Rc::downgrade(&live), generation, closer: None, over: false });
    Ok(Grant { env, remote, lease: Lease { slot, live } })
}

/// A Vault terminal just opened: says how to allow a key when this folder has none for it. A vault
/// that is not open says nothing: its switches are not known.
pub fn opened(wb: &mut Workbench) {
    let Some(folder) = super::folder_key(wb) else { return };
    let Some(snap) = ui(wb).snap.as_deref().filter(|s| matches!(s.vault, VaultState::Open)) else { return };
    // (a switch of a key that is gone, or that has environments now, lets nothing through)
    let usable = |name: &str| snap.connections.template(name).is_some_and(ferrum_vault::model::is_single);
    if !snap.terminals.get(&folder).into_iter().flatten().any(|(name, u)| u.on && usable(name)) {
        wb.notify(Level::Info, NO_KEY_ALLOWED);
    }
}

/// The terminal was asked for on the remote host; `closer` ends its address there.
pub fn started_remote(wb: &mut Workbench, lease: &Lease, closer: Option<VaultTermCloser>) {
    if let Some(o) = tui(wb).slots.get_mut(&lease.slot) {
        o.closer = closer;
    }
}

/// The terminal's shell runs as `pid` (just started: the pid is its own). Without it no program is
/// let in where the caller is checked.
pub fn started(wb: &mut Workbench, lease: &Lease, pid: u32) {
    if CALLER_CHECK == CallerCheck::Missing {
        return;
    }
    match (peer_process::identify(pid), ui(wb).terminals.ep.as_ref()) {
        (Some(shell), Some(ep)) => ep.set_shell(Slot(lease.slot), shell),
        _ => log::warn!("vault terminal: its shell could not be identified"),
    }
}

fn root_of(wb: &Workbench) -> Option<crate::host::HostPath> {
    wb.workspace.as_ref().map(|w| w.root.clone())
}

/// End what must end: the tokens of terminals that are gone, and every token when this window
/// may not have Vault terminals any more or shows another folder. Cheap when none is open.
pub fn check(wb: &mut Workbench) {
    if ui(wb).terminals.slots.is_empty() {
        return;
    }
    let why = why_not(wb);
    let (root, generation) = (root_of(wb), wb.host.generation());
    let t = tui(wb);
    let gone: Vec<u64> = t.slots.iter().filter(|(_, o)| o.live.strong_count() == 0).map(|(s, _)| *s).collect();
    let ended: Vec<u64> = t.slots.iter().filter(|(s, o)| !gone.contains(s) && (why.is_some() || root != o.root || generation != o.generation)).map(|(s, _)| *s).collect();
    let root_changed = t.slots.values().any(|o| root != o.root);
    let over: Vec<u64> = t.slots.iter().filter(|(_, o)| o.over).map(|(s, _)| *s).collect();
    for s in gone.iter().chain(&ended) {
        if over.contains(s) {
            tui(wb).slots.remove(s);
        } else {
            revoke(wb, *s);
        }
    }
    if ended.iter().any(|s| !over.contains(s)) {
        let why = why.unwrap_or(if root_changed { "The window shows another folder." } else { "The window has a new connection. Open a new Vault terminal." });
        wb.notify(Level::Info, &format!("The Vault address of your open terminals stopped working. {why}"));
    }
    if ui(wb).terminals.slots.is_empty() {
        stop_listener(wb);
    }
}

/// The token of `slot` stops working now; what it still runs is cancelled.
fn revoke(wb: &mut Workbench, slot: u64) {
    let t = tui(wb);
    t.shows = true;
    let open = t.slots.remove(&slot);
    if let Some(live) = open.as_ref().and_then(|o| o.live.upgrade()) {
        live.set(false);
    }
    if let Some(c) = open.and_then(|o| o.closer) {
        c.close();
    }
    if let Some(ep) = &t.ep {
        ep.remove_chat(Slot(slot));
    }
    if ui(wb).svc.is_some() {
        super::send(wb, Command::HubChatClosed { chat: chat_of(slot) }, |_, _, _| {});
    }
}

/// A program of terminal `slot` sent a stored key: its token stops working for good, for its
/// waiting requests too, and the user is told once.
fn key_sent(wb: &mut Workbench, slot: u64) {
    let Some(o) = tui(wb).slots.get(&slot).filter(|o| !o.over) else { return };
    let (folder, root, live, generation) = (o.folder.clone(), o.root.clone(), o.live.clone(), o.generation);
    revoke(wb, slot);
    tui(wb).slots.insert(slot, Open { folder, root, live, generation, closer: None, over: true });
    let show = ToastAction::new("Show Log", "vault.showLog", json!({"key": format!("t:{}", ferrum_vault::log::TERMINALS)}));
    wb.toasts.push_keyed(KEY_SENT_TOAST, Level::Warning, KEY_SENT_TEXT, vec![show], true);
}

/// The service's name for terminal `slot`; no chat of an agent has one of this shape (theirs are
/// `<connection>/<session>`).
fn chat_of(slot: u64) -> String {
    format!("vault-terminal:{slot}")
}

/// Vault was turned off: every address ends.
pub fn stop(wb: &mut Workbench) {
    for s in ui(wb).terminals.slots.keys().copied().collect::<Vec<_>>() {
        revoke(wb, s);
    }
    wb.toasts.dismiss_key(LOCKED_TOAST);
    wb.toasts.dismiss_key(KEY_SENT_TOAST);
    stop_listener(wb);
}

/// The listener ends, on a thread of its own (it waits for the accept thread).
fn stop_listener(wb: &mut Workbench) {
    let t = tui(wb);
    t.rx = None;
    let Some(ep) = t.ep.take() else { return };
    t.stoppers.retain(|h| !h.is_finished());
    match std::thread::Builder::new().name("vault-terminal-stop".into()).spawn(move || drop(ep)) {
        Ok(h) => t.stoppers.push(h),
        Err(e) => log::warn!("vault terminal: no thread to stop the listener: {}", e.kind()),
    }
}

// ------------------------------------------------------------------ requests

/// Whether the service's call `id` is a terminal's request.
pub fn own_call(wb: &Workbench, id: u64) -> bool {
    ui(wb).terminals.calls.contains(&id)
}

pub fn call_done(wb: &mut Workbench, id: u64) {
    tui(wb).calls.remove(&id);
}

impl TerminalsUi {
    pub fn forget_calls(&mut self) {
        self.calls.clear();
    }
}

/// Every wake: ends what must end, then the waiting requests. Never blocks. True when something
/// on the screen changed, which a request alone never does: a program may ask without a pause.
pub fn on_wake(wb: &mut Workbench) -> bool {
    if !ui(wb).terminals.slots.is_empty() {
        take_requests(wb);
    }
    let t = &mut st(wb).terminals;
    std::mem::take(&mut t.shows)
}

fn take_requests(wb: &mut Workbench) {
    check(wb);
    if vault_open(wb) && std::mem::take(&mut tui(wb).told_locked) {
        wb.toasts.dismiss_key(LOCKED_TOAST);
        tui(wb).shows = true;
    }
    while let Some(m) = ui(wb).terminals.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
        if let Incoming::Request(r) = m {
            request(wb, *r);
        }
    }
}

fn vault_open(wb: &Workbench) -> bool {
    ui(wb).svc.is_some() && ui(wb).snap.as_deref().is_some_and(|s| matches!(s.vault, VaultState::Open))
}

fn answer(wb: &Workbench, epoch: u64, id: u64, r: ferrum_vault::endpoint::http::Response) {
    let t = &ui(wb).terminals;
    if t.epoch == epoch
        && let Some(ep) = &t.ep
    {
        ep.answer(id, r);
    }
}

fn request(wb: &mut Workbench, r: Request) {
    let t = tui(wb);
    t.requests += 1;
    t.next_rpc += 1;
    let (epoch, id, rpc) = (t.epoch, r.id, json!(t.next_rpc));
    let head_only = r.method == Method::Head;
    let refuse = |code: &str, sentence: &str| translate::of_rpc(&vhub::tool_error(&rpc, code, sentence), head_only);
    let Some(folder) = t.slots.get(&r.slot.0).filter(|o| !o.over).map(|o| o.folder.clone()) else {
        return answer(wb, epoch, id, not_found());
    };
    let call = match r.refused {
        Some(refusal) => Err(refusal),
        None => match translate::to_call_flagged(r.method, r.name.as_deref(), r.rest.as_deref(), r.raw_query.as_deref(), &r.headers, r.body.clone(), r.key_in_header) {
            // a terminal proposes no key
            Ok(ToolCall::Propose(_)) => Err(refuse("denied", vhub::TERMINAL_READS_ONLY)),
            call => call,
        },
    };
    // A request refused here still goes to the service, which can tell a stored key in it: that
    // ends the address whatever the request asked for. Nothing of it can be sent.
    let (tool, refusal) = match call {
        Ok(t) => (t, None),
        Err(refusal) => {
            let target = format!("/{}{}?{}", r.name.unwrap_or_default(), r.rest.unwrap_or_default(), r.raw_query.unwrap_or_default());
            (translate::to_check(target, r.headers, r.body), Some(refusal))
        }
    };
    if !vault_open(wb) {
        // (the stored keys are not known now)
        if let Some(refusal) = refusal {
            return answer(wb, epoch, id, refusal);
        }
        answer(wb, epoch, id, refuse("vault_locked", ""));
        return tell_locked(wb);
    }
    // (a terminal has no turn; the number is the request's)
    let turn = ui(wb).terminals.next_rpc;
    let slot = r.slot.0;
    let call = HubCall { chat: chat_of(slot), who: WHO.into(), turn, folder: Some(folder), window: HubWindow::Terminal, mode: ChatMode::Asking, tool };
    let instead = refusal.clone();
    let sent = super::send(wb, Command::HubCall(Box::new(call)), move |wb, _, res| {
        let is = |c: &str| matches!(&res, Ok(Outcome::Hub(HubReply::Error { code, .. })) if code == c);
        let (locked, key) = (is("vault_locked"), is("secret_in_request"));
        let checked_only = instead.is_some();
        answer(wb, epoch, id, instead.filter(|_| !key).unwrap_or_else(|| translate::of_rpc(&rpc_of(&rpc, res), head_only)));
        if locked && !checked_only {
            tell_locked(wb);
        }
        // (after the answer: it is the last one this terminal's address gives)
        if key {
            key_sent(wb, slot);
        }
    });
    if sent != 0 {
        tui(wb).calls.insert(sent);
    } else {
        answer(wb, epoch, id, refusal.unwrap_or_else(|| translate::of_rpc(&vhub::tool_error(&json!(turn), "vault_locked", ""), head_only)));
    }
}

/// The service's reply as the JSON-RPC answer the translator takes.
fn rpc_of(rpc: &Value, r: Result<Outcome, Failure>) -> Value {
    match r {
        Ok(Outcome::Hub(HubReply::Result(v))) => vhub::tool_result(rpc, &v),
        Ok(Outcome::Hub(HubReply::Error { code, message })) => vhub::tool_error(rpc, &code, &message),
        // the service makes no card for a terminal: refused if one ever came
        Ok(Outcome::Hub(HubReply::NeedsCard(_))) => vhub::tool_error(rpc, "denied", vhub::TERMINAL_ASKS),
        _ => vhub::tool_error(rpc, "cancelled", "the call was cancelled"),
    }
}

/// The Unlock notice, once until the vault was open again. Only its button opens the vault.
fn tell_locked(wb: &mut Workbench) {
    if !std::mem::replace(&mut tui(wb).told_locked, true) {
        tui(wb).shows = true;
        wb.toasts.push_keyed(LOCKED_TOAST, Level::Info, LOCKED_TEXT, vec![ToastAction::new("Unlock...", super::hub::UNLOCK_VAULT, Value::Null)], true);
    }
}

// ------------------------------------------------------------------ the commands

pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(Cmd::new(NEW_COMMAND, "New Terminal with Vault", |wb, cx, _| new_terminal(wb, cx)).category("Terminal"));
    wb.commands.register(Cmd::new("vault.allowInTerminals", "Allow in Vault Terminals...", allow).hidden());
    wb.commands.register(Cmd::new("vault.useInDevServer", "Use in Dev Server...", use_in_dev_server).hidden());
}

fn new_terminal(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(why) = why_not_new(wb) {
        wb.notify(Level::Info, why);
        return;
    }
    open_vault(wb, cx, crate::terminal::new_with_vault);
}

/// Run `then` with the vault open, after the user's own unlock step when it needs one. No vault:
/// says so.
fn open_vault(wb: &mut Workbench, cx: &mut Cx, then: impl FnOnce(&mut Workbench, &mut Cx) + 'static) {
    if vault_open(wb) {
        return then(wb, cx);
    }
    super::unlock::after_load(wb, cx, move |wb, cx| {
        if matches!(super::unlock::vault(wb), Some((VaultState::None { .. }, _))) {
            wb.notify(Level::Info, "There is no vault yet. Add a key in the Vault view first.");
            return;
        }
        super::unlock::with_vault(wb, cx, move |wb, cx| {
            if vault_open(wb) {
                return then(wb, cx);
            }
            // a vault whose key the system keeps: it opens at the first command that needs it
            super::send(wb, Command::Unlock { passphrase: ferrum_vault::secret::SecretValue::from_str_copy("") }, move |wb, cx, r| match r {
                Ok(_) => then(wb, cx),
                Err(f) => fail(wb, &f),
            });
        });
    });
}

/// The single key a command names, when this folder can use it in a terminal.
fn key_of(wb: &mut Workbench, a: &Value) -> Option<(String, String)> {
    if let Some(why) = why_not(wb) {
        wb.notify(Level::Info, why);
        return None;
    }
    let name = a.get("template").and_then(Value::as_str).map(str::to_string).or_else(|| a.get("key").and_then(Value::as_str).and_then(|k| k.strip_prefix("t:")).map(str::to_string));
    let name = name.or_else(|| ui(wb).tree.selected.as_deref().and_then(|k| k.strip_prefix("t:")).map(str::to_string))?;
    let single = ui(wb).snap.as_deref().and_then(|s| s.connections.template(&name)).is_some_and(ferrum_vault::model::is_single);
    if !single {
        wb.notify(Level::Info, &format!("{name} has more than one environment. A Vault terminal reaches keys that have one."));
        return None;
    }
    Some((super::folder_key(wb)?, name))
}

/// `vault.allowInTerminals {"key", "on"?}`: the switch of this folder's Vault terminals. On asks.
fn allow(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some((folder, name)) = key_of(wb, a) else { return };
    let on = a.get("on").and_then(Value::as_bool);
    let confirmed = super::pre_confirmed(wb, a);
    open_vault(wb, cx, move |wb, _| {
        let to = on.unwrap_or_else(|| is_on(wb, &name) != Some(true));
        if !to {
            super::send(wb, Command::SetTerminal { folder, template: name, seen: None, on: false }, shown);
        } else if is_on(wb, &name) == Some(true) {
            wb.notify(Level::Info, &format!("Vault terminals in this folder may use {name} already."));
        } else if confirmed {
            turn_on(wb, folder, name);
        } else {
            ask_on(wb, folder, name, "");
        }
    });
}

fn shown(wb: &mut Workbench, _: &mut Cx, r: Result<Outcome, Failure>) {
    if let Err(f) = r {
        fail(wb, &f);
    }
}

fn turn_on(wb: &mut Workbench, folder: String, name: String) {
    let t = name.clone();
    send_reviewed(wb, Reviewed::new(&t, move |_, seen| Command::SetTerminal { folder: folder.clone(), template: name.clone(), seen, on: true }, shown));
}

/// The question before the switch goes on; `first` is said before it.
fn ask_on(wb: &mut Workbench, folder: String, name: String, first: &str) {
    let message = format!("Let programs in Vault terminals of '{}' use {name}?", crate::agent_mode::nav::folder_name(&folder));
    let detail = question(first, callers(wb));
    let m = Modal::new(&message, &detail, &["Turn On", "Not Now"], 1, move |wb, _, c| {
        if c == 0 {
            turn_on(wb, folder, name);
        }
    });
    super::show_modal(wb, m);
}

/// What turning the switch on means. Where a caller from outside the terminal is let in, it says so.
fn question(first: &str, check: CallerCheck) -> String {
    let mut s = format!(
        "{first}Any program you run in a terminal opened with New Terminal with Vault in this folder, an agent started there included, can then read from this service with your key, without asking you. It cannot change anything and never gets the key."
    );
    if check != CallerCheck::Enforced {
        s.push_str("\n\n");
        s.push_str(check_line(check));
        s.push('.');
    }
    s
}

/// Why `name` cannot be a variable of a Vault terminal. Names that say where a service is
/// (`*_BASE_URL`) are what this is for; names that change how programs load, run or connect, and
/// the shell's own, are refused.
pub fn name_problem(name: &str) -> Option<&'static str> {
    use ferrum_agent::policy::{dangerous_env, flagged_env, loader_env, locale_env};
    if !ferrum_vault::model::env_name_ok(name) {
        return Some("A variable name has only letters, digits and _, does not start with a digit, and has at most 64 characters.");
    }
    let u = name.to_ascii_uppercase();
    if u.starts_with("FERRUM_") {
        return Some("Names that start with FERRUM_ are Ferrum's own.");
    }
    const SHELLS: [&str; 16] = ["TERM_PROGRAM", "TERM_PROGRAM_VERSION", "COLORTERM", "COLUMNS", "LINES", "PWD", "OLDPWD", "USER", "USERNAME", "LOGNAME", "HOSTNAME", "SHLVL", "DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "WSLENV"];
    let address = u.ends_with("_BASE_URL") || u.ends_with("_API_BASE");
    if loader_env(&u) || dangerous_env(&u) || locale_env(&u) || SHELLS.contains(&u.as_str()) || (flagged_env(&u).is_some() && !address) {
        return Some("That name changes how programs load, run or connect. Choose the name your program reads the service's address or key from.");
    }
    None
}

/// `STAGING_API_BASE_URL` for `staging-api`.
fn suggested(name: &str) -> String {
    let mut s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    s.truncate(50);
    s + "_BASE_URL"
}

/// `vault.useInDevServer {"key"}`: the names of the key's two variables, asked one after the other.
/// (A scripted test names them: `address`, `dummy`.)
fn use_in_dev_server(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let Some((folder, name)) = key_of(wb, a) else { return };
    let text = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let given = super::pre_confirmed(wb, a).then(|| (text("address"), text("dummy")));
    open_vault(wb, cx, move |wb, _| match given {
        Some((address, dummy)) => save_names(wb, folder, name, address, dummy),
        None => {
            let now = ui(wb).snap.as_deref().and_then(|s| used(s, &folder, &name)).cloned().unwrap_or_default();
            let initial = now.address.unwrap_or_else(|| suggested(&name));
            ask_address(wb, folder, name, initial, now.dummy.unwrap_or_default());
        }
    });
}

fn ask_address(wb: &mut Workbench, folder: String, name: String, initial: String, dummy: String) {
    let message = format!("The variable your program reads the address of {name} from (empty: none)");
    super::prompt(wb, &message, &initial, None, move |wb, _, v| {
        let v = v.trim().to_string();
        if v.is_empty() {
            save_names(wb, folder, name, v, String::new());
        } else if let Some(why) = name_problem(&v) {
            wb.notify(Level::Warning, why);
            ask_address(wb, folder, name, v, dummy);
        } else {
            ask_dummy(wb, folder, name, v, dummy);
        }
    });
}

fn ask_dummy(wb: &mut Workbench, folder: String, name: String, address: String, initial: String) {
    super::prompt(wb, "If your program insists on a key: the variable to put a fake one in (empty: none)", &initial, None, move |wb, _, v| {
        let v = v.trim().to_string();
        match name_problem(&v).filter(|_| !v.is_empty()) {
            Some(why) => {
                wb.notify(Level::Warning, why);
                ask_dummy(wb, folder, name, address, v);
            }
            None => save_names(wb, folder, name, address, v),
        }
    });
}

fn save_names(wb: &mut Workbench, folder: String, name: String, address: String, dummy: String) {
    if let Some(why) = [&address, &dummy].into_iter().filter(|n| !n.is_empty()).find_map(|n| name_problem(n)) {
        wb.notify(Level::Warning, why);
        return;
    }
    let some = |s: String| (!s.is_empty()).then_some(s);
    let (address, dummy) = (some(address), some(dummy));
    let named = address.clone();
    let command = Command::SetTerminalNames { folder: folder.clone(), template: name.clone(), address, dummy };
    super::send(wb, command, move |wb, _, r| {
        if let Err(f) = r {
            return fail(wb, &f);
        }
        let said = match named {
            Some(a) => format!("A new Vault terminal in this folder has the address of {name} in {a}. {OPEN_ONES_KEEP}"),
            None => format!("New Vault terminals have no variable for {name}. {OPEN_ONES_KEEP}"),
        };
        if is_on(wb, &name) == Some(false) && !said.starts_with("New") {
            ask_on(wb, folder, name, &format!("{said}\n\n"));
        } else {
            wb.notify(Level::Info, &said);
        }
    });
}

// ------------------------------------------------------------------ the Vault view

/// What this system does about a caller from outside the terminal.
fn check_line(check: CallerCheck) -> &'static str {
    match check {
        CallerCheck::Enforced => "Vault terminals: only programs started in the terminal are let in",
        CallerCheck::Observed => "Vault terminals: whether a caller belongs to the terminal is observed, not enforced yet",
        CallerCheck::Missing => "Vault terminals: callers are not checked on this system; any program of yours that has the address can use it",
    }
}

/// The lines of `template`'s details.
pub fn view_lines(wb: &Workbench, template: &str) -> Vec<String> {
    let single = ui(wb).snap.as_deref().and_then(|s| s.connections.template(template)).is_some_and(ferrum_vault::model::is_single);
    if !single || why_not(wb).is_some() {
        return Vec::new();
    }
    let folder = super::folder_key(wb).unwrap_or_default();
    let mut out = vec![
        match is_on(wb, template) {
            None => "Programs in Vault terminals may use it: unlock the vault to see",
            Some(true) => "Programs in Vault terminals may use it: on for this folder (reads only)",
            Some(false) => "Programs in Vault terminals may use it: off for this folder",
        }
        .to_string(),
    ];
    if let Some(u) = ui(wb).snap.as_deref().and_then(|s| used(s, &folder, template)) {
        if let Some(a) = &u.address {
            let fake = u.dummy.as_ref().map(|d| format!(", a fake key in {d}")).unwrap_or_default();
            out.push(format!("Vault terminals: its address in {a}{fake}"));
        }
        if u.on {
            out.push(check_line(callers(wb)).to_string());
        }
    }
    if let Some(s) = ui(wb).terminals.ep.as_ref().map(Endpoint::stats) {
        let n = s.caller_stranger + s.caller_unknown;
        if n > 0 {
            let did = if CALLER_CHECK == CallerCheck::Enforced { "refused" } else { "noticed" };
            out.push(format!("Vault terminals: {n} requests from outside a terminal were {did}"));
        }
    }
    out
}

/// `/vault/terminals`: counts only.
pub fn dump(wb: &Workbench) -> Value {
    let t = &ui(wb).terminals;
    let s = t.ep.as_ref().map(Endpoint::stats).unwrap_or_default();
    json!({
        "open": t.slots.values().filter(|o| !o.over).count(),
        "listening": t.ep.is_some(),
        "requests": t.requests,
        "accepts": s.accept_returns,
        "wakes": s.waker_calls,
        "strangers": s.caller_stranger,
        "unknown": s.caller_unknown,
        "badTokens": s.bad_tokens,
        "whyNot": why_not_new(wb),
        "button": ui(wb).terminal_button.map(|r| [r.x, r.y, r.w, r.h]),
        "toldLocked": t.told_locked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_change_how_programs_run_are_refused() {
        for n in ["STRIPE_BASE_URL", "STRIPE_API_KEY", "OPENAI_BASE_URL", "ANTHROPIC_BASE_URL", "OPENAI_API_BASE", "apiUrl", "_X", "DATABASE_API_URL"] {
            assert_eq!(name_problem(n), None, "{n}");
        }
        for n in [
            "", "1A", "A-B", "A=B", "A B", "A\n", "\u{c4}", "FERRUM_VAULT_URL", "ferrum_x", "PATH", "Path", "LD_PRELOAD", "ld_library_path", "DYLD_INSERT_LIBRARIES", "NODE_OPTIONS", "PYTHONPATH", "HTTP_PROXY",
            "https_proxy", "ALL_PROXY", "MY_PROXY", "NO_PROXY", "BASH_ENV", "ENV", "PS1", "IFS", "HOME", "SHELL", "EDITOR", "GIT_SSH_COMMAND", "SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS", "NODE_TLS_REJECT_UNAUTHORIZED", "TERM", "TERM_PROGRAM", "TMPDIR", "LANG",
            "LC_ALL", "PWD", "USER", "WSLENV", "SSH_AUTH_SOCK", "npm_config_registry", "NPM_CONFIG_BASE_URL", "PIP_BASE_URL", "LD_BASE_URL",
        ] {
            assert!(name_problem(n).is_some(), "{n:?}");
        }
        assert!(name_problem(&"A".repeat(65)).is_some());
    }

    #[test]
    fn the_suggested_name_is_one_that_passes() {
        for (k, n) in [("staging-api", "STAGING_API_BASE_URL"), ("2fa.x", "_2FA_X_BASE_URL")] {
            assert_eq!(suggested(k), n);
            assert_eq!(name_problem(n), None);
        }
        assert_eq!(name_problem(&suggested(&"a".repeat(64))), None);
    }

    #[test]
    fn the_view_says_what_the_system_checks() {
        assert!(check_line(CallerCheck::Observed).contains("observed, not enforced yet"));
        assert!(check_line(CallerCheck::Missing).contains("not checked"));
        assert_eq!(check_line(CALLER_CHECK).contains("only programs started in the terminal"), cfg!(target_os = "linux"));
    }

    /// Turning the switch on is asked with what this system does not check.
    #[test]
    fn the_question_says_where_callers_are_not_checked() {
        assert!(question("Saved. ", CallerCheck::Observed).starts_with("Saved. Any program"));
        assert!(question("", CallerCheck::Observed).ends_with("is observed, not enforced yet."));
        assert!(question("", CallerCheck::Missing).ends_with("any program of yours that has the address can use it."));
        assert!(question("", CallerCheck::Enforced).ends_with("never gets the key."));
    }

    #[test]
    fn an_inherited_address_goes_with_the_variables_that_hold_it() {
        let v = |vars: &[(&str, &str)]| inherited(vars.iter().map(|(n, v)| (n.into(), v.into()))).into_iter().map(|n| n.into_string().unwrap_or_default()).collect::<Vec<_>>();
        let url = "http://127.0.0.1:9/k/T";
        assert_eq!(v(&[("A", "http://127.0.0.1:9/k/T/orders"), (VARIABLE, url), ("B", FAKE_KEY), ("C", "http://127.0.0.1:9/k/"), ("PATH", "/bin")]), ["A", VARIABLE, "B"]);
        assert_eq!(v(&[(VARIABLE, ""), ("A", "/x"), ("B", "")]), [VARIABLE]);
    }

    /// The fake key is no name of a real one's shape, and no stored key can be it.
    #[test]
    fn the_fake_key_is_plainly_fake() {
        assert!(FAKE_KEY.contains("not-a-real-key"));
    }
}
