//! Two guards around agent work that do not depend on what the agent reports:
//!
//! * **Project agent configuration**: before EVERY start of an
//!   agent process in a folder (first start, restart after an exit or a crash, after a
//!   mode / transport change, inline sessions), `ferrum_agent::project_config::scan_with`
//!   runs on a background thread (bounded in entries and bytes); when the folder has
//!   configuration a blocking dialog summarises what it would do, and what the agent about
//!   to start does with it ("Cancel" is the default, "Start Agent" needs a deliberate
//!   move). The decision is remembered per folder for exactly that content (a SHA-256 key)
//!   in `<config>/agent-project-config.json`; a scan that could not check everything is
//!   never remembered. Processes the Claude bridge starts itself (one per session, resume)
//!   pass the same check on its writer thread (`project_config::SpawnGate`).
//! * **What changed during a turn**: a bounded snapshot of the folder is taken
//!   (background thread) BEFORE a chat prompt is sent, and another after the turn's grace
//!   period; every difference not attributed to the agent is listed in the turn's Review as
//!   "unannounced during this turn — not attributed", control files first and flagged
//!   dangerous; what Ferrum's own save pipeline wrote is attributed as such. Nothing runs
//!   while no turn does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossbeam_channel::{Receiver, unbounded};
use ferrum_agent::activity::TurnId;
use ferrum_agent::manifest::{self, Diff};
use ferrum_agent::project_config::{self, Family, LaunchProfile, ProjectConfig, SpawnGate};
use serde_json::{Value, json};

use super::attribution::Verdict;
use crate::notify::Level;
use crate::workbench::Workbench;

/// Prefix of the error `start` returns while the project-configuration decision is pending.
pub const GATE_PENDING: &str = "Waiting for your decision about this folder's agent configuration";

/// A start's scan and whether a `.codex` entry is near ([`codex_config_near`]).
type GateScan = (ProjectConfig, bool);

#[derive(Default)]
pub struct ProjectGate {
    /// The folder the scan / decision belong to.
    root: Option<PathBuf>,
    /// The scan of the start attempt in progress: (agent, its launch profile, the result and
    /// whether a `.codex` entry is in the folder or a parent: [`codex_config_near`]).
    job: Option<(String, LaunchProfile, Receiver<GateScan>)>,
    /// A finished scan not yet used by a start (each start uses one fresh scan).
    cfg: Option<(String, LaunchProfile, Arc<ProjectConfig>, bool)>,
    asking: bool,
    /// The agent whose dialog `asking` is for (a terminal start does not wait for another's).
    asking_for: Option<String>,
    /// The folder has its own Codex configuration: the last
    /// scan a start used held a Codex configuration item, or a `.codex` entry was in the folder
    /// or a parent up to the repository's root then ([`codex_config_near`]). Codex's next process
    /// gets no local address while it is set; one that appears mid-connection closes the running
    /// connections instead (`vault::hub::codex_config_appeared`). A folder switch clears it with
    /// the rest of the gate.
    pub codex_config: bool,
    /// The user accepted the dialog for this agent: its next start passes once (the scan
    /// the user just read; also one whose decision cannot be remembered).
    pass_once: Option<(String, Option<[u8; 32]>)>,
    /// The chat message that waits for the decision.
    pub queued: Option<(String, Vec<Value>)>,
    /// A live connection whose bridge asked the gate again ([`regate`]) while another agent's
    /// scan or question held it: driven again when that agent is done with the gate
    /// ([`resume_waiting`]).
    waiting_live: Option<String>,
    /// Scans started (tests, diagnostics).
    pub scans: u64,
    /// Project-configuration dialogs shown (tests, diagnostics).
    pub dialogs: u64,
    /// Dialogs withdrawn because their message was taken back (tests, diagnostics).
    pub withdrawn: u64,
    /// Starts / prompts refused by the configuration check in a row (reset when a prompt
    /// reaches the agent): the second gives up instead of asking forever.
    pub refusals: u32,
    /// The next decision is ASKED even when the fresh scan's key is the remembered one: a
    /// check refused although the dialog's scan matches the decision (never a silent
    /// "accepted -> refused -> accepted" loop).
    force_ask: bool,
    /// The user asked to see the question again ([`review`]): the next decision is asked also in
    /// a folder accepted for good, unless the files are the ones already reviewed.
    review: bool,
    /// The chat was told that Ferrum could not check everything in this accepted folder.
    told_unchecked: bool,
    /// Refusal loops given up (tests, diagnostics).
    pub gave_up: u64,
}

impl ProjectGate {
    /// Is a scan or a dialog of the gate pending?
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.asking
    }

    /// The start attempt the scan was for is over (cancelled, failed): its scan (running
    /// or finished) is forgotten, so the next attempt scans afresh, and a decision that
    /// was not used yet is not kept for a later start. A dialog that is up stays.
    pub fn forget_attempt(&mut self) {
        self.refusals = 0;
        self.force_ask = false;
        self.job = None;
        self.cfg = None;
        self.pass_once = None;
        self.queued = None;
    }

    /// The live connection that waited behind a terminal agent's start ([`resume_waiting`]),
    /// to be driven through the gate now; `live`: is that connection still running? Taken only
    /// when it can be driven: not while the gate is busy or an inline request waits (it stays
    /// for the next resume; `poll_gate` does not drive it then either); a connection that ended
    /// is forgotten.
    fn take_waiting_live(&mut self, inline_pending: bool, live: impl Fn(&str) -> bool) -> Option<String> {
        if self.busy() || inline_pending {
            return None;
        }
        let id = self.waiting_live.take()?;
        live(&id).then_some(id)
    }

    /// Agent `id`'s own pass through the gate ([`allow_next`]): a wait of that connection is
    /// over, so a later terminal start does not drive it again (an extra scan, an extra
    /// `accept_for`, a question its bridge never asked).
    fn gate_passed(&mut self, id: &str) {
        if self.waiting_live.as_deref() == Some(id) {
            self.waiting_live = None;
        }
    }

    /// A terminal agent's start that ended (failed, cancelled, withdrawn, back to its first-run
    /// dialog): ITS once-only pass, its unused scan and its scan job are forgotten, so the next
    /// start scans afresh. Not [`Self::forget_attempt`]: what belongs to
    /// another agent, and the chat message that waits (`queued`), stay.
    pub fn forget_terminal_attempt(&mut self, id: &str) {
        if self.pass_once.as_ref().is_some_and(|(a, _)| a == id) {
            self.pass_once = None;
        }
        if self.cfg.as_ref().is_some_and(|(a, _, _, _)| a == id) {
            self.cfg = None;
        }
        if self.job.as_ref().is_some_and(|(a, _, _)| a == id) {
            self.job = None;
        }
    }
}

pub(crate) fn decisions_file() -> PathBuf {
    ferrum_workspace::settings::config_dir().join("agent-project-config.json")
}

/// The name a folder's decision is stored under: its path, with the remote host's key in
/// front for a folder on a remote host (`wsl+Ubuntu:/home/me/proj`): the same path on this
/// machine and in a distribution are different folders.
pub(super) fn decision_name(wb: &Workbench, root: &Path) -> String {
    match wb.host.key_prefix().filter(|_| super::hostfs::folder_is_remote(wb)) {
        Some(prefix) => format!("{prefix}:{}", root.to_string_lossy()),
        None => root.to_string_lossy().into_owned(),
    }
}

pub(crate) fn load_decision(name: &str) -> Option<String> {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let text = ferrum_workspace::safe_read::read_to_string(&decisions_file(), &policy).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    Some(v.get("decisions")?.get(name)?.as_str()?.to_string())
}

/// The name agent `id`'s decision about `root` is stored under: a terminal agent keeps its own
/// (the folder's name and its id: two used in turn each keep theirs; the key still
/// holds the scan, so a changed file asks again); every other agent the folder's.
pub(super) fn decision_name_for(wb: &Workbench, root: &Path, id: &str) -> String {
    let folder = decision_name(wb, root);
    if super::termchat::is_terminal(id) { format!("{folder} {id}") } else { folder }
}

/// The bound the folder's remembered decision was made with (its first search of nested
/// instruction files ran out of time: `project_config::WalkCache`), if any. Only with a
/// remembered decision (a bound alone is never used).
pub(crate) fn load_bound(name: &str) -> Option<project_config::Bound> {
    load_bound_in(&decisions_file(), name)
}

/// Whether the folder's remembered decision was made for a COMPLETE search of it.
pub(crate) fn load_complete(name: &str) -> bool {
    load_complete_in(&decisions_file(), name)
}

fn load_complete_in(file: &Path, name: &str) -> bool {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let Ok(text) = ferrum_workspace::safe_read::read_to_string(file, &policy) else { return false };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return false };
    v.get("decisions").and_then(|d| d.get(name)).is_some_and(Value::is_string) && v.get("bounds").and_then(|b| b.get(name)).and_then(Value::as_str) == Some(COMPLETE)
}

/// The `bounds` value of a decision made for a complete search.
const COMPLETE: &str = "complete";

/// The user accepted folder `name` for good (the dialog says so): later starts pass without a
/// question, also when the files changed. `what` is what the acceptance is about
/// ([`accepted_what`]); another value there does not count, but a wider acceptance covers the
/// narrower one.
fn accepted_for_good(file: &Path, name: &str, what: &str) -> bool {
    let v = read_decisions(file);
    let stored = v.get("always").and_then(|a| a.get(name)).and_then(|a| a.get("what")).and_then(Value::as_str);
    stored == Some(what) || (what == FOLDER && stored == Some(FOLDER_LOADED))
}

/// The folder was accepted.
const FOLDER: &str = "folder";
/// The folder was accepted for a Claude Code that loads the project's own settings or skills:
/// the user turned that on after a dialog that called them "Not loaded", so it is asked once.
const FOLDER_LOADED: &str = "folder, with its project settings";

/// What an acceptance for good is about: the folder; for a terminal agent the definition the
/// user approved too (another definition is asked about again).
fn accepted_what<'a>(id: &str, family: Family, profile: &'a LaunchProfile) -> &'a str {
    if super::termchat::is_terminal(id) {
        return &profile.tag;
    }
    match family {
        Family::ClaudeBridge { limits: false } | Family::ClaudeBridgeProject => FOLDER_LOADED,
        _ => FOLDER,
    }
}

fn read_decisions(file: &Path) -> Value {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let v: Option<Value> = ferrum_workspace::safe_read::read_to_string(file, &policy).ok().and_then(|t| serde_json::from_str(&t).ok());
    v.filter(Value::is_object).unwrap_or_else(|| json!({}))
}

fn write_decisions(f: &Path, v: &Value) -> std::io::Result<()> {
    if let Some(d) = f.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = f.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap_or_default())?;
    std::fs::rename(&tmp, f)
}

/// Remember that folder `name` is accepted for good.
fn accept_for_good(f: &Path, name: &str, what: &str) -> std::io::Result<()> {
    let mut v = read_decisions(f);
    if !v.get("always").is_some_and(Value::is_object) {
        v["always"] = json!({});
    }
    v["always"][name] = json!({ "what": what, "seen": {} });
    write_decisions(f, &v)
}

/// The files of a folder accepted for good, as the launch `tag` sees them now (`key`, hex):
/// remembered. How they compare with what the same launch saw before.
fn seen(f: &Path, name: &str, tag: &str, key: &str) -> std::io::Result<Seen> {
    let mut v = read_decisions(f);
    let Some(entry) = v.get_mut("always").and_then(|a| a.get_mut(name)).filter(|e| e.is_object()) else { return Ok(Seen::Same) };
    if !entry.get("seen").is_some_and(Value::is_object) {
        entry["seen"] = json!({});
    }
    let before = entry["seen"].get(tag).and_then(Value::as_str).map(str::to_string);
    if before.as_deref() == Some(key) {
        return Ok(Seen::Same);
    }
    entry["seen"][tag] = json!(key);
    write_decisions(f, &v)?;
    Ok(if before.is_some() { Seen::Changed } else { Seen::FirstLook })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Same,
    Changed,
    /// This launch was not used in the folder since it was accepted.
    FirstLook,
}

/// The open folder's trust was taken away, or given anew: every answer about its agent files is
/// forgotten (every agent's), so the question comes again.
pub(crate) fn forget_accepted(wb: &Workbench) {
    let Some(root) = super::root(wb) else { return };
    forget_folder(&decision_name(wb, &root));
}

/// [`forget_accepted`] of the folder stored as `folder` ([`decision_name`]; the trust records use
/// the same names), open or not.
pub(crate) fn forget_folder(folder: &str) {
    if let Err(e) = forget_folder_in(&decisions_file(), folder) {
        log::warn!("the folder's accepted agent configuration could not be forgotten: {e}");
    }
}

fn forget_folder_in(f: &Path, folder: &str) -> std::io::Result<()> {
    let mut v = read_decisions(f);
    let same = |n: &str| if crate::trust::split_remote_key(folder).is_some() { n == folder } else { ferrum_platform::paths::eq(Path::new(n), Path::new(folder)) };
    // (a terminal agent's own answer: the folder's name and the agent's id)
    let of_folder = |n: &str| same(n) || n.rsplit_once(' ').is_some_and(|(p, id)| super::termchat::is_terminal(id) && same(p));
    let mut changed = false;
    for part in ["always", "decisions", "bounds"] {
        if let Some(m) = v.get_mut(part).and_then(Value::as_object_mut) {
            let before = m.len();
            m.retain(|n, _| !of_folder(n));
            changed |= m.len() != before;
        }
    }
    if changed { write_decisions(f, &v) } else { Ok(()) }
}

/// The user wants to see the question about the open folder's agent files again (a routine does
/// not run with files nobody reviewed): the next check asks when they are not the reviewed ones.
pub fn review(wb: &mut Workbench, id: &str) -> Result<Option<[u8; 32]>, String> {
    if let Some(root) = super::root(wb)
        && wb.agent.project.root.as_ref() != Some(&root)
    {
        wb.agent.project = ProjectGate { root: Some(root), ..Default::default() };
    }
    wb.agent.project.review = true;
    project_gate(wb, id)
}

/// Is the open folder accepted for good for agent `id`?
pub(super) fn is_accepted(wb: &Workbench, id: &str) -> bool {
    let Some(root) = super::root(wb) else { return false };
    let (family, profile) = family_and_profile(wb, id);
    accepted_for_good(&decisions_file(), &decision_name_for(wb, &root, id), accepted_what(id, family, &profile))
}

/// The chat's quiet line when the files of a folder accepted for good changed.
pub const CHANGED_NOTE: &str = "This folder's agent files changed. You accepted this folder, so Ferrum went on without asking.";
/// The same when the check could not read everything (then it cannot tell what changed).
pub const UNCHECKED_NOTE: &str = "Ferrum could not check all of this folder's agent files, so they may have changed. You accepted this folder, so Ferrum went on without asking.";
/// The same for the first start of another agent, or with other launch settings.
pub const OTHER_LAUNCH_NOTE: &str = "You accepted this folder for an earlier start. This one may use other agent files of the folder than the ones shown to you then.";

