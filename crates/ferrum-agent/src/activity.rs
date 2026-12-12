//! The activity log: an ordered, bounded, append-only record of what an agent did, per
//! turn. Two sources, kept apart:
//!
//! * **Observed** entries come from the editor-mediated capabilities (the runtime saw the
//!   read / write / command happen: ground truth), or from the editor's own observation of
//!   the disk while an agent tool call was running ([`Provenance::ObservedDisk`]).
//! * **Claimed** entries come from the agent's `tool_call` / `tool_call_update` reports
//!   (title, kind, locations, raw input): what the agent SAYS it does. A claimed entry is
//!   linked to the observed entries that happened while it ran ([`Entry::confirmed_by`]);
//!   one that never touched a mediated capability stays claimed.
//!
//! Floods are coalesced: past [`COALESCE_AFTER`] reads / searches / other tool reports in
//! one [`COALESCE_WINDOW_MS`] window, further ones fold into one [`Kind::Coalesced`] entry
//! that keeps the exact count, the number of distinct paths and a sample. Per-file read
//! coverage (what audit and presence need) is kept exactly in a side index regardless.
//! Edits, commands and permission requests are never coalesced. The log holds at most
//! `cap` entries: when it is full, the OLDEST TURN is evicted whole (never a turn in part,
//! never the running one); only a single turn larger than the cap ends in one
//! [`Kind::Overflow`] entry that counts what was dropped. What the agent claimed to WRITE is
//! kept apart in a per-turn index ([`ActivityLog::write_claims_for`]) that eviction and
//! overflow never touch (bounded to the last [`CLAIM_TURNS`] turns), so attribution and
//! review of a turn never depend on the log's fill level.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;

use ferrum_text::oplog::{Frontier, GroupId};

use crate::host::{EditPiece, ReadSource, TermExit};
use crate::policy::Approval;
use crate::protocol::{ToolCallFields, ToolContent, ToolKind, ToolStatus};

/// Stable id of an entry (unique per log, never reused).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(pub u64);

/// A prompt turn (one user prompt and everything the agent did for it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TurnId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provenance {
    /// Seen by the editor (mediated capability).
    Observed,
    /// Seen by the editor on disk / in a document while a claimed tool call ran.
    ObservedDisk,
    /// Reported by the agent only.
    Claimed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Status {
    Pending,
    Running,
    Done,
    Failed,
    Cancelled,
    Denied,
}

impl Status {
    pub fn is_active(self) -> bool {
        matches!(self, Status::Pending | Status::Running)
    }

    pub fn from_tool(s: &ToolStatus) -> Status {
        match s {
            ToolStatus::Pending | ToolStatus::Other(_) => Status::Pending,
            ToolStatus::InProgress => Status::Running,
            ToolStatus::Completed => Status::Done,
            ToolStatus::Failed => Status::Failed,
        }
    }
}

/// A place in a file: 0-based, half-open line range when known.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Location {
    pub path: PathBuf,
    pub lines: Option<Range<u32>>,
}

