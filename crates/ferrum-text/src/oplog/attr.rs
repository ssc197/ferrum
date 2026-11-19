//! The attribution map: a sequence of segments parallel to the rope, each saying which
//! op run (and which of its units) produced a stretch of chars. A B+tree keyed by char
//! counts (inner nodes hold child sums, leaves up to 32 segments) in arenas: O(log n) per
//! edit with few cache misses, no heap allocation in steady state (freed nodes are
//! reused); adjacent segments of the same run with consecutive units coalesce, so memory
//! is proportional to runs, not chars.

use super::{Author, GroupId, OpId};

/// Run index of the initial text.
pub(crate) const BASE: u32 = u32::MAX;

/// `chars` chars produced by units `unit..unit + chars` of log run `run` (or by the base
/// text when `run == BASE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seg {
    pub run: u32,
    pub unit: u32,
    pub chars: u64,
}

impl Seg {
    pub fn base(chars: u64) -> Seg {
        Seg { run: BASE, unit: 0, chars }
    }

    #[inline]
    pub fn joins(&self, next: &Seg) -> bool {
        self.run == next.run && (self.run == BASE || self.unit as u64 + self.chars == next.unit as u64)
    }

    fn split(&self, at: u64) -> (Seg, Seg) {
        let right_unit = if self.run == BASE { 0 } else { self.unit + at as u32 };
        (Seg { chars: at, ..*self }, Seg { run: self.run, unit: right_unit, chars: self.chars - at })
    }
}

/// Push `s` onto a segment list, coalescing with the last one.
pub(crate) fn push_seg(v: &mut Vec<Seg>, s: Seg) {
    if s.chars == 0 {
        return;
    }
    if let Some(last) = v.last_mut()
        && last.joins(&s)
    {
        last.chars += s.chars;
        return;
    }
    v.push(s);
}

/// Entries per tree node (a leaf may briefly hold two more before it splits).
const CAP: usize = 32;
/// Tag of leaf ids (inner nodes have it clear).
const LEAF: u32 = 1 << 31;

#[derive(Clone, Debug)]
struct Leaf {
    len: usize,
    segs: [Seg; CAP + 2],
}

#[derive(Clone, Debug)]
struct Inner {
    len: usize,
    kids: [u32; CAP + 1],
    sums: [u64; CAP + 1],
}

const EMPTY_SEG: Seg = Seg { run: BASE, unit: 0, chars: 0 };

/// A change a child reports to its parent.
enum Up {
    None,
    /// The child split: insert this new right sibling (id, chars) after it.
    Split(u32, u64),
    /// The child became empty: drop it.
    Empty,
}

#[derive(Debug, Clone)]
pub(crate) struct AttrMap {
    leaves: Vec<Leaf>,
    inners: Vec<Inner>,
    free_leaves: Vec<u32>,
    free_inners: Vec<u32>,
    root: u32,
    total: u64,
    live: usize,
}

impl AttrMap {
    pub fn new(base_chars: u64) -> AttrMap {
        let mut m = AttrMap { leaves: Vec::new(), inners: Vec::new(), free_leaves: Vec::new(), free_inners: Vec::new(), root: 0, total: 0, live: 0 };
        m.root = m.new_leaf();
        if base_chars > 0 {
            let l = &mut m.leaves[0];
            l.segs[0] = Seg::base(base_chars);
            l.len = 1;
            m.total = base_chars;
            m.live = 1;
        }
        m
    }

    /// Number of segments.
    pub fn segments(&self) -> usize {
        self.live
    }

    /// Approximate heap bytes.
    pub fn heap_bytes(&self) -> usize {
        self.leaves.capacity() * std::mem::size_of::<Leaf>()
            + self.inners.capacity() * std::mem::size_of::<Inner>()
            + (self.free_leaves.capacity() + self.free_inners.capacity()) * 4
    }

    pub fn len_chars(&self) -> u64 {
        self.total
    }

    fn new_leaf(&mut self) -> u32 {
        let l = Leaf { len: 0, segs: [EMPTY_SEG; CAP + 2] };
        let i = match self.free_leaves.pop() {
            Some(i) => {
                self.leaves[i as usize] = l;
                i
            }
            None => {
                self.leaves.push(l);
                (self.leaves.len() - 1) as u32
            }
        };
        i | LEAF
    }

    fn new_inner(&mut self) -> u32 {
        let n = Inner { len: 0, kids: [0; CAP + 1], sums: [0; CAP + 1] };
        match self.free_inners.pop() {
            Some(i) => {
                self.inners[i as usize] = n;
                i
            }
            None => {
                self.inners.push(n);
                (self.inners.len() - 1) as u32
            }
        }
    }