/// A start or message in a folder accepted for good passes, and the chat says what the user did
/// not review. The reviewed key (`decisions`) stays as it is: routines, which run unattended,
/// compare with it.
fn pass_accepted(wb: &mut Workbench, id: &str, name: &str, profile: &LaunchProfile, cfg: &ProjectConfig) {
    let Some(k) = cfg.key_hex() else {
        if !std::mem::replace(&mut wb.agent.project.told_unchecked, true) {
            super::push_extra(wb, id, super::Extra::Notice(UNCHECKED_NOTE.into()));
        }
        return;
    };
    match seen(&decisions_file(), name, &profile.tag, &k) {
        Ok(Seen::Same) => {}
        Ok(Seen::Changed) => super::push_extra(wb, id, super::Extra::Notice(CHANGED_NOTE.into())),
        Ok(Seen::FirstLook) => super::push_extra(wb, id, super::Extra::Notice(OTHER_LAUNCH_NOTE.into())),
        Err(e) => log::warn!("the folder's agent files could not be remembered: {e}"),
    }
}

fn load_bound_in(file: &Path, name: &str) -> Option<project_config::Bound> {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let text = ferrum_workspace::safe_read::read_to_string(file, &policy).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v.get("decisions")?.get(name)?.as_str()?;
    project_config::Bound::from_tag(v.get("bounds")?.get(name)?.as_str()?)
}

/// Remember the decision `key` for folder `name`, with the bound its scan was kept to
/// (`bound`: the next run of the app searches the same part, see `load_bound`; a bound that
/// checks nothing nested is not kept: the next run tries the whole folder again).
fn store_decision(name: &str, key: &str, bound: Option<&project_config::Bound>, complete: bool) -> std::io::Result<()> {
    store_decision_with(&decisions_file(), name, key, bound, complete)
}

#[cfg(test)]
fn store_decision_in(f: &Path, name: &str, key: &str, bound: Option<&project_config::Bound>) -> std::io::Result<()> {
    store_decision_with(f, name, key, bound, false)
}

/// `complete`: the scan searched the whole folder (kept as `bounds[name] = "complete"`).
fn store_decision_with(f: &Path, name: &str, key: &str, bound: Option<&project_config::Bound>, complete: bool) -> std::io::Result<()> {
    let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: 1 << 20, symlinks: ferrum_workspace::safe_read::Symlinks::Refuse };
    let mut v: Value = ferrum_workspace::safe_read::read_to_string(f, &policy).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_else(|| json!({}));
    if !v.get("decisions").is_some_and(Value::is_object) {
        v["decisions"] = json!({});
    }
    v["decisions"][name] = json!(key);
    if let Some(m) = v.as_object_mut() {
        // (the whole-level bounds of 6eb89ac: never used again)
        m.remove("levels");
    }
    if !v.get("bounds").is_some_and(Value::is_object) {
        v["bounds"] = json!({});
    }
    match (bound.filter(|b| b.checks_nested()), v["bounds"].as_object_mut()) {
        (Some(b), Some(m)) => {
            m.insert(name.to_string(), json!(b.tag()));
        }
        (None, Some(m)) if complete => {
            m.insert(name.to_string(), json!(COMPLETE));
        }
        (None, Some(m)) => {
            m.remove(name);
        }
        _ => {}
    }
    write_decisions(f, &v)
}

/// Which agent family the dialog speaks about, and the launch profile that is part of the
/// decision key (a change of the launch limits asks again).
pub fn family_and_profile(wb: &Workbench, id: &str) -> (Family, LaunchProfile) {
    if super::termchat::is_terminal(id) {
        // a terminal agent: the definition the user approved is part of the decision
        let fp = super::termchat::gate_fingerprint(wb, id).map_or_else(|| "none".to_string(), |f| ferrum_agent::sha256::hex(&f));
        return launch_profile(id, None, &wb.agent.settings, &fp);
    }
    launch_profile(id, wb.agent.entry(id).map(|e| &e.kind), &super::settings_here(wb), &super::customize::gate_tag(wb))
}

/// [`family_and_profile`] from its inputs (also the headless routine runs: the same key).
pub fn launch_profile(id: &str, kind: Option<&ferrum_agent::registry::AgentKind>, settings: &super::settings::AgentSettings, gate_tag: &str) -> (Family, LaunchProfile) {
    let (family, how) = match kind {
        Some(ferrum_agent::registry::AgentKind::Native { bridge: ferrum_agent::bridge::BridgeKind::Claude, .. }) => {
            let l = settings.claude_options(id).limits;
            let limits = l.user_settings_only && l.no_hooks;
            // "Load this project's skills": the project's setting source is loaded too
            let family = if limits && gate_tag.split_whitespace().any(|t| t == "ps=on") { Family::ClaudeBridgeProject } else { Family::ClaudeBridge { limits } };
            // the project MCP servers the user turned on are part of the decision
            (family, format!("claude-bridge user_settings_only={} no_hooks={}{gate_tag}", l.user_settings_only, l.no_hooks))
        }
        Some(ferrum_agent::registry::AgentKind::Native { bridge: ferrum_agent::bridge::BridgeKind::Codex, .. }) => (Family::CodexBridge, "codex-bridge".to_string()),
        // `gate_tag`: the hex fingerprint of the approved definition ("term:<id> terminal <hex>")
        _ if ferrum_agent::terminal_agent::is_terminal_id(id) => (Family::Terminal, format!("terminal {gate_tag}")),
        _ if id == "claude-code" => (Family::ClaudeAdapter, "claude-adapter".to_string()),
        _ if id == "codex" => (Family::CodexAdapter, "codex-adapter".to_string()),
        _ => (Family::Other, "acp".to_string()),
    };
    (family, LaunchProfile { tag: format!("{id} {how}") })
}

/// The gate a bridge checks before the processes it starts itself.
pub fn spawn_gate(wb: &Workbench, id: &str) -> Option<Arc<SpawnGate>> {
    let root = super::root(wb)?;
    let (_, profile) = family_and_profile(wb, id);
    // a folder on a remote host is scanned by the server there (and a spawn sends the
    // accepted key along: the server checks and spawns in one step)
    Some(Arc::new(match super::hostfs::remote(wb).filter(|_| super::hostfs::folder_is_remote(wb)) {
        Some(r) => SpawnGate::with_scanner(root, profile, r.scanner()),
        None => SpawnGate::new(root, profile).with_walks(wb.agent.walks.clone()),
    }))
}

/// How this window's folder is scanned for agent configuration: here (the search for nested
/// instruction files reused from `wb.agent.walks`), or by the remote host (which reuses its
/// own).
fn scanner(wb: &Workbench) -> Arc<project_config::ScanFn> {
    scanner_for(super::hostfs::folder_is_remote(wb), super::hostfs::remote(wb).cloned(), &wb.agent.walks)
}

/// The text of a scan of a remote folder whose host channel is not open.
const NO_HOST_SCAN: &str = "this folder's agent configuration (the remote host's agent channel is not open)";

/// [`scanner`] from its inputs: a remote folder is scanned by its host only; without the host's
/// channel (a drop or a reconnect in between) the scan fails closed and nothing is walked on
/// this machine (as `snapshot_for`).
fn scanner_for(remote_folder: bool, remote: Option<Arc<super::remote::RemoteAgents>>, walks: &Arc<project_config::WalkCache>) -> Arc<project_config::ScanFn> {
    match (remote_folder, remote) {
        (true, Some(r)) => r.scanner(),
        (true, None) => Arc::new(|_: &Path, _: &LaunchProfile| ProjectConfig { failures: vec![NO_HOST_SCAN.into()], ..Default::default() }),
        (false, _) => {
            let walks = walks.clone();
            Arc::new(move |root: &Path, profile: &LaunchProfile| walks.scan(root, profile))
        }
    }
}

/// Watcher events of this machine's folder: an instruction file, a `.claude/` folder or a
/// dependency folder created, removed or renamed where Ferrum watches makes the next
/// configuration check search the folder again before it answers. (The watcher covers the
/// folders open in the explorer only; the snapshot before each message covers the rest,
/// see `poll_scans`.)
pub fn fs_events(wb: &mut Workbench, events: &[ferrum_workspace::FsEvent]) {
    if super::hostfs::folder_is_remote(wb) {
        return;
    }
    let Some(root) = super::root(wb) else { return };
    let relevant = events.iter().any(|e| {
        e.kind != ferrum_workspace::FsEventKind::Modified
            && e.path.strip_prefix(&root).is_ok_and(|r| {
                r.components().any(|c| c.as_os_str().to_str().is_some_and(project_config::is_claude_dir_name))
                    || r.file_name().and_then(|n| n.to_str()).is_some_and(|n| project_config::is_instruction_name(n) || n == "node_modules" || n == "target")
            })
    });
    if relevant {
        wb.agent.walks.forget(&root);
    }
    // A `.codex` entry of the folder created, changed or
    // removed (its name without case: Windows and macOS file systems ignore it): the folder
    // may have its own Codex configuration now, so every running Codex connection's address
    // closes until its process starts again (fail closed: also a removal; the next start scans)
    if events.iter().any(|e| e.path.strip_prefix(&root).is_ok_and(|r| r.components().next().is_some_and(|c| is_codex_name(c.as_os_str())))) {
        crate::vault::hub::codex_config_appeared(wb);
    }
}

/// Does the snapshot `snap` of this machine's folder list a nested instruction file or
/// `.claude/` folder the cached search did not find? Then the search is forgotten (the next
/// check walks again) and true is returned.
fn snapshot_misses(snap: Option<&super::remote::Snap>) -> bool {
    // (checked, and the search forgotten, by the snapshot's thread: [`local_snapshot`])
    snap.is_some_and(|s| s.local.is_some() && s.missed)
}

/// May agent `id` start a process in this folder now? Each call that passes uses one fresh
/// scan (or the user's decision about the scan just shown). `Err(GATE_PENDING…)` while the
/// scan runs or the dialog waits; the caller keeps what it wanted to send and retries after
/// the decision. `Ok(key)`: the key the start was allowed for (None: nothing to remember).
pub fn project_gate(wb: &mut Workbench, id: &str) -> Result<Option<[u8; 32]>, String> {
    if crate::features::refused(wb, crate::features::Feature::Agents, "project_gate") {
        return Err(crate::features::Feature::Agents.off_text().into());
    }
    let Some(root) = super::root(wb) else { return Ok(None) };
    if wb.agent.project.root.as_ref() != Some(&root) {
        // Another folder: nothing of the old one is carried over.
        wb.agent.project = ProjectGate { root: Some(root.clone()), ..Default::default() };
    }
    if wb.agent.project.pass_once.as_ref().is_some_and(|(a, _)| a == id)
        && let Some((_, key)) = wb.agent.project.pass_once.take()
    {
        return Ok(key);
    }
    let (family, profile) = family_and_profile(wb, id);
    let probe = claude_probe_input(wb, id);
    let decision = decision_name_for(wb, &root, id);
    let g = &mut wb.agent.project;
    let fresh = g.cfg.as_ref().is_some_and(|(a, p, _, _)| a == id && *p == profile);
    if fresh {
        let (_, _, cfg, near) = g.cfg.take().expect("cfg");
        // The scan this start uses says whether the folder has
        // its own Codex configuration: a Codex configuration item, or a `.codex` entry in the
        // folder or a parent up to the repository's root (an empty folder too, where a file could
        // appear unwatched; looked for on the scan's thread: [`codex_config_near`])
        if near || cfg.findings.iter().any(|f| f.kind == project_config::Kind::Codex) {
            crate::vault::hub::codex_config_seen(wb);
        } else {
            wb.agent.project.codex_config = false;
        }
        let g = &mut wb.agent.project;
        // a terminal agent asks on the first start in a folder even when nothing was found
        if cfg.is_empty() && !project_config::asks_when_empty(family) {
            return Ok(cfg.key);
        }
        if check_timed_out(&cfg) {
            // the check did not finish within its cap: not sent, no consent dialog (sending
            // again is the retry)
            g.force_ask = false;
            if super::termchat::is_terminal(id) {
                // a terminal agent's start ends with the sentence (`termchat::fail`); the chat
                // message or inline request waiting behind it is another agent's and goes on to
                // its own gate when this start is done with it
                return Err(TIMED_OUT_ERROR.into());
            }
            let waiting = g.queued.take().is_some();
            if wb.agent.inline.pending {
                wb.agent.inline.pending = false;
                super::inline::failed(wb, id, TIMED_OUT_ERROR);
            }
            if waiting {
                super::push_extra(wb, id, super::Extra::Error(TIMED_OUT_ERROR.into()));
                super::send::on_agent(wb, id, super::send::Event::GateFailed, None);
                wb.agent.chat_dirty = true;
            }
            return Err(TIMED_OUT_ERROR.into());
        }
        // accepted for good: no question, whatever changed since
        let review = std::mem::take(&mut g.review);
        if !review && accepted_for_good(&decisions_file(), &decision, accepted_what(id, family, &profile)) {
            g.force_ask = false;
            let key = cfg.key;
            pass_accepted(wb, id, &decision, &profile, &cfg);
            return Ok(key);
        }
        if let Some(k) = cfg.key_hex()
            && load_decision(&decision).as_deref() == Some(k.as_str())
            && !g.force_ask
        {
            return Ok(cfg.key);
        }
        if !g.asking {
            g.asking = true;
            g.asking_for = Some(id.to_string());
            g.force_ask = false;
            show_dialog(wb, root, id.to_string(), cfg);
        }
        return Err(format!("{GATE_PENDING}."));
    }
    if g.asking {
        if g.asking_for.as_deref() != Some(id) && super::termchat::is_terminal(g.asking_for.as_deref().unwrap_or("")) {
            g.waiting_live = Some(id.to_string());
        }
        return Err(format!("{GATE_PENDING}."));
    }
    if g.job.as_ref().is_some_and(|(a, _, _)| a != id && super::termchat::is_terminal(a)) {
        g.waiting_live = Some(id.to_string());
    }
    if g.job.is_none() {
        // a decision remembered from an earlier run of the app about a folder too slow to
        // search fully: this run searches the same part (else its first search would reach
        // another part in its time and ask again after every start of the app)
        if !super::hostfs::folder_is_remote(wb) && !wb.agent.walks.has(&root) {
            if load_complete(&decision) {
                // searched completely when the user accepted: the first walk of this run has
                // the cap and never adopts a bound
                wb.agent.walks.seed_complete(&root);
            } else if let Some(b) = load_bound(&decision) {
                wb.agent.walks.seed_bound(&root, b);
            }
        }
        let (tx, rx) = unbounded();
        let waker = wb.waker.clone();
        let r = root.clone();
        let p = profile.clone();
        let (scan, runner) = (scanner(wb), super::probe_runner(wb));
        // a local folder only: Codex in a remote window gets no address anyway
        let look = (!super::hostfs::folder_is_remote(wb)).then(home_dir);
        // tests: a terminal agent's scan that takes this long and then did not finish in time (a
        // debug build's scripted run only: a release binary holds no such name)
        #[cfg(debug_assertions)]
        let times_out = (wb.start.test_mode && super::termchat::is_terminal(id))
            .then(|| std::env::var("FERRUM_TEST_TERMINAL_GATE_TIMES_OUT_MS").ok().and_then(|v| v.parse::<u64>().ok()))
            .flatten();
        #[cfg(not(debug_assertions))]
        let times_out: Option<u64> = None;
        let g = &mut wb.agent.project;
        if std::thread::Builder::new()
            .name("ferrum-agent-projcfg".into())
            .spawn(move || {
                // the Claude bridge: whether the installed claude applies the launch limits
                // (cached for the dialog and the bridge; bounded, never on the UI thread)
                if let Some((program, limits)) = probe {
                    let _ = ferrum_agent::bridge::claude::limits_probe_blocking_on(&program, &limits, &*runner);
                }
                let near = look.is_some_and(|home| codex_config_near(&r, home.as_deref()));
                let mut cfg = scan(&r, &p);
                if let Some(ms) = times_out {
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    cfg.key = None;
                    cfg.walk_stopped = Some(project_config::cap_note(std::time::Duration::from_millis(ms)));
                }
                let _ = tx.send((cfg, near));
                waker();
            })
            .is_ok()
        {
            g.scans += 1;
            g.job = Some((id.to_string(), profile, rx));
        }
    }
    Err(format!("{GATE_PENDING} (checking it)."))
}

