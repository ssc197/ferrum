//! Terminal agents in the app
//! the command-line agents the user names in the USER settings
//! (`ferrum.agent.terminalAgents`), whether each can start here, and their rows in the lists.
//!
//! * **User settings only.** [`reload`] reads the key from `Settings::user_layer()` and
//!   nothing else: a folder's `.vscode/settings.json`, trusted or not, can neither add nor
//!   change a terminal agent.
//! * **The feature switch first.** While `features::terminal_agents_on` is false (Terminal
//!   agents or Agents off) the key is not read or parsed, every list here is empty, no
//!   resolution runs and no notice is raised.
//! * **The real program.** Whether an agent can start is decided by
//!   `registry::launch_terminal` (the program policy: never inside the folder, never through a
//!   relative `PATH` entry; interpreters and npm shims resolved by the same policy; no batch
//!   file) on a short-lived thread, never on the UI thread. Nothing is run.
//! * **No secret in a dump.** An agent's environment is dumped by name only.
//! * **The start**: [`new_chat`] and [`start`]: Agents and the
//!   feature, the folder, Restricted Mode, the limit of [`MAX_RUNNING`]; the program resolved
//!   AGAIN on a short-lived thread (never the cached `Ready` program of the lists); the first-run
//!   dialog (`confirm`) unless this definition is approved for this host; the folder's gate
//!   (`guard::project_gate`, which for a terminal agent asks on the first start in a folder);
//!   and before the spawn the program resolved again and compared with what the dialog showed
//!   ([`still_what_was_shown`]): a difference starts nothing and asks again. The spawn uses the
//!   [`Approved`] copy only.
//! * Terminal agents are not `AgentEntry`s: no ACP connection, probe or runtime exists for
//!   them, and they are not offered where a chat is handed off, for inline chat or for
//!   routines.

use std::collections::BTreeMap;
use std::path::PathBuf;

pub mod confirm;

use crossbeam_channel::{Receiver, TryRecvError, unbounded};
use ferrum_agent::registry;
use ferrum_agent::terminal_agent::{self, KEY, Rejected, TerminalAgent};
use ferrum_platform::cli::Program;
use ferrum_platform::program::ResolveError;
use serde_json::{Value, json};

use super::welcome::{self, RowState};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;

/// The key of the notice that the setting changed outside Ferrum.
pub const CHANGED_OUTSIDE: &str = "agent.terminal.changedOutside";
/// Its text.
pub const CHANGED_OUTSIDE_TEXT: &str = "Terminal agents in your settings changed outside Ferrum.";
/// What a remote window whose server lacks the capability `terminal-agents` says.
pub const TOO_OLD_TEXT: &str = "The Ferrum server on the remote host is too old for terminal agents. Reconnect to update it.";
/// A remote window that is not connected.
const REMOTE_OFFLINE_TEXT: &str = "Terminal agents need the connection to the remote host.";
/// A remote window whose server can run terminal agents: the start there is a later step
const REMOTE_NOT_YET_TEXT: &str = "Terminal agents do not run in a remote window yet.";
/// Restricted Mode: nothing of a terminal agent is looked for (Restricted Mode
/// refuses terminal agents like all agents).
pub const RESTRICTED_TEXT: &str = "Terminal agents need a trusted folder. Ferrum does not look for them in Restricted Mode.";
/// At most this many terminal chats run in one window (step 2).
pub const MAX_RUNNING: usize = 8;
/// The ninth start.
pub const LIMIT_TEXT: &str = "Stop one of the running terminal chats first.";
/// The first-run dialog or the folder's gate was cancelled.
pub const CANCELLED_TEXT: &str = "Not started: you chose Cancel.";
/// The definition the chat was for is not in the settings any more.
pub const GONE_TEXT: &str = "This terminal agent is no longer in your settings.";
/// A start needs the window's folder.
pub const NO_FOLDER_TEXT: &str = "Open a folder to start a terminal agent.";
/// Another chat's first-run dialog is up (one at a time).
pub const BUSY_TEXT: &str = "Another terminal agent is waiting for your answer. Answer it first, then start this one again.";
/// The folder's gate waits for another agent's scan or question (one at a time).
pub const GATE_BUSY_TEXT: &str = "Another agent is waiting for your answer about this folder. Answer it first, then start this one again.";
/// A start dropped by a folder switch, `agent::stop_all` or the feature going off.
pub const WITHDRAWN_TEXT: &str = "Not started: the folder or the agents of this window changed.";

/// Where a terminal chat is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Waiting for the program's resolution or the first-run dialog.
    Confirming,
    /// Approved; waiting for the folder's gate (and the check right before the spawn).
    Gating,
    Starting,
    Running,
    Exited(Option<i32>),
    Lost(String),
    /// Not started, or ended: `TermChat::error` says why.
    Ended,
}

impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Confirming => "confirming",
            State::Gating => "gating",
            State::Starting => "starting",
            State::Running => "running",
            State::Exited(_) => "exited",
            State::Lost(_) => "lost",
            State::Ended => "ended",
        }
    }
}

/// What the user was shown and approved for this start: the spawn uses this copy and nothing else.
#[derive(Clone, PartialEq, Eq)]
pub struct Approved {
    pub agent: TerminalAgent,
    pub program: Program,
    pub host: String,
    pub fingerprint: [u8; 32],
    pub resume: bool,
}

/// One terminal chat.
pub struct TermChat {
    pub id: String,
    /// `term:<id>`.
    pub agent: String,
    /// The printed name ("<name> (terminal agent)").
    pub name: String,
    pub state: State,
    pub resumed: bool,
    pub approved: Option<Approved>,
    pub surface: Option<crate::terminal::surface::Surface>,
    pub title: Option<String>,
    pub started_ms: i64,
    pub error: Option<String>,
    /// The start's resolution of the program on its way (one at a time).
    job: Option<Receiver<Result<Program, ResolveError>>>,
}

/// Whether a terminal agent can start here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermAvail {
    Checking,
    /// The program a start runs (what the first-run dialog shows).
    Ready { program: Program },
    NotFound { hint: String },
    /// Found, and refused by the policy (inside the folder, through a relative `PATH` entry,
    /// a batch file that is not an npm shim), or it cannot run in this window.
    Refused { reason: String },
    /// The remote host's server lacks the capability `terminal-agents`.
    TooOld,
}

impl TermAvail {
    fn name(&self) -> &'static str {
        match self {
            TermAvail::Checking => "checking",
            TermAvail::Ready { .. } => "ready",
            TermAvail::NotFound { .. } => "notFound",
            TermAvail::Refused { .. } => "refused",
            TermAvail::TooOld => "tooOld",
        }
    }
}

/// What the terminal agents did (dump-state).
#[derive(Clone, Debug, Default)]
pub struct Counts {
    /// Notices that the setting changed outside Ferrum.
    pub changed_outside: u64,
    /// Spawns.
    pub spawns: u64,
    /// Starts that went back to the first-run dialog because the definition or the program
    /// changed since the dialog showed it.
    pub restarts_from_change: u64,
    /// Starts refused by [`MAX_RUNNING`].
    pub refused_limit: u64,
    /// The starts' own resolutions of the program.
    pub start_resolves: u64,
    /// Resolution jobs started (the resolver's counter).
    pub resolve_jobs: u64,
}

/// The terminal agents of the window (`AgentService::term`).
#[derive(Default)]
pub struct TermChats {
    pub agents: Vec<TerminalAgent>,
    pub rejected: Vec<Rejected>,
    /// By agent id (`term:<id>`).
    pub avail: BTreeMap<String, TermAvail>,
    /// The terminal chats of the window.
    pub chats: Vec<TermChat>,
    /// The approvals (`confirm.rs`).
    pub confirm: confirm::Store,
    /// The chat whose first-run dialog is up (one at a time).
    pub dialog: Option<String>,
    /// The chat whose start waits for the folder's gate.
    pub gating: Option<String>,
    /// Each agent's program as the last start resolved it (the resolution of NOW for
    /// [`still_what_was_shown`]; never what is spawned).
    last_resolved: BTreeMap<String, Program>,
    pub counts: Counts,
    /// Custom ACP agents (`ferrum.agent.customAgents`) that are not added, with the reason
    /// (`registry::with_user_agents_noted`): listed beside the rejected terminal agents.
    pub skipped_custom: Vec<(String, String)>,
    /// This window's own write of the key (the form, the test hook): the reload it
    /// causes raises no notice.
    own_write: bool,
    /// A list was read since the feature came on: only a change after that is a notice.
    loaded: bool,
    /// The host and folders the last resolution was for.
    resolved_for: Option<(String, Vec<PathBuf>)>,
    resolve_rx: Option<Receiver<Vec<(String, TermAvail)>>>,
    /// The resolution thread runs (at most one at a time; it clears this when it ends). Kept
    /// when the feature goes off, so a thread still running is never joined by a second.
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A newer list, host or folder came while the thread ran: its answer is not used, and the
    /// resolution starts again when it ends.
    queued: bool,
}

/// Terminal agents are in effect: the feature (with Agents) is on and `ferrum.agent.enabled` is
/// not false. Off means off: nothing is read or resolved.
fn on(wb: &Workbench) -> bool {
    crate::features::terminal_agents_on(wb) && wb.agent.settings.enabled
}