/// What an entry records.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    TurnStart { prompt_chars: u64 },
    TurnEnd { stop: String },
    /// A message (or thought) began; `chars` grows as chunks arrive.
    Message { thought: bool, chars: u64 },
    Plan { entries: u32, completed: u32 },
    Read {
        path: PathBuf,
        /// Lines returned (0-based, half-open); `None` = the whole file.
        lines: Option<Range<u32>>,
        /// Lines in the document at read time.
        total_lines: u32,
        bytes: u64,
        source: Option<ReadSource>,
        version: Option<u64>,
    },
    Search { query: Option<String>, results: Option<u64> },
    Edit {
        path: PathBuf,
        pieces: Vec<EditPiece>,
        lines_added: u32,
        lines_removed: u32,
        group: GroupId,
        minimal: bool,
        version_before: u64,
        version_after: u64,
        created: bool,
        /// Committed frontier after the edit (replay step).
        frontier_after: Frontier,
    },
    Create { path: PathBuf },
    Delete { path: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    Command {
        argv: Vec<String>,
        cwd: PathBuf,
        approval: Option<Approval>,
        exit: Option<TermExit>,
        started_ms: u64,
        duration_ms: Option<u64>,
        output_bytes: u64,
        truncated: bool,
        /// `terminal/output` / `wait_for_exit` calls by the agent.
        output_fetches: u32,
        /// The agent fetched the output after the command had exited.
        fetched_after_exit: bool,
        /// Looks like a test / build / type check.
        is_check: bool,
    },
    /// An agent-reported tool call.
    Tool {
        tool_kind: ToolKind,
        title: String,
        name: Option<String>,
        locations: Vec<Location>,
        /// `rawInput.command` as reported (agents that run commands themselves).
        command: Option<String>,
        /// Diff content the agent attached: (path, lines added, lines removed).
        diffs: Vec<(PathBuf, u32, u32)>,
    },
    Permission { what: String, answer: Option<String>, allowed: Option<bool> },
    Coalesced { what: &'static str, count: u64, paths: u64, sample: Vec<PathBuf> },
    /// The editor saw a file change on disk while a claimed tool call ran.
    DiskChange { path: PathBuf },
    Overflow { dropped: u64 },
}

impl Kind {
    fn coalesce_class(&self, prov: Provenance) -> Option<&'static str> {
        match self {
            Kind::Read { .. } => Some("read"),
            Kind::Search { .. } => Some("search"),
            Kind::Tool { tool_kind, .. } if prov == Provenance::Claimed => match tool_kind {
                ToolKind::Read => Some("read"),
                ToolKind::Search => Some("search"),
                ToolKind::Fetch => Some("fetch"),
                ToolKind::Think | ToolKind::Other(_) => Some("tool"),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn path(&self) -> Option<&PathBuf> {
        match self {
            Kind::Read { path, .. } | Kind::Edit { path, .. } | Kind::Create { path } | Kind::Delete { path } | Kind::DiskChange { path } => Some(path),
            Kind::Rename { to, .. } => Some(to),
            _ => None,
        }
    }
}

/// One record.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: EntryId,
    pub turn: TurnId,
    /// Wall-clock milliseconds when it started.
    pub at_ms: u64,
    pub status: Status,
    pub provenance: Provenance,
    pub kind: Kind,
    pub location: Option<Location>,
    /// The agent tool call this belongs to (claimed entries: their own id; observed ones:
    /// the claimed tool call that was running, if one matched).
    pub tool_call: Option<String>,
    /// Claimed entries: observed entries that happened while it ran.
    pub confirmed_by: Vec<EntryId>,
}

/// Read coverage of one file (exact, never coalesced).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadSpan {
    pub entry: EntryId,
    pub turn: TurnId,
    pub lines: Option<Range<u32>>,
    pub total_lines: u32,
    pub version: Option<u64>,
    pub provenance: Provenance,
    pub at_ms: u64,
}

/// Floods: after this many coalescible entries of one class in one window...
pub const COALESCE_AFTER: usize = 20;
pub const COALESCE_WINDOW_MS: u64 = 1000;
/// Distinct paths remembered per coalesced entry.
const COALESCE_PATHS: usize = 4096;
/// Files with read coverage kept.
const MAX_COVERAGE_FILES: usize = 20_000;
/// Spans kept per file.
const MAX_SPANS_PER_FILE: usize = 256;
/// Turns whose write claims are kept (older ones are no longer reviewable here).
pub const CLAIM_TURNS: usize = 64;
/// Tool calls with write claims kept per turn.
const CLAIMS_PER_TURN: usize = 100_000;
/// Paths kept per claimed tool call.
const PATHS_PER_CLAIM: usize = 64;

/// What one agent tool call claimed to write (merged over its reports).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WriteClaim {
    pub kind: Option<ToolKind>,
    pub paths: Vec<PathBuf>,
    pub has_diff: bool,
}

impl WriteClaim {
    pub fn writes(&self) -> bool {
        self.has_diff || self.kind.as_ref().is_some_and(ToolKind::writes)
    }
}

#[derive(Default)]
struct Window {
    class: &'static str,
    start_ms: u64,
    count: usize,
    coalesced: Option<usize>,
    paths: HashSet<PathBuf>,
}