/// `.codex` without case (ASCII).
fn is_codex_name(n: &std::ffi::OsStr) -> bool {
    n.to_str().is_some_and(|n| n.eq_ignore_ascii_case(".codex"))
}

/// The user's home folder (`HOME`; `USERPROFILE` on Windows), whose `.codex` is the user's own
/// Codex configuration, never a project's.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Most folders [`codex_config_near`] looks in.
const CODEX_LOOK_DEPTH: usize = 64;

/// Is there a `.codex` entry (any kind: a folder, a file, a link; its name without case) in
/// `folder` or a parent of it, up to and including the first that holds `.git` (the repository's
/// root), else up to the file system's root? The walk stops
/// at `home` and never looks there (`~/.codex` is the user's own configuration), and after
/// [`CODEX_LOOK_DEPTH`] folders. Blocking: the scan's thread only, never the UI thread.
pub fn codex_config_near(folder: &Path, home: Option<&Path>) -> bool {
    let mut dir = Some(folder);
    for _ in 0..CODEX_LOOK_DEPTH {
        let Some(d) = dir else { break };
        if home.is_some_and(|h| d == h) {
            break;
        }
        if codex_entry_in(d) {
            return true;
        }
        if d.join(".git").symlink_metadata().is_ok() {
            break;
        }
        dir = d.parent();
    }
    false
}

