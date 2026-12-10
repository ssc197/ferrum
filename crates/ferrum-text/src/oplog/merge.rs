//! Merging concurrent edits of several replicas: an event
//! graph of wire ops and an eg-walker transform (Gentle and Kleppmann, "Collaborative
//! Text Editing with Eg-walker", 2024) with the FugueMax / YjsMod ordering of concurrent
//! inserts in its YATA formulation (Weidner and Kleppmann, "The Art of the Fugue", 2023;
//! Nicolaescu et al., YATA, 2016). Written from the papers and the design document only.
//!
//! Two layers (normative): the buffer's op log stays linear and


//! single-replica (a wire op of another replica is applied as an *echo run* authored by
//! [`Author::Remote`](super::Author::Remote)); the [`EventGraph`] here keeps the wire ops
//! of all replicas since the floor. The [`Walker`] (a transient list-CRDT state) exists
//! only while concurrent ops have to be transformed; with no concurrency an incoming op
//! is applied as it is (the fast path).
//!
//! Nothing here touches the rope: [`Merger::integrate`] returns the pieces the buffer
//! applies, in order.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};

use super::{GroupId, Op, OpId, OpKind, ReplicaId};

/// Most runs the graph keeps since the floor.


pub const GRAPH_MAX_RUNS: usize = 65_536;
/// Most text bytes (inserts and deletes) the graph keeps since the floor.
pub const GRAPH_MAX_TEXT: usize = 16 << 20;
/// Remote `(replica, group)` pairs remembered per document.


const GROUP_LRU: usize = 1024;

/// Why a collaboration call refused. On every error the caller


/// resynchronises the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeError {
    /// Structurally invalid, out of bounds, a forged replica: hostile or broken input.
    Invalid(&'static str),
    /// A parent is not known: causal delivery was violated.
    MissingParents(OpId),
    /// An atomic hold or an explicit transaction is open.
    Busy,
    /// The graph since the floor would exceed [`GRAPH_MAX_RUNS`] / [`GRAPH_MAX_TEXT`].
    Window,
    /// An invariant failed (a bug); the caller resyncs.
    Internal(&'static str),
}

impl std::fmt::Display for MergeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MergeError::Invalid(w) => write!(f, "invalid op: {w}"),
            MergeError::MissingParents(id) => write!(f, "unknown parent {id:?}"),
            MergeError::Busy => write!(f, "an atomic edit or transaction is open"),
            MergeError::Window => write!(f, "too many ops since the last stable version"),
            MergeError::Internal(w) => write!(f, "merge invariant failed: {w}"),
        }
    }
}

impl std::error::Error for MergeError {}

/// Sizes of a shared document's merge state ([`Buffer::collab_stats`](crate::Buffer::collab_stats)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CollabStats {
    /// Wire runs in the graph (since the floor).
    pub graph_runs: usize,
    pub graph_units: u64,
    pub graph_text_bytes: usize,
    /// Storage index of the first run in the graph (runs before it were dropped).
    pub first_index: u64,
    /// Records of the walker (0: none exists).
    pub walker_records: usize,
    pub floor: Option<OpId>,
    /// Document length at the floor.
    pub floor_chars: u64,
    /// Critical runs known.
    pub critical: usize,
    /// Number of heads of the graph frontier.
    pub heads: usize,
}

/// One wire op in the graph.
#[derive(Debug)]
struct WireRun {
    op: Op,
    /// Storage indices of the parents (the floor is not in the graph and is left out).
    pidx: Vec<u64>,
    /// Change of the document's length when this op was applied here.
    delta: i64,
}

/// The wire ops of all replicas since the floor, in storage order.


#[derive(Debug, Default)]
pub(crate) struct EventGraph {
    ops: VecDeque<WireRun>,
    first_index: u64,
    /// Per replica: its runs in the graph and its high-water seq.
    reps: Replicas,
    /// The graph frontier (sorted; may name the floor).
    frontier: Vec<OpId>,
    floor: Option<OpId>,
    floor_chars: u64,
    /// Storage indices of the critical runs, ascending.
    crit: Vec<u64>,
    text_bytes: usize,
}

impl EventGraph {
    fn end(&self) -> u64 {
        self.first_index + self.ops.len() as u64
    }

    fn run(&self, idx: u64) -> &WireRun {
        &self.ops[(idx - self.first_index) as usize]
    }

    /// Storage index of the run containing unit `id`.
    fn find(&self, id: OpId) -> Option<u64> {
        let v = &self.reps.get(id.replica.0)?.runs;
        let k = v.partition_point(|&(s, _)| s <= id.seq);
        let (_, idx) = *v.get(k.checked_sub(1)?)?;
        let op = &self.run(idx).op;
        (id.seq < op.id.seq + op.len).then_some(idx)
    }

    /// Storage indices of the heads (the floor left out).
    fn frontier_idx(&self) -> Vec<u64> {
        let mut v: Vec<u64> = self.frontier.iter().filter(|id| Some(**id) != self.floor).filter_map(|id| self.find(*id)).collect();
        v.sort_unstable();
        v
    }