    fn free(&mut self, id: u32) {
        if id & LEAF != 0 {
            self.free_leaves.push(id & !LEAF);
        } else {
            self.free_inners.push(id);
        }
    }

    /// Index of the child of inner `n` that holds position `k` (the first child whose
    /// range ends at or after `k`, so an insertion at a boundary goes to the end of the
    /// left child), and the chars before it.
    fn child_for(n: &Inner, k: u64) -> (usize, u64) {
        let mut acc = 0;
        for c in 0..n.len {
            if k <= acc + n.sums[c] || c + 1 == n.len {
                return (c, acc);
            }
            acc += n.sums[c];
        }
        (0, 0)
    }

    /// Like `child_for` but the child that contains char `k` (k < its end).
    fn child_containing(n: &Inner, k: u64) -> (usize, u64) {
        let mut acc = 0;
        for c in 0..n.len {
            if k < acc + n.sums[c] || c + 1 == n.len {
                return (c, acc);
            }
            acc += n.sums[c];
        }
        (0, 0)
    }

    fn split_leaf(&mut self, li: usize) -> Up {
        let r = self.new_leaf();
        let ri = (r & !LEAF) as usize;
        let len = self.leaves[li].len;
        let half = len / 2;
        let (left, right) = if li < ri {
            let (a, b) = self.leaves.split_at_mut(ri);
            (&mut a[li], &mut b[0])
        } else {
            let (a, b) = self.leaves.split_at_mut(li);
            (&mut b[0], &mut a[ri])
        };
        right.segs[..len - half].copy_from_slice(&left.segs[half..len]);
        right.len = len - half;
        left.len = half;
        let sum = right.segs[..right.len].iter().map(|s| s.chars).sum();
        Up::Split(r, sum)
    }

    fn split_inner(&mut self, ni: usize) -> Up {
        let r = self.new_inner() as usize;
        let len = self.inners[ni].len;
        let half = len / 2;
        let (left, right) = if ni < r {
            let (a, b) = self.inners.split_at_mut(r);
            (&mut a[ni], &mut b[0])
        } else {
            let (a, b) = self.inners.split_at_mut(ni);
            (&mut b[0], &mut a[r])
        };
        right.kids[..len - half].copy_from_slice(&left.kids[half..len]);
        right.sums[..len - half].copy_from_slice(&left.sums[half..len]);
        right.len = len - half;
        left.len = half;
        let sum = right.sums[..right.len].iter().sum();
        Up::Split(r as u32, sum)
    }

    /// Apply a child's report to inner `ni` at child index `c`.
    fn absorb(&mut self, ni: usize, c: usize, up: Up) -> Up {
        match up {
            Up::None => Up::None,
            Up::Split(id, sum) => {
                let n = &mut self.inners[ni];
                n.sums[c] -= sum;
                n.kids.copy_within(c + 1..n.len, c + 2);
                n.sums.copy_within(c + 1..n.len, c + 2);
                n.kids[c + 1] = id;
                n.sums[c + 1] = sum;
                n.len += 1;
                if n.len > CAP { self.split_inner(ni) } else { Up::None }
            }
            Up::Empty => {
                let id = self.inners[ni].kids[c];
                self.free(id);
                let n = &mut self.inners[ni];
                n.kids.copy_within(c + 1..n.len, c);
                n.sums.copy_within(c + 1..n.len, c);
                n.len -= 1;
                if n.len == 0 { Up::Empty } else { Up::None }
            }
        }
    }

    fn grow_root(&mut self, up: Up) {
        match up {
            Up::None => {}
            Up::Split(id, sum) => {
                let old = self.root;
                let r = self.new_inner();
                let n = &mut self.inners[r as usize];
                n.kids[0] = old;
                n.sums[0] = self.total - sum;
                n.kids[1] = id;
                n.sums[1] = sum;
                n.len = 2;
                self.root = r;
            }
            Up::Empty => {
                self.free(self.root);
                self.root = self.new_leaf();
            }
        }
        // An inner root with one child is replaced by it.
        while self.root & LEAF == 0 && self.inners[self.root as usize].len == 1 {
            let kid = self.inners[self.root as usize].kids[0];
            self.free(self.root);
            self.root = kid;
        }
    }

