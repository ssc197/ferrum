//! Rebuilding documents from ops, and causal queries over the event graph.

use std::collections::{HashMap, HashSet};

use ropey::Rope;

use super::{Frontier, Op, OpId, OpKind};

/// Why ops could not be replayed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayError {
    /// Op `index` is structurally invalid.
    Invalid { index: usize, why: &'static str },
    /// Op `index` lies (partly) outside the document.
    OutOfBounds { index: usize },
    /// Op `index` deletes text that differs from the document's.
    TextMismatch { index: usize },
    /// Op `index` does not continue the linear history (its parents are not the previous op).
    NotLinear { index: usize },
    /// The frontier is not contained in the ops.
    UnknownFrontier,
}

impl std::fmt::Display for ReplayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ReplayError {}

/// Apply the first `units` unit ops of `op` (all of them with `u64::MAX`). O(log n) per
/// op plus the text length.
fn apply_prefix(rope: &mut Rope, op: &Op, units: u64, index: usize) -> Result<(), ReplayError> {
    let n = units.min(op.len) as usize;
    let len = rope.len_chars() as u64;
    match &op.kind {
        OpKind::Insert { pos, text } => {
            if *pos > len {
                return Err(ReplayError::OutOfBounds { index });
            }
            let end = text.char_indices().nth(n).map_or(text.len(), |(b, _)| b);
            rope.insert(*pos as usize, &text[..end]);
        }
        OpKind::Delete { pos, text, backward } => {
            if pos.saturating_add(op.len) > len {
                return Err(ReplayError::OutOfBounds { index });
            }
            let p = *pos as usize;
            let l = op.len as usize;
            if rope.slice(p..p + l) != text.as_str() {
                return Err(ReplayError::TextMismatch { index });
            }
            if *backward {
                rope.remove(p + l - n..p + l);
            } else {
                rope.remove(p..p + n);
            }
        }
    }
    Ok(())
}

/// Validate op `i` and that it continues the linear history: op 0 must start exactly at
/// `base` (the frontier of the base text: a hole before the first op is never accepted),
/// every later op at the previous op's last unit.
fn check_linear(ops: &[Op], i: usize, base: &Frontier) -> Result<(), ReplayError> {
    let op = &ops[i];
    op.validate().map_err(|why| ReplayError::Invalid { index: i, why })?;
    let ok = if i == 0 { op.parents == *base } else { op.parents.as_slice() == [ops[i - 1].last_id()] };
    if ok { Ok(()) } else { Err(ReplayError::NotLinear { index: i }) }
}

/// Validate and apply one whole op (index `index` for errors).
pub(crate) fn apply_op(rope: &mut Rope, op: &Op, index: usize) -> Result<(), ReplayError> {
    op.validate().map_err(|why| ReplayError::Invalid { index, why })?;
    apply_prefix(rope, op, u64::MAX, index)
}

/// Replay a linear log onto `base`, the text at the empty frontier (a buffer's whole
/// log): op 0 must have no parents, each later op the previous op's last unit.
pub fn replay(base: &str, ops: &[Op]) -> Result<Rope, ReplayError> {
    replay_from(base, &Frontier::empty(), ops)
}

/// Replay a linear log onto `base`, the text at `base_frontier`: op 0's parents must be
/// exactly `base_frontier`.
pub fn replay_from(base: &str, base_frontier: &Frontier, ops: &[Op]) -> Result<Rope, ReplayError> {
    let mut rope = Rope::from_str(base);
    for (i, op) in ops.iter().enumerate() {
        check_linear(ops, i, base_frontier)?;
        apply_prefix(&mut rope, op, u64::MAX, i)?;
    }
    Ok(rope)
}

/// The document at `frontier` (empty = `base`) of a linear log; the frontier may name
/// any unit op, including one in the middle of a run.
pub fn version_at(base: &str, ops: &[Op], frontier: &Frontier) -> Result<Rope, ReplayError> {
    let mut rope = Rope::from_str(base);
    let Some(target) = frontier.as_slice().last().copied() else { return Ok(rope) };
    if frontier.len() != 1 {
        return Err(ReplayError::UnknownFrontier);
    }
    for (i, op) in ops.iter().enumerate() {
        check_linear(ops, i, &Frontier::empty())?;
        if op.range().contains(target) {
            apply_prefix(&mut rope, op, target.seq - op.id.seq + 1, i)?;
            return Ok(rope);
        }
        apply_prefix(&mut rope, op, u64::MAX, i)?;
    }
    Err(ReplayError::UnknownFrontier)
}