    /// Check `op`'s parents and map them to storage indices.
    fn parent_indices(&self, op: &Op) -> Result<Vec<u64>, MergeError> {
        let ps = op.parents.as_slice();
        if ps.is_empty() && self.floor.is_some() {
            return Err(MergeError::Invalid("an op after the floor names the base text"));
        }
        let mut out = Vec::with_capacity(ps.len());
        for &p in ps {
            if Some(p) == self.floor {
                continue;
            }
            match self.find(p) {
                Some(idx) => {
                    if self.run(idx).op.last_id() != p {
                        return Err(MergeError::Invalid("a parent is not the last unit of its run"));
                    }
                    out.push(idx);
                }
                None if self.hw(p.replica.0).is_some_and(|h| p.seq < h) => {
                    return Err(MergeError::Invalid("a parent is before the floor"));
                }
                None => return Err(MergeError::MissingParents(p)),
            }
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// Append `op` (its parents checked: `pidx`) at storage index `end()`.
    fn append(&mut self, op: Op, pidx: Vec<u64>, delta: i64) {
        let n = self.end();
        // Critical versions: a critical run `c` stays critical iff the new run
        // descends from it, i.e. iff some parent is stored at or after `c` (everything
        // stored after a critical run descends from it; everything before is its
        // ancestor). The new run is critical iff its parents are the whole frontier.
        let m: i128 = pidx.iter().map(|&i| i as i128).max().unwrap_or(-1);
        while self.crit.last().is_some_and(|&c| (c as i128) > m) {
            self.crit.pop();
        }
        let ps = op.parents.as_slice();
        if same_set(ps, &self.frontier) {
            self.crit.push(n);
        }
        self.frontier.retain(|id| !ps.contains(id));
        self.frontier.push(op.last_id());
        self.frontier.sort_unstable();
        let r = op.id.replica.0;
        let e = self.reps.get_or_insert(r);
        e.runs.push((op.id.seq, n));
        e.hw = e.hw.max(op.id.seq + op.len);
        self.text_bytes += op.text().len();
        self.ops.push_back(WireRun { op, pidx, delta });
    }

    /// One past the highest seq of `replica` ever stored.
    fn hw(&self, replica: u64) -> Option<u64> {
        self.reps.get(replica).map(|e| e.hw)
    }

    fn full_for(&self, op: &Op) -> bool {
        self.ops.len() >= GRAPH_MAX_RUNS || self.text_bytes + op.text().len() > GRAPH_MAX_TEXT
    }

    /// `(only_a, only_b)`: the runs that are ancestors of (or in) frontier `a` but not of
    /// `b`, descending, and the other way round, ascending. Frontiers are storage indices.
    fn diff(&self, a: &[u64], b: &[u64]) -> (Vec<u64>, Vec<u64>) {
        const A: u8 = 1;
        const B: u8 = 2;
        const BOTH: u8 = 3;
        let mut heap: BinaryHeap<(u64, u8)> = BinaryHeap::new();
        let mut pending = 0usize;
        for &x in a.iter().filter(|&&x| x >= self.first_index) {
            heap.push((x, A));
            pending += 1;
        }
        for &x in b.iter().filter(|&&x| x >= self.first_index) {
            heap.push((x, B));
            pending += 1;
        }
        let (mut only_a, mut only_b) = (Vec::new(), Vec::new());
        while pending > 0 {
            let Some((idx, mut flag)) = heap.pop() else { break };
            if flag != BOTH {
                pending -= 1;
            }
            while let Some(&(j, f)) = heap.peek() {
                if j != idx {
                    break;
                }
                heap.pop();
                if f != BOTH {
                    pending -= 1;
                }
                flag |= f;
            }
            match flag {
                A => only_a.push(idx),
                B => only_b.push(idx),
                _ => {}
            }
            for &p in &self.run(idx).pidx {
                if p >= self.first_index {
                    heap.push((p, flag));
                    if flag != BOTH {
                        pending += 1;
                    }
                }
            }
        }
        only_b.reverse();
        (only_a, only_b)
    }
}

/// One replica's runs in the graph: (first seq, storage index), ascending, and one past
/// its highest seq ever stored (kept when runs are dropped: duplicates of dropped ops are
/// recognised).
#[derive(Debug)]
struct RepRuns {
    replica: u64,
    runs: Vec<(u64, u64)>,
    hw: u64,
}

/// The replicas of a graph: few in practice (the participants), so a list scanned
/// linearly behind a one-entry cache; a hash index once there are many (hostile input
/// cannot make a lookup linear in the graph).
#[derive(Debug, Default)]
struct Replicas {
    list: Vec<RepRuns>,
    index: HashMap<u64, usize>,
    last: std::sync::atomic::AtomicUsize,
}

const FEW_REPLICAS: usize = 16;

impl Replicas {
    fn slot(&self, replica: u64) -> Option<usize> {
        use std::sync::atomic::Ordering::Relaxed;
        let l = self.last.load(Relaxed);
        if self.list.get(l).is_some_and(|e| e.replica == replica) {
            return Some(l);
        }
        let i = if self.list.len() <= FEW_REPLICAS { self.list.iter().position(|e| e.replica == replica) } else { self.index.get(&replica).copied() };
        if let Some(i) = i {
            self.last.store(i, Relaxed);
        }
        i
    }

    fn get(&self, replica: u64) -> Option<&RepRuns> {
        self.slot(replica).map(|i| &self.list[i])
    }

    fn get_or_insert(&mut self, replica: u64) -> &mut RepRuns {
        let i = match self.slot(replica) {
            Some(i) => i,
            None => {
                self.list.push(RepRuns { replica, runs: Vec::new(), hw: 0 });
                let i = self.list.len() - 1;
                if self.list.len() > FEW_REPLICAS {
                    if self.index.is_empty() {
                        self.index = self.list.iter().enumerate().map(|(k, e)| (e.replica, k)).collect();
                    } else {
                        self.index.insert(replica, i);
                    }
                }
                i
            }
        };
        &mut self.list[i]
    }
}

/// A char id: `(replica, seq)`. Replica 0 (never a valid replica) holds the placeholder
/// chars of the floor text, `seq` = their offset.
type Cid = (u64, u64);

/// A run of chars of the walker. Characters after the first have the previous
/// char of the record as left origin; all share `right`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rec {
    rep: u64,
    seq: u64,
    len: u64,
    /// Inserted in the prepare version (`prep != NotYet`).
    ins: bool,
    /// Number of applied deletes in the prepare version (`Del(n)`; `Ins` when 0).
    del: u32,
    /// Visible in the effect version.
    eff: bool,
    left: Option<Cid>,
    right: Option<Cid>,
}

impl Rec {
    fn prep_visible(&self) -> bool {
        self.ins && self.del == 0
    }

