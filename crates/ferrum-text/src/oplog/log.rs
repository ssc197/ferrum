//! In-memory storage of a buffer's op log: compact run records, their text in a chunked
//! arena (or, for the run still growing, in a reusable scratch buffer), attribution side
//! lists, the commit pointer and the sink.
//!
//! Commit rule: a run is *committed* (and delivered to the [`OpSink`], in order, exactly
//! once) as soon as it is sealed — it can no longer grow, because a later op did not
//! coalesce into it, or [`OpLog::seal`] ran (undo / redo, a checkpoint, `flush_ops`) — and
//! no atomic hold ([`Buffer::begin_atomic`](crate::Buffer::begin_atomic)) is open. Runs
//! created while a hold is open stay pending until every open hold is released (each
//! `commit` / `restore` releases its own hold only), and a `restore` drops the runs since
//! its checkpoint from the log as if they never happened. Committed runs are never removed.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ropey::RopeSlice;

use super::attr::{BASE, Seg};
use super::{Author, DocKey, EditContext, Frontier, GroupId, Op, OpId, OpKindRef, OpOrigin, OpRange, OpRef, OpSink, OpStatus, ReplicaId};

pub(crate) const NONE: u32 = u32::MAX;
/// Texts at least this long get their own arena chunk and never coalesce.
const LARGE: usize = 16 << 10;
/// The growing run stops coalescing past this many bytes.
const MAX_OPEN: usize = 8 << 10;
const MIN_CHUNK: usize = 1 << 10;
const MAX_CHUNK: usize = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunKind {
    Ins,
    DelF,
    DelB,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum OriginKind {
    Edit,
    Undo,
    Redo,
    Revert,
    Rollback,
}

/// Why an op is created: its origin kind and (for inverse ops) the run / first unit it
/// targets (the range length is the op's own length).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    pub kind: OriginKind,
    pub run: u32,
    pub unit: u32,
}

impl Origin {
    pub const EDIT: Origin = Origin { kind: OriginKind::Edit, run: NONE, unit: 0 };

    pub fn of(kind: OriginKind, run: u32, unit: u32) -> Origin {
        Origin { kind, run, unit }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextLoc {
    /// In the scratch buffer of the open run.
    Open,
    Arena { chunk: u32, off: u32, len: u32 },
    /// The same document-order text as another run (undo / redo / rollback ops).
    Same(u32),
    /// An open insert run of a multi-cursor burst (text in `OpLog::multi`).
    Multi,
    Evicted,
}

/// One op run (see [`Op`]); positions and lengths in chars.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Run {
    pub seq: u64,
    pub pos: u64,
    pub time_ms: u64,
    pub group: GroupId,
    pub text: TextLoc,
    pub len: u32,
    /// Pool range: for deletes the attribution of the removed chars, for inserts an
    /// explicit attribution (`attr == NONE`: the run's own units).
    pub attr: u32,
    pub attr_len: u32,
    pub origin: Origin,
    pub author: u16,
    pub replica: u16,
    pub kind: RunKind,
    /// Text bytes owned by this run (counted against the undo budget).
    pub own_bytes: u32,
}

impl Run {
    pub fn is_insert(&self) -> bool {
        self.kind == RunKind::Ins
    }
}

/// Why the log cannot answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogError {
    /// The text of an op needed for the answer was evicted from memory (undo budget).
    Evicted,
    /// The frontier names an op this log does not contain.
    UnknownOp(OpId),
}

impl std::fmt::Display for LogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogError::Evicted => write!(f, "op text was evicted from memory"),
            LogError::UnknownOp(id) => write!(f, "unknown op {id:?}"),
        }
    }
}

impl std::error::Error for LogError {}

/// Sizes of a buffer's op log ([`Buffer::op_log_stats`](crate::Buffer::op_log_stats)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpLogStats {
    /// Op runs in the log.
    pub runs: usize,
    /// Unit ops (chars inserted + deleted).
    pub units: u64,
    pub committed: usize,
    pub pending: usize,
    /// Text bytes held in memory.
    pub text_bytes: usize,
    /// Heap bytes of run records, arena chunks (capacity), side lists and scratch.
    pub heap_bytes: usize,
    pub authors: Vec<Author>,
    /// Runs whose text was evicted by the undo budget.
    pub evicted_runs: usize,
    /// Runs (and their text bytes) the undo budget evicted but whose text is retained
    /// until a consumer (sink / `take_committed`) has received them. Zero without one.
    pub retained_runs: usize,
    pub retained_bytes: usize,
}

#[derive(Debug)]
enum ChunkText {
    Small(String),
    /// A text of its own (>= LARGE): shared, so applying it never copies it again.
    Large(Arc<String>),
}

#[derive(Debug)]
struct Chunk {
    text: ChunkText,
    live: usize,
}

impl Chunk {
    fn str(&self) -> &str {
        match &self.text {
            ChunkText::Small(s) => s,
            ChunkText::Large(s) => s,
        }
    }
}

#[derive(Debug, Default)]
struct Arena {
    chunks: Vec<Chunk>,
    /// Chunk receiving small texts.
    cur: Option<u32>,
    bytes: usize,
}

/// Text taken out of the log (cheap for large texts), so the buffer can apply it while
/// the log is being appended to.
pub(crate) enum Shared {
    Arc(Arc<String>, usize, usize),
    Owned(String),
}

impl Shared {
    pub fn as_str(&self) -> &str {
        match self {
            Shared::Arc(s, a, b) => &s[*a..*b],
            Shared::Owned(s) => s,
        }
    }
}

impl Arena {
    fn get(&self, chunk: u32, off: u32, len: u32) -> &str {
        &self.chunks[chunk as usize].str()[off as usize..off as usize + len as usize]
    }

    fn shared(&self, chunk: u32, off: u32, len: u32) -> Shared {
        match &self.chunks[chunk as usize].text {
            ChunkText::Large(a) => Shared::Arc(a.clone(), off as usize, (off + len) as usize),
            ChunkText::Small(s) => Shared::Owned(s[off as usize..(off + len) as usize].to_string()),
        }
    }

    fn small(&mut self, n: usize) -> (u32, &mut String) {
        let fits = self.cur.is_some_and(|c| match &self.chunks[c as usize].text {
            ChunkText::Small(t) => t.capacity() - t.len() >= n,
            ChunkText::Large(_) => false,
        });
        if !fits {
            let prev = self.cur.map_or(0, |c| match &self.chunks[c as usize].text {
                ChunkText::Small(t) => t.capacity(),
                ChunkText::Large(_) => 0,
            });
            let cap = (prev * 2).clamp(MIN_CHUNK, MAX_CHUNK).max(n);
            self.chunks.push(Chunk { text: ChunkText::Small(String::with_capacity(cap)), live: 0 });
            self.cur = Some((self.chunks.len() - 1) as u32);
        }
        let c = self.cur.unwrap_or(0);
        match &mut self.chunks[c as usize].text {
            ChunkText::Small(t) => (c, t),
            ChunkText::Large(_) => unreachable!("current chunk is small"),
        }
    }

    fn finish(&mut self, chunk: u32, off: usize, n: usize) -> TextLoc {
        self.chunks[chunk as usize].live += n;
        self.bytes += n;
        TextLoc::Arena { chunk, off: off as u32, len: n as u32 }
    }

    fn large(&mut self, s: String) -> TextLoc {
        let n = s.len();
        self.chunks.push(Chunk { text: ChunkText::Large(Arc::new(s)), live: 0 });
        let c = (self.chunks.len() - 1) as u32;
        self.finish(c, 0, n)
    }

    fn push(&mut self, s: &str) -> TextLoc {
        if s.len() >= LARGE {
            return self.large(s.to_string());
        }
        let (c, t) = self.small(s.len());
        let off = t.len();
        t.push_str(s);
        self.finish(c, off, s.len())
    }

    fn push_rev(&mut self, s: &str) -> TextLoc {
        if s.len() >= LARGE {
            return self.large(s.chars().rev().collect());
        }
        let (c, t) = self.small(s.len());
        let off = t.len();
        for x in s.chars().rev() {
            t.push(x);
        }
        self.finish(c, off, s.len())
    }