/// `agent_id` is a terminal agent's (`term:<id>`).
pub fn is_terminal(agent_id: &str) -> bool {
    terminal_agent::is_terminal_id(agent_id)
}

/// The configured terminal agent `agent_id` (`term:<id>`); none while the feature is off.
pub fn agent<'a>(wb: &'a Workbench, agent_id: &str) -> Option<&'a TerminalAgent> {
    let id = agent_id.strip_prefix(terminal_agent::ID_PREFIX)?;
    wb.agent.term.agents.iter().find(|a| a.id == id)
}

/// The host a terminal agent runs on: `"local"`, or the key trust uses for the window's host.
pub fn host_key(wb: &Workbench) -> String {
    match super::hostfs::folder_is_remote(wb) {
        true => wb.host.key_prefix().unwrap_or_else(|| "local".into()),
        false => "local".into(),
    }
}

/// Read the list again: from the USER layer only, and only while the feature is on.
/// `from_file_event`: the settings were reloaded (the file's change event, or a write of this
/// window): a list that differs from the one in memory, not written by this window, raises the
/// notice that it changed outside Ferrum.
pub fn reload(wb: &mut Workbench, from_file_event: bool) {
    if !on(wb) {
        // a start waiting for an answer is dropped without one
        withdraw_all(wb);
        // nothing of the setting is read while the feature is not in effect
        let counts = std::mem::take(&mut wb.agent.term.counts);
        let skipped = std::mem::take(&mut wb.agent.term.skipped_custom);
        let busy = wb.agent.term.busy.clone();
        wb.agent.term = TermChats { counts, skipped_custom: skipped, busy, ..Default::default() };
        wb.toasts.dismiss_key(CHANGED_OUTSIDE);
        return;
    }
    let value = ferrum_workspace::settings::lookup(wb.settings.user_layer(), KEY);
    let other_names: Vec<String> = wb.agent.entries.iter().map(|e| e.display_name.clone()).collect();
    let (agents, rejected) = terminal_agent::parse(value.as_ref(), &other_names);
    let t = &mut wb.agent.term;
    let changed = t.agents != agents || t.rejected != rejected;
    let outside = changed && from_file_event && t.loaded && !t.own_write;
    t.own_write = false;
    t.loaded = true;
    if changed {
        t.agents = agents;
        t.rejected = rejected;
        t.avail.retain(|id, _| t.agents.iter().any(|a| a.agent_id() == *id));
        t.resolved_for = None;
    }
    if outside {
        t.counts.changed_outside += 1;
        // "Show": the settings file
        let show = ToastAction::new("Show", "workbench.action.openSettingsJson", Value::Null);
        wb.toasts.push_keyed(CHANGED_OUTSIDE, Level::Warning, CHANGED_OUTSIDE_TEXT, vec![show], true);
    }
    ensure_resolved(wb);
    if changed {
        wb.agent.chat_dirty = true;
    }
}

/// This window writes the list (the form; the test hook): no notice for it.
pub fn set_user(wb: &mut Workbench, value: Value) -> anyhow::Result<()> {
    wb.agent.term.own_write = true;
    let r = wb.settings.set_user(KEY, value);
    super::reload_settings(wb);
    // a write that changed nothing leaves no flag behind for an outside change
    wb.agent.term.own_write = false;
    r
}