    fn last(&self) -> Cid {
        (self.rep, self.seq + self.len - 1)
    }

    fn contains(&self, c: Cid) -> bool {
        self.rep == c.0 && c.1 >= self.seq && c.1 < self.seq + self.len
    }
}

/// A place in record order, for the comparisons of the integration rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pos {
    Start,
    At(usize, u64),
    End,
}

/// One edit to apply to the local document, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Insert the op's whole text at char `pos`.
    Insert { pos: u64 },
    /// Delete `len` chars at char `pos`.
    Delete { pos: u64, len: u64 },
}

/// The transient CRDT state: records in document order covering every char since
/// the floor (deleted ones included), the prepare version and each delete's targets.
#[derive(Debug, Default)]
struct Walker {
    recs: Vec<Rec>,
    /// The prepare version: storage indices of its heads (empty: the floor).
    prepare: Vec<u64>,
    /// Storage index of a delete op -> the char ranges it targeted.
    del_target: HashMap<u64, Vec<(Cid, u64)>>,
}

impl Walker {
    fn at_floor(floor_chars: u64) -> Walker {
        let mut w = Walker::default();
        if floor_chars > 0 {
            w.recs.push(Rec { rep: 0, seq: 0, len: floor_chars, ins: true, del: 0, eff: true, left: None, right: None });
        }
        w
    }

    fn eff_chars(&self) -> u64 {
        self.recs.iter().filter(|r| r.eff).map(|r| r.len).sum()
    }

    fn prep_chars(&self) -> u64 {
        self.recs.iter().filter(|r| r.prep_visible()).map(|r| r.len).sum()
    }

    /// Split record `i` after `at` chars (0 < at < len).
    fn split(&mut self, i: usize, at: u64) {
        let r = self.recs[i];
        debug_assert!(at > 0 && at < r.len);
        let mut b = r;
        b.seq += at;
        b.len -= at;
        b.left = Some((r.rep, r.seq + at - 1));
        self.recs[i].len = at;
        self.recs.insert(i + 1, b);
    }

    /// Records `a` and `b` (adjacent, `a` first) are one run of chars.
    fn mergeable(a: &Rec, b: &Rec) -> bool {
        a.rep == b.rep
            && b.seq == a.seq + a.len
            && b.left == Some(a.last())
            && b.right == a.right
            && a.ins == b.ins
            && a.del == b.del
            && a.eff == b.eff
    }

    fn coalesce(&mut self) {
        if self.recs.len() < 2 {
            return;
        }
        let mut w = 0;
        for r in 1..self.recs.len() {
            let x = self.recs[r];
            if Self::mergeable(&self.recs[w], &x) {
                self.recs[w].len += x.len;
            } else {
                w += 1;
                self.recs[w] = x;
            }
        }
        self.recs.truncate(w + 1);
    }

