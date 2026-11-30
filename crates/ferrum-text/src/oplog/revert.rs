//! Selective revert: the inverse of a set of ops (a group, a transaction) in the
//! coordinates of the current document.
//!
//! The ops from the first member of the set to the end of the log are replayed on a
//! list of spans that keeps deleted text as zero-width tombstones, so every char
//! inserted by the set and every char the set deleted can be followed to its current
//! place. The set is closed under undo / redo / revert / rollback links: undoing,
//! redoing or reverting a group's transaction (and undoing that revert) are the group's
//! own history, not conflicting edits.
//!
//! Conflicts are decided per *unit* op (a run is only a compressed sequence of unit
//! ops, so coalescing never changes an outcome). A later unit op that is not in the set
//! *conflicts* when it deletes a char the set inserted, inserts strictly inside text the
//! set inserted (between two of its chars), or inserts at a place where the set deleted
//! text and no set-inserted text next to it says on which side (a bare deletion point).
//! An insert at a deletion point next to the set's inserted text (a replacement) belongs
//! to that text's outer side: before the deleted text when the replacement follows it,
//! after it when the replacement precedes it. Deletes around a deletion point are fine
//! (a unit delete removes one char and never spans one). Edits elsewhere (including
//! directly before or after the set's text) are fine. Without conflicts the result is
//! exactly the document as if the set's ops had never been applied (the later ops kept).

use super::log::{NONE, OpLog, OriginKind, RunKind};
use super::{Author, GroupId, OpId};
use std::ops::Range;

/// One later op that prevents the revert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertConflict {
    /// Current byte range of the reverted text the op touches (empty: a deletion point).
    pub range: Range<usize>,
    /// The conflicting op (first unit of its run), its author and group.
    pub op: OpId,
    pub author: Author,
    pub group: GroupId,
}

/// Why [`Buffer::revert_group`](crate::Buffer::revert_group) changed nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertError {
    /// Later ops depend on the set; nothing was changed.
    Conflicts(Vec<RevertConflict>),
    /// The set has no ops in this document.
    NotFound,
    /// Text the revert needs was evicted from memory (undo budget).
    Evicted,
}

impl std::fmt::Display for RevertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RevertError::Conflicts(c) => write!(f, "{} later edit(s) depend on it", c.len()),
            RevertError::NotFound => write!(f, "no edits of it in this document"),
            RevertError::Evicted => write!(f, "its history is no longer in memory"),
        }
    }
}

impl std::error::Error for RevertError {}

#[derive(Clone, Copy, Debug)]
struct Span {
    chars: u64,
    visible: bool,
    /// Inserted by a member of the set (`ins_run` / `ins_unit` name the chars' op).
    set_ins: bool,
    ins_run: u32,
    ins_unit: u32,
    /// Deleted by member `del_run`; `del_off` = char offset in that run's text.
    del_run: u32,
    del_off: u64,
    /// Deleted by an op outside the set.
    del_other: bool,
    conflict: u32,
}

impl Span {
    fn pre(chars: u64) -> Span {
        Span {
            chars,
            visible: true,
            set_ins: false,
            ins_run: NONE,
            ins_unit: 0,
            del_run: NONE,
            del_off: 0,
            del_other: false,
            conflict: NONE,
        }
    }

    /// Deleted by the set only: visible in the document without the set.
    fn is_tomb(&self) -> bool {
        !self.visible && !self.set_ins && !self.del_other && self.del_run != NONE
    }

    /// Visible text the set neither inserted nor marked: interchangeable with its neighbours.
    fn is_plain(&self) -> bool {
        self.visible && !self.set_ins && self.conflict == NONE
    }

    /// Plays no further part: invisible, not a set deletion point, no conflict mark.
    fn is_dead(&self) -> bool {
        !self.visible && !self.is_tomb() && self.conflict == NONE
    }

    fn split(&self, at: u64) -> (Span, Span) {
        let mut l = *self;
        let mut r = *self;
        l.chars = at;
        r.chars -= at;
        if r.set_ins {
            r.ins_unit += at as u32;
        }
        if r.del_run != NONE {
            r.del_off += at;
        }
        (l, r)
    }
}

