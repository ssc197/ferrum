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
//! * Terminal agents are not `AgentEntry`s: no ACP connection, probe or runtime exists for
//!   them, and they are not offered where a chat is handed off, for inline chat or for
//!   routines.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crossbeam_channel::{Receiver, unbounded};
use ferrum_agent::registry;
use ferrum_agent::terminal_agent::{self, KEY, Rejected, TerminalAgent};
use ferrum_platform::cli::Program;
use ferrum_platform::program::ResolveError;
use serde_json::{Value, json};

use super::welcome::{self, RowState};
use crate::notify::{Level, ToastAction};
use crate::workbench::Workbench;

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
/// A terminal agent's row in the first-run list, until a terminal chat can be started.
pub const NOT_STARTABLE_YET: &str = "Terminal agents cannot be started from this list yet.";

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

/// The resolution thread ended (on the wake it sent). True when the lists changed.
pub fn on_wake(wb: &mut Workbench) -> bool {
    let mut changed = false;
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
        // the chats come with the start
        "chats": [],
        "resolving": t.resolve_rx.is_some(),
        "queued": t.queued,
        "counts": {"changedOutside": t.counts.changed_outside, "resolveJobs": t.counts.resolve_jobs},
    })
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