    /// Apply `f` to every char of `range` (one replica's consecutive ids), splitting
    /// records at the range's ends.
    fn flip(&mut self, start: Cid, len: u64, f: impl Fn(&mut Rec)) -> Result<(), MergeError> {
        let (rep, s) = start;
        let e = s + len;
        let mut covered = 0u64;
        let mut i = 0;
        while i < self.recs.len() && covered < len {
            let r = self.recs[i];
            if r.rep != rep || r.seq + r.len <= s || r.seq >= e {
                i += 1;
                continue;
            }
            if r.seq < s {
                self.split(i, s - r.seq);
                i += 1;
                continue;
            }
            if r.seq + r.len > e {
                self.split(i, e - r.seq);
            }
            f(&mut self.recs[i]);
            covered += self.recs[i].len;
            i += 1;
        }
        if covered != len {
            return Err(MergeError::Internal("a char of the graph is missing from the walker"));
        }
        Ok(())
    }

    /// Move the prepare version to the frontier `target` (storage indices).
    fn move_prepare(&mut self, g: &EventGraph, target: &[u64]) -> Result<(), MergeError> {
        if self.prepare == target {
            return Ok(());
        }
        let (retreat, advance) = g.diff(&self.prepare, target);
        // Retreat and advance only count (`ins`, `del`), so their order does not matter:
        // gather the char ranges, sort them and join neighbours, one pass per range.
        for (list, dir) in [(&retreat, false), (&advance, true)] {
            let mut ins: Vec<(Cid, u64)> = Vec::new();
            let mut del: Vec<(Cid, u64)> = Vec::new();
            for &idx in list.iter() {
                let op = &g.run(idx).op;
                if op.is_insert() {
                    ins.push(((op.id.replica.0, op.id.seq), op.len));
                } else if let Some(t) = self.del_target.get(&idx) {
                    del.extend_from_slice(t);
                } else {
                    return Err(MergeError::Internal("a delete of the graph has no recorded target"));
                }
            }
            for (ranges, is_ins) in [(ins, true), (del, false)] {
                for (start, len) in join_ranges(ranges) {
                    match (is_ins, dir) {
                        (true, true) => self.flip(start, len, |r| r.ins = true)?,
                        (true, false) => self.flip(start, len, |r| r.ins = false)?,
                        (false, true) => self.flip(start, len, |r| r.del += 1)?,
                        (false, false) => {
                            let bad = std::cell::Cell::new(false);
                            self.flip(start, len, |r| match r.del.checked_sub(1) {
                                Some(d) => r.del = d,
                                None => bad.set(true),
                            })?;
                            if bad.get() {
                                return Err(MergeError::Internal("retreating a delete that is not applied"));
                            }
                        }
                    }
                }
            }
        }
        self.prepare = target.to_vec();
        self.coalesce();
        Ok(())
    }

    /// Where char `c` is (record, offset).
    fn pos_of(&self, c: Cid) -> Result<Pos, MergeError> {
        self.recs
            .iter()
            .position(|r| r.contains(c))
            .map(|i| Pos::At(i, c.1 - self.recs[i].seq))
            .ok_or(MergeError::Internal("an origin is missing from the walker"))
    }

    /// Index of the record that starts with the `n`-th (0-based) prepare-visible char,
    /// splitting if needed; `recs.len()` when `n` is the count of prepare-visible chars.
    fn split_at_prep(&mut self, n: u64) -> usize {
        let mut seen = 0u64;
        let mut i = 0;
        while i < self.recs.len() {
            let r = self.recs[i];
            if r.prep_visible() {
                if n < seen + r.len {
                    if n > seen {
                        self.split(i, n - seen);
                        return i + 1;
                    }
                    return i;
                }
                seen += r.len;
            }
            i += 1;
        }
        self.recs.len()
    }