/// Resolve every agent's program for the window's host and folders, unless that was done:
/// once per change of the list, the host, the folders or the trust, on a short-lived thread, at
/// most one at a time (a change while it runs waits for it and starts again). Nothing is looked
/// for in Restricted Mode.
pub fn ensure_resolved(wb: &mut Workbench) {
    if !on(wb) {
        return;
    }
    let roots: Vec<PathBuf> = super::hostfs::root_display(wb).into_iter().collect();
    let remote = super::hostfs::folder_is_remote(wb);
    let trusted = wb.agents_trusted();
    // a remote window resolves again when the connection or its server changes
    let host = match (remote, wb.host.conn()) {
        (false, _) => host_key(wb),
        (true, None) => format!("{} offline", host_key(wb)),
        (true, Some(c)) => format!("{} {}", host_key(wb), c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS)),
    };
    let key = (format!("{host} trusted={trusted}"), roots.clone());
    if wb.agent.term.resolved_for.as_ref() == Some(&key) {
        return;
    }
    let ids: Vec<String> = wb.agent.term.agents.iter().map(TerminalAgent::agent_id).collect();
    let t = &mut wb.agent.term;
    t.resolve_rx = None;
    t.avail.clear();
    if t.busy.load(std::sync::atomic::Ordering::SeqCst) {
        // the running thread's answer is for an older list: wait for it, then start again
        t.queued = true;
        t.resolved_for = None;
        t.avail = ids.into_iter().map(|id| (id, TermAvail::Checking)).collect();
        return;
    }
    t.resolved_for = Some(key);
    if ids.is_empty() {
        return;
    }
    let fixed = if !trusted {
        Some(TermAvail::Refused { reason: RESTRICTED_TEXT.into() })
    } else if remote {
        // the capability treated as absent is the start refused
        Some(match wb.host.conn() {
            None => TermAvail::Refused { reason: REMOTE_OFFLINE_TEXT.into() },
            Some(c) if !c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) => TermAvail::TooOld,
            Some(_) => TermAvail::Refused { reason: REMOTE_NOT_YET_TEXT.into() },
        })
    } else {
        None
    };
    if let Some(a) = fixed {
        wb.agent.term.avail = ids.into_iter().map(|id| (id, a.clone())).collect();
        return;
    }
    let commands: Vec<(String, String)> = wb.agent.term.agents.iter().map(|a| (a.agent_id(), a.command.clone())).collect();
    let t = &mut wb.agent.term;
    for id in &ids {
        t.avail.insert(id.clone(), TermAvail::Checking);
    }
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    let busy = t.busy.clone();
    busy.store(true, std::sync::atomic::Ordering::SeqCst);
    t.counts.resolve_jobs += 1;
    let spawned = std::thread::Builder::new().name("ferrum-agent-term-detect".into()).spawn({
        let busy = busy.clone();
        move || {
            let out: Vec<(String, TermAvail)> = commands.into_iter().map(|(id, command)| (id, avail_of(registry::launch_terminal(&command, &roots, &registry::resolve_terminal)))).collect();
            busy.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = tx.send(out);
            // also when nobody waits for the answer: a queued resolution starts on this wake
            waker();
        }
    });
    match spawned {
        Ok(_) => wb.agent.term.resolve_rx = Some(rx),
        Err(e) => {
            busy.store(false, std::sync::atomic::Ordering::SeqCst);
            let reason = format!("Ferrum could not look for the program ({e}).");
            for a in wb.agent.term.avail.values_mut() {
                *a = TermAvail::Refused { reason: reason.clone() };
            }
        }
    }
}

/// Look again ("Check Again", Chat: Check Installed Agents): the next [`ensure_resolved`]
/// resolves every program anew.
pub fn forget_resolution(wb: &mut Workbench) {
    wb.agent.term.resolved_for = None;
}

/// What the resolver's verdict means for the lists.
fn avail_of(r: Result<Program, ResolveError>) -> TermAvail {
    match r {
        Ok(program) => TermAvail::Ready { program },
        Err(ResolveError::NotFound(hint)) => TermAvail::NotFound { hint },
        Err(ResolveError::Refused(reason)) => TermAvail::Refused { reason },
    }
}

/// The resolution thread ended (on the wake it sent): the lists' and the starts'. True when
/// something shown changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut changed = starts_on_wake(wb, cx);
    if let Some(rx) = &wb.agent.term.resolve_rx
        && let Ok(results) = rx.try_recv()
    {
        wb.agent.term.resolve_rx = None;
        changed |= apply_results(&mut wb.agent.term, results);
    }
    let t = &wb.agent.term;
    if t.queued && !t.busy.load(std::sync::atomic::Ordering::SeqCst) {
        wb.agent.term.queued = false;
        ensure_resolved(wb);
        changed = true;
    }
    if changed {
        wb.agent.chat_dirty = true;
    }
    changed
}

/// A thread's answer: used unless a newer list is waiting for its own (then it is for an older
/// one).
fn apply_results(t: &mut TermChats, results: Vec<(String, TermAvail)>) -> bool {
    if t.queued {
        return false;
    }
    for (id, a) in results {
        if let Some(slot) = t.avail.get_mut(&id) {
            *slot = a;
        }
    }
    true
}

/// The state of a terminal agent's row.
pub fn row_state(wb: &Workbench, agent_id: &str) -> RowState {
    match wb.agent.term.avail.get(agent_id) {
        None | Some(TermAvail::Checking) => RowState::Checking,
        Some(TermAvail::Ready { .. }) => RowState::Ready,
        Some(TermAvail::NotFound { .. }) => RowState::NotInstalled,
        Some(TermAvail::Refused { reason }) => RowState::NotUsable(reason.clone()),
        Some(TermAvail::TooOld) => RowState::NotUsable(TOO_OLD_TEXT.into()),
    }
}

