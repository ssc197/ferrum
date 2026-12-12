//! Watcher attribution: Claude Code and Codex write files themselves, so the editor
//! OBSERVES their writes (the file watcher) and must decide which reloads belong to the
//! agent's turn.
//!
//! Rules (deterministic; nothing is guessed):
//! 1. Only while a turn runs, or within [`GRACE_MS`] after it ended (the watcher debounce
//!    and the background reload arrive after the agent's write), is a disk change a
//!    candidate at all. Otherwise this module does nothing (zero cost).
//! 2. A change is attributed to the agent only when one of the turn's agent-reported
//!    write-kind tool calls (edit / delete / move, or any tool call carrying a diff) names
//!    the path AND, when that tool call carried diff content, the new disk text contains
//!    the announced new text (or no longer contains the announced old text for a pure
//!    deletion). A tool call that named the path but sent no diff attributes "by path
//!    only" (labelled so). Everything else is an "external change during agent turn":
//!    reloaded as an ordinary external change (author `Tool(Reload)`), listed in the
//!    activity, never folded into the agent's group.
//! 3. An open document with unsaved changes is never overwritten: the existing conflict
//!    flow (Reload / Keep My Changes) applies and the turn is flagged.
//! 4. An attributed reload is applied through the normal edit path
//!    (`apply_disk_text` = `replace_text` → `apply_edits`, minimal edits) inside
//!    `with_edit_context(Agent, turn group)`: the journal, undo and the op log see it
//!    like any edit, and the turn can be reviewed / reverted as one group.
//! 5. Floods: changes are coalesced per path, open documents are reloaded by the
//!    document store's own background loader, and the rest is processed at most
//!    [`BATCH`] paths per timer tick.
//! 6. The watermark: a change is judged only once the agent's messages that were sent
//!    before it are in. The agent announces a write (its tool call) and then writes the
//!    file; the two reach this window by different ways (the agent's stdout through the
//!    connection, and through the inspection stage that fetches the facts of the paths it
//!    names, in a remote window; the file watcher's event, or the document store's reload).
//!    So an observation keeps the connection's [`lines_read`] at the moment the change was
//!    seen, and waits until the UI has taken every event of those lines ([`caught_up`]):
//!    the tool call that named the file is then in the turn's claims if the agent sent it
//!    before the write. A reload of an open document waits as well ([`hold`]), and is
//!    applied the moment it is judged. Bounded: when the turn ended (its last message is
//!    in, so all its tool calls are), or [`HOLD_MS`] after the change was seen, it is
//!    judged with what is there. No timer of its own: it is looked at when the agent's
//!    messages are taken (the same wake) and on the work tick that runs while observations
//!    are pending anyway.
//!
//! [`lines_read`]: ferrum_agent::connection::AgentConnection::lines_read
//! [`caught_up`]: ferrum_agent::connection::AgentConnection::caught_up

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use ferrum_agent::activity::{Kind, TurnId};
use ferrum_agent::protocol::{ToolContent, ToolKind};
use ferrum_agent::runtime::AgentRuntime;
use ferrum_text::oplog::{Author, EditContext, Frontier};
use ferrum_workspace::FsEventKind;
use serde_json::{Value, json};

use crate::docs::DocId;
use crate::workbench::Workbench;

/// A change this long after the turn ended still counts as a candidate.
pub const GRACE_MS: u64 = 3000;
/// Paths processed per tick.
pub const BATCH: usize = 32;
/// Longest wait of a change for the agent's messages (the watermark) before it is judged
/// with what is there.
pub const HOLD_MS: u64 = 10_000;

#[derive(Clone, Debug)]
pub struct Observation {
    pub path: PathBuf,
    pub kind: FsEventKind,
    pub at_ms: u64,
    pub conn: String,
    pub turn: TurnId,
    /// The watermark it waits for: the connection's lines read when the change was seen.
    pub mark: u64,
    /// When the change was seen (ms; the bound of the wait).
    pub seen_ms: u64,
}