    /// Apply an insert of `len` chars with id `id` at prepare-visible position `pos` (the
    /// prepare version is at its parents). Returns the eff-visible position.
    fn insert(&mut self, id: OpId, pos: u64, len: u64) -> Result<u64, MergeError> {
        if pos > self.prep_chars() {
            return Err(MergeError::Invalid("insert position beyond the end of its version"));
        }
        // 1. left = the pos-th prepare-visible char (1-based): the record before the one
        //    starting with prepare-visible char `pos` (0-based) after splitting there.
        let li: Option<usize> = if pos == 0 {
            None
        } else {
            let after = self.split_at_prep(pos);
            // The last prepare-visible record before `after`.
            (0..after).rev().find(|&i| self.recs[i].prep_visible())
        };
        let start = li.map_or(0, |i| i + 1);
        // 2. right = the first char after left that exists in the prepare version.
        let ri = (start..self.recs.len()).find(|&i| self.recs[i].ins).unwrap_or(self.recs.len());
        let left = li.map(|i| self.recs[i].last());
        let right = (ri < self.recs.len()).then(|| (self.recs[ri].rep, self.recs[ri].seq));
        // 3. The integration rule, per record: the chars after a record's first have
        //    its previous char as left origin, so they are skipped by the rule.
        let new_id: Cid = (id.replica.0, id.seq);
        let lpos = li.map_or(Pos::Start, |i| Pos::At(i, self.recs[i].len - 1));
        let rpos = if ri < self.recs.len() { Pos::At(ri, 0) } else { Pos::End };
        let mut dest = start;
        let mut scanning = false;
        let mut j = start;
        loop {
            if !scanning {
                dest = j;
            }
            if j >= self.recs.len() || j == ri {
                break;
            }
            let o = self.recs[j];
            let ol = match o.left {
                None => Pos::Start,
                Some(c) if Some(c) == left => lpos,
                Some(c) => self.pos_of(c)?,
            };
            if ol < lpos {
                break;
            }
            if ol == lpos {
                let or = match o.right {
                    None => Pos::End,
                    Some(c) if Some(c) == right => rpos,
                    Some(c) => self.pos_of(c)?,
                };
                match or.cmp(&rpos) {
                    Ordering::Less => scanning = true,
                    Ordering::Equal => {
                        if new_id < (o.rep, o.seq) {
                            break;
                        }
                        scanning = false;
                    }
                    Ordering::Greater => scanning = false,
                }
            }
            j += 1;
        }
        let eff_pos: u64 = self.recs[..dest].iter().filter(|r| r.eff).map(|r| r.len).sum();
        self.recs.insert(dest, Rec { rep: new_id.0, seq: new_id.1, len, ins: true, del: 0, eff: true, left, right });
        Ok(eff_pos)
    }

    /// Apply a delete of the prepare-visible chars `pos..pos + len` (the prepare version
    /// is at its parents) for the graph run `idx`. Returns the pieces of the effect version
    /// (highest position first).
    fn delete(&mut self, idx: u64, pos: u64, len: u64) -> Result<Vec<Piece>, MergeError> {
        if pos.checked_add(len).is_none_or(|e| e > self.prep_chars()) {
            return Err(MergeError::Invalid("delete range beyond the end of its version"));
        }
        let first = self.split_at_prep(pos);
        let end = self.split_at_prep(pos + len);
        let mut eff_before: u64 = self.recs[..first].iter().filter(|r| r.eff).map(|r| r.len).sum();
        let mut targets: Vec<(Cid, u64)> = Vec::new();
        let mut groups: Vec<(u64, u64)> = Vec::new();
        for rec in &mut self.recs[first..end] {
            let r = *rec;
            if r.prep_visible() {
                targets.push(((r.rep, r.seq), r.len));
                rec.del += 1;
                if r.eff {
                    rec.eff = false;
                    match groups.last_mut() {
                        Some((p, l)) if *p + *l == eff_before => *l += r.len,
                        _ => groups.push((eff_before, r.len)),
                    }
                }
            }
            if r.eff {
                eff_before += r.len;
            }
        }
        self.del_target.insert(idx, targets);
        Ok(groups.into_iter().rev().map(|(pos, len)| Piece::Delete { pos, len }).collect())
    }

    /// Apply graph run `idx` (its op) after moving the prepare version to its parents.
    fn apply(&mut self, g: &EventGraph, idx: u64, op: &Op, pidx: &[u64]) -> Result<Vec<Piece>, MergeError> {
        self.move_prepare(g, pidx)?;
        let out = match &op.kind {
            OpKind::Insert { pos, .. } => vec![Piece::Insert { pos: self.insert(op.id, *pos, op.len)? }],
            OpKind::Delete { pos, .. } => self.delete(idx, *pos, op.len)?,
        };
        self.prepare = vec![idx];
        self.coalesce();
        Ok(out)
    }
}

/// Sort ranges of char ids and join the ones that continue each other (never the
/// overlapping ones: a char deleted twice is counted twice).
fn join_ranges(mut v: Vec<(Cid, u64)>) -> Vec<(Cid, u64)> {
    v.sort_unstable();
    let mut out: Vec<(Cid, u64)> = Vec::with_capacity(v.len());
    for (s, l) in v {
        match out.last_mut() {
            Some((ps, pl)) if ps.0 == s.0 && ps.1 + *pl == s.1 => *pl += l,
            _ => out.push((s, l)),
        }
    }
    out
}

/// The merge state of a shared buffer (owned by the `Buffer` while it is shared).
#[derive(Debug)]
pub(crate) struct Merger {
    graph: EventGraph,
    walker: Option<Walker>,
    /// Storage indices of local runs not taken by `take_local` yet.
    local: Vec<u64>,
    /// (replica, remote group) -> (local group, last use).
    groups: HashMap<(u64, GroupId), (GroupId, u64)>,
    clock: u64,
    /// The last mapping used (consecutive ops of one remote action).
    last_group: Option<((u64, GroupId), GroupId)>,
    /// A local op could not be fed to the walker (a bug): every later integration fails
    /// with it, so the caller resynchronises.
    failed: Option<MergeError>,
}