/// The rows of the terminal agents, after the other agents' (none while the feature is off).
/// The name always says "(terminal agent)".
pub fn rows(wb: &Workbench) -> Vec<welcome::Row> {
    if !on(wb) {
        return Vec::new();
    }
    wb.agent
        .term
        .agents
        .iter()
        .map(|a| {
            let id = a.agent_id();
            let state = row_state(wb, &id);
            let shown = state.label().to_string();
            welcome::Row { id, name: a.printed(), state, shown }
        })
        .collect()
}

/// `/agent/terminal`: the feature, the agents (environment names only, never a value), the
/// rejected entries, the counts.
pub fn dump(wb: &Workbench) -> Value {
    let t = &wb.agent.term;
    let feature = match (on(wb), wb.features.on(crate::features::Feature::Agents) && wb.agent.settings.enabled) {
        (true, _) => "on",
        (false, false) => "needsAgents",
        (false, true) => "off",
    };
    let agents: Vec<Value> = t
        .agents
        .iter()
        .map(|a| {
            let avail = t.avail.get(&a.agent_id());
            let program = match avail {
                Some(TermAvail::Ready { program }) => Some(program),
                _ => None,
            };
            json!({
                "id": a.id,
                "agent": a.agent_id(),
                "name": a.name,
                "printed": a.printed(),
                "command": a.command,
                "args": a.args,
                "resumeArgs": a.resume_args,
                "envNames": a.env_names(),
                "icon": a.icon.map(String::from),
                "bell": format!("{:?}", a.bell).to_ascii_lowercase(),
                "state": avail.map_or("checking", TermAvail::name),
                "added": super::added::is_added(wb, &a.agent_id()),
                "why": match avail {
                    Some(TermAvail::NotFound { hint }) => Some(hint.clone()),
                    Some(TermAvail::Refused { reason }) => Some(reason.clone()),
                    Some(TermAvail::TooOld) => Some(TOO_OLD_TEXT.to_string()),
                    _ => None,
                },
                "program": program.map(|p| p.exec.to_string_lossy().into_owned()),
                "pre": program.map(|p| p.pre.iter().map(|x| x.to_string_lossy().into_owned()).collect::<Vec<_>>()),
            })
        })
        .collect();
    json!({
        "feature": feature,
        "agents": agents,
        // the summary entry (no id, "N more entries are not read") is marked as one
        "rejected": t.rejected.iter().map(|r| json!({"index": r.index, "id": r.id, "reason": r.reason, "summary": r.id.is_none() && r.index >= terminal_agent::MAX_AGENTS,
            // a rejected definition is no agent the user added
            "added": r.id.as_ref().is_some_and(|id| super::added::is_added(wb, &format!("{}{id}", terminal_agent::ID_PREFIX)))})).collect::<Vec<_>>(),
        "skippedCustom": t.skipped_custom.iter().map(|(id, why)| json!({"id": id, "reason": why})).collect::<Vec<_>>(),
        "rows": rows(wb).iter().map(|r| json!({"id": r.id, "name": r.name, "state": r.state.label()})).collect::<Vec<_>>(),
        "chats": t.chats.iter().map(|c| json!({
            "id": c.id,
            "agent": c.agent,
            "name": c.name,
            "state": c.state.name(),
            "code": match &c.state { State::Exited(code) => json!(code), _ => Value::Null },
            "resumed": c.resumed,
            "error": c.error,
            "resolving": c.job.is_some(),
            // what was approved: never a value of the definition
            "approved": c.approved.as_ref().map(|a| json!({"fingerprint": ferrum_agent::sha256::hex(&a.fingerprint), "host": a.host, "resume": a.resume, "program": a.program.exec.to_string_lossy()})),
        })).collect::<Vec<_>>(),
        "dialog": t.dialog,
        "gating": t.gating,
        "confirm": confirm::dump(wb),
        "resolving": t.resolve_rx.is_some(),
        "queued": t.queued,
        "counts": {"changedOutside": t.counts.changed_outside, "resolveJobs": t.counts.resolve_jobs, "spawns": t.counts.spawns, "restartsFromChange": t.counts.restarts_from_change, "refusedLimit": t.counts.refused_limit, "startResolves": t.counts.start_resolves},
    })
}

// ---------------------------------------------------------------- the start

/// A new chat id: `t-` and 16 hex digits (the hasher's keys come from the OS).
fn new_chat_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u64(N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    format!("t-{:016x}", h.finish())
}

fn chat_mut<'a>(wb: &'a mut Workbench, chat: &str) -> Option<&'a mut TermChat> {
    wb.agent.term.chats.iter_mut().find(|c| c.id == chat)
}