/// What became of one observed change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Folded into the agent's turn group. `by_content`: the announced diff matched.
    Agent { tool: Option<String>, by_content: bool },
    /// Not tied to the agent with certainty: an ordinary external change.
    External { why: String },
    /// The open document had unsaved changes: the conflict flow applies; turn flagged.
    Conflict,
}

#[derive(Clone, Debug)]
pub struct Record {
    pub path: PathBuf,
    pub conn: String,
    pub turn: TurnId,
    pub kind: &'static str,
    pub verdict: Verdict,
    pub at_ms: u64,
}

impl Record {
    pub fn to_json(&self) -> Value {
        let (v, extra) = match &self.verdict {
            Verdict::Agent { tool, by_content } => ("agent", json!({ "tool": tool, "byContent": by_content })),
            Verdict::External { why } => ("external", json!({ "why": why })),
            Verdict::Conflict => ("conflict", Value::Null),
        };
        json!({ "path": self.path.display().to_string(), "turn": self.turn.0, "kind": self.kind, "verdict": v, "detail": extra })
    }
}

/// State kept between the watcher event and the document store's reload.
#[derive(Default)]
pub struct Tracker {
    pending: BTreeMap<PathBuf, Observation>,
    expect: HashMap<DocId, Observation>,
    pub records: Vec<Record>,
    pub processed: u64,
    pub ticks: u64,
    pub max_batch: usize,
    pub events_seen: u64,
    /// Files whose change landed before their document had loaded (not revertable here).
    pub late: std::collections::BTreeSet<PathBuf>,
    /// A window on a remote host: documents whose reload was just judged (when, ms). The
    /// reload comes through the document store's own watcher channel and the workspace
    /// watcher's event for the same change through another, in no fixed order: an event
    /// that arrives shortly AFTER its reload is that same change, not a new one.
    reloaded: HashMap<DocId, u64>,
    /// Reloads of open documents waiting for the watermark (one per document: the newest).
    held: Vec<(DocId, crate::docs::StoreEvent)>,
    /// Held reloads judged and due to be handled again ([`take_released`]).
    released: Vec<crate::docs::StoreEvent>,
    /// Held reloads, and work ticks on which a change waited for the agent's messages
    /// (tests, diagnostics).
    pub waited: u64,
}

/// How long after a judged reload a watcher event for the same document is taken to be the
/// same change (a remote window: two channels, see [`Tracker::reloaded`]).
const SAME_CHANGE_MS: u64 = 2000;

/// A reload being applied for the agent: what the edit path needs, and what to record.
pub struct ReloadToken {
    pub ctx: EditContext,
    obs: Observation,
    tool: Option<String>,
    version_before: u64,
    frontier_before: Frontier,
    old: String,
    created: bool,
}

impl Tracker {
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.expect.is_empty() || !self.held.is_empty()
    }
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn record(&mut self, o: &Observation, kind: &'static str, verdict: Verdict) {
        self.records.push(Record { path: o.path.clone(), conn: o.conn.clone(), turn: o.turn, kind, verdict, at_ms: o.at_ms });
        if self.records.len() > 4000 {
            self.records.drain(..1000);
        }
    }

    /// External changes recorded for a turn (the activity view lists them).
    pub fn external_for(&self, conn: &str, turn: TurnId) -> impl Iterator<Item = &Record> {
        let c = conn.to_string();
        self.records.iter().filter(move |r| r.conn == c && r.turn == turn && !matches!(r.verdict, Verdict::Agent { .. }))
    }

    pub fn dump(&self) -> Value {
        json!({
            "pending": self.pending.len(),
            "expect": self.expect.len(),
            "held": self.held.len(),
            "waited": self.waited,
            "late": self.late.len(),
            "processed": self.processed,
            "ticks": self.ticks,
            "maxBatch": self.max_batch,
            "eventsSeen": self.events_seen,
            "records": self.records.iter().rev().take(200).map(Record::to_json).collect::<Vec<_>>(),
        })
    }
}

/// The agent tool calls of `turn` that claim to write `path`: (tool id, diffs for the path
/// as (old, new)).
/// An announced diff for a path: (old text, new text).
pub type Diff = (Option<String>, String);
/// A tool call claiming to write a path: (tool call id, its diffs for the path, kind).
pub type Claim = (String, Vec<Diff>, ToolKind);