impl Merger {
    /// Start sharing at the current document (`chars` long): floor = this text.
    pub fn new(chars: u64) -> Merger {
        Merger {
            graph: EventGraph { floor_chars: chars, ..EventGraph::default() },
            walker: None,
            local: Vec::new(),
            groups: HashMap::new(),
            clock: 0,
            last_group: None,
            failed: None,
        }
    }

    /// A guest's start: the floor, the document length at the floor and


    /// the graph ops after it in the host's storage order; the document (`doc_chars`)
    /// already contains them. The walker is built and checked.
    pub fn from_tail(floor: Option<OpId>, floor_chars: u64, tail: &[Op], own: ReplicaId, doc_chars: u64) -> Result<Merger, MergeError> {
        let mut m = Merger::new(floor_chars);
        m.graph.floor = floor;
        m.graph.frontier = floor.into_iter().collect();
        if tail.is_empty() {
            return if floor_chars == doc_chars { Ok(m) } else { Err(MergeError::Invalid("the snapshot length differs from the floor length")) };
        }
        let mut w = Walker::at_floor(floor_chars);
        for op in tail {
            m.check_remote(op, own)?;
            if m.graph.find(op.id).is_some() || m.graph.hw(op.id.replica.0).is_some_and(|h| op.id.seq < h) {
                return Err(MergeError::Invalid("a tail op is repeated"));
            }
            let pidx = m.graph.parent_indices(op)?;
            if m.graph.full_for(op) {
                return Err(MergeError::Window);
            }
            let idx = m.graph.end();
            let pieces = w.apply(&m.graph, idx, op, &pidx)?;
            let delta = delta_of(op, &pieces);
            m.graph.append(op.clone(), pidx, delta);
        }
        if w.eff_chars() != doc_chars {
            return Err(MergeError::Invalid("the snapshot text differs from its floor and tail"));
        }
        m.walker = Some(w);
        Ok(m)
    }

    /// Structural checks of a received op.
    fn check_remote(&self, op: &Op, own: ReplicaId) -> Result<(), MergeError> {
        op.validate().map_err(MergeError::Invalid)?;
        let r = op.id.replica;
        if r == own || r == ReplicaId::local() || r.0 == 0 {
            return Err(MergeError::Invalid("forged replica"));
        }
        if let OpKind::Insert { text, .. } = &op.kind
            && text.contains('\r')
        {
            return Err(MergeError::Invalid("inserted text contains a carriage return"));
        }
        Ok(())
    }

    /// A local run was committed (already applied to the document): it becomes a wire op
    /// with the graph frontier as parents.
    pub fn local(&mut self, mut op: Op) {
        op.parents = super::Frontier::from_ids(self.graph.frontier.clone());
        let pidx = self.graph.frontier_idx();
        let idx = self.graph.end();
        if let Some(w) = self.walker.as_mut() {
            let pieces = match w.apply(&self.graph, idx, &op, &pidx) {
                Ok(p) => p,
                Err(e) => {
                    debug_assert!(false, "a local op does not apply to the walker: {e}");
                    log::error!("collaboration: a local op does not apply to the walker ({e})");
                    self.failed.get_or_insert(e);
                    self.walker = None;
                    Vec::new()
                }
            };
            if self.failed.is_some() {
                let delta = if op.is_insert() { op.len as i64 } else { -(op.len as i64) };
                self.graph.append(op, pidx, delta);
                self.local.push(idx);
                return;
            }
            debug_assert_eq!(
                pieces,
                match &op.kind {
                    OpKind::Insert { pos, .. } => vec![Piece::Insert { pos: *pos }],
                    OpKind::Delete { pos, .. } => vec![Piece::Delete { pos: *pos, len: op.len }],
                },
                "a local op transformed against the whole graph is itself"
            );
        }
        let delta = if op.is_insert() { op.len as i64 } else { -(op.len as i64) };
        self.graph.append(op, pidx, delta);
        self.local.push(idx);
    }