/// A `.codex` entry in `d` (its name without case). A folder that cannot be listed is asked for
/// `.codex` itself; any answer but "not found" counts as one (fail closed).
fn codex_entry_in(d: &Path) -> bool {
    match std::fs::read_dir(d) {
        Ok(entries) => entries.flatten().any(|e| is_codex_name(&e.file_name())),
        Err(_) => !matches!(d.join(".codex").symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
    }
}

/// The installed `claude` and the limits to check, for the Claude bridge.
fn claude_probe_input(wb: &Workbench, id: &str) -> Option<(PathBuf, ferrum_agent::registry::LaunchLimits)> {
    let e = wb.agent.entry(id)?;
    if !matches!(e.kind, ferrum_agent::registry::AgentKind::Native { bridge: ferrum_agent::bridge::BridgeKind::Claude, .. }) {
        return None;
    }
    let program = match wb.agent.avail.get(id) {
        Some(super::Avail::Ready { program, .. }) => program.clone(),
        _ => return None,
    };
    Some((program, super::settings_here(wb).claude_options(id).limits))
}

/// The dialog in its short form: the one-line message, at most three lines that matter for
/// the decision (what Ferrum's launch limits keep out / what is loaded, what may still be
/// read, what could not be checked), one plain sentence about being asked again, and
/// behind "Show Details" every file with what it does and what this agent does with it,
/// every item that was not checked, and the full statement about the launch.
pub fn gate_summary(name: &str, family: Family, cfg: &ProjectConfig, verified: Option<bool>) -> (String, crate::modal::Summary) {
    use crate::modal::{DetailRow, Tone};
    use ferrum_agent::project_config::Use;
    let message = format!("This folder contains agent configuration that {name} may use.");
    let group = |u: Use| -> Option<(String, usize)> {
        let found: Vec<&project_config::Finding> = cfg.findings.iter().filter(|f| project_config::use_of(family, f.kind) == u).collect();
        if found.is_empty() {
            return None;
        }
        // always in the same order, whatever the files' order
        const ORDER: [&str; 7] = ["project settings", "hooks", "MCP servers", "instruction files", "commands, agents and skills", "Codex configuration", "agent files"];
        let kinds: Vec<&'static str> = ORDER.into_iter().filter(|k| found.iter().any(|f| f.kind.plain() == *k)).collect();
        Some((kinds.join(", "), found.len()))
    };
    let files = |n: usize| if n == 1 { "1 file".to_string() } else { format!("{n} files") };
    let mut bullets: Vec<(String, Tone)> = Vec::new();
    if let Some((kinds, n)) = group(Use::Applies) {
        // nothing keeps these out: the most important line
        let verb = if matches!(family, Family::CodexBridge) { "Read by" } else { "Loaded by" };
        bullets.push((format!("{verb} {name}: {kinds} ({}). They can approve actions and run commands for you.", files(n)), Tone::Warning));
    }
    if let Some((kinds, n)) = group(Use::NotLoaded) {
        bullets.push((format!("Not loaded: {kinds} ({})", files(n)), Tone::Normal));
    }
    if let Some((kinds, n)) = group(Use::May) {
        bullets.push((format!("May still be read: {kinds} ({})", files(n)), Tone::Normal));
    }
    // what could not be checked, NAMED (the first; Show Details lists every one): always one
    // of the three lines, whatever else the dialog says
    let notes = cfg.unchecked_notes();
    let unchecked: Vec<&str> = cfg.failures.iter().map(String::as_str).chain(cfg.walk_stopped.as_deref()).chain(notes.iter().map(String::as_str)).collect();
    let unchecked_line = match unchecked.as_slice() {
        [] => None,
        [one] => Some(format!("Could not check: {one}")),
        [first, rest @ ..] => Some(format!("Could not check {} items: {first}, and {} more (Show Details)", rest.len() + 1, rest.len())),
    };
    if !unchecked.is_empty() {
        bullets.truncate(2);
    } else if bullets.len() < 3
        && let Some((kinds, n)) = group(Use::OtherAgent)
    {
        bullets.push((format!("For another agent: {kinds} ({})", files(n)), Tone::Muted));
    } else if bullets.len() < 3 && !cfg.skipped.is_empty() {
        let n = cfg.skipped.len();
        bullets.push((format!("Not searched: {n} dependency or build folder{}", if n == 1 { "" } else { "s" }), Tone::Muted));
    }
    bullets.truncate(3);
    // the project's settings that apply with its setting source: from THIS scan, every one
    if matches!(family, Family::ClaudeBridgeProject) && cfg.findings.iter().any(|f| f.kind == project_config::Kind::ClaudeSettings) {
        let n = cfg.settings_effects.len();
        let cmds = cfg.settings_effects.iter().filter(|e| e.starts_with(ferrum_agent::customize::RUNS_A_COMMAND)).count();
        let line = if n == 0 {
            "The project's settings (.claude/settings.json) apply: Ferrum could not list what they set (Show Details)".to_string()
        } else {
            format!("The project's settings (.claude/settings.json) apply: {n} setting{}{} (Show Details lists every one)", if n == 1 { "" } else { "s" }, if cmds > 0 { format!(", {cmds} would run a command (Ferrum turns those off)") } else { String::new() })
        };
        bullets.insert(0, (line, Tone::Warning));
        bullets.truncate(3);
    }
    if let Some(l) = unchecked_line {
        bullets.truncate(2);
        bullets.push((l, Tone::Warning));
    }
    let closed = cfg.key.is_none();
    let footer = ASKED_ONCE;
    // ---- details: nothing the long form said is dropped
    let mut rows: Vec<DetailRow> = Vec::new();
    for f in &cfg.findings {
        let tag = match project_config::use_of(family, f.kind) {
            Use::NotLoaded => ("Not loaded", Tone::Good),
            Use::Applies => ("Loaded", Tone::Warning),
            Use::May => ("May be read", Tone::Normal),
            Use::OtherAgent => ("Another agent's", Tone::Muted),
        };
        let head = if f.outside { format!("{} (outside this folder, also read by the agent)", f.file) } else { f.file.clone() };
        rows.push(DetailRow::head(head, Some(tag)));
        for l in &f.lines {
            rows.push(DetailRow::line(l.clone(), Tone::Muted));
        }
    }
    for f in &cfg.failures {
        rows.push(DetailRow::head(f.clone(), Some(("Not checked", Tone::Warning))));
    }
    if let Some(w) = &cfg.walk_stopped {
        rows.push(DetailRow::head(w.clone(), Some(("Not checked", Tone::Warning))));
    }
    for n in &notes {
        rows.push(DetailRow::head(n.clone(), Some(("Not checked", Tone::Warning))));
    }
    if let Some((what, why)) = cfg.skipped_note() {
        let mut c = what.chars();
        let what = c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default();
        rows.push(DetailRow::head(what, Some(("Not searched", Tone::Muted))));
        rows.push(DetailRow::line(why, Tone::Muted));
    }
    if matches!(family, Family::ClaudeBridgeProject) && !cfg.settings_effects.is_empty() {
        rows.push(DetailRow::head(".claude/settings.json \u{2014} what it sets (applies with the project's setting source)", Some(("Loaded", Tone::Warning))));
        for e in &cfg.settings_effects {
            let tone = if e.starts_with(ferrum_agent::customize::RUNS_A_COMMAND) { Tone::Danger } else { Tone::Normal };
            rows.push(DetailRow::line(e.clone(), tone));
        }
    }
    rows.push(DetailRow::para(""));
    for p in agent_sentences(name, family, cfg, verified) {
        rows.push(DetailRow::para(p));
    }
    rows.push(DetailRow::para("Start the agent only if you have read these files and trust them."));
    if closed {
        rows.push(DetailRow::para("Ferrum could not check everything (the items marked Not checked)."));
    }
    rows.push(DetailRow::para(ASKED_ONCE_LONG));
    (message, crate::modal::Summary::new(bullets, footer, rows))
}

/// The paragraph of the dialog about what the agent about to start does with the found
/// items. `verified`: the probe of the installed claude (Some(true): it lists every limit).
fn agent_paragraph(name: &str, family: Family, cfg: &ProjectConfig, verified: Option<bool>) -> String {
    agent_sentences(name, family, cfg, verified).join(" ")
}

/// [`agent_paragraph`], one statement per item.
fn agent_sentences(name: &str, family: Family, cfg: &ProjectConfig, verified: Option<bool>) -> Vec<String> {
    let a = cfg.applies(family);
    let list = |v: &[String]| v.join(", ");
    let mut out = Vec::new();
    match family {
        Family::ClaudeBridge { limits: true } => {
            out.push(match verified {
                Some(true) => format!("{name} is started with Ferrum's launch limits (--setting-sources user, --strict-mcp-config, hooks off): the installed claude lists all of them."),
                _ => format!("{name} is started with Ferrum's launch limits (--setting-sources user, --strict-mcp-config, hooks off); Ferrum has not checked the installed claude yet (the bridge refuses to start one that lacks them)."),
            });
            if !a.not_loaded.is_empty() {
                out.push(format!("Not loaded because of these limits: {} (permissions, hooks, environment, MCP servers of this folder).", list(&a.not_loaded)));
            }
            if !a.may.is_empty() {
                out.push(format!("May still be read by {name} (not verified with these limits): {}. Instruction files become part of its prompt and can ask it to do anything it is allowed to.", list(&a.may)));
            }
        }
        Family::ClaudeBridgeProject => {
            out.push(format!("{name} is started with the project's setting source (--setting-sources user,project: you turned on \u{201c}Load this project's skills, commands and subagents\u{201d} for this folder), --strict-mcp-config and Ferrum's --settings with every hook off. The project's .claude/settings.json applies: its permission rules, environment, extra directories and the other settings listed (Ferrum turns off the ones that run a command: the helpers are set back to your own values, the status line and file suggestion stay off with the hooks; plugins only the project enables are turned off)."));
            if !a.applies.is_empty() {
                out.push(format!("Loaded: {}.", list(&a.applies)));
            }
            if !a.not_loaded.is_empty() {
                out.push(format!("Not loaded: {} (.claude/settings.local.json, the project's MCP servers and hooks).", list(&a.not_loaded)));
            }
            if !a.may.is_empty() {
                out.push(format!("May still be read by {name}: {}.", list(&a.may)));
            }
        }
        Family::ClaudeBridge { limits: false } => {
            out.push(format!("{name} loads this folder's settings, MCP servers and hooks (your user setting ferrum.agent.claude.projectSettings is on)."));
            if !a.applies.is_empty() {
                out.push(format!("Applies: {}.", list(&a.applies)));
            }
            if !a.may.is_empty() {
                out.push(format!("May also be read: {}.", list(&a.may)));
            }
        }
        Family::ClaudeAdapter | Family::CodexAdapter | Family::Terminal | Family::Other => {
            out.push(format!("{name} follows this configuration when it starts here: it can pre-approve actions, run hooks and start tools with your permissions. Ferrum has no launch switch to turn it off for this agent."));
            if !a.applies.is_empty() {
                out.push(format!("Applies: {}.", list(&a.applies)));
            }
            if !a.may.is_empty() {
                out.push(format!("May also be read: {}.", list(&a.may)));
            }
        }
        Family::CodexBridge => {
            out.push(format!(
                "Ferrum's Codex bridge sends its own approval and sandbox policy with every turn (the mode you pick): a project .codex/config.toml cannot widen them. Project configuration can still define MCP servers, model providers and base URLs, notification commands and the shell environment (once Codex trusts the project), and instruction files become part of {name}'s prompt."
            ));
            if !a.applies.is_empty() {
                out.push(format!("Read by {name}: {}.", list(&a.applies)));
            }
            if !a.may.is_empty() {
                out.push(format!("May also be read: {}.", list(&a.may)));
            }
        }
    }
    if !a.other_agent.is_empty() {
        out.push(format!("For another agent (not read by {name}): {}.", list(&a.other_agent)));
    }
    out
}

/// The folder's scan for agent `id`'s start came back and waits for it (a terminal agent's start
/// goes on with it: `termchat::gate_polled`).
pub fn scan_waiting(wb: &Workbench, id: &str) -> bool {
    wb.agent.project.cfg.as_ref().is_some_and(|(a, _, _, _)| a == id)
}

/// Is the folder's question (the gate's dialog) on screen for agent `id`?
pub fn asks_for(wb: &Workbench, id: &str) -> bool {
    let g = &wb.agent.project;
    g.asking && g.asking_for.as_deref() == Some(id)
}

/// May agent `id`'s start go to the gate now without waiting for another agent's scan or
/// dialog (the gate has one slot)? Its own pass, scan or job: yes. (a terminal start
/// fails with a sentence instead of waiting for a scan of its own that never comes.)
pub fn gate_free_for(wb: &Workbench, id: &str) -> bool {
    let g = &wb.agent.project;
    if super::root(wb) != g.root {
        // another folder: `project_gate` starts over
        return true;
    }
    if g.pass_once.as_ref().is_some_and(|(a, _)| a == id) || g.cfg.as_ref().is_some_and(|(a, _, _, _)| a == id) {
        return true;
    }
    !(g.job.as_ref().is_some_and(|(a, _, _)| a != id) || (g.asking && g.asking_for.as_deref() != Some(id)))
}

/// A terminal agent's start is done with the gate (passed, failed, cancelled): its own leftovers
/// are forgotten ([`ProjectGate::forget_terminal_attempt`]) and the chat message that waited
/// behind it goes on once the gate is free (`resume`: not while everything stops).
pub fn terminal_attempt_over(wb: &mut Workbench, id: &str, resume: bool) {
    wb.agent.project.forget_terminal_attempt(id);
    if resume {
        resume_waiting(wb);
    }
}

/// The chat message that waited while a terminal agent held the gate goes on (its own gate);
/// so does a live connection whose bridge asked the gate again meanwhile: its
/// scan starts now, and `poll_gate` goes on with it as for any live connection.
fn resume_waiting(wb: &mut Workbench) {
    if !wb.agent.project.busy()
        && let Some((text, blocks)) = wb.agent.project.queued.take()
    {
        super::resume(wb, text, blocks);
    }
    let inline_pending = wb.agent.inline.pending;
    let conns = &wb.agent.conns;
    if let Some(id) = wb.agent.project.take_waiting_live(inline_pending, |id| conns.get(id).is_some_and(|c| c.exited.is_none()))
        && let Ok(key) = project_gate(wb, &id)
    {
        allow_next(wb, &id, key, false);
    }
}

/// A terminal agent's first-start question about this folder:
/// asked also when the scan found nothing; the files Ferrum knows are listed,
/// each with what a terminal agent may do with it. The answer goes to `termchat::gate_answered`.
pub fn terminal_message(name: &str) -> String {
    format!("Ferrum does not know which files {name} loads from this folder. Start it only if you trust this folder's contents.")
}

fn show_terminal_dialog(wb: &mut Workbench, root: PathBuf, id: String, cfg: Arc<ProjectConfig>) {
    use crate::modal::{DetailRow, Tone};
    let name = super::termchat::agent(wb, &id).map(ferrum_agent::terminal_agent::TerminalAgent::printed).unwrap_or_else(|| format!("{} (terminal agent)", ferrum_agent::policy::reveal(&id)));
    let scratch = wb.workspace.is_some() && wb.trust.scratch;
    let mut message = terminal_message(&name);
    if scratch {
        message = format!("{message} {SCRATCH_SENTENCE}");
    }
    let mut rows: Vec<DetailRow> = Vec::new();
    for f in &cfg.findings {
        let head = if f.outside { format!("{} (outside this folder)", f.file) } else { f.file.clone() };
        rows.push(DetailRow::head(head, None));
        rows.push(DetailRow::answer(project_config::TERMINAL_MAY_RUN, Tone::Warning));
    }
    for f in cfg.failures.iter().chain(cfg.walk_stopped.iter()).cloned().chain(cfg.unchecked_notes()) {
        rows.push(DetailRow::head(f, Some(("Not checked", Tone::Warning))));
    }
    let footer = "Ferrum asks once for this folder, and again only if the agent's definition changes.";
    // the plain statement of what a terminal agent is, between the question and
    // the files (the gate's dialog shows it); the ACP gate's text is not this one
    let detail = format!("{message}\n\n{}\n\n{}", super::termchat::form::STATEMENT, cfg.summary(40));
    let (key, bound, complete) = (cfg.key, cfg.searched.clone(), untimed(&cfg));
    let r2 = root.clone();
    // the definition (fingerprint) of the start this question is shown for
    let shown_for = super::termchat::gate_fingerprint(wb, &id);
    let asked_tag = family_and_profile(wb, &id).1.tag;
    let mut m = crate::modal::Modal::new(&message, &detail, &["Start", "Cancel"], 1, move |wb, cx, choice| {
        wb.agent.project.asking = false;
        if super::root(wb).as_ref() != Some(&r2) {
            return;
        }
        if choice == 0 {
            let name = decision_name_for(wb, &r2, &id);
            let stored = key.map_or(Ok(()), |k| store_decision(&name, &ferrum_agent::sha256::hex(&k), bound.as_ref(), complete));
            // (the definition the question was shown for, not one edited meanwhile)
            if let Err(e) = stored.and_then(|()| accept_for_good(&decisions_file(), &name, &asked_tag)).and_then(|()| match &key {
                Some(k) => seen(&decisions_file(), &name, &asked_tag, &ferrum_agent::sha256::hex(k)).map(|_| ()),
                None => Ok(()),
            }) {
                wb.notify(Level::Warning, &format!("The decision could not be saved ({e}); Ferrum asks again next time."));
            }
            // the start that waits for this answer passes the gate once (it resolves the program
            // again and compares it with what the first-run dialog showed before anything runs);
            // with no start waiting any more (withdrawn while this dialog stayed) nothing is kept,
            // nor for a start of another definition than the one this question was shown for
            if super::termchat::gate_waits(wb, &id) && shown_for.is_some() && super::termchat::gate_fingerprint(wb, &id) == shown_for {
                wb.agent.project.pass_once = Some((id.clone(), key));
            }
            super::termchat::gate_answered(wb, cx, &id, true);
        } else {
            // this start's own leftovers only: a chat message that waits stays
            wb.agent.project.forget_terminal_attempt(&id);
            super::termchat::gate_answered(wb, cx, &id, false);
        }
        // a chat message that waited behind this question goes on to its own gate
        resume_waiting(wb);
        wb.agent.chat_dirty = true;
    });
    if !rows.is_empty() {
        // a dialog with a list paints the list, not the detail: the statement
        // is its first row
        rows.insert(0, DetailRow::para(super::termchat::form::STATEMENT.to_string()));
        let mut s = crate::modal::Summary::new(Vec::new(), footer, rows);
        s.expanded = true;
        m = m.with_summary(s);
    }
    wb.show_modal(m.with_tag(GATE_DIALOG).for_folder(root));
}

fn show_dialog(wb: &mut Workbench, root: PathBuf, id: String, cfg: Arc<ProjectConfig>) {
    wb.agent.project.dialogs += 1;
    if matches!(family_and_profile(wb, &id).0, Family::Terminal) {
        return show_terminal_dialog(wb, root, id, cfg);
    }
    let name = wb.agent.display_name(&id);
    let (family, _) = family_and_profile(wb, &id);
    let runner = super::probe_runner(wb);
    let probe = claude_probe_input(wb, &id).and_then(|(program, limits)| ferrum_agent::bridge::claude::limits_probe_cached_on(&program, &limits, &*runner));
    if let Some(Err(text)) = probe {
        // The bridge will refuse to start this claude: say so instead of offering a start.
        let detail = format!("{}\n\n{}", cfg.summary(30), ferrum_agent::policy::reveal_text(&text));
        let r2 = root.clone();
        let sel = id.clone();
        let m = crate::modal::Modal::new(&format!("{name} cannot be started with Ferrum's launch limits"), &detail, &["OK"], 0, move |wb, _cx, _| {
            wb.agent.project.asking = false;
            if super::root(wb).as_ref() != Some(&r2) {
                return;
            }
            let waiting = wb.agent.project.queued.take().is_some();
            if wb.agent.inline.pending {
                wb.agent.inline.pending = false;
                super::inline::failed(wb, &sel, "Not started: the installed claude does not support Ferrum's launch limits.");
            }
            let name = wb.agent.display_name(&sel);
            let back = if waiting { " Your message was not sent and is back in the message box." } else { "" };
            super::push_extra(wb, &sel, super::Extra::Notice(format!("{name} was not started: the installed version does not support the limits Ferrum starts it with.{back}")));
            super::send::on_agent(wb, &sel, super::send::Event::GateFailed, None);
            wb.agent.chat_dirty = true;
        })
        .for_folder(root);
        wb.show_modal(m);
        return;
    }
    let verified = probe.map(|r| r.is_ok());
    let tail = if cfg.key.is_none() { format!("Ferrum could not check everything (see \u{201c}Not checked\u{201d}). {ASKED_ONCE_LONG}") } else { ASKED_ONCE_LONG.to_string() };
    // the exact program Ferrum starts (as resolved at detection; a remote host re-resolves
    // it at the spawn and refuses another one)
    let program = match wb.agent.avail.get(&id) {
        Some(super::Avail::Ready { program, .. }) => format!("Ferrum starts: {}{}", program.display(), if super::hostfs::folder_is_remote(wb) { format!(" (in {})", wb.host.label()) } else { String::new() }),
        _ => String::new(),
    };
    // a scratch folder starts empty: what is there was written during this chat
    let scratch = wb.workspace.is_some() && wb.trust.scratch;
    let detail = format!(
        "{}{}\n\n{}\n\nStart the agent only if you have read these files and trust them. {tail}{}{program}",
        if scratch { format!("{SCRATCH_SENTENCE}\n\n") } else { String::new() },
        cfg.summary(40),
        agent_paragraph(&name, family, &cfg, verified),
        if program.is_empty() { "" } else { "\n\n" }
    );
    let key = cfg.key;
    let bound = cfg.searched.clone();
    let complete = untimed(&cfg);
    let r2 = root.clone();
    let (mut message, mut summary) = gate_summary(&name, family, &cfg, verified);
    if scratch {
        message = format!("{message} {SCRATCH_SENTENCE}");
    }
    if matches!(family, Family::ClaudeBridge { limits: true } | Family::ClaudeBridgeProject)
        && let Some(l) = super::customize::gate_line(wb)
    {
        summary.details.push(crate::modal::DetailRow::para(l.clone()));
        if summary.bullets.len() < 3 {
            summary.bullets.push((l, crate::modal::Tone::Normal));
        }
    }
    if matches!(family, Family::ClaudeBridge { limits: true } | Family::ClaudeBridgeProject)
        && let Some(l) = super::customize::instructions_line(wb)
    {
        summary.details.push(crate::modal::DetailRow::para(l.clone()));
        if summary.bullets.len() < 3 {
            summary.bullets.push((l, crate::modal::Tone::Normal));
        }
    }
    if !program.is_empty() {
        summary.details.push(crate::modal::DetailRow::para(program.clone()));
    }
    let m = crate::modal::Modal::new(
        &message,
        &detail,
        &["Start Agent", "Cancel"],
        1,
        move |wb, cx, choice| {
            wb.agent.project.asking = false;
            if super::root(wb).as_ref() != Some(&r2) {
                return;
            }
            let sel = id.clone();
            if choice == 0 {
                let name = decision_name(wb, &r2);
                let stored = key.map_or(Ok(()), |k| store_decision(&name, &ferrum_agent::sha256::hex(&k), bound.as_ref(), complete));
                let (family, profile) = family_and_profile(wb, &id);
                if let Err(e) = stored.and_then(|()| accept_for_good(&decisions_file(), &name, accepted_what(&id, family, &profile))).and_then(|()| match &key {
                    Some(k) => seen(&decisions_file(), &name, &profile.tag, &ferrum_agent::sha256::hex(k)).map(|_| ()),
                    None => Ok(()),
                }) {
                    wb.notify(Level::Warning, &format!("The decision could not be saved ({e}); Ferrum asks again next time."));
                }
                // The decision is for what waits for it: the message (or the inline request).
                // A remembered key also serves the live agent's next process (every start
                // compares a fresh scan with it). A decision that cannot be remembered (the
                // scan failed closed) covers the one process start and the one message that
                // waited for it: with no message waiting any more it is not kept at all.
                let queued = wb.agent.project.queued.take();
                let live = wb.agent.conns.get(&id).is_some_and(|c| c.exited.is_none());
                let waits = queued.is_some() || wb.agent.inline.pending;
                if waits || (live && key.is_some()) {
                    allow_next(wb, &id, key, waits);
                }
                if let Some((text, blocks)) = queued {
                    super::resume(wb, text, blocks);
                }
            } else {
                let waiting = wb.agent.project.queued.take().is_some();
                if wb.agent.inline.pending {
                    wb.agent.inline.pending = false;
                    super::inline::failed(wb, &sel, "Not started: you cancelled because of this folder's agent configuration.");
                }
                let name = wb.agent.display_name(&sel);
                let back = if waiting { " Your message was not sent and is back in the message box." } else { "" };
                super::push_extra(wb, &sel, super::Extra::Notice(format!("{name} was not started: you chose Cancel.{back}")));
                super::send::on_agent(wb, &sel, super::send::Event::GateDeclined, None);
            }
            wb.agent.chat_dirty = true;
            let _ = cx;
        },
    )
    .with_summary(summary)
    .with_tag(GATE_DIALOG)
    .for_folder(root);
    wb.show_modal(m);
}

/// The dialog's plain sentence about later starts, and the same in full for the details.
pub const ASKED_ONCE: &str = "Ferrum asks once for this folder, not again when these files change.";
pub const ASKED_ONCE_LONG: &str = "Ferrum asks once for this folder. Later starts go on without a question, also when these files change or another agent is used here; the chat then says that they changed. To be asked again, remove the folder's trust with \u{201c}Workspaces: Manage Workspace Trust\u{201d}.";

/// The extra sentence of the dialog in a scratch folder.
pub const SCRATCH_SENTENCE: &str = "This is a scratch folder of Ferrum: these files were written during this chat.";

/// The tag of the project-configuration dialog.
pub const GATE_DIALOG: &str = "agent-project-config";

/// The message the project-configuration dialog was for is gone (Stop, the agent's exit
/// during the start, a trust change): the dialog has nothing left to authorise and closes
/// WITHOUT running its callback (no decision is made). Not while an inline request still
/// waits for it. Returns whether a dialog was withdrawn.
pub fn withdraw_dialog(wb: &mut Workbench) -> bool {
    if wb.agent.inline.pending {
        return false;
    }
    remove_gate_dialog(wb)
}

/// A terminal agent's question about this folder goes without a decision (its start was
/// withdrawn or stopped): unlike [`withdraw_dialog`], also while an inline request waits, which
/// waits for the gate's slot and not for this question. Nothing when the
/// question up is not a terminal agent's.
pub fn withdraw_terminal_dialog(wb: &mut Workbench) -> bool {
    let g = &wb.agent.project;
    if !(g.asking && g.asking_for.as_deref().is_some_and(super::termchat::is_terminal)) {
        return false;
    }
    remove_gate_dialog(wb)
}

/// The gate's dialog closes (or leaves the queue) without its callback.
fn remove_gate_dialog(wb: &mut Workbench) -> bool {
    let tagged = |m: &crate::modal::Modal| m.tag == Some(GATE_DIALOG);
    let before = wb.modal_queue.len();
    wb.modal_queue.retain(|m| !tagged(m));
    let mut gone = before != wb.modal_queue.len();
    if wb.modal.as_ref().is_some_and(tagged) {
        wb.modal = None;
        gone = true;
        if let Some(next) = wb.modal_queue.pop_front() {
            wb.set_front_modal(next);
        }
    }
    if gone {
        wb.agent.project.asking = false;
        wb.agent.project.withdrawn += 1;
    }
    gone
}

/// A bridge refused to start a process because the configuration changed since the user
/// accepted it (`project_config::GATE_CHANGED`): scan again and ask; `queued` is sent after
/// the user's decision.
pub fn regate(wb: &mut Workbench, id: &str, queued: Option<(String, Vec<Value>)>) {
    // A refusal right after a decision: the user is asked (also when the fresh scan matches
    // the remembered decision). A second refusal in a row is given up: the chat returns to
    // idle with the message back in the box and says why — never a refusal loop.
    // In a folder accepted for good nobody is asked: files that change while the agent starts
    // (a clone that is still running) get a few more tries.
    let accepted = is_accepted(wb, id);
    let g = &mut wb.agent.project;
    g.refusals += 1;
    if g.refusals > if accepted { 4 } else { 1 } {
        g.refusals = 0;
        g.force_ask = false;
        g.gave_up += 1;
        g.forget_attempt();
        let profile = wb.agent.gates.get(id).map(|g| g.profile().tag).unwrap_or_default();
        log::warn!("the configuration check refused {id} twice in a row (profile `{profile}`); giving up");
        let name = wb.agent.display_name(id);
        super::push_extra(
            wb,
            id,
            super::Extra::Error(format!(
                "{name} was not started: the check right before the start did not match the configuration you accepted, again. Your message was not sent and is back in the message box. Send it again to retry."
            )),
        );
        super::send::on_agent(wb, id, super::send::Event::StartFailed, Some(super::NOT_SENT.into()));
        if wb.agent.inline.pending {
            super::inline::failed(wb, id, "Not started: this folder's agent configuration changed just now. Send again.");
        }
        return;
    }
    wb.agent.project.force_ask = true;
    if queued.is_some() {
        wb.agent.project.queued = queued;
        // the message waits for the question again
        super::send::on_agent(wb, id, super::send::Event::ConfigChanged, None);
    }
    wb.agent.project.cfg = None;
    let _ = project_gate(wb, id);
}

/// The start (or, for a live connection, the bridge's next process) the user's decision /
/// the fresh scan was for may go ahead once.
/// `for_message`: a message (or inline request) waits for this decision: an unremembered
/// decision may then be used once (by the start, and by the check before that message).
fn allow_next(wb: &mut Workbench, id: &str, key: Option<[u8; 32]>, for_message: bool) {
    wb.agent.project.gate_passed(id);
    if wb.agent.conns.get(id).is_some_and(|c| c.exited.is_none()) {
        // the profile the decision's scan used (`project_gate` scanned with it): every check
        // of the connection compares with the same inputs from now on
        let (_, profile) = family_and_profile(wb, id);
        if let Some(g) = wb.agent.gates.get(id) {
            g.accept_for(key, for_message, profile);
        }
    } else {
        wb.agent.project.pass_once = Some((id.to_string(), key));
    }
}

/// A check of the folder runs for agent `id`.
pub(super) fn checking(wb: &Workbench, id: &str) -> bool {
    wb.agent.project.job.as_ref().is_some_and(|(i, _, _)| i == id)
}

/// Poll the scan job (called on every agent wake).
pub fn poll_gate(wb: &mut Workbench) {
    let Some((_, _, rx)) = &wb.agent.project.job else { return };
    let Ok((cfg, near)) = rx.try_recv() else { return };
    let (id, profile, _) = wb.agent.project.job.take().expect("job");
    wb.agent.project.cfg = Some((id.clone(), profile, Arc::new(cfg), near));
    if super::termchat::is_terminal(&id) {
        // a terminal agent's start goes on with it (`termchat::gate_polled`); a chat message that
        // waited behind it goes on when that start is done with the gate
        wb.agent.chat_dirty = true;
        return;
    }
    // continue what waited: the queued chat message, a connection whose bridge asked again
    // (the inline request retries itself on this wake, see `inline::poll`)
    let live = wb.agent.conns.get(&id).is_some_and(|c| c.exited.is_none());
    // (in a folder accepted for good nobody is asked, so an inline request of a live connection
    // is let through here)
    let inline = wb.agent.inline.pending;
    if (wb.agent.project.queued.is_some() || (live && (!inline || is_accepted(wb, &id))))
        && let Ok(key) = project_gate(wb, &id)
    {
        let waits = wb.agent.project.queued.is_some() || inline;
        allow_next(wb, &id, key, waits);
        if let Some((text, blocks)) = wb.agent.project.queued.take() {
            super::resume(wb, text, blocks);
        }
    }
    wb.agent.chat_dirty = true;
}

// ---------------------------------------------------------------- turn manifests

enum Job {
    Before,
    After(String, TurnId),
}

/// (agent, purpose, the check's result) of a `session/new` waiting for the gate.
type SessionGate = (String, ferrum_agent::runtime::Purpose, Receiver<Result<(), String>>);

/// A snapshot and, for an after-snapshot, the differences from the turn's before-snapshot
/// (computed off the UI thread: here for a local folder, by the server for a remote one).
/// `Err`: the remote host did not answer.
type SnapResult = super::remote::SnapResult;

#[derive(Default)]
pub struct TurnScans {
    job: Option<(Job, Receiver<SnapResult>)>,
    /// The prompt waiting for its "before" snapshot: (conn, session, text, blocks).
    pending: Option<(String, String, String, Vec<Value>)>,
    before: BTreeMap<(String, TurnId), super::remote::Snap>,
    /// Turns that ended: (conn, turn, when the after-snapshot is due).
    due: Vec<(String, TurnId, u64)>,
    /// Claude bridge: the project-configuration check before the pending prompt (a prompt
    /// can start a `claude` process: resume after an exit or an eviction).
    gate: Option<Receiver<Result<(), String>>>,
    /// The Claude Code ACP adapter: the project-configuration check before a `session/new`
    /// (the adapter starts one `claude` per session, out of Ferrum's sight):
    /// (agent, purpose, the check's result).
    session_gate: Option<SessionGate>,
    /// Raw differences per turn (filtered against attribution when read).
    pub results: BTreeMap<(String, TurnId), (Vec<Diff>, bool)>,
    /// The before-snapshot of the pending prompt, held while the configuration check runs
    /// again because the snapshot listed a nested instruction file the check had not seen.
    held: Option<super::remote::Snap>,
    /// The pending prompt's check already ran again (once per prompt).
    rechecked: bool,
    /// Checks run again because a snapshot listed a new nested instruction file (tests).
    pub rechecks: u64,
    /// This machine's folder: its snapshots, each updated from the previous one with the
    /// changes the file system reported (one walk of the folder, not one per message).
    tracker: Option<Arc<std::sync::Mutex<manifest::Tracker>>>,
    /// A walk started by typing in the chat runs (at most one).
    warming: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The last complete snapshot of this machine's folder (see [`Recent`]).
    recent: Recent,
    /// The before-snapshot of the pending prompt, ready without a walk (see `send_prompt`).
    ready_before: Option<super::remote::Snap>,
    /// Turns whose Review compares with a snapshot that may include changes made between
    /// turns (a folder whose changes the file system does not report).
    pub approx: BTreeSet<(String, TurnId)>,
    /// The remote host's snapshot started by typing (its slot is forgotten with the next one).
    pub(super) warmed_remote: bool,
}

impl TurnScans {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// A `session/new` waits for its configuration check (the Claude Code adapter).
    pub fn session_gate_busy(&self) -> bool {
        self.session_gate.is_some()
    }

    /// The prompt of `agent` that waited for its snapshot / check is given up: nothing is
    /// sent when they finish.
    pub fn forget_prompt(&mut self, agent: &str) {
        if self.pending.as_ref().is_some_and(|p| p.0 == agent) {
            self.pending = None;
            self.gate = None;
            self.held = None;
            self.ready_before = None;
        }
    }
}

/// Does a `session/new` of agent `id` start a process Ferrum does not see? The Claude Code
/// ACP adapter (the hidden fallback, `ferrum.agent.claude.transport: "acp-adapter"`) starts
/// one `claude` per session itself. (Ferrum's Claude bridge checks the gate right before each
/// of its own spawns; Codex, bridge or adapter, runs one process per connection.)
pub fn sessions_start_processes(wb: &Workbench, id: &str) -> bool {
    matches!(family_and_profile(wb, id).0, Family::ClaudeAdapter)
}

/// Open a session of `id` for `purpose`: for an agent whose sessions start processes
/// ([`sessions_start_processes`]) after a fresh project-configuration check (a background
/// thread; the session is opened on the wake that brings the result, or the user is asked
/// again). `Ok(())`: opened or on its way (the caller marks it as being created).
pub fn new_session(wb: &mut Workbench, id: &str, purpose: ferrum_agent::runtime::Purpose) -> Result<(), String> {
    if crate::features::refused(wb, crate::features::Feature::Agents, "new_session") {
        return Err(crate::features::Feature::Agents.off_text().into());
    }
    let Some(root) = super::root(wb) else { return Err("no folder".into()) };
    if sessions_start_processes(wb, id)
        && let Some(g) = wb.agent.gates.get(id).cloned()
    {
        if wb.agent.scans.session_gate.is_some() {
            return Err("The agent is still starting. Try again in a moment.".into());
        }
        let (tx, rx) = unbounded();
        let waker = wb.waker.clone();
        std::thread::Builder::new()
            .name("ferrum-agent-projcfg".into())
            .spawn(move || {
                let _ = tx.send(g.check());
                waker();
            })
            .map_err(|e| e.to_string())?;
        wb.agent.scans.session_gate = Some((id.to_string(), purpose, rx));
        return Ok(());
    }
    // a past chat opened from the history resumes (`session/resume`) instead
    super::history::open_session(wb, id, &root, purpose)
}

/// The check before an adapter's `session/new` finished: open the session, or ask again.
fn poll_session_gate(wb: &mut Workbench) {
    let Some((_, _, rx)) = &wb.agent.scans.session_gate else { return };
    let r = match rx.try_recv() {
        Ok(r) => r,
        Err(crossbeam_channel::TryRecvError::Empty) => return,
        Err(_) => Err("the project-configuration check did not finish".into()),
    };
    let (id, purpose, _) = wb.agent.scans.session_gate.take().expect("session gate");
    let inline = purpose == ferrum_agent::runtime::Purpose::InlineEdit;
    let opened: Result<(), String> = match r {
        Ok(()) => match super::root(wb) {
            Some(root) => super::history::open_session(wb, &id, &root, purpose),
            None => Err("no folder".into()),
        },
        Err(e) => {
            // never a session (a process) for a configuration the user did not accept
            let queued = wb.agent.conns.get_mut(&id).and_then(|c| {
                c.creating_session = false;
                c.creating_inline = false;
                c.queued.take()
            });
            log::info!("session/new of {id} refused by the configuration gate: {e}");
            let name = wb.agent.display_name(&id);
            super::push_extra(wb, &id, super::Extra::Notice(format!("This folder's agent configuration is not the one you accepted, so Ferrum asks you again before it starts {name}.")));
            if inline {
                super::inline::failed(wb, &id, "Not started: this folder's agent configuration changed. Send again to review it.");
            }
            regate(wb, &id, queued);
            return;
        }
    };
    open_failed(wb, &id, purpose, opened);
}

/// A session that waited for a remote window's Vault relay (`vault::endpoint::settle`) is asked
/// for now, as the check above would have asked for it.
pub(crate) fn open_waited(wb: &mut Workbench, id: &str, purpose: ferrum_agent::runtime::Purpose) {
    let opened = match super::root(wb) {
        Some(root) => super::history::open_session(wb, id, &root, purpose),
        None => Err("no folder".into()),
    };
    open_failed(wb, id, purpose, opened);
}

/// A session that could not be asked for: the chat says why, and a message that waited for it
/// comes back.
fn open_failed(wb: &mut Workbench, id: &str, purpose: ferrum_agent::runtime::Purpose, opened: Result<(), String>) {
    let inline = purpose == ferrum_agent::runtime::Purpose::InlineEdit;
    if let Err(e) = opened
        && let Some(c) = wb.agent.conns.get_mut(id)
    {
        c.creating_session = false;
        c.creating_inline = false;
        let waiting = !inline && c.queued.take().is_some();
        if inline {
            super::inline::failed(wb, id, &e);
        }
        super::push_extra(wb, id, super::Extra::Error(e));
        if waiting {
            super::send::on_agent(wb, id, super::send::Event::StartFailed, Some(super::NOT_SENT.into()));
        }
    }
    wb.agent.chat_dirty = true;
}

/// The snapshot tracker of this machine's folder `root` (made on first use; another folder
/// gets a new one).
fn tracker(wb: &mut Workbench, root: &Path) -> Arc<std::sync::Mutex<manifest::Tracker>> {
    if let Some(t) = &wb.agent.scans.tracker
        && t.try_lock().map_or(true, |t| t.root() == root)
    {
        // (a snapshot in progress holds it: it is this folder's, the folder's state is
        // reset with every folder switch)
        return t.clone();
    }
    // tests (a debug build's scripted run only; a release binary holds
    // neither name): a lowered entry bound (a folder "larger than the snapshot bound"), and a file
    // system that reports no change and walks slowly (a WSL share)
    #[cfg(debug_assertions)]
    let (bound, walk_ms) = {
        let test = |name: &str| wb.start.test_mode.then(|| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok())).flatten();
        (test("FERRUM_TEST_SNAPSHOT_MAX_ENTRIES").map(|v| v as usize), test("FERRUM_TEST_UNWATCHED_WALK_MS"))
    };
    #[cfg(not(debug_assertions))]
    let (bound, walk_ms): (Option<usize>, Option<u64>) = (None, None);
    let mut tr = manifest::Tracker::new(root, bound.unwrap_or(manifest::MAX_ENTRIES));
    if let Some(ms) = walk_ms {
        tr = tr.unwatched_for_test(std::time::Duration::from_millis(ms));
    }
    let t = Arc::new(std::sync::Mutex::new(tr));
    wb.agent.scans.tracker = Some(t.clone());
    *wb.agent.scans.recent.lock().unwrap_or_else(|e| e.into_inner()) = None;
    t
}