/// Reads the activity's per-turn write-claim index (never evicted while the turn is
/// reviewable), not the bounded log.
pub fn claims_for(rt: &AgentRuntime, turn: TurnId, path: &Path) -> Vec<Claim> {
    let mut out: Vec<Claim> = Vec::new();
    let tool_calls = rt.turn(turn).and_then(|t| rt.session(&t.session)).map(|s| &s.tool_calls);
    for (id, tool_kind) in rt.activity().write_claims_for(turn, path) {
        let id = &id;
        let mut d = Vec::new();
        if let Some(tc) = tool_calls.and_then(|m| m.get(id)) {
            for c in tc.content.iter().flatten() {
                if let ToolContent::Diff { path: p, old_text, new_text, .. } = c
                    && p == path
                {
                    d.push((old_text.clone(), new_text.clone()));
                }
            }
        }
        out.push((id.clone(), d, tool_kind.clone()));
    }
    out
}

/// Does the new disk text match one of the announced diffs?
pub fn content_matches(new_disk: &str, diffs: &[(Option<String>, String)]) -> bool {
    let norm = |s: &str| s.replace("\r\n", "\n");
    let new_disk = norm(new_disk);
    diffs.iter().any(|(old, new)| {
        let new = norm(new);
        if !new.is_empty() {
            new_disk.contains(&new)
        } else {
            old.as_ref().is_some_and(|o| !o.is_empty() && !new_disk.contains(&norm(o)))
        }
    })
}

fn inside(rules: ferrum_agent::policy::PathRules, root: &Path, p: &Path) -> bool {
    rules.rel(p, root).is_some_and(|rel| !rel.split('/').any(|c| c == ".git"))
}

/// Watcher events of a window on a remote host (the server's watcher: the same events,
/// with the remote host's paths).
pub fn remote_fs_events(wb: &mut Workbench, events: &[ferrum_remote::RemoteFsEvent]) {
    if wb.agent.conns.is_empty() || super::hostfs::remote(wb).is_none() {
        return;
    }
    let ev: Vec<ferrum_workspace::FsEvent> = events.iter().map(|e| ferrum_workspace::FsEvent { path: super::remote::from_remote(&e.path), kind: e.kind }).collect();
    fs_events(wb, &ev);
}

/// Watcher events (called from the workbench's wake before the document store reacts).
pub fn fs_events(wb: &mut Workbench, events: &[ferrum_workspace::FsEvent]) {
    let now = ferrum_agent::util::now_ms();
    let Some((conn, turn)) = super::live_turn(wb, now) else { return };
    let Some(root) = super::hostfs::root_display(wb) else { return };
    let rules = super::hostfs::rules(wb);
    let remote = super::hostfs::remote(wb).filter(|_| super::hostfs::folder_is_remote(wb)).cloned();
    let mut observe: Vec<PathBuf> = Vec::new();
    let mut arm = false;
    for e in events {
        if !inside(rules, &root, &e.path) {
            continue;
        }
        if remote.is_some() {
            // what is there NOW is the server's to tell: asked for off the UI thread; the
            // observation is processed when an answer newer than the event is here
            observe.push(e.path.clone());
        }
        wb.agent.attribution.events_seen += 1;
        let obs = Observation { path: e.path.clone(), kind: e.kind, at_ms: now, conn: conn.clone(), turn, mark: mark_of(wb, &conn), seen_ms: now };
        let open = super::hostfs::doc_of(wb, &e.path).and_then(|id| wb.docs.get(id).map(|d| (id, d.is_ready(), d.is_dirty() || d.conflict)));
        // (a remote path whose facts are on their way counts as still there: the store's
        // own stat decides about the document)
        match open {
            // A remote folder: the reload of this change was already judged (it came through
            // the document store's own channel before this event): the same change.
            Some((id, true, false)) if remote.is_some() && wb.agent.attribution.reloaded.get(&id).is_some_and(|t| now.saturating_sub(*t) <= SAME_CHANGE_MS) => {}
            Some((id, true, dirty)) if e.kind != FsEventKind::Removed || super::hostfs::exists_or(wb, &e.path, true) => {
                if dirty {
                    // The store raises its conflict dialog; we flag the turn now.
                    let t = &mut wb.agent.attribution;
                    t.record(&obs, "modified", Verdict::Conflict);
                    super::flag_turn(wb, &conn, turn, format!("changed {} on disk while it had your unsaved changes: your changes were kept (resolve the conflict to see the agent's version)", display(&e.path)));
                } else {
                    wb.agent.attribution.expect.insert(id, obs);
                    arm = true;
                }
            }
            _ => {
                wb.agent.attribution.pending.insert(e.path.clone(), obs);
                arm = true;
            }
        }
    }
    if let Some(r) = &remote {
        r.want_observed(observe);
    }
    if arm {
        wb.agent.want_work_timer = true;
    }
}