    /// Integrate one received op. `None`: a duplicate, skipped.
    /// Otherwise the pieces to apply to the document (`doc_chars` long), in order; the op
    /// is in the graph already. Nothing is changed when an error is returned.
    pub fn integrate(&mut self, op: &Op, own: ReplicaId, doc_chars: u64) -> Result<Option<Vec<Piece>>, MergeError> {
        if let Some(e) = self.failed {
            return Err(e);
        }
        self.check_remote(op, own)?;
        // 2. Duplicates (after a rejoin) are skipped; a partial overlap is invalid.
        if let Some(idx) = self.graph.find(op.id).or_else(|| self.graph.find(op.last_id())) {
            let k = &self.graph.run(idx).op;
            return if k.id == op.id && k.len == op.len { Ok(None) } else { Err(MergeError::Invalid("an op overlaps a known op partly")) };
        }
        if let Some(h) = self.graph.hw(op.id.replica.0)
            && op.id.seq < h
        {
            return if op.id.seq + op.len <= h { Ok(None) } else { Err(MergeError::Invalid("an op overlaps a known op partly")) };
        }
        // 3. Parents.
        let pidx = self.graph.parent_indices(op)?;
        if self.graph.full_for(op) {
            return Err(MergeError::Window);
        }
        let idx = self.graph.end();
        let pieces = if self.walker.is_none() && same_set(op.parents.as_slice(), &self.graph.frontier) {
            // 4. Fast path: the op is in the coordinates of the document.
            match &op.kind {
                OpKind::Insert { pos, .. } => {
                    if *pos > doc_chars {
                        return Err(MergeError::Invalid("insert position beyond the end of the document"));
                    }
                    vec![Piece::Insert { pos: *pos }]
                }
                OpKind::Delete { pos, .. } => {
                    if pos.checked_add(op.len).is_none_or(|e| e > doc_chars) {
                        return Err(MergeError::Invalid("delete range beyond the end of the document"));
                    }
                    vec![Piece::Delete { pos: *pos, len: op.len }]
                }
            }
        } else {
            // 5. Slow path.
            if self.walker.is_none() {
                self.walker = Some(self.build(doc_chars)?);
            }
            let w = self.walker.as_mut().expect("walker exists");
            // Bounds are checked before anything changes (the prepare version moving is
            // not a change: it is a function of the graph).
            w.move_prepare(&self.graph, &pidx)?;
            let prep = w.prep_chars();
            let ok = match &op.kind {
                OpKind::Insert { pos, .. } => *pos <= prep,
                OpKind::Delete { pos, .. } => pos.checked_add(op.len).is_some_and(|e| e <= prep),
            };
            if !ok {
                return Err(MergeError::Invalid("position beyond the end of its version"));
            }
            let pieces = w.apply(&self.graph, idx, op, &pidx)?;
            debug_assert_eq!(w.eff_chars() as i64, doc_chars as i64 + delta_of(op, &pieces), "walker and document out of step");
            pieces
        };
        let delta = delta_of(op, &pieces);
        self.graph.append(op.clone(), pidx, delta);
        Ok(Some(pieces))
    }

    /// Build the walker from the floor and check it against the document.
    fn build(&self, doc_chars: u64) -> Result<Walker, MergeError> {
        let mut w = Walker::at_floor(self.graph.floor_chars);
        for k in 0..self.graph.ops.len() {
            let idx = self.graph.first_index + k as u64;
            let r = &self.graph.ops[k];
            let pidx = r.pidx.clone();
            w.apply(&self.graph, idx, &r.op, &pidx).map_err(|e| match e {
                MergeError::Invalid(_) => MergeError::Internal("a graph op does not apply to the walker"),
                e => e,
            })?;
        }
        if w.eff_chars() != doc_chars {
            return Err(MergeError::Internal("the walker's text length differs from the document"));
        }
        Ok(w)
    }

    /// The local group a remote `(replica, group)` maps to (fresh on first sight).
    pub fn map_group(&mut self, replica: ReplicaId, group: GroupId) -> GroupId {
        let key = (replica.0, group);
        if let Some((k, g)) = self.last_group
            && k == key
        {
            return g;
        }
        self.clock += 1;
        let t = self.clock;
        let g = match self.groups.get_mut(&key) {
            Some(e) => {
                e.1 = t;
                e.0
            }
            None => {
                if self.groups.len() >= GROUP_LRU {
                    // Forget the least recently used half at once (amortised O(1)).
                    let mut ticks: Vec<u64> = self.groups.values().map(|v| v.1).collect();
                    let mid = ticks.len() / 2;
                    let (_, &mut cut, _) = ticks.select_nth_unstable(mid);
                    self.groups.retain(|_, v| v.1 > cut);
                }
                let g = GroupId::fresh();
                self.groups.insert(key, (g, t));
                g
            }
        };
        self.last_group = Some((key, g));
        g
    }

    pub fn frontier(&self) -> super::Frontier {
        super::Frontier::from_ids(self.graph.frontier.clone())
    }

    pub fn index(&self) -> u64 {
        self.graph.end()
    }

    pub fn take_local(&mut self) -> Vec<Op> {
        let first = self.graph.first_index;
        std::mem::take(&mut self.local).into_iter().filter(|&i| i >= first).map(|i| self.graph.run(i).op.clone()).collect()
    }

    pub fn ops_since(&self, from: u64) -> Result<Vec<Op>, MergeError> {
        if from < self.graph.first_index {
            return Err(MergeError::Invalid("storage index before the floor"));
        }
        if from > self.graph.end() {
            return Err(MergeError::Invalid("storage index beyond the graph"));
        }
        Ok(self.graph.ops.iter().skip((from - self.graph.first_index) as usize).map(|r| r.op.clone()).collect())
    }

    pub fn tail(&self) -> (Option<OpId>, u64, Vec<Op>) {
        (self.graph.floor, self.graph.floor_chars, self.graph.ops.iter().map(|r| r.op.clone()).collect())
    }