/// Terminal chats that run (or are being started).
pub fn running(wb: &Workbench) -> usize {
    wb.agent.term.chats.iter().filter(|c| matches!(c.state, State::Starting | State::Running)).count()
}

/// A new terminal chat with `agent_id` (`term:<id>`), started at once (the dialog, the gate).
pub fn new_chat(wb: &mut Workbench, cx: &mut Cx, agent_id: &str) {
    let name = agent(wb, agent_id).map(TerminalAgent::printed);
    let id = new_chat_id();
    wb.agent.term.chats.push(TermChat {
        id: id.clone(),
        agent: agent_id.to_string(),
        name: name.unwrap_or_else(|| format!("{} (terminal agent)", ferrum_agent::policy::reveal(agent_id.strip_prefix(terminal_agent::ID_PREFIX).unwrap_or(agent_id)))),
        state: State::Confirming,
        resumed: false,
        approved: None,
        surface: None,
        title: None,
        started_ms: 0,
        error: None,
        job: None,
    });
    wb.agent.chat_dirty = true;
    start(wb, cx, &id, false);
}

/// Why a terminal agent cannot start in this window now (step 1), if it cannot.
fn refusal(wb: &Workbench) -> Option<String> {
    if !on(wb) {
        return Some(crate::features::terminal_agents_off_text(wb).to_string());
    }
    if let Some(why) = super::unavailable_reason(wb) {
        return Some(why);
    }
    if super::hostfs::root_display(wb).is_none() {
        return Some(NO_FOLDER_TEXT.into());
    }
    if super::hostfs::folder_is_remote(wb) {
        // Nothing is resolved or started there yet
        return Some(match wb.host.conn() {
            None => REMOTE_OFFLINE_TEXT.into(),
            Some(c) if !c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) => TOO_OLD_TEXT.into(),
            Some(_) => REMOTE_NOT_YET_TEXT.into(),
        });
    }
    None
}

/// The start of `chat` ends here and says why (it can be started again).
pub(crate) fn fail(wb: &mut Workbench, chat: &str, why: &str) {
    let t = &mut wb.agent.term;
    let gating = t.gating.as_deref() == Some(chat);
    if gating {
        t.gating = None;
    }
    let dialog = t.dialog.as_deref() == Some(chat);
    let mut agent_id = None;
    if let Some(c) = t.chats.iter_mut().find(|c| c.id == chat) {
        c.state = State::Ended;
        c.error = Some(why.to_string());
        c.job = None;
        agent_id = Some(c.agent.clone());
    }
    if dialog {
        confirm::withdraw(wb);
    }
    if gating && let Some(a) = agent_id {
        // the gate's leftovers of this start are not used by a later one
        super::guard::terminal_attempt_over(wb, &a, true);
    }
    wb.agent.chat_dirty = true;
}

/// the first-run dialog, the gate (its scan and its dialog) and the resolution's wake. Every
/// entry resolves the program again first; nothing runs before [`spawn`], and `spawn` is reached
/// only right after a fresh resolution matched what the dialog showed.
pub fn start(wb: &mut Workbench, cx: &mut Cx, chat: &str, resume: bool) {
    let _ = cx;
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    if c.job.is_some() {
        // a resolution is on its way: its wake goes on
        return;
    }
    let agent_id = c.agent.clone();
    let active = matches!(c.state, State::Starting | State::Running);
    if active {
        return;
    }
    if let Some(why) = refusal(wb) {
        return fail(wb, chat, &why);
    }
    if running(wb) >= MAX_RUNNING {
        wb.agent.term.counts.refused_limit += 1;
        return fail(wb, chat, LIMIT_TEXT);
    }
    let Some(def) = agent(wb, &agent_id).cloned() else { return fail(wb, chat, GONE_TEXT) };
    let roots: Vec<PathBuf> = super::hostfs::root_display(wb).into_iter().collect();
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    let command = def.command.clone();
    let spawned = std::thread::Builder::new().name("ferrum-agent-term-start".into()).spawn(move || {
        let _ = tx.send(registry::launch_terminal(&command, &roots, &registry::resolve_terminal));
        waker();
    });
    if let Err(e) = spawned {
        return fail(wb, chat, &format!("Ferrum could not look for the program ({e})."));
    }
    wb.agent.term.counts.start_resolves += 1;
    if let Some(c) = chat_mut(wb, chat) {
        c.job = Some(rx);
        c.resumed = resume;
        c.error = None;
        if !matches!(c.state, State::Confirming | State::Gating) {
            c.state = State::Confirming;
        }
    }
    wb.agent.chat_dirty = true;
}