    fn push_slice(&mut self, sl: RopeSlice<'_>) -> TextLoc {
        let n = sl.len_bytes();
        if n >= LARGE {
            let mut s = String::with_capacity(n);
            for part in sl.chunks() {
                s.push_str(part);
            }
            return self.large(s);
        }
        let (c, t) = self.small(n);
        let off = t.len();
        for part in sl.chunks() {
            t.push_str(part);
        }
        self.finish(c, off, n)
    }

    fn release(&mut self, chunk: u32, len: u32) {
        let cur = self.cur;
        let ch = &mut self.chunks[chunk as usize];
        ch.live -= len as usize;
        self.bytes -= len as usize;
        if ch.live == 0 && cur != Some(chunk) {
            ch.text = ChunkText::Small(String::new());
        }
    }

    fn heap(&self) -> usize {
        self.chunks.capacity() * std::mem::size_of::<Chunk>()
            + self
                .chunks
                .iter()
                .map(|c| match &c.text {
                    ChunkText::Small(s) => s.capacity(),
                    ChunkText::Large(s) => s.capacity(),
                })
                .sum::<usize>()
    }
}

/// The growing (last, unsealed) run.
#[derive(Debug)]
struct Open {
    run: u32,
    /// Undo node the run belongs to (runs never span transactions).
    node: u64,
    /// Number of edits merged into it.
    pieces: u32,
}

/// One open insert run of a multi-cursor burst (see `OpLog::multi_insert`).
#[derive(Debug)]
struct MultiOpen {
    run: u32,
    node: u64,
    text: String,
}

/// A Fenwick tree of lengths that grows at the end: O(log n) push, add and prefix sum.
#[derive(Debug, Default)]
struct Fenwick {
    t: Vec<u64>,
    total: u64,
}

impl Fenwick {
    fn clear(&mut self) {
        self.t.clear();
        self.total = 0;
    }

    /// Sum of the first `k` values.
    fn prefix(&self, mut k: usize) -> u64 {
        let mut s = 0;
        while k > 0 {
            s += self.t[k - 1];
            k &= k - 1;
        }
        s
    }

    fn total(&self) -> u64 {
        self.total
    }

    fn push(&mut self, v: u64) {
        let i = self.t.len() + 1;
        let low = i.isolate_lowest_one();
        let covered = self.prefix(i - 1) - self.prefix(i - low);
        self.t.push(v + covered);
        self.total += v;
    }

    fn add(&mut self, k: usize, v: u64) {
        let mut i = k + 1;
        while i <= self.t.len() {
            self.t[i - 1] += v;
            i += i.isolate_lowest_one();
        }
        self.total += v;
    }
}

/// The log is never compacted below this many runs (and grows by at least this much
/// between compactions).
pub(crate) const MIN_COMPACT: usize = 4096;

/// Seqs reserved per multi-cursor run (a run grows inside its block; unused seqs are a gap).
const MULTI_RESERVE: u64 = 256;

struct SinkBox(Box<dyn OpSink>);

impl std::fmt::Debug for SinkBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpSink")
    }
}

#[derive(Debug)]
pub(crate) struct OpLog {
    pub runs: Vec<Run>,
    arena: Arena,
    /// Attribution side lists (document order).
    pool: Vec<Seg>,
    open: Option<Open>,
    /// Text of the open run: document order, except for backward deletes (deletion order).
    scratch: String,
    /// Attribution of the open delete run's removed chars, document order.
    scratch_attr: VecDeque<Seg>,
    /// Open insert runs of a multi-cursor burst, in creation order (= decreasing
    /// position; they are the last runs of the log). Empty or `open` is None.
    multi: Vec<MultiOpen>,
    /// Lengths of the `multi` runs (prefix sums for `multi_hit`).
    multi_len: Fenwick,
    /// Next unit seq: monotonic for the life of the log, never lowered (a truncation
    /// leaves a gap), so an id once handed out — even a pending one — never names
    /// another op.
    next_seq: u64,
    pub committed: usize,
    /// Committed runs below this were handed out (sink or `take_committed`).
    delivered: usize,
    /// `take_committed` was used: undelivered runs are kept for it.
    pulled: bool,
    /// Runs whose text no live undo node needs but that keep it until no consumer needs
    /// it any more ([`OpLog::needs_text`]): evicted nodes' runs not delivered yet, inverse
    /// ops holding text handed over from an evicted run. Released by `evict_deferred`.
    deferred_evict: Vec<u32>,
    /// Compaction holes: (run index, parent) for each run whose predecessor in the
    /// original log was compacted away (its `parents` are that op's last unit).
    gaps: Vec<(u32, OpId)>,
    /// Largest unit seq of any compacted run: history before it is partly gone.
    compacted_max: Option<u64>,
    /// `next_group_counter()` at the last compaction that dropped runs: local groups
    /// below it may have lost ops to it.
    group_watermark: u64,
    /// `Buffer` compacts the log when it reaches this many runs.
    pub next_compact: usize,
    /// Least growth between compactions (`MIN_COMPACT`; tests lower it).
    pub min_compact: usize,
    /// Unreferenced recent runs a compaction keeps (None: derived from the undo budget).
    pub compact_window: Option<usize>,
    /// Runs below this index never grow again (set by `Buffer::checkpoint(&self)`).
    seal_floor: AtomicUsize,
    authors: Vec<Author>,
    replicas: Vec<ReplicaId>,
    sink: Option<SinkBox>,
    /// Open atomic holds (tokens, increasing).
    pub holds: Vec<u64>,
    next_hold: u64,
    /// Seq ranges dropped by `restore` truncations (first dropped seq, `next_seq` then),
    /// in order.
    pub truncations: Vec<(u64, u64)>,
    /// Group index, maintained on every run push / truncation: groups in order of their
    /// first run, with that run's author.
    groups: Vec<(GroupId, u16)>,
    /// Per group: (index in `groups`, number of runs).
    /// Per group: (index in `groups`, number of runs, seq of its first op ever — kept
    /// when compaction drops that op, so a revert knows the group is out of reach).
    group_runs: HashMap<GroupId, (u32, u32, u64)>,
    /// Text sharing: run -> the runs whose text is `TextLoc::Same(run)` (undo / redo /
    /// rollback ops of it), increasing. Evicting a run with referrers hands its text to
    /// them instead of releasing it, so a live op never loses its text.
    text_refs: HashMap<u32, Vec<u32>>,
    pub doc: DocKey,
    /// Collaboration: while the buffer is shared, every run that
    /// commits is copied out here as an op for the merger (its parents are assigned when
    /// the merger takes it). `None`: not shared, nothing is copied.
    pub collab: Option<Vec<Op>>,
    /// Set while echo runs (received ops) commit: they are not local ops.
    pub collab_echo: bool,
}

impl OpLog {
    pub fn new(doc: DocKey) -> OpLog {
        OpLog {
            runs: Vec::new(),
            arena: Arena::default(),
            pool: Vec::new(),
            open: None,
            scratch: String::new(),
            scratch_attr: VecDeque::new(),
            multi: Vec::new(),
            multi_len: Fenwick::default(),
            next_seq: 0,
            committed: 0,
            delivered: 0,
            pulled: false,
            deferred_evict: Vec::new(),
            gaps: Vec::new(),
            compacted_max: None,
            group_watermark: 0,
            next_compact: MIN_COMPACT,
            min_compact: MIN_COMPACT,
            compact_window: None,
            seal_floor: AtomicUsize::new(0),
            authors: vec![Author::Human],
            // One editing session = one fresh replica (see `ReplicaId`).
            replicas: vec![ReplicaId::random()],
            sink: None,
            holds: Vec::new(),
            next_hold: 1,
            truncations: Vec::new(),
            groups: Vec::new(),
            group_runs: HashMap::new(),
            text_refs: HashMap::new(),
            doc,
            collab: None,
            collab_echo: false,
        }
    }

    pub fn len(&self) -> usize {
        self.runs.len()
    }