/// This machine's folder, now (see [`manifest::Tracker`]); with `before`, the differences
/// from it. The nested-instruction-file check of the configuration gate looks at what the
/// snapshot recorded anew (everything after a walk). BLOCKING.
fn local_snapshot(tracker: &std::sync::Mutex<manifest::Tracker>, walks: &project_config::WalkCache, before: Option<super::remote::Snap>, recent: &Recent) -> SnapResult {
    let mut t = tracker.lock().unwrap_or_else(|e| e.into_inner());
    let taken = t.snapshot();
    let m = taken.manifest;
    let root = t.root().to_path_buf();
    let missed = match &taken.fresh {
        Some(fresh) => walks.misses(&root, fresh.iter().filter_map(|p| m.entries.get(p).map(|s| (p.as_path(), s.kind == 'd')))),
        None => walks.misses(&root, m.entries.iter().map(|(p, s)| (p.as_path(), s.kind == 'd'))),
    };
    if missed {
        walks.forget(&root);
    }
    let d = before.and_then(|b| b.local).map(|b| (t.diff(&b, &m), b.truncated || m.truncated));
    let unwatched = t.unwatched();
    drop(t);
    *recent.lock().unwrap_or_else(|e| e.into_inner()) = Some((m.clone(), unwatched));
    Ok((super::remote::Snap { truncated: m.truncated, local: Some(m), slot: None, host: 0, missed, approx: false }, d))
}