fn display(p: &Path) -> String {
    crate::pathfmt::escape(&p.display().to_string())
}

/// A window on a remote host: the document store is about to reload `doc` because its file
/// changed on the remote host. While a chat turn is live that change is a candidate for the
/// agent's (the same candidate a local watcher event makes), judged by [`reload_context`].
pub fn remote_reload(wb: &mut Workbench, doc: DocId) {
    if !super::hostfs::folder_is_remote(wb) || wb.agent.conns.is_empty() || wb.agent.attribution.expect.contains_key(&doc) {
        return;
    }
    let now = ferrum_agent::util::now_ms();
    let Some((conn, turn)) = super::live_turn(wb, now) else { return };
    let (Some(root), Some(path)) = (super::hostfs::root_display(wb), wb.docs.get(doc).and_then(super::hostfs::doc_path)) else { return };
    if !inside(super::hostfs::rules(wb), &root, &path) {
        return;
    }
    wb.agent.attribution.events_seen += 1;
    let mark = mark_of(wb, &conn);
    wb.agent.attribution.expect.insert(doc, Observation { path, kind: FsEventKind::Modified, at_ms: now, conn, turn, mark, seen_ms: now });
}

/// The watermark of "now" on connection `conn` (see the module rules, 6).
fn mark_of(wb: &Workbench, conn: &str) -> u64 {
    wb.agent.conns.get(conn).and_then(|c| c.rt.as_ref()).map_or(0, |rt| rt.connection().lines_read())
}

/// May `o` be judged now? The agent's messages sent before the change are in (the
/// watermark), or its turn ended, or it waited [`HOLD_MS`] (module rules, 6).
fn judgeable(wb: &Workbench, o: &Observation, now: u64) -> bool {
    let Some(rt) = wb.agent.conns.get(&o.conn).and_then(|c| c.rt.as_ref()) else { return true };
    rt.connection().caught_up(o.mark) || rt.turn(o.turn).is_none_or(|t| t.ended_ms.is_some()) || now.saturating_sub(o.seen_ms) >= HOLD_MS
}

/// Must the reload of `doc` the store is about to apply wait for the agent's messages?
pub fn must_hold(wb: &mut Workbench, doc: DocId) -> bool {
    let now = ferrum_agent::util::now_ms();
    let t = &wb.agent.attribution;
    let wait = t.expect.get(&doc).is_some_and(|o| !judgeable(wb, o, now));
    if wait && !t.held.iter().any(|(d, _)| *d == doc) {
        wb.agent.attribution.waited += 1;
    }
    wait
}

/// Keep a reload (`StoreEvent::Reloaded`) until it can be judged; a newer one of the same
/// document replaces it.
pub fn hold(wb: &mut Workbench, ev: crate::docs::StoreEvent) {
    let doc = ev.doc();
    let t = &mut wb.agent.attribution;
    t.held.retain(|(d, _)| *d != doc);
    t.held.push((doc, ev));
    wb.agent.want_work_timer = true;
}