    pub fn set_sink(&mut self, sink: Option<Box<dyn OpSink>>) {
        self.sink = sink.map(SinkBox);
        // Ops committed before the sink was installed are not delivered to it.
        self.delivered = self.committed;
        self.evict_deferred();
    }

    /// A consumer (sink or `take_committed` puller) receives committed ops.
    fn consumer(&self) -> bool {
        self.sink.is_some() || self.pulled
    }

    /// The retention rule's log side: run `i` must keep its text (whatever the undo tree
    /// says) while it is pending or open, and — only when a consumer is attached — while
    /// it is committed but not handed out yet.
    pub fn needs_text(&self, i: u32) -> bool {
        let i = i as usize;
        i >= self.committed || self.is_open(i as u32) || (self.consumer() && i >= self.delivered)
    }

    /// Bytes of text held only for consumers / pending ops (no live undo node owns it).
    pub fn retained_bytes(&self) -> usize {
        self.deferred_evict.iter().map(|&i| self.runs[i as usize].own_bytes as usize).sum()
    }

    /// An undo node takes over run `i`'s text (the inverse ops of its last undo in a
    /// shared buffer): it is no longer released when committed / delivered, only when the
    /// node lets it go (`evict_text`).
    pub fn adopt_text(&mut self, i: u32) {
        self.deferred_evict.retain(|&x| x != i);
    }

    /// Keep run `i`'s text until it is no longer needed (`evict_deferred`).
    fn defer(&mut self, i: u32) {
        if !self.deferred_evict.contains(&i) {
            self.deferred_evict.push(i);
        }
    }

    pub fn author(&self, run: &Run) -> Author {
        self.authors[run.author as usize]
    }

    /// Whether any run of `group` is in the log: O(1).
    pub fn has_group(&self, group: GroupId) -> bool {
        self.group_runs.contains_key(&group)
    }