    /// The last unit of the latest critical run stored before `before`, if any.
    pub fn critical_before(&self, before: u64) -> Option<OpId> {
        let k = self.graph.crit.partition_point(|&c| c < before);
        let c = *self.graph.crit.get(k.checked_sub(1)?)?;
        (c >= self.graph.first_index).then(|| self.graph.run(c).op.last_id())
    }

    /// Drop the graph up to and including the run whose last unit is `floor`.
    pub fn set_floor(&mut self, floor: OpId) -> Result<(), MergeError> {
        if self.graph.floor == Some(floor) {
            return Ok(());
        }
        let f = self.graph.find(floor).ok_or(MergeError::Invalid("the floor is not in the graph"))?;
        if self.graph.run(f).op.last_id() != floor {
            return Err(MergeError::Invalid("the floor is not the last unit of its run"));
        }
        // Everything stored before the floor must be its ancestor and everything after it
        // its descendant (it is a stable critical version): else the floor is wrong.
        let first = self.graph.first_index;
        let n = (f - first + 1) as usize;
        let mut anc = vec![false; n];
        anc[n - 1] = true;
        for k in (0..n).rev() {
            if anc[k] {
                for &p in &self.graph.ops[k].pidx {
                    if p >= first {
                        anc[(p - first) as usize] = true;
                    }
                }
            }
        }
        if anc.iter().any(|a| !a) {
            return Err(MergeError::Invalid("an op stored before the floor is not its ancestor"));
        }
        let mut desc = vec![false; self.graph.ops.len()];
        desc[n - 1] = true;
        for k in n..self.graph.ops.len() {
            let r = &self.graph.ops[k];
            desc[k] = r.pidx.iter().any(|&p| p >= first && desc[(p - first) as usize]) || r.op.parents.as_slice().contains(&floor);
            if !desc[k] {
                return Err(MergeError::Invalid("an op stored after the floor is concurrent with it"));
            }
        }
        for _ in 0..n {
            let r = self.graph.ops.pop_front().expect("run below the floor");
            self.graph.floor_chars = (self.graph.floor_chars as i64 + r.delta) as u64;
            self.graph.text_bytes -= r.op.text().len();
        }
        for e in &mut self.graph.reps.list {
            e.runs.retain(|&(_, i)| i >= first + n as u64);
        }
        self.graph.first_index += n as u64;
        self.graph.floor = Some(floor);
        let fi = self.graph.first_index;
        // Parents at or before the floor are the floor version now: not in the graph.
        for r in self.graph.ops.iter_mut() {
            r.pidx.retain(|&p| p >= fi);
        }
        self.graph.crit.retain(|&c| c >= fi);
        self.local.retain(|&i| i >= fi);
        // The walker's detail before the floor is no longer needed: rebuilt on demand.
        self.walker = None;
        Ok(())
    }

    pub fn stats(&self) -> CollabStats {
        CollabStats {
            graph_runs: self.graph.ops.len(),
            graph_units: self.graph.ops.iter().map(|r| r.op.len).sum(),
            graph_text_bytes: self.graph.text_bytes,
            first_index: self.graph.first_index,
            walker_records: self.walker.as_ref().map_or(0, |w| w.recs.len()),
            floor: self.graph.floor,
            floor_chars: self.graph.floor_chars,
            critical: self.graph.crit.len(),
            heads: self.graph.frontier.len(),
        }
    }

    /// Test check: the walker (if any) matches the document length, and the graph indices
    /// are consistent.
    pub fn check(&self, doc_chars: u64) -> Result<(), String> {
        if let Some(w) = &self.walker
            && w.eff_chars() != doc_chars
        {
            return Err(format!("walker has {} visible chars, the document {doc_chars}", w.eff_chars()));
        }
        let sum: i64 = self.graph.ops.iter().map(|r| r.delta).sum();
        if self.graph.floor_chars as i64 + sum != doc_chars as i64 {
            return Err(format!("floor {} + deltas {sum} != document {doc_chars}", self.graph.floor_chars));
        }
        for (k, r) in self.graph.ops.iter().enumerate() {
            let idx = self.graph.first_index + k as u64;
            if self.graph.find(r.op.id) != Some(idx) {
                return Err(format!("run {idx} is not found by its id"));
            }
        }
        Ok(())
    }
}

/// `a` (any order, maybe repeated) and `b` (sorted, distinct) hold the same ids.
fn same_set(a: &[OpId], b: &[OpId]) -> bool {
    if a.windows(2).all(|w| w[0] < w[1]) {
        return a == b;
    }
    let mut v = a.to_vec();
    v.sort_unstable();
    v.dedup();
    v == b
}

/// The change of the document's length the pieces of `op` cause.
fn delta_of(op: &Op, pieces: &[Piece]) -> i64 {
    pieces
        .iter()
        .map(|p| match *p {
            Piece::Insert { .. } => op.len as i64,
            Piece::Delete { len, .. } => -(len as i64),
        })
        .sum()
}
