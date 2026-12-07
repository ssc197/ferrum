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
    if !crate::features::terminal_agents_on(wb) {
        // nothing of the setting is read while the feature is not in effect
        let counts = std::mem::take(&mut wb.agent.term.counts);
        let skipped = std::mem::take(&mut wb.agent.term.skipped_custom);
        wb.agent.term = TermChats { counts, skipped_custom: skipped, ..Default::default() };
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
/// once per change of the list, the host or the folders, on a short-lived thread.
pub fn ensure_resolved(wb: &mut Workbench) {
    if !crate::features::terminal_agents_on(wb) {
        return;
    }
    let roots: Vec<PathBuf> = super::hostfs::root_display(wb).into_iter().collect();
    let remote = super::hostfs::folder_is_remote(wb);
    // a remote window resolves again when the connection or its server changes
    let host = match (remote, wb.host.conn()) {
        (false, _) => host_key(wb),
        (true, None) => format!("{} offline", host_key(wb)),
        (true, Some(c)) => format!("{} {}", host_key(wb), c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS)),
    };
    let key = (host, roots.clone());
    if wb.agent.term.resolved_for.as_ref() == Some(&key) {
        return;
    }
    let ids: Vec<String> = wb.agent.term.agents.iter().map(TerminalAgent::agent_id).collect();
    wb.agent.term.resolved_for = Some(key);
    wb.agent.term.resolve_rx = None;
    wb.agent.term.avail.clear();
    if ids.is_empty() {
        return;
    }
    if remote {
        // the capability treated as absent is the start refused
        let a = match wb.host.conn() {
            None => TermAvail::Refused { reason: REMOTE_OFFLINE_TEXT.into() },
            Some(c) if !c.server_has(ferrum_remote::version::CAP_TERMINAL_AGENTS) => TermAvail::TooOld,
            Some(_) => TermAvail::Refused { reason: REMOTE_NOT_YET_TEXT.into() },
        };
        wb.agent.term.avail = ids.into_iter().map(|id| (id, a.clone())).collect();
        return;
    }
    let commands: Vec<(String, String)> = wb.agent.term.agents.iter().map(|a| (a.agent_id(), a.command.clone())).collect();
    for id in &ids {
        wb.agent.term.avail.insert(id.clone(), TermAvail::Checking);
    }
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    wb.agent.term.counts.resolve_jobs += 1;
    let spawned = std::thread::Builder::new().name("ferrum-agent-term-detect".into()).spawn(move || {
        let out: Vec<(String, TermAvail)> = commands.into_iter().map(|(id, command)| (id, avail_of(registry::launch_terminal(&command, &roots, &registry::resolve_program)))).collect();
        if tx.send(out).is_ok() {
            waker();
        }
    });
    match spawned {
        Ok(_) => wb.agent.term.resolve_rx = Some(rx),
        Err(e) => {
            let reason = format!("Ferrum could not look for the program ({e}).");
            for a in wb.agent.term.avail.values_mut() {
                *a = TermAvail::Refused { reason: reason.clone() };
            }
        }
    }
}

/// What the resolver's answer means for the lists.
fn avail_of(r: Result<Program, String>) -> TermAvail {
    match r {
        Ok(program) => TermAvail::Ready { program },
        // found and refused (the policy's words), or a batch file that is not a shim
        Err(e) if e == registry::NOT_A_SHIM || e.contains("refus") || e.contains("workspace") || e.contains("relative") => TermAvail::Refused { reason: e },
        Err(hint) => TermAvail::NotFound { hint },
    }
}

/// The resolution job finished (on the wake it sent). True when the lists changed.
pub fn on_wake(wb: &mut Workbench) -> bool {
    let Some(rx) = &wb.agent.term.resolve_rx else { return false };
    let Ok(results) = rx.try_recv() else { return false };
    wb.agent.term.resolve_rx = None;
    for (id, a) in results {
        if let Some(slot) = wb.agent.term.avail.get_mut(&id) {
            *slot = a;
        }
    }
    wb.agent.chat_dirty = true;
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
    if !crate::features::terminal_agents_on(wb) {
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
    let feature = match (crate::features::terminal_agents_on(wb), wb.features.on(crate::features::Feature::Agents)) {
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
        "rejected": t.rejected.iter().map(|r| json!({"index": r.index, "id": r.id, "reason": r.reason, "summary": r.id.is_none() && r.index >= terminal_agent::MAX_AGENTS})).collect::<Vec<_>>(),
        "skippedCustom": t.skipped_custom.iter().map(|(id, why)| json!({"id": id, "reason": why})).collect::<Vec<_>>(),
        "rows": rows(wb).iter().map(|r| json!({"id": r.id, "name": r.name, "state": r.state.label()})).collect::<Vec<_>>(),
        // the chats come with the start
        "chats": [],
        "resolving": t.resolve_rx.is_some(),
        "counts": {"changedOutside": t.counts.changed_outside, "resolveJobs": t.counts.resolve_jobs},
    })
}