    /// The distinct groups in log order with the author of their first run: O(groups).
    pub fn groups(&self) -> impl Iterator<Item = (GroupId, Author)> + '_ {
        self.groups.iter().map(|&(g, a)| (g, self.authors[a as usize]))
    }

    /// Test check: the group index equals a recomputation from the runs.
    pub fn check_groups(&self) -> Result<(), String> {
        let mut naive: Vec<(GroupId, u16)> = Vec::new();
        let mut counts: HashMap<GroupId, u32> = HashMap::new();
        for r in &self.runs {
            let c = counts.entry(r.group).or_insert(0);
            if *c == 0 {
                naive.push((r.group, r.author));
            }
            *c += 1;
        }
        if naive != self.groups {
            return Err(format!("group index {:?} != recomputed {naive:?}", self.groups));
        }
        for (i, (g, _)) in self.groups.iter().enumerate() {
            if self.group_runs.get(g).map(|e| (e.0, e.1)) != Some((i as u32, counts[g])) {
                return Err(format!("group {g:?}: index entry {:?}, expected ({i}, {})", self.group_runs.get(g), counts[g]));
            }
        }
        if self.group_runs.len() != self.groups.len() {
            return Err("group index has stale entries".into());
        }
        Ok(())
    }

    /// Seq of the first op group `group` ever had in this log (None: no runs now).
    pub fn group_first_seq(&self, group: GroupId) -> Option<u64> {
        self.group_runs.get(&group).map(|e| e.2)
    }

    /// First seq to record for a group that has no runs in the log now: 0 ("before
    /// anything") when it may have had ops that a compaction dropped — any local group
    /// allocated before the last dropping compaction, any foreign one — so a revert of it
    /// reports `Evicted` instead of replaying only its recent ops.
    fn first_seq_for(&self, group: GroupId, seq: u64) -> u64 {
        let maybe = self.compacted_max.is_some() && (group.replica != ReplicaId::local() || group.counter < self.group_watermark);
        if maybe { 0 } else { seq }
    }

    /// No runs of `group` are in the log, but some may have been compacted away.
    pub fn group_maybe_compacted(&self, group: GroupId) -> bool {
        self.first_seq_for(group, u64::MAX) == 0
    }

    fn index_group(&mut self, group: GroupId, author: u16, first_seq: u64) {
        let next = self.groups.len() as u32;
        let e = self.group_runs.entry(group).or_insert((next, 0, first_seq));
        if e.1 == 0 {
            self.groups.push((group, author));
        }
        e.1 += 1;
    }

    fn unindex_group(&mut self, group: GroupId) {
        let Some(e) = self.group_runs.get_mut(&group) else { return };
        e.1 -= 1;
        if e.1 == 0 {
            // Truncation removes the newest runs, so a group losing its last run is
            // always the newest-first group still indexed.
            debug_assert_eq!(e.0 as usize + 1, self.groups.len());
            self.group_runs.remove(&group);
            self.groups.pop();
        }
    }

    pub fn replica(&self, run: &Run) -> ReplicaId {
        self.replicas[run.replica as usize]
    }

    pub fn op_id(&self, run: u32, unit: u32) -> OpId {
        let r = &self.runs[run as usize];
        OpId { replica: self.replica(r), seq: r.seq + unit as u64 }
    }

    fn author_ix(&mut self, a: Author) -> u16 {
        if let Some(i) = self.authors.iter().position(|x| *x == a) {
            return i as u16;
        }
        self.authors.push(a);
        (self.authors.len() - 1) as u16
    }

    pub fn author_index(&self, a: Author) -> Option<u16> {
        self.authors.iter().position(|x| *x == a).map(|i| i as u16)
    }

    pub fn authors_seen(&self) -> Vec<Author> {
        let mut seen = vec![false; self.authors.len()];
        for r in &self.runs {
            seen[r.author as usize] = true;
        }
        self.authors.iter().zip(seen).filter(|(_, s)| *s).map(|(a, _)| *a).collect()
    }

    /// Forbid coalescing into the runs that exist now (`&self`: checkpoints).
    pub fn seal_floor_here(&self) {
        self.seal_floor.store(self.runs.len(), Ordering::Relaxed);
    }

    /// The open run if it may still grow for `node` / `ctx`.
    fn open_for(&mut self, node: u64, author: u16, group: GroupId) -> Option<u32> {
        let floor = self.seal_floor.load(Ordering::Relaxed);
        let o = self.open.as_ref()?;
        let r = &self.runs[o.run as usize];
        if (o.run as usize) < floor
            || o.node != node
            || r.author != author
            || r.group != group
            || self.scratch.len() > MAX_OPEN
            || r.seq + r.len as u64 != self.next_seq
        {
            self.seal();
            return None;
        }
        Some(o.run)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_run(&mut self, kind: RunKind, pos: u64, len: u32, ctx: &EditContext, group: GroupId, origin: Origin, now_ms: u64) -> u32 {
        let author = self.author_ix(ctx.author);
        let seq = self.next_seq;
        self.next_seq += len as u64;
        self.runs.push(Run {
            seq,
            pos,
            time_ms: now_ms,
            group,
            text: TextLoc::Evicted,
            len,
            attr: NONE,
            attr_len: 0,
            origin,
            author,
            replica: 0,
            kind,
            own_bytes: 0,
        });
        let first = if self.group_runs.contains_key(&group) { seq } else { self.first_seq_for(group, seq) };
        self.index_group(group, author, first);
        (self.runs.len() - 1) as u32
    }

    /// Record an insert of `text` (`chars` chars) at char `pos`. Returns (run, first unit).
    #[allow(clippy::too_many_arguments)]
    pub fn push_insert(
        &mut self,
        pos: u64,
        chars: u64,
        text: &str,
        ctx: &EditContext,
        group: GroupId,
        node: u64,
        origin: Origin,
        attr: Option<&[Seg]>,
        now_ms: u64,
    ) -> (u32, u32) {
        let author = self.author_ix(ctx.author);
        if origin.kind == OriginKind::Edit
            && attr.is_none()
            && text.len() < LARGE
            && let Some(res) = self.multi_insert(pos, chars, text, ctx, group, node, now_ms)
        {
            return res;
        }
        if origin.kind == OriginKind::Edit
            && attr.is_none()
            && text.len() < LARGE
            && let Some(i) = self.open_for(node, author, group)
        {
            let r = self.runs[i as usize];
            if r.kind == RunKind::Ins && r.pos + r.len as u64 == pos {
                self.scratch.push_str(text);
                let run = &mut self.runs[i as usize];
                let unit = run.len;
                run.len += chars as u32;
                run.own_bytes += text.len() as u32;
                self.next_seq += chars;
                if let Some(o) = self.open.as_mut() {
                    o.pieces += 1;
                }
                return (i, unit);
            }
            self.seal();
        } else {
            self.seal();
        }
        let i = self.new_run(RunKind::Ins, pos, chars as u32, ctx, group, origin, now_ms);
        if let Some(segs) = attr {
            let start = self.pool.len();
            for s in segs {
                pool_push(&mut self.pool, start, *s);
            }
            let run = &mut self.runs[i as usize];
            run.attr = start as u32;
            run.attr_len = (self.pool.len() - start) as u32;
        }
        if origin.kind == OriginKind::Edit && attr.is_none() && text.len() < LARGE {
            self.scratch.clear();
            self.scratch.push_str(text);
            let run = &mut self.runs[i as usize];
            run.text = TextLoc::Open;
            run.own_bytes = text.len() as u32;
            self.open = Some(Open { run: i, node, pieces: 1 });
        } else {
            self.set_text(i, origin, text, None);
        }
        (i, 0)
    }

    /// Multi-cursor typing: a change set is applied last to first, so within one burst
    /// every new insert run lies at or below the start of every run opened before it.
    /// Then the log order of those runs is a valid sequential history with each run's
    /// stored position unchanged, and they may all stay open: one run per cursor instead
    /// of one per cursor per keystroke. Each reserves `MULTI_RESERVE` seqs to grow in.
    /// Returns None (after sealing whatever no longer fits) for the ordinary path.
    #[allow(clippy::too_many_arguments)]
    fn multi_insert(&mut self, pos: u64, chars: u64, text: &str, ctx: &EditContext, group: GroupId, node: u64, now_ms: u64) -> Option<(u32, u32)> {
        let author = self.author_ix(ctx.author);
        let floor = self.seal_floor.load(Ordering::Relaxed);
        if self.multi.is_empty() {
            // Enter: the open single insert run, and an insert at or below its start.
            let o = self.open.as_ref()?;
            let r = self.runs[o.run as usize];
            if r.kind != RunKind::Ins
                || (o.run as usize) < floor
                || o.node != node
                || r.author != author
                || r.group != group
                || pos > r.pos
                || r.seq + r.len as u64 != self.next_seq
                || r.len as u64 + chars > MULTI_RESERVE
                || self.scratch.len() > MAX_OPEN
            {
                return None;
            }
            let run = o.run;
            self.open = None;
            let t = std::mem::take(&mut self.scratch);
            self.runs[run as usize].text = TextLoc::Multi;
            self.multi_push(MultiOpen { run, node, text: t });
            self.next_seq = r.seq + MULTI_RESERVE;
            return Some(self.multi_new(pos, chars, text, ctx, group, node, now_ms));
        }
        let first = self.multi[0].run as usize;
        let r0 = self.runs[first];
        if first < floor || self.multi[0].node != node || r0.author != author || r0.group != group {
            self.seal();
            return None;
        }
        if let Some(k) = self.multi_hit(pos) {
            let i = self.multi[k].run;
            let r = self.runs[i as usize];
            if r.len as u64 + chars > MULTI_RESERVE || self.multi[k].text.len() > MAX_OPEN {
                self.seal();
                return None;
            }
            self.multi[k].text.push_str(text);
            self.multi_len.add(k, chars);
            let run = &mut self.runs[i as usize];
            let unit = run.len;
            run.len += chars as u32;
            run.own_bytes += text.len() as u32;
            return Some((i, unit));
        }
        let lowest = self.runs[self.multi.last().unwrap().run as usize].pos;
        if pos <= lowest {
            return Some(self.multi_new(pos, chars, text, ctx, group, node, now_ms));
        }
        self.seal();
        None
    }

    /// The open burst run whose current end is `pos`: O(log² cursors). The current end
    /// of run k is its stored end shifted by the lengths of the runs opened after it (all
    /// of them lie before it in the document), so current ends strictly decrease with k
    /// (runs are non-empty and do not overlap) and a binary search over the prefix sums
    /// finds it.
    fn multi_hit(&self, pos: u64) -> Option<usize> {
        let total = self.multi_len.total();
        let end = |k: usize| {
            let r = &self.runs[self.multi[k].run as usize];
            r.pos + r.len as u64 + (total - self.multi_len.prefix(k + 1))
        };
        // First k whose current end is <= pos.
        let (mut lo, mut hi) = (0usize, self.multi.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if end(mid) <= pos { hi = mid } else { lo = mid + 1 }
        }
        (lo < self.multi.len() && end(lo) == pos).then_some(lo)
    }

    fn multi_push(&mut self, m: MultiOpen) {
        debug_assert!(self.multi.last().is_none_or(|l| l.run + 1 == m.run), "burst runs are consecutive");
        self.multi_len.push(self.runs[m.run as usize].len as u64);
        self.multi.push(m);
    }

    #[allow(clippy::too_many_arguments)]
    fn multi_new(&mut self, pos: u64, chars: u64, text: &str, ctx: &EditContext, group: GroupId, node: u64, now_ms: u64) -> (u32, u32) {
        let i = self.new_run(RunKind::Ins, pos, chars as u32, ctx, group, Origin::EDIT, now_ms);
        self.next_seq = self.runs[i as usize].seq + MULTI_RESERVE;
        let run = &mut self.runs[i as usize];
        run.text = TextLoc::Multi;
        run.own_bytes = text.len() as u32;
        self.multi_push(MultiOpen { run: i, node, text: text.to_string() });
        (i, 0)
    }

    /// Index in `multi` of open burst run `i` (they are consecutive runs).
    fn multi_ix(&self, i: u32) -> Option<usize> {
        let first = self.multi.first()?.run;
        (i >= first && ((i - first) as usize) < self.multi.len()).then(|| (i - first) as usize)
    }

    fn is_open(&self, i: u32) -> bool {
        self.open.as_ref().is_some_and(|o| o.run == i) || self.multi_ix(i).is_some()
    }

    fn open_count(&self) -> usize {
        usize::from(self.open.is_some()) + self.multi.len()
    }

    /// Text storage of a sealed run created with known text.
    fn set_text(&mut self, i: u32, origin: Origin, text: &str, slice: Option<RopeSlice<'_>>) {
        let loc = match origin.kind {
            // Share the inverted run's text, unless it is gone (an insert inverted after
            // its text was evicted): then this op keeps its own copy. Only an op of the
            // whole run shares it (an undo of a shared buffer inverts pieces of runs).
            OriginKind::Undo | OriginKind::Redo | OriginKind::Rollback
                if origin.run != NONE
                    && origin.unit == 0
                    && self.runs[origin.run as usize].len == self.runs[i as usize].len
                    && self.has_text(origin.run) =>
            {
                TextLoc::Same(origin.run)
            }
            _ => match slice {
                Some(s) => self.arena.push_slice(s),
                None => self.arena.push(text),
            },
        };
        if let TextLoc::Same(t) = loc {
            self.text_refs.entry(t).or_default().push(i);
        }
        let run = &mut self.runs[i as usize];
        run.text = loc;
        run.own_bytes = match loc {
            TextLoc::Arena { len, .. } => len,
            _ => 0,
        };
        // An inverse op that had to copy its text (its target's was gone) belongs to no
        // undo node: it keeps the copy only while pending / undelivered.
        if matches!(origin.kind, OriginKind::Undo | OriginKind::Redo | OriginKind::Rollback) && matches!(loc, TextLoc::Arena { .. }) {
            self.defer(i);
        }
    }

    /// Record a delete of `chars` chars at char `pos`; `removed` is the deleted text and
    /// `segs` its attribution (document order).
    #[allow(clippy::too_many_arguments)]
    pub fn push_delete(
        &mut self,
        pos: u64,
        chars: u64,
        removed: RopeSlice<'_>,
        segs: &[Seg],
        ctx: &EditContext,
        group: GroupId,
        node: u64,
        origin: Origin,
        now_ms: u64,
    ) -> u32 {
        let author = self.author_ix(ctx.author);
        let bytes = removed.len_bytes();
        if origin.kind == OriginKind::Edit
            && bytes < LARGE
            && let Some(i) = self.open_for(node, author, group)
        {
            let r = self.runs[i as usize];
            let pieces = self.open.as_ref().map_or(0, |o| o.pieces);
            let fwd_ok = r.kind == RunKind::DelF || (r.kind != RunKind::Ins && pieces == 1);
            let bwd_ok = r.kind == RunKind::DelB || (r.kind != RunKind::Ins && pieces == 1);
            if fwd_ok && r.pos == pos {
                if r.kind == RunKind::DelB {
                    // one piece: deletion order -> document order
                    reverse_chars(&mut self.scratch);
                }
                for part in removed.chunks() {
                    self.scratch.push_str(part);
                }
                for s in segs {
                    push_back_seg(&mut self.scratch_attr, *s);
                }
                self.grow_open(i, RunKind::DelF, pos, chars, bytes);
                return i;
            }
            if bwd_ok && pos + chars == r.pos {
                if r.kind == RunKind::DelF {
                    reverse_chars(&mut self.scratch);
                }
                let mut it = removed.chars_at(removed.len_chars());
                while let Some(c) = it.prev() {
                    self.scratch.push(c);
                }
                for s in segs.iter().rev() {
                    push_front_seg(&mut self.scratch_attr, *s);
                }
                self.grow_open(i, RunKind::DelB, pos, chars, bytes);
                return i;
            }
            self.seal();
        } else {
            self.seal();
        }
        let i = self.new_run(RunKind::DelF, pos, chars as u32, ctx, group, origin, now_ms);
        if origin.kind == OriginKind::Edit && bytes < LARGE {
            self.scratch.clear();
            for part in removed.chunks() {
                self.scratch.push_str(part);
            }
            self.scratch_attr.clear();
            for s in segs {
                push_back_seg(&mut self.scratch_attr, *s);
            }
            let run = &mut self.runs[i as usize];
            run.text = TextLoc::Open;
            run.own_bytes = bytes as u32;
            self.open = Some(Open { run: i, node, pieces: 1 });
        } else {
            self.set_text(i, origin, "", Some(removed));
            let start = self.pool.len();
            for s in segs {
                pool_push(&mut self.pool, start, *s);
            }
            let run = &mut self.runs[i as usize];
            run.attr = start as u32;
            run.attr_len = (self.pool.len() - start) as u32;
        }
        i
    }

    fn grow_open(&mut self, i: u32, kind: RunKind, pos: u64, chars: u64, bytes: usize) {
        let run = &mut self.runs[i as usize];
        run.kind = kind;
        run.pos = pos;
        run.len += chars as u32;
        run.own_bytes += bytes as u32;
        self.next_seq += chars;
        if let Some(o) = self.open.as_mut() {
            o.pieces += 1;
        }
    }

    /// Stop the open run from growing: move its text and attribution to the arena / pool.
    pub fn seal(&mut self) {
        self.multi_len.clear();
        for m in std::mem::take(&mut self.multi) {
            let loc = self.arena.push(&m.text);
            self.runs[m.run as usize].text = loc;
        }
        let Some(o) = self.open.take() else { return };
        let i = o.run as usize;
        let kind = self.runs[i].kind;
        let loc = if kind == RunKind::DelB { self.arena.push_rev(&self.scratch) } else { self.arena.push(&self.scratch) };
        self.scratch.clear();
        let run = &mut self.runs[i];
        run.text = loc;
        if kind != RunKind::Ins {
            let start = self.pool.len();
            for s in self.scratch_attr.drain(..) {
                pool_push(&mut self.pool, start, s);
            }
            let run = &mut self.runs[i];
            run.attr = start as u32;
            run.attr_len = (self.pool.len() - start) as u32;
        }
    }

    /// Text of run `i` in document order.
    pub fn text(&self, i: u32) -> Result<Cow<'_, str>, LogError> {
        let mut i = i;
        loop {
            let r = &self.runs[i as usize];
            match r.text {
                TextLoc::Open => {
                    return Ok(if r.kind == RunKind::DelB {
                        Cow::Owned(self.scratch.chars().rev().collect())
                    } else {
                        Cow::Borrowed(self.scratch.as_str())
                    });
                }
                TextLoc::Arena { chunk, off, len } => return Ok(Cow::Borrowed(self.arena.get(chunk, off, len))),
                TextLoc::Same(j) => i = j,
                TextLoc::Multi => {
                    let m = &self.multi[self.multi_ix(i).expect("multi run is open")];
                    return Ok(Cow::Borrowed(m.text.as_str()));
                }
                TextLoc::Evicted => return Err(LogError::Evicted),
            }
        }
    }

    /// Like [`OpLog::text`], detached from the log (large texts are shared, not copied).
    pub fn text_shared(&self, i: u32) -> Result<Shared, LogError> {
        let mut i = i;
        loop {
            let r = &self.runs[i as usize];
            match r.text {
                TextLoc::Arena { chunk, off, len } => return Ok(self.arena.shared(chunk, off, len)),
                TextLoc::Same(j) => i = j,
                TextLoc::Open | TextLoc::Multi => return Ok(Shared::Owned(self.text(i)?.into_owned())),
                TextLoc::Evicted => return Err(LogError::Evicted),
            }
        }
    }

    pub fn has_text(&self, i: u32) -> bool {
        let mut i = i;
        loop {
            match self.runs[i as usize].text {
                TextLoc::Same(j) => i = j,
                TextLoc::Evicted => return false,
                _ => return true,
            }
        }
    }

    /// Attribution of the chars a delete run removed, or an insert run gave (document order).
    pub fn segs(&self, i: u32, out: &mut Vec<Seg>) {
        out.clear();
        let r = &self.runs[i as usize];
        if r.kind == RunKind::Ins {
            if r.attr == NONE {
                out.push(Seg { run: i, unit: 0, chars: r.len as u64 });
            } else {
                out.extend_from_slice(&self.pool[r.attr as usize..(r.attr + r.attr_len) as usize]);
            }
        } else if matches!(r.text, TextLoc::Open) {
            out.extend(self.scratch_attr.iter().copied());
        } else if r.attr != NONE {
            out.extend_from_slice(&self.pool[r.attr as usize..(r.attr + r.attr_len) as usize]);
        }
    }

    /// Run `i`'s undo node is gone (undo budget, `clear_history`): release its text now,
    /// or once no consumer / pending state needs it.
    pub fn evict_text(&mut self, i: u32) {
        if self.needs_text(i) {
            self.defer(i);
            return;
        }
        self.release_text(i);
    }

    /// Drop run `i`'s text. Runs borrowing it (`Same` links, transitively: inverse ops of
    /// it) keep it only if they still need it themselves — the first such takes it over
    /// (and is deferred), the others borrow from that one; the rest lose it. So text
    /// survives an evicted undo node only as long as a consumer has not received it.
    fn release_text(&mut self, i: u32) {
        let r = self.runs[i as usize];
        // Every run reaching `i`'s text through `Same` links.
        let mut refs = Vec::new();
        let mut stack = self.text_refs.remove(&i).unwrap_or_default();
        while let Some(j) = stack.pop() {
            refs.push(j);
            if let Some(more) = self.text_refs.remove(&j) {
                stack.extend(more);
            }
        }
        refs.sort_unstable();
        match r.text {
            TextLoc::Same(t) => {
                // `i` only borrowed: its referrers borrow from `t` directly.
                let list = self.text_refs.entry(t).or_default();
                list.retain(|&x| x != i);
                for &j in &refs {
                    self.runs[j as usize].text = TextLoc::Same(t);
                }
                list.extend(refs);
                list.sort_unstable();
                if list.is_empty() {
                    self.text_refs.remove(&t);
                }
            }
            TextLoc::Arena { chunk, len, .. } => {
                let needy: Vec<u32> = refs.iter().copied().filter(|&j| self.needs_text(j)).collect();
                for &j in &refs {
                    if !needy.contains(&j) {
                        let rj = &mut self.runs[j as usize];
                        rj.text = TextLoc::Evicted;
                        rj.own_bytes = 0;
                    }
                }
                match needy.split_first() {
                    None => self.arena.release(chunk, len),
                    Some((&j, rest)) => {
                        let rj = &mut self.runs[j as usize];
                        rj.text = r.text;
                        rj.own_bytes = r.own_bytes;
                        self.defer(j);
                        for &k in rest {
                            self.runs[k as usize].text = TextLoc::Same(j);
                        }
                        if !rest.is_empty() {
                            self.text_refs.insert(j, rest.to_vec());
                        }
                    }
                }
            }
            TextLoc::Evicted | TextLoc::Open | TextLoc::Multi => debug_assert!(refs.is_empty(), "run {i} has referrers but no text"),
        }
        let r = &mut self.runs[i as usize];
        r.text = TextLoc::Evicted;
        r.own_bytes = 0;
    }

    /// Test check: `text_refs` is exactly the inverse of the `Same` links, and every
    /// pending run has its text.
    pub fn check_text(&self) -> Result<(), String> {
        let mut inverse: HashMap<u32, Vec<u32>> = HashMap::new();
        for (i, r) in self.runs.iter().enumerate() {
            if let TextLoc::Same(t) = r.text {
                if t as usize >= i {
                    return Err(format!("run {i} borrows text from a later run {t}"));
                }
                inverse.entry(t).or_default().push(i as u32);
            }
        }
        if inverse != self.text_refs {
            return Err(format!("text_refs {:?} != Same links {inverse:?}", self.text_refs));
        }
        for i in self.committed..self.runs.len() {
            if !self.runs[i].is_insert() && !self.has_text(i as u32) || self.text(i as u32).is_err() {
                return Err(format!("pending run {i} has no text"));
            }
        }
        if !self.gaps.windows(2).all(|w| w[0].0 < w[1].0) || self.gaps.last().is_some_and(|g| g.0 as usize >= self.runs.len()) {
            return Err(format!("compaction gaps out of order: {:?}", self.gaps));
        }
        Ok(())
    }

    /// Test check of the retention rule: a run owns text only if a live undo node needs
    /// it (`in_node`), or it is open, or it is deferred because it still needs it.
    pub fn check_retention(&self, in_node: &[bool]) -> Result<(), String> {
        for (i, r) in self.runs.iter().enumerate() {
            if let TextLoc::Arena { len, .. } = r.text {
                let deferred = self.deferred_evict.contains(&(i as u32));
                if !in_node[i] && !deferred {
                    return Err(format!("run {i} ({:?}, origin {:?}) keeps {len} bytes no undo node or consumer needs", r.kind, r.origin.kind));
                }
                if deferred && !in_node[i] && !self.needs_text(i as u32) {
                    return Err(format!("run {i} is deferred but needed by nobody"));
                }
            }
        }
        Ok(())
    }

    /// Drop runs `to..` (all pending), as if they had never been recorded. Their seqs are
    /// not reused: the log has a gap there.
    pub fn truncate(&mut self, to: usize) {
        if to >= self.runs.len() {
            return;
        }
        debug_assert!(self.committed <= to, "truncating committed ops");
        let dropped = (self.runs[to].seq, self.next_seq);
        if self.open.as_ref().is_some_and(|o| o.run as usize >= to) {
            self.open = None;
            self.scratch.clear();
            self.scratch_attr.clear();
        }
        if self.multi.iter().any(|m| m.run as usize >= to) {
            // Callers seal before truncating; never keep a half-truncated burst.
            debug_assert!(false, "truncating open multi-cursor runs");
            self.seal();
        }
        for i in (to..self.runs.len()).rev() {
            match self.runs[i].text {
                TextLoc::Arena { chunk, len, .. } => self.arena.release(chunk, len),
                TextLoc::Same(t) if (t as usize) < to => {
                    if let Some(refs) = self.text_refs.get_mut(&t) {
                        refs.retain(|&x| x as usize != i);
                        if refs.is_empty() {
                            self.text_refs.remove(&t);
                        }
                    }
                }
                _ => {}
            }
            // Runs `to..` are gone: so are the lists of their referrers (all `>= to`).
            self.text_refs.remove(&(i as u32));
            self.unindex_group(self.runs[i].group);
        }
        self.runs.truncate(to);
        // `next_seq` stays: the dropped ids were visible (frontier, attribution) and
        // must never be reused for different ops.
        self.committed = self.committed.min(to);
        self.delivered = self.delivered.min(to);
        self.deferred_evict.retain(|&i| (i as usize) < to);
        self.gaps.retain(|&(i, _)| (i as usize) < to);
        self.truncations.push(dropped);
        let f = self.seal_floor.load(Ordering::Relaxed);
        self.seal_floor.store(f.min(to), Ordering::Relaxed);
    }

    pub fn new_hold(&mut self) -> u64 {
        let t = self.next_hold;
        self.next_hold += 1;
        self.holds.push(t);
        t
    }

    /// Release hold `token` only: another (later or concurrent) hold keeps its ops pending
    /// until it is committed or restored itself.
    pub fn release_hold(&mut self, token: u64) {
        self.holds.retain(|&t| t != token);
    }

    /// Commit (and deliver) every sealed run when no hold is open.
    pub fn try_commit(&mut self) {
        if !self.holds.is_empty() {
            return;
        }
        let floor = self.seal_floor.load(Ordering::Relaxed);
        if self.open.as_ref().is_some_and(|o| (o.run as usize) < floor) || self.multi.first().is_some_and(|m| (m.run as usize) < floor) {
            self.seal();
        }
        let end = self.runs.len() - self.open_count();
        if self.committed >= end {
            return;
        }
        let from = self.committed;
        self.committed = end;
        if self.collab.is_some() && !self.collab_echo {
            let ops: Vec<Op> = (from..end)
                .filter_map(|i| match self.materialize(i as u32) {
                    Ok(op) => Some(op),
                    Err(e) => {
                        debug_assert!(false, "committed op {i} has no text: {e}");
                        log::error!("op log: committed op {i} has no text ({e}); not shared");
                        None
                    }
                })
                .collect();
            if let Some(c) = self.collab.as_mut() {
                c.extend(ops);
            }
        }
        if !self.consumer() {
            self.evict_deferred();
        }
    }

    /// Hand every committed, undelivered run to the sink as one batch. The cursor moves
    /// BEFORE the call, so a sink that panics never sees the same ops twice.
    pub fn deliver(&mut self) {
        if self.sink.is_none() || self.delivered >= self.committed {
            return;
        }
        let range = self.take_range();
        let mut ops = Vec::with_capacity(range.len());
        for i in range {
            match self.materialize(i as u32) {
                Ok(op) => ops.push(op),
                Err(e) => {
                    debug_assert!(false, "committed op {i} has no text: {e}");
                    log::error!("op log: committed op {i} has no text ({e}); not delivered");
                }
            }
        }
        let doc = self.doc;
        if let Some(s) = self.sink.as_mut() {
            s.0.committed(doc, &ops);
        }
        self.evict_deferred();
    }

    /// Release the deferred texts no longer needed (delivered, or committed without a
    /// consumer).
    pub fn evict_deferred(&mut self) {
        if self.deferred_evict.is_empty() {
            return;
        }
        let mut keep = Vec::new();
        for i in std::mem::take(&mut self.deferred_evict) {
            if self.needs_text(i) {
                keep.push(i);
            } else {
                self.release_text(i);
            }
        }
        // `release_text` may have deferred a referrer it handed the text to.
        keep.append(&mut self.deferred_evict);
        self.deferred_evict = keep;
    }

    /// Mark that a puller consumes committed ops (undelivered text is kept for it).
    pub fn set_pulled(&mut self) {
        self.pulled = true;
    }

    /// The committed runs not handed out yet; marks them handed out.
    pub fn take_range(&mut self) -> std::ops::Range<usize> {
        let r = self.delivered..self.committed;
        self.delivered = self.committed;
        r
    }

    /// Run `i` as a borrowed op (its text is not copied).
    pub fn op_ref(&self, i: u32) -> Result<OpRef<'_>, LogError> {
        let r = &self.runs[i as usize];
        let text = self.text(i)?;
        let parents = self.parent_of(i);
        let kind = match r.kind {
            RunKind::Ins => OpKindRef::Insert { pos: r.pos, text },
            RunKind::DelF => OpKindRef::Delete { pos: r.pos, text, backward: false },
            RunKind::DelB => OpKindRef::Delete { pos: r.pos, text, backward: true },
        };
        let origin = if r.origin.kind == OriginKind::Edit {
            OpOrigin::Edit
        } else {
            let range = OpRange { start: self.op_id(r.origin.run, r.origin.unit), len: r.len as u64 };
            match r.origin.kind {
                OriginKind::Edit => OpOrigin::Edit,
                OriginKind::Undo => OpOrigin::Undo(range),
                OriginKind::Redo => OpOrigin::Redo(range),
                OriginKind::Revert => OpOrigin::Revert(range),
                OriginKind::Rollback => OpOrigin::Rollback(range),
            }
        };
        Ok(OpRef {
            id: OpId { replica: self.replica(r), seq: r.seq },
            len: r.len as u64,
            parents,
            author: self.author(r),
            group: r.group,
            kind,
            origin,
            time_ms: r.time_ms,
        })
    }

    /// The parents of run `i`: the last unit of the op before it in the original log (a
    /// compacted one is remembered in `gaps`), empty for the first op.
    fn parent_of(&self, i: u32) -> Frontier {
        if let Ok(g) = self.gaps.binary_search_by_key(&i, |&(r, _)| r) {
            return Frontier::one(self.gaps[g].1);
        }
        if i == 0 {
            return Frontier::empty();
        }
        Frontier::one(self.last_unit(i - 1))
    }

    fn last_unit(&self, i: u32) -> OpId {
        let p = &self.runs[i as usize];
        OpId { replica: self.replica(p), seq: p.seq + (p.len as u64).max(1) - 1 }
    }

    /// Whether ops with seq `>= seq` (or any op, for `None`) were compacted away: history
    /// replayed from there is incomplete.
    pub fn compacted_since(&self, seq: Option<u64>) -> bool {
        match (self.compacted_max, seq) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(m), Some(s)) => m >= s,
        }
    }

    /// Seq of run `i`'s first unit, or the next seq for `i == len` (a position in the log
    /// that survives compaction, for checkpoints).
    pub fn seq_at(&self, i: usize) -> u64 {
        self.runs.get(i).map_or(self.next_seq, |r| r.seq)
    }

    /// Index of the first run whose seq is `>= seq` (inverse of `seq_at`).
    pub fn index_of_seq(&self, seq: u64) -> usize {
        self.runs.partition_point(|r| r.seq < seq)
    }

    /// Seal the open run and commit what can be committed.
    pub fn flush(&mut self) {
        self.seal();
        self.try_commit();
    }

    /// The full [`Op`] of run `i`.
    pub fn materialize(&self, i: u32) -> Result<Op, LogError> {
        Ok(self.op_ref(i)?.to_op())
    }

    /// The run containing unit op `id`.
    pub fn find(&self, id: OpId) -> Option<(u32, u32)> {
        let i = self.runs.partition_point(|r| r.seq + r.len as u64 <= id.seq);
        let r = self.runs.get(i)?;
        if self.replica(r) != id.replica || id.seq < r.seq {
            return None;
        }
        Some((i as u32, (id.seq - r.seq) as u32))
    }

    /// This log's own replica (the session's).
    pub fn own_replica(&self) -> ReplicaId {
        self.replicas[0]
    }

    pub fn status(&self, id: OpId) -> OpStatus {
        if id.replica != self.own_replica() {
            return OpStatus::Unknown;
        }
        match self.find(id) {
            Some((run, _)) if (run as usize) < self.committed => OpStatus::Committed,
            Some(_) => OpStatus::Pending,
            None if id.seq >= self.next_seq => OpStatus::Unknown,
            None if self.truncations.iter().any(|&(a, b)| (a..b).contains(&id.seq)) => OpStatus::Discarded,
            // Compacted away (committed and delivered long ago).
            None if self.compacted_max.is_some_and(|m| id.seq <= m) => OpStatus::Committed,
            None => OpStatus::Discarded,
        }
    }

    /// The latest committed unit op (empty: none).
    pub fn committed_frontier(&self) -> Frontier {
        match self.committed.checked_sub(1).map(|i| &self.runs[i]) {
            None => Frontier::empty(),
            Some(r) => Frontier::one(OpId { replica: self.replica(r), seq: r.seq + r.len as u64 - 1 }),
        }
    }

    /// The latest unit op: always a stable version id. The open runs of a multi-cursor
    /// burst grow inside reserved seq blocks that come BEFORE later runs of the burst, so
    /// a frontier taken mid-burst would gain units typed after it; handing one out ends
    /// the burst (they never grow again: the next keystroke starts new runs). A single
    /// open run only ever grows after its last unit, so it may stay open.
    pub fn frontier(&self) -> Frontier {
        if !self.multi.is_empty() {
            self.seal_floor_here();
        }
        match self.runs.last() {
            None => Frontier::empty(),
            Some(r) => Frontier::one(OpId { replica: self.replica(r), seq: r.seq + r.len as u64 - 1 }),
        }
    }

    pub fn stats(&self) -> OpLogStats {
        let evicted = self.runs.iter().filter(|r| r.text == TextLoc::Evicted).count();
        OpLogStats {
            runs: self.runs.len(),
            units: self.runs.iter().map(|r| r.len as u64).sum(),
            committed: self.committed,
            pending: self.runs.len() - self.committed,
            text_bytes: self.arena.bytes + self.scratch.len() + self.multi.iter().map(|m| m.text.len()).sum::<usize>(),
            heap_bytes: self.runs.capacity() * std::mem::size_of::<Run>()
                + self.arena.heap()
                + self.pool.capacity() * std::mem::size_of::<Seg>()
                + self.scratch.capacity()
                + self.scratch_attr.capacity() * std::mem::size_of::<Seg>()
                + self.multi.iter().map(|m| m.text.capacity()).sum::<usize>(),
            authors: self.authors_seen(),
            evicted_runs: evicted,
            retained_runs: self.deferred_evict.len(),
            retained_bytes: self.retained_bytes(),
        }
    }

    /// Compact the run metadata: drop every run that nothing needs any more, so the log
    /// is bounded by what is live instead of by the session's length. `keep` arrives with
    /// the caller's pins (runs of live undo nodes, runs the attribution map refers to);
    /// the log adds the runs that are pending, open or (with a consumer) undelivered, the
    /// last committed / delivered / recorded runs (frontiers), the `window` newest
    /// unpinned runs (so revert / `version_at` / restore keep a bounded reach back), and
    /// then everything a kept run refers to (inverted run, shared text, attribution side
    /// lists). Ops are only ever dropped after they were committed and handed out.
    ///
    /// Returns `lower` (`lower[i]` = kept runs before old index `i`, for `i <= len`), the
    /// renumbering the caller applies to its own run references, or `None` when nothing
    /// was dropped. Never called while a hold is open.
    pub fn compact(&mut self, keep: &mut [bool], window: usize) -> Option<Vec<u32>> {
        let n = self.runs.len();
        debug_assert_eq!(keep.len(), n);
        debug_assert!(self.holds.is_empty());
        let from = if self.consumer() { self.delivered.min(self.committed) } else { self.committed };
        for k in &mut keep[from..] {
            *k = true;
        }
        for i in [self.committed, self.delivered, n] {
            if i > 0 {
                keep[i - 1] = true;
            }
        }
        for &i in &self.deferred_evict {
            keep[i as usize] = true;
        }
        let mut w = window;
        for i in (0..n).rev() {
            if !keep[i] {
                if w == 0 {
                    break;
                }
                w -= 1;
                keep[i] = true;
            }
        }
        if self.open.is_some() {
            for s in &self.scratch_attr {
                if s.run != BASE {
                    keep[s.run as usize] = true;
                }
            }
        }
        // References point to earlier runs only: one backward pass closes the set.
        for i in (0..n).rev() {
            if !keep[i] {
                continue;
            }
            let r = self.runs[i];
            if r.origin.run != NONE {
                keep[r.origin.run as usize] = true;
            }
            if let TextLoc::Same(t) = r.text {
                keep[t as usize] = true;
            }
            if r.attr != NONE {
                for s in &self.pool[r.attr as usize..(r.attr + r.attr_len) as usize] {
                    if s.run != BASE {
                        keep[s.run as usize] = true;
                    }
                }
            }
        }
        if keep.iter().all(|&k| k) {
            return None;
        }
        self.group_watermark = super::next_group_counter();
        let mut lower = Vec::with_capacity(n + 1);
        let mut c = 0u32;
        for &k in keep.iter() {
            lower.push(c);
            c += u32::from(k);
        }
        lower.push(c);
        let map = |i: u32| lower[i as usize];
        let mut runs = Vec::with_capacity(c as usize);
        let mut pool = Vec::new();
        let mut gaps = Vec::new();
        let mut old_gaps = std::mem::take(&mut self.gaps).into_iter().peekable();
        for i in 0..n {
            let old_parent = match old_gaps.peek() {
                Some(&(g, p)) if g as usize == i => {
                    old_gaps.next();
                    Some(p)
                }
                _ => None,
            };
            let r = self.runs[i];
            if !keep[i] {
                let last = r.seq + (r.len as u64).max(1) - 1;
                self.compacted_max = Some(self.compacted_max.map_or(last, |m| m.max(last)));
                if let TextLoc::Arena { chunk, len, .. } = r.text {
                    self.arena.release(chunk, len);
                }
                continue;
            }
            if old_parent.is_some() || (i > 0 && !keep[i - 1]) {
                let p = old_parent.unwrap_or_else(|| self.last_unit(i as u32 - 1));
                gaps.push((map(i as u32), p));
            }
            let mut r = r;
            if r.origin.run != NONE {
                r.origin.run = map(r.origin.run);
            }
            if let TextLoc::Same(t) = r.text {
                r.text = TextLoc::Same(map(t));
            }
            if r.attr != NONE {
                let start = pool.len();
                for s in &self.pool[r.attr as usize..(r.attr + r.attr_len) as usize] {
                    let mut s = *s;
                    if s.run != BASE {
                        s.run = map(s.run);
                    }
                    pool_push(&mut pool, start, s);
                }
                r.attr = start as u32;
                r.attr_len = (pool.len() - start) as u32;
            }
            runs.push(r);
        }
        self.runs = runs;
        self.pool = pool;
        self.gaps = gaps;
        for s in self.scratch_attr.iter_mut() {
            if s.run != BASE {
                s.run = map(s.run);
            }
        }
        if let Some(o) = self.open.as_mut() {
            o.run = map(o.run);
        }
        for m in &mut self.multi {
            m.run = map(m.run);
        }
        for i in &mut self.deferred_evict {
            *i = map(*i);
        }
        self.committed = lower[self.committed] as usize;
        self.delivered = lower[self.delivered] as usize;
        let f = self.seal_floor.load(Ordering::Relaxed).min(n);
        self.seal_floor.store(lower[f] as usize, Ordering::Relaxed);
        self.text_refs.clear();
        for (i, r) in self.runs.iter().enumerate() {
            if let TextLoc::Same(t) = r.text {
                self.text_refs.entry(t).or_default().push(i as u32);
            }
        }
        self.groups = Vec::new();
        let old = std::mem::take(&mut self.group_runs);
        for i in 0..self.runs.len() {
            let r = self.runs[i];
            let first = old.get(&r.group).map_or(r.seq, |e| e.2);
            self.index_group(r.group, r.author, first);
        }
        self.compact_arena();
        Some(lower)
    }

    /// Drop arena chunks without live text (their slots would otherwise accumulate).
    fn compact_arena(&mut self) {
        let a = &mut self.arena;
        let mut new_ix = vec![NONE; a.chunks.len()];
        let mut chunks = Vec::new();
        for (i, ch) in std::mem::take(&mut a.chunks).into_iter().enumerate() {
            if ch.live > 0 || a.cur == Some(i as u32) {
                new_ix[i] = chunks.len() as u32;
                chunks.push(ch);
            }
        }
        a.chunks = chunks;
        a.cur = a.cur.map(|c| new_ix[c as usize]);
        for r in &mut self.runs {
            if let TextLoc::Arena { chunk, off, len } = r.text {
                debug_assert_ne!(new_ix[chunk as usize], NONE);
                r.text = TextLoc::Arena { chunk: new_ix[chunk as usize], off, len };
            }
        }
    }

    /// `(char pos, chars to delete, text to insert)` that undoes units `from..` of run `i`
    /// (applied to the document right after the run).
    pub fn undo_units(&self, i: u32, from: u32) -> Result<(u64, u64, Cow<'_, str>), LogError> {
        let r = &self.runs[i as usize];
        let n = (r.len - from) as u64;
        Ok(match r.kind {
            RunKind::Ins => (r.pos + from as u64, n, Cow::Borrowed("")),
            RunKind::DelF => (r.pos, 0, char_slice(self.text(i)?, from as usize, r.len as usize)),
            RunKind::DelB => (r.pos, 0, char_slice(self.text(i)?, 0, n as usize)),
        })
    }
}