/// The starts' resolutions that came back (on their wake).
fn starts_on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut done: Vec<(String, Result<Program, ResolveError>)> = Vec::new();
    for c in &wb.agent.term.chats {
        if let Some(rx) = &c.job {
            match rx.try_recv() {
                Ok(r) => done.push((c.id.clone(), r)),
                Err(TryRecvError::Disconnected) => done.push((c.id.clone(), Err(ResolveError::Refused("Ferrum could not look for the program.".into())))),
                Err(TryRecvError::Empty) => {}
            }
        }
    }
    let any = !done.is_empty();
    for (chat, r) in done {
        if let Some(c) = chat_mut(wb, &chat) {
            c.job = None;
        }
        resolved(wb, cx, &chat, r);
    }
    any
}

/// Step 3 to 6 with the program resolved just now.
fn resolved(wb: &mut Workbench, cx: &mut Cx, chat: &str, r: Result<Program, ResolveError>) {
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else { return };
    if !matches!(c.state, State::Confirming | State::Gating) {
        return;
    }
    let (agent_id, resume) = (c.agent.clone(), c.resumed);
    if let Some(why) = refusal(wb) {
        return fail(wb, chat, &why);
    }
    let program = match r {
        Ok(p) => p,
        Err(ResolveError::NotFound(why)) | Err(ResolveError::Refused(why)) => return fail(wb, chat, &why),
    };
    let Some(def) = agent(wb, &agent_id).cloned() else { return fail(wb, chat, GONE_TEXT) };
    let host = host_key(wb);
    wb.agent.term.last_resolved.insert(agent_id.clone(), program.clone());
    // step 6: what the dialog showed against the definition and the program of NOW
    let changed = wb.agent.term.chats.iter().find(|c| c.id == chat).and_then(|c| c.approved.as_ref()).is_some_and(|a| a.resume != resume || !still_what_was_shown(wb, a));
    if changed {
        wb.agent.term.counts.restarts_from_change += 1;
        if wb.agent.term.gating.as_deref() == Some(chat) {
            wb.agent.term.gating = None;
        }
        // an answer of the gate given for what changed is not kept for the definition of now
        // the next pass through the gate scans afresh
        super::guard::terminal_attempt_over(wb, &agent_id, true);
        if let Some(c) = chat_mut(wb, chat) {
            c.approved = None;
            c.state = State::Confirming;
        }
    }
    let approved_now = wb.agent.term.chats.iter().find(|c| c.id == chat).is_some_and(|c| c.approved.is_some());
    if !approved_now {
        let fingerprint = def.fingerprint(&host, &program);
        let a = Approved { agent: def, program, host, fingerprint, resume };
        confirm::ensure_loaded(wb);
        let known = confirm::approved(wb, &a.host, &agent_id, &fingerprint);
        if let Some(c) = chat_mut(wb, chat) {
            c.approved = Some(a.clone());
            c.state = if known { State::Gating } else { State::Confirming };
        }
        if !known {
            if wb.agent.term.dialog.as_deref().is_some_and(|d| d != chat) {
                return fail(wb, chat, BUSY_TEXT);
            }
            confirm::show(wb, chat, &a);
            return;
        }
    }
    // step 4: the folder's gate (for a terminal agent: asks on the first start in a folder)
    if wb.agent.term.gating.as_deref().is_some_and(|g| g != chat) {
        return fail(wb, chat, BUSY_TEXT);
    }
    if !super::guard::gate_free_for(wb, &agent_id) {
        // another agent's scan or question holds the gate: not waited for
        return fail(wb, chat, GATE_BUSY_TEXT);
    }
    wb.agent.term.gating = Some(chat.to_string());
    if let Some(c) = chat_mut(wb, chat) {
        c.state = State::Gating;
    }
    match super::guard::project_gate(wb, &agent_id) {
        Ok(_) => {
            wb.agent.term.gating = None;
            super::guard::terminal_attempt_over(wb, &agent_id, true);
            spawn(wb, cx, chat);
        }
        // the scan's wake ([`gate_polled`]) or the gate dialog's answer ([`gate_answered`]) goes on
        Err(e) if e.starts_with(super::guard::GATE_PENDING) => {}
        Err(e) => fail(wb, chat, &e),
    }
    wb.agent.chat_dirty = true;
}

/// Step 6's check: the captured `Approved` against the definition and resolution of NOW (the
/// program the last start of that agent resolved). False: back to Confirming.
pub(crate) fn still_what_was_shown(wb: &Workbench, a: &Approved) -> bool {
    let id = a.agent.agent_id();
    let (Some(def), Some(program)) = (agent(wb, &id), wb.agent.term.last_resolved.get(&id)) else { return false };
    let host = host_key(wb);
    *def == a.agent && *program == a.program && host == a.host && def.fingerprint(&host, program) == a.fingerprint
}