/// One edit of the revert, in current char coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// Delete `chars` chars at `at`, produced by units `unit..` of insert run `run`.
    Delete { at: u64, chars: u64, run: u32, unit: u32 },
    /// Insert, at `at`, chars `off..off + chars` (document order) of delete run `run`'s text.
    Insert { at: u64, chars: u64, run: u32, off: u64 },
}

pub(crate) struct ConflictAt {
    pub chars: Range<u64>,
    pub run: u32,
}

/// Membership of every run in the closure of `base` under undo / redo / revert / rollback
/// links: an earlier revert of the set (and undoing it) is part of the set's own history.
pub(crate) fn closure(log: &OpLog, base: &dyn Fn(u32) -> bool) -> Vec<bool> {
    let mut in_set = vec![false; log.len()];
    for i in 0..log.len() {
        let r = &log.runs[i];
        in_set[i] = base(i as u32)
            || (matches!(r.origin.kind, OriginKind::Undo | OriginKind::Redo | OriginKind::Revert | OriginKind::Rollback)
                && r.origin.run != NONE
                && in_set[r.origin.run as usize]);
    }
    in_set
}

/// Drop dead spans and merge adjacent plain ones. Neither changes the relative order of
/// the spans that matter (set text, set deletion points, conflict marks) or any visible
/// position, so placement, conflicts and pieces are unchanged; the list stays
/// proportional to the set's footprint instead of to all later history.
fn compact(spans: &mut Vec<Span>) {
    let mut w = 0;
    for r in 0..spans.len() {
        let s = spans[r];
        if s.is_dead() {
            continue;
        }
        if s.is_plain() && w > 0 && spans[w - 1].is_plain() {
            spans[w - 1].chars += s.chars;
            continue;
        }
        spans[w] = s;
        w += 1;
    }
    spans.truncate(w);
}

fn mark(tree: &mut Tree, t: u32, conflicts: &mut Vec<u32>, run: u32) {
    let sp = &mut tree.n[t as usize].s;
    if sp.conflict == NONE {
        if conflicts.last() != Some(&run) {
            conflicts.push(run);
        }
        sp.conflict = (conflicts.len() - 1) as u32;
    }
}

const NIL: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct TNode {
    s: Span,
    l: u32,
    r: u32,
    prio: u32,
    /// Visible chars in the subtree.
    vis: u64,
    /// Set deletion points (tombs) in the subtree.
    tombs: u32,
}

/// The span list as an implicit treap ordered by position, with subtree sums of visible
/// chars: finding a visible position, splitting there and inserting are O(log n), so
/// replaying the later ops costs O(later ops · log n) instead of O(later ops · spans).
struct Tree {
    n: Vec<TNode>,
    root: u32,
    rng: u64,
}

impl Tree {
    fn new() -> Tree {
        Tree { n: Vec::new(), root: NIL, rng: 0x2545_F491_4F6C_DD1D }
    }