fn char_slice(s: Cow<'_, str>, from: usize, to: usize) -> Cow<'_, str> {
    let start = s.char_indices().nth(from).map_or(s.len(), |(b, _)| b);
    let end = s.char_indices().nth(to).map_or(s.len(), |(b, _)| b);
    match s {
        Cow::Borrowed(b) => Cow::Borrowed(&b[start..end]),
        Cow::Owned(o) => Cow::Owned(o[start..end].to_string()),
    }
}

/// Append to the pool list that starts at `start`, coalescing only within that list.
fn pool_push(pool: &mut Vec<Seg>, start: usize, s: Seg) {
    if s.chars == 0 {
        return;
    }
    if pool.len() > start
        && let Some(last) = pool.last_mut()
        && last.joins(&s)
    {
        last.chars += s.chars;
        return;
    }
    pool.push(s);
}

/// Reverse the chars of `s` (allocates only when it has more than one char).
fn reverse_chars(s: &mut String) {
    let mut it = s.chars();
    if it.next().is_none() || it.next().is_none() {
        return;
    }
    *s = s.chars().rev().collect();
}

fn push_back_seg(d: &mut VecDeque<Seg>, s: Seg) {
    if s.chars == 0 {
        return;
    }
    if let Some(b) = d.back_mut()
        && b.joins(&s)
    {
        b.chars += s.chars;
        return;
    }
    d.push_back(s);
}

fn push_front_seg(d: &mut VecDeque<Seg>, s: Seg) {
    if s.chars == 0 {
        return;
    }
    if let Some(f) = d.front_mut()
        && s.joins(f)
    {
        f.chars += s.chars;
        f.unit = s.unit;
        if s.run == BASE {
            f.unit = 0;
        }
        return;
    }
    d.push_front(s);
}

/// Committed ops not handed out yet, borrowed from the log
/// ([`Buffer::take_committed`](crate::Buffer::take_committed)).
pub struct CommittedOps<'a> {
    log: &'a OpLog,
    next: usize,
    end: usize,
}

impl<'a> CommittedOps<'a> {
    pub(crate) fn new(log: &'a OpLog, range: std::ops::Range<usize>) -> Self {
        CommittedOps { log, next: range.start, end: range.end }
    }
}

impl<'a> Iterator for CommittedOps<'a> {
    type Item = Result<OpRef<'a>, LogError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next >= self.end {
            return None;
        }
        self.next += 1;
        Some(self.log.op_ref((self.next - 1) as u32))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.end - self.next, Some(self.end - self.next))
    }
}

impl ExactSizeIterator for CommittedOps<'_> {}