/// The user types in the chat: when the next message's snapshot would walk the whole
/// folder (none taken yet, or the file system's change reports were lost), the walk starts
/// now, off the UI thread, so the message does not wait for it. Started by typing only
/// (never by a timer); at most one at a time; nothing when no walk is due.
pub fn warm(wb: &mut Workbench) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "warm") {
        return;
    }
    if wb.agent.scans.pending.is_some() || wb.agent.scans.job.is_some() || wb.agent.scans.warming.as_ref().is_some_and(|w| w.load(std::sync::atomic::Ordering::Acquire)) {
        return;
    }
    let Some(root) = super::root(wb) else { return };
    if super::hostfs::folder_is_remote(wb) {
        // the server keeps its own tracker: its first walk starts now
        if wb.agent.scans.warmed_remote {
            return;
        }
        let Some(r) = super::hostfs::remote(wb).cloned() else { return };
        wb.agent.scans.warmed_remote = true;
        let _ = std::thread::Builder::new().name("ferrum-agent-scan".into()).spawn(move || r.warm());
        return;
    }
    let t = tracker(wb, &root);
    let due = t.try_lock().is_ok_and(|t| t.walk_due());
    if !due {
        return;
    }
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    wb.agent.scans.warming = Some(flag.clone());
    let recent = wb.agent.scans.recent.clone();
    let _ = std::thread::Builder::new().name("ferrum-agent-scan".into()).spawn(move || {
        let mut tr = t.lock().unwrap_or_else(|e| e.into_inner());
        let m = tr.snapshot().manifest;
        let unwatched = tr.unwatched();
        drop(tr);
        *recent.lock().unwrap_or_else(|e| e.into_inner()) = Some((m, unwatched));
        flag.store(false, std::sync::atomic::Ordering::Release);
    });
}

/// Folder snapshots of this machine's folder (tests, diagnostics): walks of the whole
/// folder, updates from reported changes, the last one's wall time and paths read, whether
/// the file system reports changes. `None` while a snapshot runs.
pub fn snapshot_stats(wb: &Workbench) -> Value {
    match wb.agent.scans.tracker.as_ref().map(|t| t.try_lock()) {
        Some(Ok(t)) => json!({"walks": t.walks, "updates": t.updates, "lastUs": t.last_us, "lastPaths": t.last_paths, "watched": t.watched()}),
        Some(Err(_)) => Value::Null,
        None => json!({"walks": 0, "updates": 0}),
    }
}

fn spawn_snapshot(wb: &mut Workbench, job: Job) {
    if crate::features::refused(wb, crate::features::Feature::Agents, "spawn_snapshot") {
        return;
    }
    let before = match &job {
        Job::After(c, t) => wb.agent.scans.before.get(&(c.clone(), *t)).cloned(),
        Job::Before => None,
    };
    if let Some(rx) = snapshot_for(wb, before, false) {
        wb.agent.scans.job = Some((job, rx));
    }
}

/// A snapshot of the window's folder on its own thread (`ferrum-agent-scan`), from the folder's
/// tracker (this machine) or the server (a remote host); with `before`, also the differences
/// from it. The caller polls the receiver on the wake the thread sends. Used by the turns'
/// snapshots ([`spawn_snapshot`]) and by a terminal chat's Review (`termchat::review`); `None`:
/// no folder, or no thread.
pub(crate) fn snapshot_for(wb: &mut Workbench, before: Option<super::remote::Snap>, keep_before: bool) -> Option<Receiver<SnapResult>> {
    let root = super::root(wb)?;
    // the folder is walked where it is: on this machine, or by the server of the remote host
    let remote = super::hostfs::remote(wb).filter(|_| super::hostfs::folder_is_remote(wb)).cloned();
    // a remote folder is never walked here: without its host's channel the snapshot
    // fails (fail closed; a remote start opens the channel before it asks)
    let local = (remote.is_none() && !super::hostfs::folder_is_remote(wb)).then(|| tracker(wb, &root));
    let walks = wb.agent.walks.clone();
    let recent = wb.agent.scans.recent.clone();
    // tests (a debug build's scripted run only; a release binary holds no
    // such name): every snapshot of this machine's folder reports a missed control entry
    #[cfg(debug_assertions)]
    let force_missed = wb.start.test_mode && std::env::var_os("FERRUM_TEST_SNAPSHOT_MISSED").is_some();
    #[cfg(not(debug_assertions))]
    let force_missed = false;
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    std::thread::Builder::new()
        .name("ferrum-agent-scan".into())
        .spawn(move || {
            let r: SnapResult = match (remote, local) {
                (Some(r), _) => r.snapshot(before.as_ref(), keep_before),
                // the test hook above
                (None, Some(t)) => local_snapshot(&t, &walks, before, &recent).map(|(mut s, d)| {
                    s.missed |= force_missed;
                    (s, d)
                }),
                (None, None) => Err("no folder".into()),
            };
            let _ = tx.send(r);
            waker();
        })
        .ok()
        .map(|_| rx)
}

/// The last complete snapshot of a folder whose changes the file system does not report (a WSL
/// share, a network drive), as a "before" snapshot that costs no walk: what a message does there
/// (see [`send_prompt`]), and what a terminal chat's start does, so neither waits for a walk of
/// 22-45 s. `None`: the file system reports changes (a snapshot is cheap) or none was taken.
pub(crate) fn ready_before_snapshot(wb: &Workbench) -> Option<super::remote::Snap> {
    unwatched_recent(wb).map(|m| super::remote::Snap { truncated: m.truncated, local: Some(m), slot: None, host: 0, missed: false, approx: true })
}

/// The last complete snapshot of this machine's folder and whether its file system reports
/// changes (`true`: it does not, every snapshot walks the whole folder).
pub(crate) type Recent = Arc<std::sync::Mutex<Option<(Arc<manifest::Manifest>, bool)>>>;

/// The last complete snapshot of this machine's folder when its file system does not report
/// changes (see [`send_prompt`]).
fn unwatched_recent(wb: &Workbench) -> Option<Arc<manifest::Manifest>> {
    if super::hostfs::folder_is_remote(wb) {
        return None;
    }
    let root = super::root(wb)?;
    let r = wb.agent.scans.recent.lock().unwrap_or_else(|e| e.into_inner());
    r.as_ref().filter(|(m, unwatched)| *unwatched && m.entries.keys().next().is_none_or(|p| p.starts_with(&root))).map(|(m, _)| m.clone())
}

/// Send a chat prompt once the folder's "before" snapshot exists (the snapshot runs on a
/// background thread; the prompt waits for it so nothing the agent does can precede it).
pub fn send_prompt(wb: &mut Workbench, id: &str, session: &str, text: String, blocks: Vec<Value>) -> Result<(), String> {
    if super::root(wb).is_none() {
        return super::prompt_now(wb, id, session, &text, blocks, None);
    }
    if wb.agent.scans.pending.is_some() {
        return Err(super::send::BUSY.into());
    }
    wb.agent.scans.pending = Some((id.to_string(), session.to_string(), text, blocks));
    wb.agent.scans.rechecked = false;
    if let Some(old) = wb.agent.scans.held.take() {
        release_snap(wb, &old);
    }
    prompt_check(wb, id);
    if let Some(m) = unwatched_recent(wb) {
        // A folder whose changes the file system does not report (a WSL share, a network
        // drive): every snapshot walks the whole folder (measured on a large monorepo
        // through `\\wsl.localhost`: 22-45 s for 179 000 entries). The message never waits
        // for that walk: its before-snapshot is the last complete one (Review may then also
        // list what changed between the turns, and says so). A walk of the previous turn
        // that is still due or running overlaps this turn: that turn is approximate too.
        if let Some((c, t, _)) = wb.agent.scans.due.first().cloned() {
            wb.agent.scans.approx.insert((c, t));
        }
        if let Some((Job::After(c, t), _)) = &wb.agent.scans.job {
            wb.agent.scans.approx.insert((c.clone(), *t));
        }
        wb.agent.scans.ready_before = Some(super::remote::Snap { truncated: m.truncated, local: Some(m), slot: None, host: 0, missed: false, approx: true });
        (wb.waker)();
    } else if wb.agent.scans.job.is_none() {
        // an after-snapshot still due serves as this prompt's before-snapshot too
        match wb.agent.scans.due.first().cloned() {
            Some((c, t, _)) => {
                wb.agent.scans.due.remove(0);
                spawn_snapshot(wb, Job::After(c, t));
            }
            None => spawn_snapshot(wb, Job::Before),
        }
    }
    wb.agent.chat_dirty = true;
    Ok(())
}

/// The configuration check before a prompt of `id` (background thread; `poll_scans` reads
/// the result). Returns whether one runs.
fn prompt_check(wb: &mut Workbench, id: &str) -> bool {
    if crate::features::refused(wb, crate::features::Feature::Agents, "prompt_check") {
        return false;
    }
    // Claude Code (bridge or adapter): a prompt can start a `claude` process (a resume)
    let claude = sessions_start_processes(wb, id) || wb.agent.entry(id).is_some_and(|e| matches!(e.kind, ferrum_agent::registry::AgentKind::Native { bridge: ferrum_agent::bridge::BridgeKind::Claude, .. }));
    let Some(g) = wb.agent.gates.get(id).cloned().filter(|_| claude) else { return false };
    let (tx, rx) = unbounded();
    let waker = wb.waker.clone();
    let ok = std::thread::Builder::new()
        .name("ferrum-agent-projcfg".into())
        .spawn(move || {
            // `peek`: whether this prompt starts a process is the bridge's call, which
            // checks again right before the spawn (a once-only decision is kept for it)
            let _ = tx.send(g.peek());
            waker();
        })
        .is_ok();
    if ok {
        wb.agent.scans.gate = Some(rx);
    }
    ok
}

/// A chat turn ended: its after-snapshot is due after the grace period.
pub fn turn_ended(wb: &mut Workbench, conn: &str, turn: TurnId) {
    let due = ferrum_agent::util::now_ms() + super::attribution::GRACE_MS;
    if wb.agent.scans.before.contains_key(&(conn.to_string(), turn)) {
        wb.agent.scans.due.push((conn.to_string(), turn, due));
    }
}

/// Whether a decision about `cfg` is kept as made for a search that does not depend on time
/// (`bounds[name] = "complete"`): a complete search, or one stopped by the entry count (the
/// same place every time) — the next run's first walk then has the cap and never adopts a
/// bound (B).
pub fn untimed(cfg: &ProjectConfig) -> bool {
    cfg.walk_stopped.is_none() || cfg.count_stopped
}

/// A scan whose check of the folder did not finish within its cap (no key, the cap's
/// sentence): never shown as a consent dialog; the message is not sent.
pub fn check_timed_out(cfg: &ProjectConfig) -> bool {
    cfg.key.is_none() && cfg.walk_stopped.as_deref().is_some_and(|w| w.starts_with(project_config::GATE_TIMED_OUT))
}

/// The chat's error when the check of the part of the folder the user accepted did not
/// finish within its cap (`project_config::GATE_TIMED_OUT`).
pub const TIMED_OUT_ERROR: &str = "Ferrum could not check this folder's agent configuration in time; nothing was sent. Send the message again to retry.";

/// The chat's notice for a prompt the configuration check held back (`e`: the gate's
/// refusal, `SpawnGate::refusal_for`): says WHY it asks again, a limitation of the check or
/// a change.
pub fn held_back_notice(e: &str) -> String {
    let why = if e.contains(project_config::GATE_SEARCHED_FULLY) {
        " because Ferrum could now search this folder fully (when you accepted it could search only a part of it): the dialog now covers all of it"
    } else if e.contains(project_config::GATE_SEARCH_CHANGED) {
        " because the part of this folder it could search changed since you accepted (the dialog says what it searched now), not because a file it checked changed"
    } else if e.contains(project_config::GATE_UNCHECKED) {
        " because it could not check all of this folder's agent configuration (the dialog names what), and a decision about a configuration it could not check is not remembered"
    } else if e.contains(project_config::GATE_DIFFERS) {
        " because a file the dialog covers changed since you accepted it"
    } else {
        ""
    };
    format!("Ferrum could not confirm that this folder's agent configuration is the one you accepted, so it asks you again{why}. Your message is sent once you choose Start Agent.")
}