    fn node(&mut self, s: Span) -> u32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.n.push(TNode { s, l: NIL, r: NIL, prio: self.rng as u32, vis: 0, tombs: 0 });
        let t = (self.n.len() - 1) as u32;
        self.upd(t);
        t
    }

    fn vis(&self, t: u32) -> u64 {
        if t == NIL { 0 } else { self.n[t as usize].vis }
    }

    fn tombs(&self, t: u32) -> u32 {
        if t == NIL { 0 } else { self.n[t as usize].tombs }
    }

    fn upd(&mut self, t: u32) {
        let x = self.n[t as usize];
        let own = if x.s.visible { x.s.chars } else { 0 };
        let v = self.vis(x.l) + self.vis(x.r) + own;
        let k = self.tombs(x.l) + self.tombs(x.r) + u32::from(x.s.is_tomb());
        let n = &mut self.n[t as usize];
        n.vis = v;
        n.tombs = k;
    }

    fn merge(&mut self, a: u32, b: u32) -> u32 {
        if a == NIL {
            return b;
        }
        if b == NIL {
            return a;
        }
        if self.n[a as usize].prio > self.n[b as usize].prio {
            let r = self.merge(self.n[a as usize].r, b);
            self.n[a as usize].r = r;
            self.upd(a);
            a
        } else {
            let l = self.merge(a, self.n[b as usize].l);
            self.n[b as usize].l = l;
            self.upd(b);
            b
        }
    }

    /// `(L, R)`: L holds exactly the first `p` visible chars and ends with the last of
    /// them (invisible spans right after it go to R); a visible span straddling `p` is
    /// split.
    fn split_vis(&mut self, t: u32, p: u64) -> (u32, u32) {
        if t == NIL {
            return (NIL, NIL);
        }
        let x = self.n[t as usize];
        let lv = self.vis(x.l);
        if p <= lv {
            let (a, b) = self.split_vis(x.l, p);
            self.n[t as usize].l = b;
            self.upd(t);
            return (a, t);
        }
        let own = if x.s.visible { x.s.chars } else { 0 };
        if p < lv + own {
            let (left, right) = x.s.split(p - lv);
            self.n[t as usize].s = left;
            let nr = self.node(right);
            let r = self.merge(nr, x.r);
            self.n[t as usize].r = NIL;
            self.upd(t);
            return (t, r);
        }
        let (a, b) = self.split_vis(x.r, p - lv - own);
        self.n[t as usize].r = a;
        self.upd(t);
        (t, b)
    }

    /// `(G, R)`: G holds the leading invisible spans of `t`.
    fn split_first_vis(&mut self, t: u32) -> (u32, u32) {
        if t == NIL {
            return (NIL, NIL);
        }
        let x = self.n[t as usize];
        if self.vis(x.l) > 0 {
            let (a, b) = self.split_first_vis(x.l);
            self.n[t as usize].l = b;
            self.upd(t);
            return (a, t);
        }
        if x.s.visible {
            self.n[t as usize].l = NIL;
            self.upd(t);
            return (x.l, t);
        }
        let (a, b) = self.split_first_vis(x.r);
        self.n[t as usize].r = a;
        self.upd(t);
        (t, b)
    }

    fn leftmost(&self, mut t: u32) -> u32 {
        while t != NIL && self.n[t as usize].l != NIL {
            t = self.n[t as usize].l;
        }
        t
    }

    fn rightmost(&self, mut t: u32) -> u32 {
        while t != NIL && self.n[t as usize].r != NIL {
            t = self.n[t as usize].r;
        }
        t
    }

    fn first_tomb(&self, mut t: u32) -> u32 {
        while t != NIL {
            let x = &self.n[t as usize];
            if self.tombs(x.l) > 0 {
                t = x.l;
            } else if x.s.is_tomb() {
                return t;
            } else {
                t = x.r;
            }
        }
        NIL
    }

    /// Node ids of subtree `t` in order.
    fn inorder(&self, t: u32, out: &mut Vec<u32>) {
        out.clear();
        let mut stack = Vec::new();
        let mut cur = t;
        while cur != NIL || !stack.is_empty() {
            while cur != NIL {
                stack.push(cur);
                cur = self.n[cur as usize].l;
            }
            let x = stack.pop().unwrap();
            out.push(x);
            cur = self.n[x as usize].r;
        }
    }

    /// Recompute the sums of subtree `t` (after changing spans inside it).
    fn fix(&mut self, t: u32) {
        if t == NIL {
            return;
        }
        let (l, r) = (self.n[t as usize].l, self.n[t as usize].r);
        self.fix(l);
        self.fix(r);
        self.upd(t);
    }

    fn to_vec(&self) -> Vec<Span> {
        let mut ids = Vec::new();
        self.inorder(self.root, &mut ids);
        ids.into_iter().map(|t| self.n[t as usize].s).collect()
    }

    /// Rebuild from `spans` (a fresh arena: dropped nodes are reclaimed).
    fn rebuild(&mut self, spans: &[Span]) {
        self.n.clear();
        self.root = NIL;
        for &s in spans {
            let t = self.node(s);
            self.root = self.merge(self.root, t);
        }
    }
}

/// Compute the revert of the runs with `in_set[i]`, given the current length in chars.
pub(crate) fn plan(log: &OpLog, in_set: &[bool], current_chars: u64) -> Result<Result<Vec<Piece>, Vec<ConflictAt>>, RevertError> {
    plan_with(log, in_set, current_chars, false)
}