    /// Insert one segment at char `k` of subtree `id`.
    fn ins(&mut self, id: u32, k: u64, seg: Seg) -> Up {
        if id & LEAF != 0 {
            let li = (id & !LEAF) as usize;
            let l = &mut self.leaves[li];
            let mut acc = 0;
            let mut j = 0;
            while j < l.len && acc + l.segs[j].chars <= k {
                acc += l.segs[j].chars;
                j += 1;
            }
            if j < l.len && acc < k {
                // inside segs[j]: split it around the new one
                let (a, b) = l.segs[j].split(k - acc);
                l.segs.copy_within(j + 1..l.len, j + 3);
                l.segs[j] = a;
                l.segs[j + 1] = seg;
                l.segs[j + 2] = b;
                l.len += 2;
                self.live += 2;
            } else if j > 0 && l.segs[j - 1].joins(&seg) {
                l.segs[j - 1].chars += seg.chars;
                return Up::None;
            } else if j < l.len && seg.joins(&l.segs[j]) {
                l.segs[j].chars += seg.chars;
                l.segs[j].unit = seg.unit;
                return Up::None;
            } else {
                l.segs.copy_within(j..l.len, j + 1);
                l.segs[j] = seg;
                l.len += 1;
                self.live += 1;
            }
            // A middle split can leave the leaf two over; split until it fits.
            if l.len > CAP {
                return self.split_leaf(li);
            }
            return Up::None;
        }
        let ni = id as usize;
        let (c, acc) = Self::child_for(&self.inners[ni], k);
        self.inners[ni].sums[c] += seg.chars;
        let kid = self.inners[ni].kids[c];
        let up = self.ins(kid, k - acc, seg);
        self.absorb(ni, c, up)
    }

    /// Remove up to `n` chars starting at char `k` of subtree `id`, within one leaf.
    /// Returns the chars removed.
    fn rem(&mut self, id: u32, k: u64, n: u64, out: &mut dyn FnMut(Seg)) -> (u64, Up) {
        if id & LEAF != 0 {
            let li = (id & !LEAF) as usize;
            let l = &mut self.leaves[li];
            let mut acc = 0;
            let mut j = 0;
            while j < l.len && acc + l.segs[j].chars <= k {
                acc += l.segs[j].chars;
                j += 1;
            }
            let mut removed = 0;
            let end = k + n;
            let mut w = j; // write index
            let mut i = j;
            let mut extra: Option<Seg> = None;
            while i < l.len {
                let s = l.segs[i];
                let (a, b) = (acc, acc + s.chars);
                if a >= end {
                    break;
                }
                let x = a.max(k);
                let y = b.min(end);
                let (left, rest) = s.split(x - a);
                let (mid, right) = rest.split(y - x);
                out(mid);
                removed += y - x;
                if left.chars > 0 {
                    l.segs[w] = left;
                    w += 1;
                }
                if right.chars > 0 {
                    if left.chars > 0 {
                        extra = Some(right); // middle cut of one segment
                    } else {
                        l.segs[w] = right;
                        w += 1;
                    }
                }
                acc = b;
                i += 1;
            }
            // shift the tail
            let tail = l.len - i;
            l.segs.copy_within(i..l.len, w);
            let mut len = w + tail;
            if let Some(r) = extra {
                l.segs.copy_within(w..len, w + 1);
                l.segs[w] = r;
                len += 1;
            }
            self.live = self.live + len - l.len;
            l.len = len;
            if l.len == 0 {
                return (removed, Up::Empty);
            }
            if l.len > CAP {
                return (removed, self.split_leaf(li));
            }
            return (removed, Up::None);
        }
        let ni = id as usize;
        let (c, acc) = Self::child_containing(&self.inners[ni], k);
        let kid = self.inners[ni].kids[c];
        let (removed, up) = self.rem(kid, k - acc, n, out);
        self.inners[ni].sums[c] -= removed;
        (removed, self.absorb(ni, c, up))
    }

    /// Merge the segments meeting at char `k` when they continue each other and share a
    /// leaf (coalescing across leaves is skipped; it only costs memory).
    fn join_at(&mut self, k: u64) {
        if k == 0 || k >= self.total {
            return;
        }
        let mut id = self.root;
        let mut k = k;
        while id & LEAF == 0 {
            let n = &self.inners[id as usize];
            let (c, acc) = Self::child_for(n, k);
            id = n.kids[c];
            k -= acc;
        }
        let l = &mut self.leaves[(id & !LEAF) as usize];
        let mut acc = 0;
        for j in 0..l.len {
            acc += l.segs[j].chars;
            if acc == k {
                if j + 1 < l.len && l.segs[j].joins(&l.segs[j + 1]) {
                    l.segs[j].chars += l.segs[j + 1].chars;
                    l.segs.copy_within(j + 2..l.len, j + 1);
                    l.len -= 1;
                    self.live -= 1;
                }
                return;
            }
            if acc > k {
                return;
            }
        }
    }