/// Poll the snapshot job, start due after-snapshots. Returns the delay until the next due
/// one (for a timer), if any.
pub fn poll_scans(wb: &mut Workbench) -> Option<u64> {
    poll_session_gate(wb);
    let mut gate_failed = None;
    if let Some(rx) = &wb.agent.scans.gate {
        match rx.try_recv() {
            Ok(r) => {
                wb.agent.scans.gate = None;
                gate_failed = r.err();
            }
            Err(crossbeam_channel::TryRecvError::Empty) => {}
            Err(_) => {
                // the check did not finish (its thread died): never "no answer = allowed"
                wb.agent.scans.gate = None;
                if let Some(old) = wb.agent.scans.held.take() {
                    release_snap(wb, &old);
                }
                if let Some((id, _, _, _)) = wb.agent.scans.pending.take() {
                    super::push_extra(wb, &id, super::Extra::Error("Ferrum could not check this folder's agent configuration before sending.".into()));
                    super::send::on_agent(wb, &id, super::send::Event::PromptFailed, Some(super::NOT_SENT.into()));
                }
            }
        }
    }
    if let Some(e) = gate_failed
        && let Some((id, _, text, blocks)) = wb.agent.scans.pending.take()
    {
        // never a prompt that may start a process for a configuration the user did not accept
        if let Some(old) = wb.agent.scans.held.take() {
            release_snap(wb, &old);
        }
        wb.agent.scans.ready_before = None;
        log::info!("prompt of {id} held back by the configuration gate: {e}");
        if e.contains(project_config::GATE_TIMED_OUT) {
            // the part the user accepted could not be checked within the cap: a plain error,
            // the message back in the box (sending it again is the retry), no dialog
            let _ = (text, blocks);
            super::push_extra(wb, &id, super::Extra::Error(TIMED_OUT_ERROR.into()));
            super::send::on_agent(wb, &id, super::send::Event::PromptFailed, Some(super::NOT_SENT.into()));
        } else {
            if !is_accepted(wb, &id) {
                super::push_extra(wb, &id, super::Extra::Notice(held_back_notice(&e)));
            }
            regate(wb, &id, Some((text, blocks)));
        }
    }
    // the last complete snapshot of a folder whose changes are not reported (see
    // `send_prompt`): the prompt goes as soon as the configuration check passed
    if wb.agent.scans.gate.is_none()
        && wb.agent.scans.held.is_none()
        && let Some(snap) = wb.agent.scans.ready_before.take()
    {
        if let Some((id, session, text, blocks)) = wb.agent.scans.pending.take()
            && let Err(e) = super::prompt_now(wb, &id, &session, &text, blocks, Some(snap))
        {
            super::push_extra(wb, &id, super::Extra::Error(e));
            super::send::on_agent(wb, &id, super::send::Event::PromptFailed, Some(super::NOT_SENT.into()));
        }
        wb.agent.chat_dirty = true;
    }
    // the check ran again (see below) and passed: the prompt goes with the snapshot it held
    if wb.agent.scans.gate.is_none()
        && let Some(snap) = wb.agent.scans.held.take()
        && let Some((id, session, text, blocks)) = wb.agent.scans.pending.take()
        && let Err(e) = super::prompt_now(wb, &id, &session, &text, blocks, Some(snap))
    {
        super::push_extra(wb, &id, super::Extra::Error(e));
        super::send::on_agent(wb, &id, super::send::Event::PromptFailed, Some(super::NOT_SENT.into()));
    }
    if wb.agent.scans.gate.is_none()
        && let Some((_, rx)) = &wb.agent.scans.job
        && let Ok(m) = rx.try_recv()
    {
        let (job, _) = wb.agent.scans.job.take().expect("job");
        // the after-snapshot that would serve the waiting message compares with a
        // "before" of an earlier connection: nothing was sent; the message takes a fresh
        // "before" as a first turn's does (the old turn is not compared)
        if fresh_before_instead(&job, m.as_ref().err().map(String::as_str), wb.agent.scans.pending.is_some()) {
            if let Job::After(c, t) = &job {
                wb.agent.scans.before.remove(&(c.clone(), *t));
            }
            spawn_snapshot(wb, Job::Before);
            let now = ferrum_agent::util::now_ms();
            return wb.agent.scans.due.iter().map(|d| d.2.saturating_sub(now)).min();
        }
        let (snap, diff) = match m {
            Ok(x) => (Some(x.0), x.1),
            Err(e) => {
                log::warn!("folder snapshot failed: {e}");
                (None, None)
            }
        };
        let before = match &job {
            Job::After(c, t) => wb.agent.scans.before.remove(&(c.clone(), *t)),
            Job::Before => None,
        };
        let had_before = before.is_some();
        if before.as_ref().is_some_and(|b| b.local.is_some()) {
            // The turn's before-snapshot (a whole folder's entries, tens of MB on a large
            // folder) is freed off the UI thread and its pages given back.
            let _ = std::thread::Builder::new().name("ferrum-agent-free".into()).spawn(move || {
                drop(before);
                ferrum_platform::process::trim_heap();
            });
        }
        if let Job::After(c, t) = job
            && had_before
            && let Some(d) = diff
        {
            wb.agent.scans.results.insert((c, t), d);
            while wb.agent.scans.results.len() > 64 {
                let k = wb.agent.scans.results.keys().next().cloned().expect("key");
                wb.agent.scans.results.remove(&k);
            }
            wb.agent.review.invalidate();
        }
        // The snapshot (it walks the folder anyway) lists a nested instruction file or
        // `.claude/` folder the configuration check's cached search had not found: the
        // check runs again (it searches the folder first) before the prompt goes, once.
        // On a remote host the server compares its snapshot with its own search (and
        // forgets it on a miss) while the first check may already have answered: the check
        // runs again after every snapshot there (it reads the known files only, one round
        // trip, unless the server's snapshot made it search again).
        let remote = snap.as_ref().is_some_and(|s| s.local.is_none()) && super::hostfs::folder_is_remote(wb);
        if (snapshot_misses(snap.as_ref()) || remote)
            && !wb.agent.scans.rechecked
            && let Some(id) = wb.agent.scans.pending.as_ref().map(|p| p.0.clone())
            && prompt_check(wb, &id)
        {
            wb.agent.scans.rechecked = true;
            wb.agent.scans.rechecks += 1;
            wb.agent.scans.held = snap;
            wb.agent.chat_dirty = true;
            let now = ferrum_agent::util::now_ms();
            return wb.agent.scans.due.iter().map(|d| d.2.saturating_sub(now)).min();
        }
        let sent = match (wb.agent.scans.pending.take(), snap) {
            (Some((id, session, text, blocks)), Some(m)) => super::prompt_now(wb, &id, &session, &text, blocks, Some(m)).map_err(|e| (id, e)),
            // never a prompt without the snapshot Review compares against
            (Some((id, ..)), None) => Err((id, "Ferrum could not take the snapshot of this folder that Review compares against (the remote host did not answer), so the message was not sent.".to_string())),
            // no message uses this snapshot: its slot is released on the host
            (None, Some(m)) => {
                release_snap(wb, &m);
                Ok(())
            }
            (None, None) => Ok(()),
        };
        if let Err((id, e)) = sent {
            super::push_extra(wb, &id, super::Extra::Error(e));
            super::send::on_agent(wb, &id, super::send::Event::PromptFailed, Some(super::NOT_SENT.into()));
        }
        wb.agent.chat_dirty = true;
    }
    let now = ferrum_agent::util::now_ms();
    if wb.agent.scans.job.is_none()
        && let Some(i) = wb.agent.scans.due.iter().position(|d| d.2 <= now)
    {
        let (c, t, _) = wb.agent.scans.due.remove(i);
        spawn_snapshot(wb, Job::After(c, t));
    }
    wb.agent.scans.due.iter().map(|d| d.2.saturating_sub(now)).min()
}

/// Record the before-snapshot of a turn that was just sent.
pub fn note_before(wb: &mut Workbench, conn: &str, turn: TurnId, m: super::remote::Snap) {
    if m.approx {
        wb.agent.scans.approx.insert((conn.to_string(), turn));
        while wb.agent.scans.approx.len() > 64 {
            let k = wb.agent.scans.approx.iter().next().cloned().expect("key");
            wb.agent.scans.approx.remove(&k);
        }
    }
    wb.agent.scans.before.insert((conn.to_string(), turn), m);
    while wb.agent.scans.before.len() > 8 {
        let k = wb.agent.scans.before.keys().next().cloned().expect("key");
        if let Some(old) = wb.agent.scans.before.remove(&k) {
            release_snap(wb, &old);
        }
    }
}

/// A remote snapshot nothing uses any more: its slot is forgotten on its host
/// with the next snapshot message (`RemoteAgents::release`: only on the host it is on).
fn release_snap(wb: &Workbench, s: &super::remote::Snap) {
    if let Some(r) = super::hostfs::remote(wb) {
        r.release(s);
    }
}

/// An after-snapshot that would serve a waiting message failed because its
/// "before" is another (earlier) agent host's: the message takes a fresh "before" instead.
fn fresh_before_instead(job: &Job, err: Option<&str>, waiting: bool) -> bool {
    matches!(job, Job::After(..)) && waiting && err == Some(super::remote::OTHER_HOST)
}

/// One change of the folder during a turn that is not attributed to the agent.
#[derive(Clone, Debug)]
pub struct Unannounced {
    pub path: PathBuf,
    pub change: &'static str,
    pub dangerous: Option<&'static str>,
    /// Written by Ferrum's own save pipeline during the turn ("saved by you" / "saved by
    /// format on save" / "saved by auto save"): the file still has exactly the stamp the save
    /// left, so nothing else wrote it after.
    pub saved: Option<&'static str>,
}

/// The unattributed changes of `turn` (None: not compared yet), and whether the folder was
/// larger than the snapshot bound.
pub fn unannounced(wb: &Workbench, conn: &str, turn: TurnId) -> Option<(Vec<Unannounced>, bool)> {
    let (diffs, truncated) = wb.agent.scans.results.get(&(conn.to_string(), turn))?;
    let t = wb.agent.rt(conn).and_then(|rt| rt.turn(turn));
    let files = t.map(|t| t.files.clone()).unwrap_or_default();
    let started = t.map(|t| t.started_ms).unwrap_or(0);
    let attributed = |p: &Path| {
        files.contains_key(p) || wb.agent.attribution.records.iter().any(|r| r.conn == conn && r.turn == turn && r.path == p && matches!(r.verdict, Verdict::Agent { .. }))
    };
    let saved = |d: &Diff| -> Option<&'static str> {
        let after = d.after?;
        wb.agent.saves.iter().rev().find(|s| s.path == d.path && s.ms >= started).filter(|s| s.stamp == after).map(|s| s.how)
    };
    // A dangerous file is listed even when attributed: its change matters by itself.
    let v = diffs
        .iter()
        .filter(|d| d.dangerous.is_some() || !attributed(&d.path))
        .map(|d| Unannounced { path: d.path.clone(), change: d.change.as_str(), dangerous: d.dangerous, saved: saved(d) })
        .collect();
    Some((v, *truncated))
}