/// The log of one agent session.
pub struct ActivityLog {
    entries: Vec<Entry>,
    cap: usize,
    next: u64,
    overflow: Option<usize>,
    windows: Vec<Window>,
    tool_entries: HashMap<String, usize>,
    coverage: HashMap<PathBuf, Vec<ReadSpan>>,
    generation: u64,
    current_turn: Option<TurnId>,
    /// Per turn: tool call id -> what it claimed to write (see the module docs).
    claims: std::collections::BTreeMap<TurnId, HashMap<String, WriteClaim>>,
    /// Tool calls that started a subagent which keeps running after its turn (a background
    /// subagent): the end of the turn does not end their entries. Bounded.
    /// (By the order each was noted in, for the bound.)
    outliving: HashMap<String, u64>,
    outliving_seq: u64,
    /// Entries dropped by whole-turn eviction (diagnostics).
    pub evicted: u64,
}

/// Background subagents whose entries are kept running past their turn.
const MAX_OUTLIVING: usize = 1024;

impl Default for ActivityLog {
    fn default() -> Self {
        ActivityLog::new(10_000)
    }
}

impl ActivityLog {
    pub fn new(cap: usize) -> ActivityLog {
        ActivityLog {
            entries: Vec::new(),
            cap: cap.max(16),
            next: 1,
            overflow: None,
            windows: Vec::new(),
            tool_entries: HashMap::new(),
            coverage: HashMap::new(),
            generation: 0,
            current_turn: None,
            claims: std::collections::BTreeMap::new(),
            outliving: HashMap::new(),
            outliving_seq: 0,
            evicted: 0,
        }
    }

    /// The tool calls of `turn` that claimed to write `path` (by location or diff), with
    /// their kind: never affected by eviction or overflow.
    pub fn write_claims_for(&self, turn: TurnId, path: &std::path::Path) -> Vec<(String, ToolKind)> {
        let Some(m) = self.claims.get(&turn) else { return vec![] };
        let mut v: Vec<(String, ToolKind)> =
            m.iter().filter(|(_, c)| c.writes() && c.paths.iter().any(|p| p == path)).map(|(id, c)| (id.clone(), c.kind.clone().unwrap_or(ToolKind::Other("other".into())))).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Every write claim of `turn` (tool call id -> claim).
    pub fn write_claims(&self, turn: TurnId) -> Option<&HashMap<String, WriteClaim>> {
        self.claims.get(&turn)
    }

    fn note_claim(&mut self, turn: TurnId, fields: &ToolCallFields) {
        let m = self.claims.entry(turn).or_default();
        if !m.contains_key(&fields.id) && m.len() >= CLAIMS_PER_TURN {
            return;
        }
        let c = m.entry(fields.id.clone()).or_default();
        if let Some(k) = &fields.kind {
            c.kind = Some(k.clone());
        }
        let mut add = |p: &PathBuf| {
            if c.paths.len() < PATHS_PER_CLAIM && !c.paths.contains(p) {
                c.paths.push(p.clone());
            }
        };
        for l in fields.locations.iter().flatten() {
            add(&l.path);
        }
        for x in fields.content.iter().flatten() {
            if let ToolContent::Diff { path, .. } = x {
                add(path);
                c.has_diff = true;
            }
        }
        while self.claims.len() > CLAIM_TURNS {
            let Some(first) = self.claims.keys().next().copied() else { break };
            self.claims.remove(&first);
        }
    }

    /// Evict the oldest turn that is not running (all of its entries). False when there is
    /// none to evict.
    fn evict_oldest_turn(&mut self) -> bool {
        let Some(victim) = self.entries.iter().map(|e| e.turn).find(|t| Some(*t) != self.current_turn) else { return false };
        let before = self.entries.len();
        self.entries.retain(|e| e.turn != victim);
        self.evicted += (before - self.entries.len()) as u64;
        // indices moved: rebuild what points into `entries`
        self.tool_entries.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if e.provenance == Provenance::Claimed
                && matches!(e.kind, Kind::Tool { .. })
                && let Some(t) = &e.tool_call
            {
                self.tool_entries.insert(t.clone(), i);
            }
        }
        self.overflow = self.entries.iter().position(|e| matches!(e.kind, Kind::Overflow { .. }));
        for w in &mut self.windows {
            w.coalesced = None;
        }
        true
    }