/// The held reloads that can be judged now: the caller hands them to the document event
/// handler again (in order).
pub fn take_released(wb: &mut Workbench) -> Vec<crate::docs::StoreEvent> {
    std::mem::take(&mut wb.agent.attribution.released)
}

/// The document store is about to apply a reload of `doc` (text `new`). Returns the
/// agent context when the change is the agent's (see the module rules).
pub fn reload_context(wb: &mut Workbench, doc: DocId, new: &str) -> Option<ReloadToken> {
    let obs = wb.agent.attribution.expect.remove(&doc)?;
    if super::hostfs::folder_is_remote(wb) {
        let now = ferrum_agent::util::now_ms();
        let t = &mut wb.agent.attribution;
        t.reloaded.retain(|_, at| now.saturating_sub(*at) <= SAME_CHANGE_MS);
        t.reloaded.insert(doc, now);
    }
    let verdict = {
        let rt = wb.agent.conns.get(&obs.conn).and_then(|c| c.rt.as_ref())?;
        let claims = claims_for(rt, obs.turn, &obs.path);
        if claims.is_empty() {
            Verdict::External { why: "no tool call of the agent named this file".into() }
        } else {
            let with_diff: Vec<&Claim> = claims.iter().filter(|c| !c.1.is_empty()).collect();
            if with_diff.is_empty() {
                Verdict::Agent { tool: claims.last().map(|c| c.0.clone()), by_content: false }
            } else {
                match with_diff.iter().rev().find(|c| content_matches(new, &c.1)) {
                    Some(c) => Verdict::Agent { tool: Some(c.0.clone()), by_content: true },
                    None => Verdict::External { why: "the new content does not match the edit the agent announced".into() },
                }
            }
        }
    };
    let kind = if matches!(obs.kind, FsEventKind::Created) { "created" } else { "modified" };
    match verdict {
        Verdict::Agent { tool, by_content } => {
            let agent = wb.agent.conns.get(&obs.conn)?.agent;
            let group = wb.agent.conns.get(&obs.conn).and_then(|c| c.rt.as_ref()).and_then(|rt| rt.turn(obs.turn)).map(|t| t.group)?;
            let d = wb.docs.get_mut(doc)?;
            d.buffer.flush_ops();
            let token = ReloadToken {
                ctx: EditContext::new(Author::Agent(agent), group),
                tool: tool.clone(),
                version_before: d.buffer.version(),
                frontier_before: d.buffer.committed_frontier(),
                old: d.buffer.text(),
                created: d.buffer.len_bytes() == 0 && !d.buffer.is_dirty() && d.disk.is_none(),
                obs: obs.clone(),
            };
            wb.agent.attribution.record(&obs, kind, Verdict::Agent { tool, by_content });
            Some(token)
        }
        v => {
            wb.agent.attribution.record(&obs, kind, v);
            wb.agent.chat_dirty = true;
            None
        }
    }
}

/// After the attributed reload was applied: record it in the turn (observed on disk).
pub fn after_reload(wb: &mut Workbench, doc: DocId, t: ReloadToken) {
    let Some(d) = wb.docs.get_mut(doc) else { return };
    d.buffer.flush_ops();
    let new = d.buffer.text();
    let (pieces, added, removed) = super::host::pieces_of(&t.old, &new);
    let outcome = ferrum_agent::host::HostWriteOutcome {
        version_before: t.version_before,
        version_after: d.buffer.version(),
        pieces,
        lines_added: added,
        lines_removed: removed,
        created: t.created,
        opened: false,
        minimal: true,
        frontier_before: t.frontier_before,
        frontier_after: d.buffer.committed_frontier(),
        total_lines: ferrum_agent::util::line_count(&new) as u32,
    };
    if let Some(rt) = wb.agent.conns.get_mut(&t.obs.conn).and_then(|c| c.rt.as_mut()) {
        rt.record_disk_edit(t.obs.turn, &t.obs.path, outcome, t.tool.as_deref());
    }
    wb.agent.chat_dirty = true;
    wb.agent.decor_dirty = true;
}