    /// Remove chars `start..end`, reporting the removed segments in document order.
    pub fn remove(&mut self, start: u64, end: u64, out: &mut dyn FnMut(Seg)) {
        let end = end.min(self.total);
        let mut n = end.saturating_sub(start);
        while n > 0 {
            let root = self.root;
            let (removed, up) = self.rem(root, start, n, out);
            self.total -= removed;
            self.grow_root(up);
            if removed == 0 {
                debug_assert!(false, "attribution remove made no progress");
                break;
            }
            n -= removed;
        }
        self.join_at(start);
    }

    /// Insert segments (in document order) at char `at`.
    pub fn insert(&mut self, at: u64, segs: &mut dyn Iterator<Item = Seg>) {
        let mut k = at;
        for s in segs {
            if s.chars == 0 {
                continue;
            }
            let root = self.root;
            let up = self.ins(root, k, s);
            self.total += s.chars;
            self.grow_root(up);
            k += s.chars;
        }
        self.join_at(k);
    }

    /// The segment containing char `at` and the char index where it starts.
    pub fn seg_at(&self, at: u64) -> Option<(Seg, u64)> {
        if at >= self.total {
            return None;
        }
        let mut id = self.root;
        let mut k = at;
        let mut base = 0;
        while id & LEAF == 0 {
            let n = &self.inners[id as usize];
            let (c, acc) = Self::child_containing(n, k);
            id = n.kids[c];
            k -= acc;
            base += acc;
        }
        let l = &self.leaves[(id & !LEAF) as usize];
        let mut acc = 0;
        for s in &l.segs[..l.len] {
            if k < acc + s.chars {
                return Some((*s, base + acc));
            }
            acc += s.chars;
        }
        None
    }

    /// Visit the segments overlapping chars `start..end` (clipped), in order, with the char
    /// index where each (clipped) piece starts.
    pub fn for_each_in(&self, start: u64, end: u64, f: &mut dyn FnMut(u64, Seg)) {
        if start < end {
            self.walk(self.root, 0, start, end, f);
        }
    }

    fn walk(&self, id: u32, base: u64, start: u64, end: u64, f: &mut dyn FnMut(u64, Seg)) {
        if id & LEAF != 0 {
            let l = &self.leaves[(id & !LEAF) as usize];
            let mut a = base;
            for s in &l.segs[..l.len] {
                let b = a + s.chars;
                if b > start && a < end {
                    let x = a.max(start);
                    let y = b.min(end);
                    let mut seg = *s;
                    if seg.run != BASE {
                        seg.unit += (x - a) as u32;
                    }
                    seg.chars = y - x;
                    f(x, seg);
                }
                if b >= end {
                    return;
                }
                a = b;
            }
            return;
        }
        let n = &self.inners[id as usize];
        let mut a = base;
        for c in 0..n.len {
            let b = a + n.sums[c];
            if b > start && a < end {
                self.walk(n.kids[c], a, start, end, f);
            }
            if b >= end {
                return;
            }
            a = b;
        }
    }

    /// Renumber every segment's run (log compaction; `map` is increasing on the runs the
    /// map refers to, so coalescing is unaffected). O(segments).
    pub fn remap_runs(&mut self, map: &dyn Fn(u32) -> u32) {
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            if id & LEAF != 0 {
                let l = &mut self.leaves[(id & !LEAF) as usize];
                for s in &mut l.segs[..l.len] {
                    if s.run != BASE {
                        s.run = map(s.run);
                    }
                }
            } else {
                let n = &self.inners[id as usize];
                stack.extend_from_slice(&n.kids[..n.len]);
            }
        }
    }

    /// Every segment in order (for tests and whole-document scans).
    pub fn for_each(&self, f: &mut dyn FnMut(u64, Seg)) {
        self.for_each_in(0, self.total, f);
    }
}

/// Where a char came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttrSource {
    /// The text the buffer was created with (file contents).
    Base,
    /// Inserted by unit op `id`.
    Op { id: OpId, author: Author, group: GroupId, time_ms: u64 },
}

impl AttrSource {
    pub fn author(&self) -> Option<Author> {
        match self {
            AttrSource::Base => None,
            AttrSource::Op { author, .. } => Some(*author),
        }
    }

    pub fn group(&self) -> Option<GroupId> {
        match self {
            AttrSource::Base => None,
            AttrSource::Op { group, .. } => Some(*group),
        }
    }