    /// Bumps on every change (a cheap "repaint needed" key for the UI).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn turn_entries(&self, turn: TurnId) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(move |e| e.turn == turn)
    }

    pub fn get(&self, id: EntryId) -> Option<&Entry> {
        // ids are increasing: binary search
        self.entries.binary_search_by_key(&id, |e| e.id).ok().map(|i| &self.entries[i])
    }

    pub fn get_mut(&mut self, id: EntryId) -> Option<&mut Entry> {
        self.generation += 1;
        self.entries.binary_search_by_key(&id, |e| e.id).ok().map(|i| &mut self.entries[i])
    }

    pub fn current_turn(&self) -> Option<TurnId> {
        self.current_turn
    }

    /// Exact read coverage of a file (all turns).
    pub fn read_coverage(&self, path: &std::path::Path) -> &[ReadSpan] {
        self.coverage.get(path).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn begin_turn(&mut self, turn: TurnId, at_ms: u64, prompt_chars: u64) -> EntryId {
        self.current_turn = Some(turn);
        self.windows.clear();
        self.push(turn, at_ms, Status::Done, Provenance::Observed, Kind::TurnStart { prompt_chars }, None, None)
    }

    pub fn end_turn(&mut self, turn: TurnId, at_ms: u64, stop: &str) -> EntryId {
        // whatever the agent left running is over now, except a subagent in the background
        let outliving = &self.outliving;
        for e in self.entries.iter_mut().filter(|e| e.turn == turn && e.status.is_active() && !e.tool_call.as_ref().is_some_and(|t| outliving.contains_key(t))) {
            e.status = if stop == "cancelled" { Status::Cancelled } else { Status::Done };
        }
        let id = self.push(turn, at_ms, Status::Done, Provenance::Observed, Kind::TurnEnd { stop: stop.into() }, None, None);
        if self.current_turn == Some(turn) {
            self.current_turn = None;
        }
        id
    }

    /// Append an entry (coalescing floods). Returns the id of the entry that holds it
    /// (a coalesced entry's id when folded).
    #[allow(clippy::too_many_arguments)]
    pub fn push(
        &mut self,
        turn: TurnId,
        at_ms: u64,
        status: Status,
        provenance: Provenance,
        kind: Kind,
        location: Option<Location>,
        tool_call: Option<String>,
    ) -> EntryId {
        self.generation += 1;
        if let Kind::Read { path, lines, total_lines, version, .. } = &kind {
            self.add_coverage(path.clone(), ReadSpan {
                entry: EntryId(self.next),
                turn,
                lines: lines.clone(),
                total_lines: *total_lines,
                version: *version,
                provenance,
                at_ms,
            });
        }
        if let Some(class) = kind.coalesce_class(provenance) {
            let path = kind.path().cloned().or_else(|| location.as_ref().map(|l| l.path.clone()));
            let wi = match self.windows.iter().position(|w| w.class == class) {
                Some(i) => i,
                None => {
                    self.windows.push(Window { class, start_ms: at_ms, ..Default::default() });
                    self.windows.len() - 1
                }
            };
            let w = &mut self.windows[wi];
            if at_ms.saturating_sub(w.start_ms) > COALESCE_WINDOW_MS {
                *w = Window { class, start_ms: at_ms, ..Default::default() };
            }
            w.count += 1;
            if w.count > COALESCE_AFTER {
                if let Some(p) = &path
                    && w.paths.len() < COALESCE_PATHS
                {
                    w.paths.insert(p.clone());
                }
                let npaths = w.paths.len() as u64;
                if let Some(ci) = w.coalesced
                    && ci < self.entries.len()
                    && let Kind::Coalesced { count, paths, sample, .. } = &mut self.entries[ci].kind
                {
                    *count += 1;
                    *paths = npaths;
                    if let Some(p) = path
                        && sample.len() < 8
                        && !sample.contains(&p)
                    {
                        sample.push(p);
                    }
                    return self.entries[ci].id;
                }
                let sample = path.into_iter().collect();
                let id = self.append(turn, at_ms, Status::Done, provenance, Kind::Coalesced { what: class, count: 1, paths: npaths, sample }, None, None);
                if let Some(i) = self.entries.iter().rposition(|e| e.id == id) {
                    self.windows[wi].coalesced = Some(i);
                }
                return id;
            }
        }
        self.append(turn, at_ms, status, provenance, kind, location, tool_call)
    }

    #[allow(clippy::too_many_arguments)]
    fn append(
        &mut self,
        turn: TurnId,
        at_ms: u64,
        status: Status,
        provenance: Provenance,
        kind: Kind,
        location: Option<Location>,
        tool_call: Option<String>,
    ) -> EntryId {
        let id = EntryId(self.next);
        self.next += 1;
        while self.entries.len() >= self.cap && self.evict_oldest_turn() {}
        if self.entries.len() >= self.cap {
            // keep the overflow counter as the last word
            match self.overflow {
                Some(i) => {
                    if let Kind::Overflow { dropped } = &mut self.entries[i].kind {
                        *dropped += 1;
                    }
                    return self.entries[i].id;
                }
                None => {
                    self.entries.push(Entry {
                        id,
                        turn,
                        at_ms,
                        status: Status::Done,
                        provenance: Provenance::Observed,
                        kind: Kind::Overflow { dropped: 1 },
                        location: None,
                        tool_call: None,
                        confirmed_by: Vec::new(),
                    });
                    self.overflow = Some(self.entries.len() - 1);
                    return id;
                }
            }
        }
        self.entries.push(Entry { id, turn, at_ms, status, provenance, kind, location, tool_call, confirmed_by: Vec::new() });
        id
    }

    fn add_coverage(&mut self, path: PathBuf, span: ReadSpan) {
        if !self.coverage.contains_key(&path) && self.coverage.len() >= MAX_COVERAGE_FILES {
            return;
        }
        let v = self.coverage.entry(path).or_default();
        if v.len() >= MAX_SPANS_PER_FILE {
            // keep the first and the newest spans: merge the oldest two of the middle
            v.remove(1);
        }
        v.push(span);
    }

    /// Create or update the claimed entry of an agent tool call.
    pub fn on_tool_call(&mut self, turn: TurnId, at_ms: u64, fields: &ToolCallFields, create: bool) -> Option<EntryId> {
        self.generation += 1;
        self.note_claim(turn, fields);
        if let Some(&i) = self.tool_entries.get(&fields.id)
            && i < self.entries.len()
            && self.entries[i].tool_call.as_deref() == Some(fields.id.as_str())
        {
            let e = &mut self.entries[i];
            if let Some(s) = &fields.status {
                e.status = Status::from_tool(s);
            }
            if let Kind::Tool { title, locations, command, diffs, tool_kind, name } = &mut e.kind {
                if let Some(t) = &fields.title {
                    *title = t.clone();
                }
                if let Some(k) = &fields.kind {
                    *tool_kind = k.clone();
                }
                if fields.name.is_some() {
                    *name = fields.name.clone();
                }
                if let Some(l) = &fields.locations {
                    *locations = l.iter().map(loc).collect();
                    e.location = locations.first().cloned();
                }
                if let Some(c) = raw_command(fields) {
                    *command = Some(c);
                }
                if let Some(c) = &fields.content {
                    *diffs = claimed_diffs(c);
                }
            }
            return Some(e.id);
        }
        // A new tool call (or an update for one we never saw: recorded the same way).
        let _ = create;
        let locations: Vec<Location> = fields.locations.as_ref().map(|l| l.iter().map(loc).collect()).unwrap_or_default();
        let location = locations.first().cloned();
        let kind = Kind::Tool {
            tool_kind: fields.kind.clone().unwrap_or(ToolKind::Other("other".into())),
            title: fields.title.clone().unwrap_or_default(),
            name: fields.name.clone(),
            locations,
            command: raw_command(fields),
            diffs: fields.content.as_deref().map(claimed_diffs).unwrap_or_default(),
        };
        let status = fields.status.as_ref().map_or(Status::Pending, Status::from_tool);
        let id = self.push(turn, at_ms, status, Provenance::Claimed, kind, location, Some(fields.id.clone()));
        if let Some(i) = self.entries.iter().rposition(|e| e.id == id)
            && matches!(self.entries[i].kind, Kind::Tool { .. })
        {
            self.tool_entries.insert(fields.id.clone(), i);
        }
        Some(id)
    }

    /// The claimed tool call (still active) an observed capability use most likely
    /// belongs to: the newest active one whose kind fits and whose locations (if any)
    /// include `path`. ACP requests carry no tool-call id, so this is a best guess and is
    /// labelled as such ("during tool call X").
    pub fn active_tool_for(&self, turn: TurnId, fits: &dyn Fn(&ToolKind) -> bool, path: Option<&std::path::Path>) -> Option<(EntryId, String)> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.turn == turn && e.provenance == Provenance::Claimed && e.status.is_active())
            .find_map(|e| match &e.kind {
                Kind::Tool { tool_kind, locations, .. } if fits(tool_kind) => {
                    let ok = match path {
                        Some(p) => locations.is_empty() || locations.iter().any(|l| l.path == p),
                        None => true,
                    };
                    ok.then(|| (e.id, e.tool_call.clone().unwrap_or_default()))
                }
                _ => None,
            })
    }

    /// The newest claimed write-kind tool call of `turn` (any status) that names `path` in
    /// its locations or diffs: for a disk change seen just after the agent reported the
    /// tool call finished.
    pub fn claimed_write_of(&self, turn: TurnId, path: &std::path::Path) -> Option<(EntryId, String)> {
        self.entries.iter().rev().filter(|e| e.turn == turn && e.provenance == Provenance::Claimed && e.status != Status::Failed).find_map(|e| match &e.kind {
            Kind::Tool { tool_kind, locations, diffs, .. }
                if tool_kind.writes() && (locations.iter().any(|l| l.path == path) || diffs.iter().any(|d| d.0 == path)) =>
            {
                Some((e.id, e.tool_call.clone().unwrap_or_default()))
            }
            _ => None,
        })
    }

    /// Link an observed entry to the claimed tool call it belongs to.
    pub fn confirm(&mut self, claimed: EntryId, observed: EntryId) {
        let tc = self.get(claimed).and_then(|e| e.tool_call.clone());
        if let Some(e) = self.get_mut(claimed)
            && !e.confirmed_by.contains(&observed)
        {
            e.confirmed_by.push(observed);
        }
        if let Some(e) = self.get_mut(observed) {
            e.tool_call = tc;
        }
    }

    /// Mark every active entry of a turn cancelled (the user cancelled the turn).
    pub fn cancel_active(&mut self, turn: TurnId) {
        self.generation += 1;
        let outliving = &self.outliving;
        for e in self.entries.iter_mut().filter(|e| e.turn == turn && e.status.is_active() && !e.tool_call.as_ref().is_some_and(|t| outliving.contains_key(t))) {
            e.status = Status::Cancelled;
        }
    }

    /// What tool call `id` says about the subagent it started (`marker`: everything known of
    /// it, `None` for a call that starts none the runtime keeps): while it runs in the
    /// background, with an end that will be reported, the end or the cancelling of its turn
    /// leaves its entry running; a stopped one is cancelled. Bounded: the oldest kept goes.
    pub fn note_subagent(&mut self, id: &str, marker: Option<&crate::subagent::SubagentInfo>) {
        let Some(m) = marker else {
            self.outliving.remove(id);
            return;
        };
        let state = m.state.unwrap_or_default();
        if m.background == Some(true) && m.end_unknown != Some(true) && !state.is_ended() {
            if !self.outliving.contains_key(id)
                && self.outliving.len() >= MAX_OUTLIVING
                && let Some(old) = self.outliving.iter().min_by_key(|(_, n)| **n).map(|(k, _)| k.clone())
            {
                self.outliving.remove(&old);
            }
            if !self.outliving.contains_key(id) {
                self.outliving_seq += 1;
                self.outliving.insert(id.to_string(), self.outliving_seq);
            }
        } else {
            self.outliving.remove(id);
        }
        if state == crate::subagent::SubagentState::Stopped {
            self.subagent_ended(id, true);
        }
    }

    /// The agent is gone: every entry kept running past its turn ends.
    pub fn subagents_gone(&mut self) {
        let ids: Vec<String> = self.outliving.keys().cloned().collect();
        for id in ids {
            self.subagent_ended(&id, true);
        }
    }

    /// The subagent started by tool call `id` is over without the agent's own report
    /// (`stopped`: it was stopped): an entry still active is cancelled (or done).
    pub fn subagent_ended(&mut self, id: &str, stopped: bool) {
        self.outliving.remove(id);
        if let Some(&i) = self.tool_entries.get(id)
            && let Some(e) = self.entries.get_mut(i)
            && e.tool_call.as_deref() == Some(id)
            && (e.status.is_active() || (stopped && e.status == Status::Failed))
        {
            self.generation += 1;
            e.status = if stopped { Status::Cancelled } else { Status::Done };
        }
    }
}