/// Causal structure of a set of op runs (possibly from several replicas / divergent
/// logs): parents, ancestry and concurrency at unit-op granularity. Built for checks and
/// for the later merge; O(runs) memory.
pub struct OpGraph<'a> {
    ops: Vec<&'a Op>,
    /// (replica, first seq) -> index, per replica sorted by seq.
    by_replica: HashMap<u64, Vec<(u64, usize)>>,
}

impl<'a> OpGraph<'a> {
    /// Ops with the same id are deduplicated (shared history of two logs).
    pub fn new(ops: impl IntoIterator<Item = &'a Op>) -> OpGraph<'a> {
        let mut seen = HashSet::new();
        let mut v = Vec::new();
        for op in ops {
            if seen.insert(op.id) {
                v.push(op);
            }
        }
        let mut by_replica: HashMap<u64, Vec<(u64, usize)>> = HashMap::new();
        for (i, op) in v.iter().enumerate() {
            by_replica.entry(op.id.replica.0).or_default().push((op.id.seq, i));
        }
        for list in by_replica.values_mut() {
            list.sort_unstable();
        }
        OpGraph { ops: v, by_replica }
    }

    fn run_of(&self, id: OpId) -> Option<usize> {
        let list = self.by_replica.get(&id.replica.0)?;
        let k = list.partition_point(|(s, _)| *s <= id.seq);
        let (_, i) = *list.get(k.checked_sub(1)?)?;
        self.ops[i].range().contains(id).then_some(i)
    }

    pub fn contains(&self, id: OpId) -> bool {
        self.run_of(id).is_some()
    }

    /// Direct parents of unit op `id`.
    pub fn parents(&self, id: OpId) -> Vec<OpId> {
        let Some(i) = self.run_of(id) else { return Vec::new() };
        let op = self.ops[i];
        if id.seq > op.id.seq {
            vec![OpId { replica: id.replica, seq: id.seq - 1 }]
        } else {
            op.parents.as_slice().to_vec()
        }
    }

    /// Whether `a` is a (strict) ancestor of `b`, i.e. `b` was applied knowing `a`.
    pub fn happened_before(&self, a: OpId, b: OpId) -> bool {
        if a == b {
            return false;
        }
        let mut stack = vec![b];
        let mut seen = HashSet::new();
        while let Some(x) = stack.pop() {
            let Some(i) = self.run_of(x) else { continue };
            let op = self.ops[i];
            // Inside a run: everything from the run start to x is an ancestor.
            if a.replica == x.replica && a.seq < x.seq && a.seq >= op.id.seq {
                return true;
            }
            if !seen.insert(op.id) {
                continue;
            }
            for p in op.parents.as_slice() {
                if *p == a {
                    return true;
                }
                stack.push(*p);
            }
        }
        false
    }

    /// The runs (as op ranges, clipped to unit granularity) concurrent with unit op `id`:
    /// neither ancestors nor descendants of it.
    pub fn concurrent_with(&self, id: OpId) -> Vec<super::OpRange> {
        let mut out = Vec::new();
        for op in &self.ops {
            // A run is concurrent as a whole or not at all relative to an op outside it,
            // except that its prefix may be an ancestor and its suffix a descendant; test
            // its first and last unit.
            if op.range().contains(id) {
                continue;
            }
            let first = op.id;
            let last = op.last_id();
            let anc = self.happened_before(last, id) || self.happened_before(first, id);
            let desc = self.happened_before(id, first);
            if !anc && !desc {
                out.push(op.range());
            }
        }
        out
    }

    /// The latest common ancestors of two unit ops (the divergence point of two logs):
    /// the common ancestors that are not ancestors of another common ancestor.
    pub fn common_ancestors(&self, a: OpId, b: OpId) -> Vec<OpId> {
        let anc_a = self.ancestors_inclusive(a);
        let anc_b = self.ancestors_inclusive(b);
        let common: Vec<OpId> = anc_a.intersection(&anc_b).copied().collect();
        let mut out: Vec<OpId> =
            common.iter().copied().filter(|c| !common.iter().any(|d| d != c && self.happened_before(*c, *d))).collect();
        out.sort_unstable();
        out
    }

    /// Every unit op that is `id` or an ancestor of it.
    pub fn ancestors_inclusive(&self, id: OpId) -> HashSet<OpId> {
        let mut out = HashSet::new();
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            let Some(i) = self.run_of(x) else { continue };
            let op = self.ops[i];
            let mut fresh = false;
            for s in op.id.seq..=x.seq {
                fresh |= out.insert(OpId { replica: x.replica, seq: s });
            }
            if fresh || x.seq == op.id.seq {
                stack.extend(op.parents.as_slice().iter().copied());
            }
        }
        out
    }
}