    pub fn op(&self) -> Option<OpId> {
        match self {
            AttrSource::Base => None,
            AttrSource::Op { id, .. } => Some(*id),
        }
    }
}

/// Attribution of one char ([`Buffer::attribution_at`](crate::Buffer::attribution_at)) or
/// of a run of chars ([`Buffer::attribution_runs`](crate::Buffer::attribution_runs): the
/// source of the first char; the rest come from the following units of the same run).
pub type Attribution = AttrSource;

/// Summary of one line ([`Buffer::line_attribution`](crate::Buffer::line_attribution)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineAttribution {
    /// Attribution runs on the line (excluding its newline).
    pub runs: usize,
    /// Distinct authors of non-base text on the line, in first-seen order.
    pub authors: Vec<Author>,
    /// The line contains initial (base) text.
    pub has_base: bool,
    /// The most recent op on the line (largest `time_ms`, then latest in the log).
    pub latest: Option<AttrSource>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(m: &AttrMap) -> Vec<(u32, u32)> {
        let mut v = Vec::new();
        m.for_each(&mut |_, s| {
            for i in 0..s.chars {
                v.push((s.run, if s.run == BASE { 0 } else { s.unit + i as u32 }));
            }
        });
        v
    }

    /// Random inserts / removes against a per-char model: multi-level trees, splits,
    /// empty leaves, root collapse, coalescing.
    #[test]
    fn btree_matches_a_per_char_model() {
        let mut x: u64 = 0x1234_5678_9ABC_DEF1;
        let mut next = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n.max(1)
        };
        for round in 0..6 {
            let base = next(200);
            let mut m = AttrMap::new(base);
            let mut model: Vec<(u32, u32)> = vec![(BASE, 0); base as usize];
            let mut run = 0u32;
            for step in 0..4000 {
                let len = model.len() as u64;
                if next(3) > 0 || len == 0 {
                    let at = next(len + 1);
                    let n = 1 + next(if round % 2 == 0 { 3 } else { 40 });
                    let seg = Seg { run, unit: 0, chars: n };
                    run += 1;
                    m.insert(at, &mut std::iter::once(seg));
                    for i in 0..n {
                        model.insert((at + i) as usize, (seg.run, i as u32));
                    }
                } else {
                    let a = next(len);
                    let b = (a + 1 + next(if round < 3 { 4 } else { 300 })).min(len);
                    let mut got = Vec::new();
                    m.remove(a, b, &mut |s| got.push(s));
                    let mut exp: Vec<(u32, u32)> = model.drain(a as usize..b as usize).collect();
                    let mut flat = Vec::new();
                    for s in got {
                        for i in 0..s.chars {
                            flat.push((s.run, if s.run == BASE { 0 } else { s.unit + i as u32 }));
                        }
                    }
                    for e in &mut exp {
                        if e.0 == BASE {
                            e.1 = 0;
                        }
                    }
                    assert_eq!(flat, exp, "round {round} step {step}: removed");
                }
                assert_eq!(m.len_chars(), model.len() as u64);
                if step % 97 == 0 {
                    assert_eq!(expand(&m), model, "round {round} step {step}");
                    for _ in 0..5 {
                        if model.is_empty() {
                            break;
                        }
                        let k = next(model.len() as u64);
                        let (seg, start) = m.seg_at(k).unwrap();
                        let unit = if seg.run == BASE { 0 } else { seg.unit + (k - start) as u32 };
                        assert_eq!((seg.run, unit), model[k as usize]);
                    }
                }
            }
            assert_eq!(expand(&m), model);
            // remove everything: back to one empty leaf
            let n = m.len_chars();
            m.remove(0, n, &mut |_| {});
            assert_eq!((m.len_chars(), m.segments()), (0, 0));
            m.insert(0, &mut std::iter::once(Seg::base(5)));
            assert_eq!(expand(&m), vec![(BASE, 0); 5]);
        }
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    #[test]
    #[ignore]
    fn attr_costs() {
        let mut m = AttrMap::new(80_000);
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for run in 0..200_000u32 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let at = x % m.len_chars();
            m.insert(at, &mut std::iter::once(Seg { run, unit: 0, chars: 1 }));
        }
        let t = std::time::Instant::now();
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let at = x % (m.len_chars() - 1);
            let mut v = Vec::new();
            m.remove(at, at + 1, &mut |s| v.push(s));
            m.insert(at, &mut v.into_iter());
        }
        println!("{} segs: remove+insert {:?}", m.segments(), t.elapsed() / 200_000);
    }
}