fn loc(l: &crate::protocol::ToolLocation) -> Location {
    Location { path: l.path.clone(), lines: l.line.map(|n| n - 1..n) }
}

fn raw_command(f: &ToolCallFields) -> Option<String> {
    let c = f.raw_input.as_ref()?.get("command")?;
    match c {
        serde_json::Value::String(s) => Some(s.chars().take(4096).collect()),
        serde_json::Value::Array(a) => Some(
            a.iter().filter_map(|x| x.as_str()).take(256).collect::<Vec<_>>().join(" ").chars().take(4096).collect(),
        ),
        _ => None,
    }
}

fn claimed_diffs(c: &[ToolContent]) -> Vec<(PathBuf, u32, u32)> {
    c.iter()
        .filter_map(|x| match x {
            ToolContent::Diff { path, old_text, new_text, .. } => {
                let old = old_text.as_deref().unwrap_or("");
                let (mut add, mut del) = (0u32, 0u32);
                for h in crate::diff::line_hunks(old, new_text) {
                    add += (h.new.end - h.new.start) as u32;
                    del += (h.old.end - h.old.start) as u32;
                }
                Some((path.clone(), add, del))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tc(id: &str, kind: &str, path: &str) -> ToolCallFields {
        ToolCallFields::parse(&serde_json::json!({"toolCallId": id, "kind": kind, "status": "completed", "locations": [{"path": path}]})).unwrap()
    }

    fn launch(id: &str, status: &str, sub: serde_json::Value) -> ToolCallFields {
        ToolCallFields::parse(&serde_json::json!({"toolCallId": id, "kind": "think", "status": status, "title": "Subagent: look", "_meta": {"ferrum": {"subagent": sub}}})).unwrap()
    }

    fn status_of(log: &ActivityLog, id: &str) -> Status {
        log.entries().iter().find(|e| e.tool_call.as_deref() == Some(id)).map(|e| e.status).unwrap()
    }

    /// A subagent in the background is not a finished step while it runs: the end of its turn
    /// (or stopping the turn) leaves its entry running; a foreground one ends with the turn.
    #[test]
    fn a_background_subagent_outlives_its_turn_in_the_log() {
        use serde_json::json;
        let mut log = ActivityLog::new(100);
        log.begin_turn(TurnId(1), 0, 1);
        let fg = launch("fg", "pending", json!({"state": "running", "background": false}));
        let bg = launch("bg", "in_progress", json!({"state": "running", "background": true}));
        for f in [&fg, &bg] {
            log.on_tool_call(TurnId(1), 1, f, true);
            log.note_subagent(&f.id, f.subagent.as_deref());
        }
        log.end_turn(TurnId(1), 10, "end_turn");
        assert_eq!(status_of(&log, "fg"), Status::Done);
        assert_eq!(status_of(&log, "bg"), Status::Running, "still running after its turn");
        // its end arrives later
        let done = launch("bg", "completed", json!({"state": "done", "background": true}));
        log.on_tool_call(TurnId(1), 20, &done, false);
        log.note_subagent("bg", done.subagent.as_deref());
        assert_eq!(status_of(&log, "bg"), Status::Done);

        // stopping the turn: the foreground one is cancelled, the background one keeps running
        log.begin_turn(TurnId(2), 30, 1);
        let fg2 = launch("fg2", "pending", json!({"state": "running", "background": false}));
        let bg2 = launch("bg2", "in_progress", json!({"state": "running", "background": true}));
        for f in [&fg2, &bg2] {
            log.on_tool_call(TurnId(2), 31, f, true);
            log.note_subagent(&f.id, f.subagent.as_deref());
        }
        log.cancel_active(TurnId(2));
        log.end_turn(TurnId(2), 40, "cancelled");
        assert_eq!(status_of(&log, "fg2"), Status::Cancelled);
        assert_eq!(status_of(&log, "bg2"), Status::Running);
        // stopped by itself: cancelled, not failed
        let stopped = launch("bg2", "failed", json!({"state": "stopped", "background": true}));
        log.on_tool_call(TurnId(2), 50, &stopped, false);
        log.note_subagent("bg2", stopped.subagent.as_deref());
        assert_eq!(status_of(&log, "bg2"), Status::Cancelled);
        // a call that starts no subagent is untouched
        log.note_subagent("fg", None);
        assert_eq!(status_of(&log, "fg"), Status::Done);
    }

    /// Launches whose end is never reported and runs the runtime does not keep take no room;
    /// at the bound the oldest goes, so a new background subagent still outlives its turn.
    #[test]
    fn subagents_kept_past_their_turn_are_bounded_without_mislabeling_new_ones() {
        use serde_json::json;
        let mut log = ActivityLog::new(1 << 20);
        log.begin_turn(TurnId(1), 0, 1);
        for i in 0..MAX_OUTLIVING {
            let r = launch(&format!("r{i}"), "completed", json!({"state": "running", "background": true, "endUnknown": true}));
            log.on_tool_call(TurnId(1), 1, &r, true);
            log.note_subagent(&r.id, r.subagent.as_deref());
        }
        log.end_turn(TurnId(1), 2, "end_turn");
        log.begin_turn(TurnId(2), 3, 1);
        let bg = launch("bg", "in_progress", json!({"state": "running", "background": true}));
        log.on_tool_call(TurnId(2), 4, &bg, true);
        log.note_subagent("bg", bg.subagent.as_deref());
        log.end_turn(TurnId(2), 5, "end_turn");
        assert_eq!(status_of(&log, "bg"), Status::Running, "a remote launch takes no room");
        // the bound full of running ones: the oldest goes for the newest
        for t in 3..3 + MAX_OUTLIVING as u64 + 1 {
            log.begin_turn(TurnId(t), t * 10, 1);
            let f = launch(&format!("b{t}"), "in_progress", json!({"state": "running", "background": true}));
            log.on_tool_call(TurnId(t), t * 10, &f, true);
            log.note_subagent(&f.id, f.subagent.as_deref());
            log.end_turn(TurnId(t), t * 10 + 1, "end_turn");
            assert_eq!(status_of(&log, &f.id), Status::Running, "{}", f.id);
        }
        assert!(log.outliving.len() <= MAX_OUTLIVING);
        // a call that is no subagent the runtime keeps lets go of its place
        log.note_subagent("bg", None);
        assert!(!log.outliving.contains_key("bg"));
        // the agent is gone: what still outlives its turn is cancelled
        log.subagents_gone();
        assert!(log.outliving.is_empty());
        assert_eq!(status_of(&log, &format!("b{}", 2 + MAX_OUTLIVING as u64 + 1)), Status::Cancelled);
    }

    #[test]
    fn a_full_log_evicts_whole_old_turns_and_keeps_write_claims() {
        let mut log = ActivityLog::new(100);
        log.begin_turn(TurnId(1), 0, 1);
        for i in 0..150 {
            log.on_tool_call(TurnId(1), i, &tc(&format!("e{i}"), "edit", &format!("/w/f{}", i % 7)), true);
        }
        log.end_turn(TurnId(1), 200, "done");
        // turn 1 alone overflowed (it was running): the overflow counter is the last word
        assert!(log.entries().iter().any(|e| matches!(e.kind, Kind::Overflow { .. })));
        // ... but every write claim of it is kept
        assert_eq!(log.write_claims_for(TurnId(1), std::path::Path::new("/w/f3")).len(), (0..150).filter(|i| i % 7 == 3).count());
        log.begin_turn(TurnId(2), 300, 1);
        log.on_tool_call(TurnId(2), 301, &tc("a", "edit", "/w/a.txt"), true);
        // turn 1 was evicted WHOLE, turn 2 is complete
        assert!(log.entries().iter().all(|e| e.turn == TurnId(2)), "{:?}", log.entries().iter().map(|e| e.turn).collect::<Vec<_>>());
        assert!(log.turn_entries(TurnId(2)).any(|e| e.tool_call.as_deref() == Some("a")));
        assert_eq!(log.write_claims_for(TurnId(2), std::path::Path::new("/w/a.txt")), vec![("a".to_string(), ToolKind::Edit)]);
        // an update of the claimed tool call still finds its entry after the eviction
        let mut u = tc("a", "edit", "/w/a.txt");
        u.status = Some(ToolStatus::InProgress);
        log.on_tool_call(TurnId(2), 302, &u, false);
        assert_eq!(log.turn_entries(TurnId(2)).filter(|e| e.tool_call.as_deref() == Some("a")).count(), 1);
        assert!(log.evicted > 0);
    }
}