/// [`plan`] in the **lenient** mode of an undo in a shared buffer,
/// 5.10), which never reports a conflict. Where the strict mode would:
///
/// * a later op outside the set deleted a char the set inserted: that char is already
///   gone and is skipped;
/// * a later op inserted strictly inside text the set inserted: the foreign chars stay,
///   the set's chars on both sides are removed;
/// * a later op inserted at a bare deletion point of the set: the restored text goes
///   before the foreign chars.
///
/// With no later foreign ops the result is the strict one (the plain inverse).
pub(crate) fn plan_lenient(log: &OpLog, in_set: &[bool], current_chars: u64) -> Result<Vec<Piece>, RevertError> {
    match plan_with(log, in_set, current_chars, true)? {
        Ok(p) => Ok(p),
        Err(_) => unreachable!("the lenient mode reports no conflicts"),
    }
}

fn plan_with(log: &OpLog, in_set: &[bool], current_chars: u64, lenient: bool) -> Result<Result<Vec<Piece>, Vec<ConflictAt>>, RevertError> {
    let Some(first) = in_set.iter().position(|&x| x) else { return Err(RevertError::NotFound) };
    // Replaying needs every op since `first`: a compaction that dropped one of them (the
    // log keeps a bounded window of history) puts the set out of reach.
    if log.compacted_since(Some(log.runs[first].seq)) {
        return Err(RevertError::Evicted);
    }
    // Length of the document before `first`.
    let mut delta: i128 = 0;
    for r in &log.runs[first..] {
        delta += if r.kind == RunKind::Ins { r.len as i128 } else { -(r.len as i128) };
    }
    let pre = (current_chars as i128 - delta).max(0) as u64;
    let mut tree = Tree::new();
    if pre > 0 {
        tree.root = tree.node(Span::pre(pre));
    }
    let mut conflict_runs: Vec<u32> = Vec::new();
    let mut compact_at = 64usize;
    let mut ids: Vec<u32> = Vec::new();
    let mut seg_buf = Vec::new();
    for (i, r) in log.runs.iter().enumerate().skip(first) {
        if tree.n.len() > compact_at {
            let mut spans = tree.to_vec();
            compact(&mut spans);
            tree.rebuild(&spans);
            compact_at = 2 * tree.n.len() + 64;
        }
        let member = in_set[i];
        let run = i as u32;
        // A member delete's text is needed only to restore what it deleted. Lenient: only
        // when that text comes back (below): an undo's own deletes remove the set's chars,
        // which leave nothing to restore, and keep no text once committed.
        if member && r.kind != RunKind::Ins && !lenient && !log.has_text(run) {
            return Err(RevertError::Evicted);
        }
        let n = r.len as u64;
        let (l, rest) = tree.split_vis(tree.root, r.pos);
        let (g, rest) = tree.split_first_vis(rest);
        if r.kind == RunKind::Ins {
            // Where in the gap `g` the new chars go: after its invisible spans, except
            // before a set deletion point that a set replacement follows.
            let mut before_gap = false;
            if !member {
                let lt = tree.rightmost(l);
                let rt = tree.leftmost(rest);
                let left = lt != NIL && tree.n[lt as usize].s.visible && tree.n[lt as usize].s.set_ins;
                let right = rt != NIL && tree.n[rt as usize].s.visible && tree.n[rt as usize].s.set_ins;
                if left && right {
                    // Lenient: the foreign chars stay between the set's (both removed).
                    if !lenient {
                        mark(&mut tree, lt, &mut conflict_runs, run);
                        mark(&mut tree, rt, &mut conflict_runs, run);
                    }
                } else if tree.tombs(g) > 0 {
                    if right {
                        before_gap = true;
                    } else if !left && !lenient {
                        // (Lenient: the foreign chars go after the gap, so the restored
                        // text goes before them.)
                        let k = tree.first_tomb(g);
                        mark(&mut tree, k, &mut conflict_runs, run);
                    }
                }
            }
            let t = if member {
                let mut sp = Span::pre(n);
                sp.set_ins = true;
                sp.ins_run = run;
                sp.ins_unit = 0;
                tree.node(sp)
            } else if lenient && r.origin.kind != OriginKind::Edit {
                // Lenient: a local op that restores text (an undo of a later delete) gives
                // back the set's own chars where their attribution says so; they are the
                // set's chars again. (Echo runs are attributed to their remote author.)
                log.segs(run, &mut seg_buf);
                let mut t = NIL;
                let mut off = 0u64;
                for sg in &seg_buf {
                    let mut sp = Span::pre(sg.chars);
                    if sg.run != super::attr::BASE && in_set.get(sg.run as usize).copied().unwrap_or(false) {
                        sp.set_ins = true;
                        sp.ins_run = run;
                        sp.ins_unit = off as u32;
                    }
                    off += sg.chars;
                    let x = tree.node(sp);
                    t = tree.merge(t, x);
                }
                if off != n {
                    // (Attribution always covers the run; keep the rest plain if not.)
                    let x = tree.node(Span::pre(n - off.min(n)));
                    t = tree.merge(t, x);
                }
                t
            } else {
                tree.node(Span::pre(n))
            };
            tree.root = if before_gap {
                let x = tree.merge(g, rest);
                let x = tree.merge(t, x);
                tree.merge(l, x)
            } else {
                let x = tree.merge(t, rest);
                let y = tree.merge(l, g);
                tree.merge(y, x)
            };
        } else {
            // The deleted range: from the first visible char at `pos` through the
            // `n`-th visible char (with the invisible spans between them).
            let (m, after) = tree.split_vis(rest, n);
            tree.inorder(m, &mut ids);
            let mut off = 0u64;
            for &k in &ids {
                let sp = tree.n[k as usize].s;
                if !member {
                    // Lenient: a char of the set deleted by someone else is already gone.
                    if sp.visible && sp.set_ins && !lenient {
                        mark(&mut tree, k, &mut conflict_runs, run);
                    }
                    if sp.visible {
                        let x = &mut tree.n[k as usize].s;
                        x.visible = false;
                        x.del_other = true;
                    }
                } else if sp.visible {
                    let x = &mut tree.n[k as usize].s;
                    x.visible = false;
                    if !sp.set_ins {
                        x.del_run = run;
                        x.del_off = off;
                    }
                    off += sp.chars;
                }
            }
            tree.fix(m);
            let x = tree.merge(m, after);
            let y = tree.merge(l, g);
            tree.root = tree.merge(y, x);
        }
    }
    let spans = tree.to_vec();
    if !conflict_runs.is_empty() {
        let mut hull: Vec<Option<(u64, u64)>> = vec![None; conflict_runs.len()];
        let mut cur = 0u64;
        for s in &spans {
            let w = if s.visible { s.chars } else { 0 };
            if s.conflict != NONE {
                let h = &mut hull[s.conflict as usize];
                *h = Some(h.map_or((cur, cur + w), |(a, b)| (a.min(cur), b.max(cur + w))));
            }
            cur += w;
        }
        let out = conflict_runs
            .iter()
            .zip(hull)
            .map(|(&run, h)| {
                let (a, b) = h.unwrap_or((0, 0));
                ConflictAt { chars: a..b, run }
            })
            .collect();
        return Ok(Err(out));
    }
    let mut pieces: Vec<Piece> = Vec::new();
    let mut cur = 0u64;
    for s in &spans {
        if s.visible {
            if s.set_ins {
                match pieces.last_mut() {
                    Some(Piece::Delete { at, chars, run, unit })
                        if *at + *chars == cur && *run == s.ins_run && *unit as u64 + *chars == s.ins_unit as u64 =>
                    {
                        *chars += s.chars;
                    }
                    _ => pieces.push(Piece::Delete { at: cur, chars: s.chars, run: s.ins_run, unit: s.ins_unit }),
                }
            }
            cur += s.chars;
        } else if s.is_tomb() {
            if !log.has_text(s.del_run) {
                return Err(RevertError::Evicted);
            }
            match pieces.last_mut() {
                Some(Piece::Insert { at, chars, run, off }) if *at == cur && *run == s.del_run && *off + *chars == s.del_off => {
                    *chars += s.chars;
                }
                _ => pieces.push(Piece::Insert { at: cur, chars: s.chars, run: s.del_run, off: s.del_off }),
            }
        }
    }
    Ok(Ok(pieces))
}