/// Step 6: called
/// only by [`resolved`], right after the check of [`still_what_was_shown`] with a fresh
/// resolution and the gate. Uses the chat's `Approved` copy only.
pub(crate) fn spawn(wb: &mut Workbench, cx: &mut Cx, chat: &str) {
    let _ = cx;
    if !on(wb) {
        return fail(wb, chat, crate::features::terminal_agents_off_text(wb));
    }
    let now = ferrum_agent::util::now_ms() as i64;
    let Some(c) = chat_mut(wb, chat) else { return };
    if c.approved.is_none() {
        return;
    }
    c.state = State::Starting;
    c.started_ms = now;
    wb.agent.term.counts.spawns += 1;
    wb.agent.chat_dirty = true;
}

/// The fingerprint in the gate's launch profile of `agent_id`: the approved definition of the
/// chat whose start waits for the gate.
pub fn gate_fingerprint(wb: &Workbench, agent_id: &str) -> Option<[u8; 32]> {
    let t = &wb.agent.term;
    let g = t.gating.as_deref()?;
    t.chats.iter().find(|c| c.id == g && c.agent == agent_id).and_then(|c| c.approved.as_ref()).map(|a| a.fingerprint)
}

/// After `guard::poll_gate`: the folder's scan for the waiting start came back; the start goes
/// on (and resolves the program again first).
pub fn gate_polled(wb: &mut Workbench, cx: &mut Cx) {
    let Some(chat) = wb.agent.term.gating.clone() else { return };
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat) else {
        wb.agent.term.gating = None;
        return;
    };
    if c.state != State::Gating || c.job.is_some() || !super::guard::scan_waiting(wb, &c.agent) {
        return;
    }
    let resume = c.resumed;
    start(wb, cx, &chat, resume);
}

/// Does a start of `agent_id` wait for the gate's answer now?
pub fn gate_waits(wb: &Workbench, agent_id: &str) -> bool {
    let t = &wb.agent.term;
    t.gating.as_deref().is_some_and(|g| t.chats.iter().any(|c| c.id == g && c.agent == agent_id && c.state == State::Gating))
}

/// The gate's dialog for `agent_id` was answered (`start`: Start).
pub fn gate_answered(wb: &mut Workbench, cx: &mut Cx, agent_id: &str, go: bool) {
    let Some(chat) = wb.agent.term.gating.clone() else { return };
    let Some(c) = wb.agent.term.chats.iter().find(|c| c.id == chat && c.agent == agent_id) else { return };
    let resume = c.resumed;
    if go {
        start(wb, cx, &chat, resume);
    } else {
        fail(wb, &chat, CANCELLED_TEXT);
    }
}

/// A folder switch, `agent::stop_all`, the feature going off: the first-run dialog and the
/// gate's dialog of a terminal start are withdrawn without a decision, and no start waiting for
/// an answer goes on.
pub fn withdraw_all(wb: &mut Workbench) {
    confirm::withdraw(wb);
    if let Some(g) = wb.agent.term.gating.take() {
        super::guard::withdraw_dialog(wb);
        // nothing of that start's gate is kept for a later one; nothing resumes
        // while everything stops
        if let Some(a) = wb.agent.term.chats.iter().find(|c| c.id == g).map(|c| c.agent.clone()) {
            super::guard::terminal_attempt_over(wb, &a, false);
        }
    }
    let mut any = false;
    for c in wb.agent.term.chats.iter_mut() {
        if matches!(c.state, State::Confirming | State::Gating) {
            c.state = State::Ended;
            c.error = Some(WITHDRAWN_TEXT.into());
            c.job = None;
            any = true;
        }
    }
    if any {
        wb.agent.chat_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer of a thread that ran for an older list is not used while a newer
    /// one waits for its own.
    #[test]
    fn an_older_threads_answer_is_not_used_while_a_newer_list_waits() {
        let mut t = TermChats::default();
        t.avail.insert("term:a".into(), TermAvail::Checking);
        t.queued = true;
        assert!(!apply_results(&mut t, vec![("term:a".into(), TermAvail::NotFound { hint: "old".into() })]));
        assert_eq!(t.avail.get("term:a"), Some(&TermAvail::Checking));
        t.queued = false;
        assert!(apply_results(&mut t, vec![("term:a".into(), TermAvail::NotFound { hint: "new".into() }), ("term:gone".into(), TermAvail::TooOld)]));
        assert_eq!(t.avail.get("term:a"), Some(&TermAvail::NotFound { hint: "new".into() }));
        assert!(!t.avail.contains_key("term:gone"), "an answer for an agent no longer listed is dropped");
    }
}