/// Test entry (`workbench.test.featureEntry`): the guarded starters, called directly.
pub(crate) fn entry_probe(wb: &mut Workbench) {
    let _ = project_gate(wb, "fake");
    let _ = new_session(wb, "fake", ferrum_agent::runtime::Purpose::Chat);
    warm(wb);
    spawn_snapshot(wb, Job::Before);
    prompt_check(wb, "fake");
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_agent::project_config::{Finding, Kind};

    fn found(file: &str, kind: Kind) -> Finding {
        Finding { file: file.into(), kind, outside: false, lines: vec!["present".into()] }
    }

    /// Only an after-snapshot refused for another host's "before", with a message
    /// waiting, takes a fresh "before" (a host that did not answer still refuses the message).
    #[test]
    fn a_message_behind_a_snapshot_of_another_host_takes_a_fresh_one() {
        let after = Job::After("fake".into(), TurnId(1));
        let other = Some(crate::agent::remote::OTHER_HOST);
        assert!(fresh_before_instead(&after, other, true));
        assert!(!fresh_before_instead(&after, other, false), "no message: nothing to take");
        assert!(!fresh_before_instead(&after, Some("the remote host did not answer"), true));
        assert!(!fresh_before_instead(&after, None, true));
        assert!(!fresh_before_instead(&Job::Before, other, true));
    }

    /// A remote folder without its host's channel is never walked on this
    /// machine: the scan fails closed (a failure, no key: never passes an empty scan).
    #[test]
    fn a_remote_folder_without_its_host_channel_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "x\n").unwrap();
        let walks = project_config::WalkCache::new();
        let profile = LaunchProfile { tag: "term:a terminal 00".into() };
        let cfg = scanner_for(true, None, &walks)(dir.path(), &profile);
        assert_eq!(cfg.failures, vec![NO_HOST_SCAN.to_string()]);
        assert!(cfg.key.is_none() && cfg.findings.is_empty() && !cfg.is_empty(), "closed, nothing walked");
        assert_eq!(walks.walks.load(std::sync::atomic::Ordering::Relaxed), 0, "nothing walked here");
        assert_eq!(project_config::decide(&cfg, None, false), (false, false));
        // a local folder is walked here
        let local = scanner_for(false, None, &walks)(dir.path(), &profile);
        assert!(local.findings.iter().any(|f| f.file.contains("CLAUDE.md")), "{:?}", local.findings);
    }

    /// A terminal start that ended forgets its own once-only pass, its
    /// unused scan and its scan job; another agent's (and the chat message waiting) stay.
    #[test]
    fn an_ended_terminal_start_forgets_only_its_own_gate_state() {
        let p = |id: &str| ferrum_agent::project_config::LaunchProfile { tag: id.into() };
        let scan = |id: &str| Some((id.to_string(), p(id), Arc::new(ProjectConfig::default()), false));
        let job = |id: &str| Some((id.to_string(), p(id), unbounded().1));
        let mut g = ProjectGate { pass_once: Some(("term:a".into(), None)), cfg: scan("term:a"), job: job("term:a"), queued: Some(("hello".into(), Vec::new())), ..Default::default() };
        g.forget_terminal_attempt("term:a");
        assert!(g.pass_once.is_none() && g.cfg.is_none() && g.job.is_none());
        assert!(g.queued.is_some(), "an ACP chat's waiting message stays");
        let mut g = ProjectGate { pass_once: Some(("claude-code".into(), None)), cfg: scan("term:b"), job: job("codex"), ..Default::default() };
        g.forget_terminal_attempt("term:a");
        assert_eq!(g.pass_once.as_ref().map(|p| p.0.as_str()), Some("claude-code"));
        assert_eq!(g.cfg.as_ref().map(|c| c.0.as_str()), Some("term:b"));
        assert_eq!(g.job.as_ref().map(|j| j.0.as_str()), Some("codex"));
    }

    /// The live connection that waited is taken only when it can be
    /// driven now: never while an inline request waits (it stays for the next resume) or the
    /// gate is busy; a connection that ended is forgotten.
    #[test]
    fn the_waiting_live_connection_is_taken_only_when_it_can_be_driven() {
        let waiting = || ProjectGate { waiting_live: Some("acp".into()), ..Default::default() };
        let mut g = waiting();
        assert_eq!(g.take_waiting_live(true, |_| true), None);
        assert_eq!(g.waiting_live.as_deref(), Some("acp"), "kept while an inline request waits");
        assert_eq!(g.take_waiting_live(false, |_| true).as_deref(), Some("acp"));
        assert!(g.waiting_live.is_none());
        let mut g = ProjectGate { asking: true, ..waiting() };
        assert_eq!(g.take_waiting_live(false, |_| true), None);
        assert_eq!(g.waiting_live.as_deref(), Some("acp"), "kept while the gate is busy");
        let mut g = waiting();
        assert_eq!(g.take_waiting_live(false, |id| id != "acp"), None);
        assert!(g.waiting_live.is_none(), "an ended connection is forgotten");
    }

    /// The connection's own pass through the gate (`allow_next`) clears
    /// its wait, so a later terminal start does not drive it again; another agent's pass does not.
    #[test]
    fn a_pass_of_the_waiting_connection_clears_its_wait() {
        let mut g = ProjectGate { waiting_live: Some("acp".into()), ..Default::default() };
        g.gate_passed("term:a");
        assert_eq!(g.waiting_live.as_deref(), Some("acp"));
        g.gate_passed("acp");
        assert!(g.waiting_live.is_none());
    }

    /// With "Load this project's skills" on, the line
    /// about the project's settings was put first and the "Could not check" line was cut
    /// off; the dialog said only that "some items could not be checked". Whatever else it
    /// shows, the dialog's short form names what it could not check.
    #[test]
    fn the_dialog_names_what_it_could_not_check() {
        let big = ".claude/skills/big.md is too big to check (2048 KiB; Ferrum reads at most 1024 KiB)";
        let cfg = ProjectConfig {
            findings: vec![
                found(".claude/settings.json", Kind::ClaudeSettings),
                found("CLAUDE.md", Kind::ClaudeInstructions),
                found(".claude/skills", Kind::ClaudeItems),
                found(".mcp.json", Kind::ClaudeMcp),
                found(".claude/settings.local.json", Kind::ClaudeLocalSettings),
                found("AGENTS.md", Kind::AgentsInstructions),
            ],
            failures: vec![big.into()],
            settings_effects: vec!["enabledPlugins".into()],
            ..Default::default()
        };
        for family in [Family::ClaudeBridgeProject, Family::ClaudeBridge { limits: true }, Family::ClaudeBridge { limits: false }, Family::CodexBridge] {
            let (_, s) = gate_summary("Claude Code", family, &cfg, Some(true));
            let b: Vec<&str> = s.bullets.iter().map(|(t, _)| t.as_str()).collect();
            assert!(b.len() <= 3, "{family:?}: {b:?}");
            assert!(b.contains(&format!("Could not check: {big}").as_str()), "{family:?}: {b:?}");
            assert_eq!(s.footer, ASKED_ONCE);
        }
        // several: the first is named, the count says how many more (Show Details lists them)
        let mut two = cfg.clone();
        two.failures.push("x could not be read (Access is denied.)".into());
        let (_, s) = gate_summary("Claude Code", Family::ClaudeBridgeProject, &two, Some(true));
        let b: Vec<&str> = s.bullets.iter().map(|(t, _)| t.as_str()).collect();
        assert!(b.contains(&format!("Could not check 2 items: {big}, and 1 more (Show Details)").as_str()), "{b:?}");
    }

    /// A folder too large or slow to search fully asked
    /// before every message. Its dialog says what was not checked and that the decision is
    /// remembered for the part checked; a prompt held back says WHY it asks again (a
    /// limitation of the check, or a change).
    #[test]
    fn a_bounded_search_and_a_held_back_prompt_say_why() {
        let cfg = ProjectConfig {
            findings: vec![found(".claude/settings.json", Kind::ClaudeSettings), found("packages/a/CLAUDE.md", Kind::ClaudeInstructions)],
            key: Some([3; 32]),
            walk_stopped: Some(project_config::bound_note(&project_config::Bound { level: 4, last: None })), // a Bound; 4 = folders 3 levels down
            searched: Some(project_config::Bound { level: 4, last: None }),
            ..Default::default()
        };
        let (_, s) = gate_summary("Claude Code", Family::ClaudeBridgeProject, &cfg, Some(true));
        let b: Vec<&str> = s.bullets.iter().map(|(t, _)| t.as_str()).collect();
        assert!(b.iter().any(|l| l.starts_with("Could not check: ") && l.contains("3 levels down") && l.contains("were not checked")), "{b:?}");
        assert_eq!(s.footer, ASKED_ONCE);
        let unchecked = held_back_notice(&SpawnGate::refusal_for(&ProjectConfig { failures: vec!["x is too big to check".into()], ..Default::default() }, Some([1; 32])));
        assert!(unchecked.contains("asks you again because it could not check all of this folder's agent configuration"), "{unchecked}");
        let changed = held_back_notice(&SpawnGate::refusal_for(&ProjectConfig { key: Some([2; 32]), ..Default::default() }, Some([1; 32])));
        assert!(changed.contains("asks you again because a file the dialog covers changed since you accepted it"), "{changed}");
        assert!(held_back_notice(&SpawnGate::refusal()).contains("so it asks you again. Your message"));
    }

    /// A folder accepted for good stays accepted when its files change; the change is told once,
    /// per launch (another agent's first look is no change); another definition does not count.
    #[test]
    fn a_folder_accepted_for_good_is_not_asked_about_again() {
        let td = tempfile::tempdir().unwrap();
        let f = td.path().join("agent-project-config.json");
        store_decision_in(&f, "/a", "k1", None).unwrap();
        assert!(!accepted_for_good(&f, "/a", "folder"), "a decision made before is for exactly those files");
        assert_eq!(seen(&f, "/a", "claude", "k1").unwrap(), Seen::Same);
        accept_for_good(&f, "/a", "folder").unwrap();
        assert!(accepted_for_good(&f, "/a", "folder") && !accepted_for_good(&f, "/b", "folder") && !accepted_for_good(&f, "/a", "term:x terminal 00"));
        for (launch, key, want) in [
            ("claude", "k1", Seen::FirstLook),
            ("claude", "k1", Seen::Same),
            ("codex", "k2", Seen::FirstLook),
            ("claude", "k3", Seen::Changed),
            ("claude", "k3", Seen::Same),
        ] {
            assert_eq!(seen(&f, "/a", launch, key).unwrap(), want, "{launch} {key}");
        }
        assert!(!accepted_for_good(&f, "/a", FOLDER_LOADED), "project settings turned on later are asked about");
        accept_for_good(&f, "/a", FOLDER_LOADED).unwrap();
        assert!(accepted_for_good(&f, "/a", FOLDER_LOADED) && accepted_for_good(&f, "/a", FOLDER));
        store_decision_in(&f, "/a", "k3", None).unwrap();
        assert!(accepted_for_good(&f, "/a", "folder"), "kept when the remembered files are updated");
    }

    /// Forgetting a folder leaves nothing of it that lets a start pass, also a terminal agent's
    /// answer, and nothing of another folder.
    #[test]
    fn forgetting_a_folder_forgets_every_answer_about_it() {
        let td = tempfile::tempdir().unwrap();
        let f = td.path().join("agent-project-config.json");
        for n in ["/a b", "/a b term:x", "/a b2", "wsl+Ubuntu:/a b"] {
            store_decision_with(&f, n, "k", None, true).unwrap();
            accept_for_good(&f, n, FOLDER).unwrap();
        }
        forget_folder_in(&f, "/a b").unwrap();
        let v = read_decisions(&f);
        for part in ["always", "decisions", "bounds"] {
            let mut left: Vec<&String> = v[part].as_object().unwrap().keys().collect();
            left.sort();
            assert_eq!(left, ["/a b2", "wsl+Ubuntu:/a b"], "{part}");
        }
        forget_folder_in(&f, "wsl+Ubuntu:/a b").unwrap();
        assert!(!accepted_for_good(&f, "wsl+Ubuntu:/a b", FOLDER) && accepted_for_good(&f, "/a b2", FOLDER));
    }

    /// A bound is stored with the decision only
    /// when it checks something nested, read back only with a decision; the notice tells a
    /// search that changed (or now covers the whole folder) from a file that changed.
    #[test]
    fn a_bound_is_kept_only_when_it_checks_something_nested_and_the_notice_says_why() {
        use project_config::Bound;
        let td = tempfile::tempdir().unwrap();
        let f = td.path().join("agent-project-config.json");
        let deep = Bound { level: 3, last: Some("packages/p06/src".into()) };
        store_decision_in(&f, "/a", "k1", Some(&deep)).unwrap();
        assert_eq!(load_bound_in(&f, "/a"), Some(deep.clone()));
        store_decision_in(&f, "/b", "k2", Some(&Bound { level: 1, last: None })).unwrap();
        assert_eq!(load_bound_in(&f, "/b"), None, "a bound that checks nothing nested is for the session only");
        store_decision_in(&f, "/a", "k3", None).unwrap();
        assert_eq!(load_bound_in(&f, "/a"), None, "a complete search removes the bound");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        let mut planted = v.clone();
        planted["bounds"]["/c"] = json!(deep.tag());
        std::fs::write(&f, planted.to_string()).unwrap();
        assert_eq!(load_bound_in(&f, "/c"), None, "never without a remembered decision");
        let cfg = |stopped: Option<String>, searched: Option<Bound>| ProjectConfig { key: Some([2; 32]), walk_stopped: stopped, searched, ..Default::default() };
        let fully = held_back_notice(&SpawnGate::refusal_with(&cfg(None, None), Some([1; 32]), Some("searched 3 packages/p06/src")));
        assert!(fully.contains("because Ferrum could now search this folder fully"), "{fully}");
        let narrower = Bound { level: 2, last: None };
        let part = held_back_notice(&SpawnGate::refusal_with(&cfg(Some(project_config::bound_note(&narrower)), Some(narrower)), Some([1; 32]), Some("complete")));
        assert!(part.contains("because the part of this folder it could search changed") && !part.contains("a file the dialog covers changed"), "{part}");
        let same = held_back_notice(&SpawnGate::refusal_with(&cfg(None, None), Some([1; 32]), Some("complete")));
        assert!(same.contains("because a file the dialog covers changed"), "{same}");
        let timed = SpawnGate::refusal_with(&ProjectConfig { walk_stopped: Some(project_config::cap_note(std::time::Duration::from_secs(60))), ..Default::default() }, Some([1; 32]), None);
        assert!(timed.contains(project_config::GATE_TIMED_OUT), "{timed}");
        assert!(TIMED_OUT_ERROR.contains("nothing was sent") && TIMED_OUT_ERROR.contains("again"));
    }

    /// A decision made for a COMPLETE search is remembered as such (the
    /// next run's first walk has the cap and never adopts a bound); a check over its cap is
    /// never a consent dialog.
    #[test]
    fn a_complete_search_is_remembered_and_a_check_over_its_cap_is_not_a_dialog() {
        use project_config::Bound;
        let td = tempfile::tempdir().unwrap();
        let f = td.path().join("agent-project-config.json");
        store_decision_with(&f, "/a", "k1", None, true).unwrap();
        assert!(load_complete_in(&f, "/a") && load_bound_in(&f, "/a").is_none());
        store_decision_with(&f, "/a", "k2", Some(&Bound { level: 3, last: None }), false).unwrap();
        assert!(!load_complete_in(&f, "/a"), "a bounded decision replaces it");
        store_decision_with(&f, "/b", "k3", None, false).unwrap();
        assert!(!load_complete_in(&f, "/b"), "a search that stopped (by count) is not complete");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        v["bounds"]["/c"] = json!(COMPLETE);
        std::fs::write(&f, v.to_string()).unwrap();
        assert!(!load_complete_in(&f, "/c"), "never without a remembered decision");
        let timed = ProjectConfig { walk_stopped: Some(project_config::cap_note(std::time::Duration::from_secs(60))), ..Default::default() };
        assert!(check_timed_out(&timed));
        let other = ProjectConfig { failures: vec!["x is too big to check".into()], ..Default::default() };
        assert!(!check_timed_out(&other), "another unchecked item is still the dialog");
        // A search stopped by the entry count is kept as complete (untimed)
        assert!(untimed(&ProjectConfig::default()));
        assert!(untimed(&ProjectConfig { walk_stopped: Some("Ferrum stopped after looking at 200000 entries".into()), count_stopped: true, ..Default::default() }));
        let bounded = Bound { level: 2, last: None };
        assert!(!untimed(&ProjectConfig { walk_stopped: Some(project_config::bound_note(&bounded)), searched: Some(bounded), ..Default::default() }));
    }
}

/// Where the start looks for a `.codex` entry.
#[cfg(test)]
mod vault_codex_look_tests {
    use super::codex_config_near;
    use std::fs;

    #[test]
    fn a_parent_up_to_the_repository_root_counts_the_home_never() {
        let t = tempfile::tempdir().unwrap();
        let repo = t.path().join("repo");
        let app = repo.join("packages/app");
        fs::create_dir_all(&app).unwrap();
        fs::create_dir_all(repo.join(".git")).unwrap();
        let home = t.path().join("home");
        fs::create_dir_all(&home).unwrap();
        assert!(!codex_config_near(&app, Some(&home)), "no .codex anywhere");
        // the repository's root holds one: a subfolder of it counts
        fs::create_dir_all(repo.join(".codex")).unwrap();
        fs::write(repo.join(".codex/config.toml"), "model = \"fixture\"\n").unwrap();
        assert!(codex_config_near(&app, Some(&home)));
        fs::remove_dir_all(repo.join(".codex")).unwrap();
        // above the repository's root: not looked at
        fs::create_dir_all(t.path().join(".codex")).unwrap();
        assert!(!codex_config_near(&app, Some(&home)), "the walk stops at the folder with .git");
        fs::remove_dir_all(t.path().join(".codex")).unwrap();
        // a folder in the middle, any case, any kind (a file here)
        fs::write(repo.join("packages/.CODEX"), "x").unwrap();
        assert!(codex_config_near(&app, Some(&home)), "matched without case");
        fs::remove_file(repo.join("packages/.CODEX")).unwrap();
        // the user's home above the folder, without a repository: its .codex is the user's own
        let h = t.path().join("h");
        let proj = h.join("work/proj");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(h.join(".codex")).unwrap();
        assert!(!codex_config_near(&proj, Some(&h)), "~/.codex never counts and the walk stops at home");
        fs::create_dir_all(h.join("work/.codex")).unwrap();
        assert!(codex_config_near(&proj, Some(&h)), "below home it counts");
    }
}