/// The store found unsaved changes under a disk change (its conflict dialog is up).
pub fn external_conflict(wb: &mut Workbench, doc: DocId) {
    if let Some(obs) = wb.agent.attribution.expect.remove(&doc) {
        let already = wb.agent.attribution.records.iter().rev().take(8).any(|r| r.path == obs.path && r.verdict == Verdict::Conflict);
        if !already {
            wb.agent.attribution.record(&obs, "modified", Verdict::Conflict);
            super::flag_turn(wb, &obs.conn, obs.turn, format!("changed {} on disk while it had your unsaved changes: your changes were kept", display(&obs.path)));
        }
    }
}

/// Process queued observations of files that are not open (and deletions), at most
/// [`BATCH`] per call. Returns whether more remain.
pub fn process(wb: &mut Workbench) -> bool {
    let now = ferrum_agent::util::now_ms();
    // Held reloads whose observation can be judged now (or that lost it): released.
    if !wb.agent.attribution.held.is_empty() {
        let t = &wb.agent.attribution;
        let ready: Vec<DocId> = t.held.iter().map(|(d, _)| *d).filter(|d| t.expect.get(d).is_none_or(|o| judgeable(wb, o, now))).collect();
        let t = &mut wb.agent.attribution;
        for d in ready {
            if let Some(i) = t.held.iter().position(|(x, _)| *x == d) {
                let (_, ev) = t.held.remove(i);
                t.released.push(ev);
            }
        }
    }
    let t = &mut wb.agent.attribution;
    t.ticks += 1;
    // An open document whose reload never came: the store loaded the file AFTER the agent
    // wrote it (a document Ferrum opened when the agent announced the edit, but the write
    // was faster). Its earlier text is unknown: observed and listed, not revertable here.
    // (Not one whose reload is here and waits for the agent's messages.)
    let stale: Vec<DocId> = t.expect.iter().filter(|(d, o)| now.saturating_sub(o.at_ms) >= 1500 && !t.held.iter().any(|(h, _)| h == *d)).map(|(d, _)| *d).collect();
    for d in stale {
        if let Some(o) = t.expect.remove(&d) {
            t.late.insert(o.path.clone());
            t.pending.insert(o.path.clone(), Observation { at_ms: 0, ..o });
        }
    }
    // Give the agent's tool-call report a moment to arrive (it may come right after the
    // write), and wait for the agent's messages sent before the change (the watermark).
    let t = &wb.agent.attribution;
    let ready: Vec<PathBuf> = t.pending.iter().filter(|(_, o)| now.saturating_sub(o.at_ms) >= 80 && judgeable(wb, o, now)).map(|(p, _)| p.clone()).take(BATCH).collect();
    let waiting = t.pending.len() - ready.len().min(t.pending.len());
    let t = &mut wb.agent.attribution;
    if waiting > 0 && ready.is_empty() {
        t.waited += 1;
    }
    t.max_batch = t.max_batch.max(ready.len());
    for p in ready {
        // A remote folder: the facts asked for when the event came (fresh ones: fetched
        // after it). Not here yet: the observation waits (bounded: after 10 s it is
        // processed as unknown = still there, without a content check).
        let exists = match super::hostfs::remote(wb).filter(|_| super::hostfs::folder_is_remote(wb)) {
            Some(r) => {
                let at = wb.agent.attribution.pending.get(&p).map_or(0, |o| o.at_ms);
                match r.facts.get(&p) {
                    Some(f) if f.at_ms >= at || at == 0 => f.present(),
                    _ if now.saturating_sub(at) < 10_000 && at != 0 => continue,
                    other => other.is_none_or(|f| f.present()),
                }
            }
            None => super::hostfs::exists_or(wb, &p, true),
        };
        let Some(obs) = wb.agent.attribution.pending.remove(&p) else { continue };
        wb.agent.attribution.processed += 1;
        let Some(rt) = wb.agent.conns.get(&obs.conn).and_then(|c| c.rt.as_ref()) else { continue };
        let claims = claims_for(rt, obs.turn, &obs.path);
        let kind_s = if !exists {
            "deleted"
        } else if obs.kind == FsEventKind::Created || obs.kind == FsEventKind::Renamed {
            "created"
        } else {
            "modified"
        };
        if claims.is_empty() && !exists && super::hostfs::doc_of(wb, &obs.path).is_none() {
            // Gone, never open, never named: a temporary file (an atomic write's), or a
            // deletion nobody here can attribute or review: not listed.
            continue;
        }
        if claims.is_empty() {
            wb.agent.attribution.record(&obs, kind_s, Verdict::External { why: "no tool call of the agent named this file".into() });
            wb.agent.chat_dirty = true;
            continue;
        }
        let tool = claims.last().map(|c| c.0.clone());
        let kind = if !exists {
            // A move tool call naming this path as its source: a rename.
            match claims.iter().find(|c| c.2 == ToolKind::Move) {
                Some(_) => {
                    let to = move_target(rt, obs.turn, &obs.path);
                    match to {
                        Some(to) => Kind::Rename { from: obs.path.clone(), to },
                        None => Kind::Delete { path: obs.path.clone() },
                    }
                }
                None => Kind::Delete { path: obs.path.clone() },
            }
        } else if kind_s == "created" {
            Kind::Create { path: obs.path.clone() }
        } else {
            Kind::DiskChange { path: obs.path.clone() }
        };
        // Content check for files we could not watch as documents: small files only.
        let mut by_content = false;
        if exists {
            let diffs: Vec<(Option<String>, String)> = claims.iter().flat_map(|c| c.1.clone()).collect();
            if !diffs.is_empty() {
                let text = super::hostfs::small_text(wb, &obs.path, super::host::MAX_SYNC_READ);
                match text {
                    Some(t) if content_matches(&t, &diffs) => by_content = true,
                    Some(_) => {
                        wb.agent.attribution.record(&obs, kind_s, Verdict::External { why: "the new content does not match the edit the agent announced".into() });
                        wb.agent.chat_dirty = true;
                        continue;
                    }
                    None => {}
                }
            }
        }
        // A file the agent changed that Ferrum had not loaded before the write (it was not
        // open, or its preload for the announced edit came after the write): its earlier
        // text is unknown, so the change cannot be reviewed or reverted here (said so).
        let unloaded = kind_s == "modified"
            && rt.turn(obs.turn).is_some_and(|t| !t.files.contains_key(&obs.path))
            && super::hostfs::doc_of(wb, &obs.path).is_none_or(|d| !wb.agent.attribution.expect.contains_key(&d));
        if let Some(rt) = wb.agent.conns.get_mut(&obs.conn).and_then(|c| c.rt.as_mut()) {
            rt.record_disk_event(obs.turn, kind, tool.as_deref());
        }
        if wb.agent.attribution.late.remove(&obs.path) || unloaded {
            super::flag_turn(
                wb,
                &obs.conn,
                obs.turn,
                "some files changed on disk before Ferrum had loaded their previous text: they are in the activity but cannot be reviewed or reverted here".into(),
            );
        }
        wb.agent.attribution.record(&obs, kind_s, Verdict::Agent { tool, by_content });
        wb.agent.chat_dirty = true;
        wb.agent.decor_dirty = true;
    }
    wb.agent.attribution.has_pending()
}

/// The destination a move tool call of `turn` names for `from` (its second location).
fn move_target(rt: &AgentRuntime, turn: TurnId, from: &Path) -> Option<PathBuf> {
    for e in rt.activity().turn_entries(turn) {
        if let Kind::Tool { tool_kind: ToolKind::Move, locations, .. } = &e.kind
            && locations.first().is_some_and(|l| l.path == from)
        {
            return locations.get(1).map(|l| l.path.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_matching_is_strict() {
        let d = vec![(Some("old".to_string()), "new line\n".to_string())];
        assert!(content_matches("a\nnew line\nb\n", &d));
        assert!(!content_matches("a\nsomething else\n", &d));
        let del = vec![(Some("gone\n".to_string()), String::new())];
        assert!(content_matches("a\n", &del));
        assert!(!content_matches("a\ngone\n", &del));
        assert!(content_matches("x\r\nnew line\r\n", &d));
    }
}
