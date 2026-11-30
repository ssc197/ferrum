//! Undo history as a tree of transactions.
//!
//! Node 0 (the root) is the state the history starts from; every other node is a
//! transaction: a contiguous range of op runs in the buffer's [log](crate::oplog) plus the
//! selections before / after it. The text of a transaction is not stored here — the tree
//! references the runs, whose text lives in the log. Undo moves to the parent (appending
//! inverse ops), a new edit after an undo starts a new branch and keeps the old one, redo
//! follows the most recently used child. Node ids are never reused, so a later on-disk
//! store can serve evicted nodes by id.
//!
//! Grouping is unchanged from the linear history: consecutive `Insert` (typing) or
//! `Delete` steps merge within the merge timeout when the selections were not moved in
//! between; `Other` never merges except inside an explicit transaction.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::ops::Range;
use std::time::{Duration, Instant};

use crate::selection::{Selection, SelectionSet};

/// Default byte budget of the undo/redo history of one buffer.
pub(crate) const DEFAULT_BUDGET: usize = 64 << 20;
pub(crate) const NO_NODE: u64 = u64::MAX;

/// Kind of an edit, used for undo grouping. Consecutive `Insert` (typing) or
/// `Delete` (backspace/delete) steps merge when they happen within the merge
/// timeout and the selections were not moved in between. `Other` never merges
/// (except inside an explicit transaction).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    Insert,
    Delete,
    Other,
}

/// Identifies a node of the undo tree (never reused; the root of a fresh history is 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UndoNodeId(pub u64);

#[derive(Clone, Debug)]
pub(crate) struct Node {
    pub parent: u64,
    pub first_child: u64,
    pub next_sibling: u64,
    /// Redo target.
    pub mru: u64,
    /// The parent's `mru` before this node was created (for `restore`).
    pub prev_parent_mru: u64,
    /// Log runs of the transaction (empty for the root).
    pub runs: Range<u32>,
    pub before: Sels,
    pub after: Sels,
    pub kind: EditKind,
    /// State id of the document at this node.
    pub state: u64,
    /// Last time this node was current (LRU eviction).
    pub visit: u64,
    pub on_path: bool,
    /// Budget bytes: node + selections + text owned by its runs.
    pub bytes: usize,
    /// Text bytes owned by its runs.
    pub text: usize,
    /// Distance from the original root (absolute; the undo depth is relative to `root`).
    pub depth: u32,
    /// The group was allocated for this transaction (no explicit context group). The
    /// author and group themselves are those of the node's first op run.
    pub auto_group: bool,
}

/// Selections stored in a node: a single selection inline (the common case: no heap).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Sels {
    #[default]
    None,
    One(Selection),
    Many(Box<SelectionSet>),
}

impl Sels {
    pub fn from(s: Option<&SelectionSet>) -> Sels {
        match s {
            None => Sels::None,
            Some(s) if s.len() == 1 => Sels::One(s.primary()),
            Some(s) => Sels::Many(Box::new(s.clone())),
        }
    }

    pub fn get(&self) -> Option<SelectionSet> {
        match self {
            Sels::None => None,
            Sels::One(x) => Some(SelectionSet::single(*x)),
            Sels::Many(b) => Some((**b).clone()),
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Sels::None)
    }

    pub fn eq_set(&self, s: Option<&SelectionSet>) -> bool {
        match (self, s) {
            (Sels::None, None) => true,
            (Sels::One(x), Some(s)) => s.len() == 1 && s.primary() == *x,
            (Sels::Many(b), Some(s)) => **b == *s,
            _ => false,
        }
    }

    fn heap(&self) -> usize {
        match self {
            Sels::Many(b) => std::mem::size_of::<SelectionSet>() + b.len() * std::mem::size_of::<Selection>(),
            _ => 0,
        }
    }
}

/// Per node, for undo / redo in a shared buffer.
#[derive(Clone, Debug, Default)]
pub(crate) struct Aux {
    /// Log runs of the inverse ops of the node's last undo in a shared buffer (`None`:
    /// redone since; empty: the undo changed nothing). A redo reverts them.
    pub undone: Option<Range<u32>>,
    /// Inverse ops of the node (undo / redo in a shared buffer) whose text is a copy of
    /// pieces of its runs: the node keeps that text (counted in its `text`), because a
    /// later undo or redo may restore from it.
    pub extra: Vec<u32>,
}

impl Aux {
    fn runs(&self) -> impl Iterator<Item = u32> + '_ {
        self.undone.clone().unwrap_or(0..0).chain(self.extra.iter().copied())
    }
}

/// Budget bytes of one op run record of a transaction (the log keeps it alive for it).
const RUN_BYTES: usize = std::mem::size_of::<crate::oplog::log::Run>();

impl Node {
    fn cost(&self) -> usize {
        std::mem::size_of::<Node>() + self.before.heap() + self.after.heap() + self.text + self.runs.len() * RUN_BYTES
    }
}

#[derive(Debug)]
pub(crate) struct History {
    pub nodes: Vec<Option<Box<Node>>>,
    pub root: u64,
    pub current: u64,
    pub alive: usize,
    pub depth: u32,
    pub explicit_open: bool,
    pub force_break: bool,
    /// The last recorded step may still receive its "after" selections.
    pub after_pending: bool,
    pub merge_timeout: Duration,
    /// Time of the last edit merged into `current`.
    pub last_time: Instant,
    /// Total `bytes` of all nodes.
    pub bytes: usize,
    pub budget: usize,
    clock: u64,
    /// Off-path leaves by last visit (eviction candidates); a min-heap with lazy
    /// deletion: entries whose node is gone, back on the path, no longer a leaf or
    /// visited since are skipped when popped.
    leaves: BinaryHeap<Reverse<(u64, u64)>>,
    /// (node, old mru, old visit) while an atomic hold is open.
    pub journal: Vec<(u64, u64, u64)>,
    /// What undo and redo in a shared buffer remember per node;
    /// empty for a buffer that was never shared (the nodes themselves are unchanged).
    pub aux: HashMap<u64, Aux>,
    pub journal_on: bool,
}

impl History {
    pub fn new(state: u64) -> History {
        let root = Node {
            parent: NO_NODE,
            first_child: NO_NODE,
            next_sibling: NO_NODE,
            mru: NO_NODE,
            prev_parent_mru: NO_NODE,
            runs: 0..0,
            before: Sels::None,
            after: Sels::None,
            kind: EditKind::Other,
            state,
            visit: 0,
            on_path: true,
            bytes: 0,
            text: 0,
            depth: 0,
            auto_group: false,
        };
        let mut h = History {
            nodes: vec![Some(Box::new(root))],
            root: 0,
            current: 0,
            alive: 1,
            depth: 0,
            explicit_open: false,
            force_break: false,
            after_pending: false,
            merge_timeout: Duration::from_millis(300),
            last_time: Instant::now(),
            bytes: 0,
            budget: DEFAULT_BUDGET,
            clock: 1,
            leaves: BinaryHeap::new(),
            journal: Vec::new(),
            journal_on: false,
            aux: HashMap::new(),
        };
        let b = h.node(0).cost();
        h.node_mut(0).bytes = b;
        h.bytes = b;
        h
    }

    #[inline]
    pub fn node(&self, id: u64) -> &Node {
        self.nodes[id as usize].as_deref().expect("live undo node")
    }

    #[inline]
    pub fn node_mut(&mut self, id: u64) -> &mut Node {
        self.nodes[id as usize].as_deref_mut().expect("live undo node")
    }

    pub fn get(&self, id: u64) -> Option<&Node> {
        self.nodes.get(id as usize).and_then(|n| n.as_deref())
    }

    pub fn next_id(&self) -> u64 {
        self.nodes.len() as u64
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn set_mru(&mut self, node: u64, child: u64) {
        let old = self.node(node).mru;
        if old != child {
            if self.journal_on {
                let v = self.node(node).visit;
                self.journal.push((node, old, v));
            }
            self.node_mut(node).mru = child;
        }
    }

    fn set_visit(&mut self, node: u64) {
        let t = self.tick();
        if self.journal_on {
            let n = self.node(node);
            self.journal.push((node, n.mru, n.visit));
        }
        self.node_mut(node).visit = t;
    }

    pub fn children(&self, id: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let mut c = self.node(id).first_child;
        while c != NO_NODE {
            out.push(c);
            c = self.node(c).next_sibling;
        }
        out
    }

    fn is_leaf(&self, id: u64) -> bool {
        self.node(id).first_child == NO_NODE
    }

    /// A heap entry still describes an off-path leaf.
    fn is_evictable(&self, visit: u64, id: u64) -> bool {
        self.get(id).is_some_and(|n| !n.on_path && n.first_child == NO_NODE && n.visit == visit)
    }

    fn push_leaf(&mut self, visit: u64, id: u64) {
        self.leaves.push(Reverse((visit, id)));
        self.compact_leaves();
    }

    /// Drop stale heap entries once they outnumber live nodes (amortised O(1): after a
    /// compaction the heap holds at most `alive` entries). Called whenever the heap grows
    /// or `alive` shrinks, so `leaves.len() <= 2 * alive + 64` always holds.
    fn compact_leaves(&mut self) {
        if self.leaves.len() > 2 * self.alive + 64 {
            let mut v: Vec<Reverse<(u64, u64)>> = std::mem::take(&mut self.leaves).into_vec();
            v.sort_unstable();
            v.dedup();
            v.retain(|Reverse((visit, id))| self.is_evictable(*visit, *id));
            self.leaves = BinaryHeap::from(v);
        }
    }

    /// Number of transactions from the root to the current node.
    pub fn undo_depth(&self) -> usize {
        (self.node(self.current).depth - self.node(self.root).depth) as usize
    }

    /// The child redo goes to.
    pub fn redo_target(&self, id: u64) -> Option<u64> {
        let n = self.node(id);
        if n.mru != NO_NODE && self.get(n.mru).is_some_and(|c| c.parent == id) {
            return Some(n.mru);
        }
        // newest child
        self.children(id).into_iter().max()
    }

    pub fn redo_depth(&self) -> usize {
        let mut n = 0;
        let mut x = self.current;
        while let Some(c) = self.redo_target(x) {
            n += 1;
            x = c;
        }
        n
    }

    /// Whether the next edit merges into the current transaction (`same_ctx`: the edit
    /// context matches the transaction's author and group).
    pub fn should_merge(&self, kind: EditKind, before: Option<&SelectionSet>, now: Instant, same_ctx: bool) -> bool {
        if self.current == self.root || !same_ctx {
            return false;
        }
        let last = self.node(self.current);
        if self.depth > 0 {
            return self.explicit_open;
        }
        !self.force_break
            && kind != EditKind::Other
            && last.kind == kind
            && now.saturating_duration_since(self.last_time) <= self.merge_timeout
            && before.is_some()
            && last.after.eq_set(before)
    }

    /// Start a new transaction as a child of the current node; returns its id.
    pub fn begin_node(
        &mut self,
        kind: EditKind,
        before: Option<&SelectionSet>,
        runs_start: u32,
        state: u64,
        auto_group: bool,
    ) -> u64 {
        let id = self.next_id();
        let parent = self.current;
        let prev_mru = self.node(parent).mru;
        let depth = self.node(parent).depth + 1;
        let mut n = Node {
            parent,
            first_child: NO_NODE,
            next_sibling: NO_NODE,
            mru: NO_NODE,
            prev_parent_mru: prev_mru,
            runs: runs_start..runs_start,
            before: Sels::from(before),
            after: Sels::None,
            kind,
            state,
            visit: 0,
            on_path: true,
            bytes: 0,
            text: 0,
            depth,
            auto_group,
        };
        n.bytes = n.cost();
        self.bytes += n.bytes;
        // append as the last child (children stay in creation order)
        let mut c = self.node(parent).first_child;
        if c == NO_NODE {
            self.node_mut(parent).first_child = id;
        } else {
            while self.node(c).next_sibling != NO_NODE {
                c = self.node(c).next_sibling;
            }
            self.node_mut(c).next_sibling = id;
        }
        self.nodes.push(Some(Box::new(n)));
        self.alive += 1;
        self.set_mru(parent, id);
        self.current = id;
        self.set_visit(id);
        if self.depth > 0 {
            self.explicit_open = true;
        }
        id
    }

    /// Account an edit merged into (or just recorded in) the current node.
    pub fn finish_edit(&mut self, runs_end: u32, text_delta: usize, state: u64, before: Option<&SelectionSet>, now: Instant, merged: bool) {
        let cur = self.current;
        let old = self.node(cur).bytes;
        {
            let n = self.node_mut(cur);
            n.runs.end = runs_end;
            n.text += text_delta;
            n.state = state;
            if merged {
                n.after = Sels::None;
                if n.before.is_none() {
                    n.before = Sels::from(before);
                }
            }
        }
        let nb = self.node(cur).cost();
        self.node_mut(cur).bytes = nb;
        self.bytes = self.bytes - old + nb;
        self.last_time = now;
        self.force_break = false;
        self.after_pending = true;
    }

    pub fn set_after(&mut self, sels: &SelectionSet) {
        if self.after_pending && self.current != self.root {
            let cur = self.current;
            let old = self.node(cur).bytes;
            self.node_mut(cur).after = Sels::from(Some(sels));
            let nb = self.node(cur).cost();
            self.node_mut(cur).bytes = nb;
            self.bytes = self.bytes - old + nb;
        }
        self.after_pending = false;
    }

    pub fn break_group(&mut self) {
        self.force_break = true;
        self.after_pending = false;
    }

    /// Move to the parent (after its inverse ops were applied).
    pub fn moved_up(&mut self) {
        let n = self.current;
        let p = self.node(n).parent;
        self.set_visit(n);
        self.node_mut(n).on_path = false;
        if self.is_leaf(n) {
            let v = self.node(n).visit;
            self.push_leaf(v, n);
        }
        self.set_mru(p, n);
        self.current = p;
        self.set_visit(p);
    }

    /// Move to child `c` (after its ops were re-applied).
    pub fn moved_down(&mut self, c: u64) {
        let p = self.current;
        debug_assert_eq!(self.node(c).parent, p);
        self.node_mut(c).on_path = true;
        self.set_mru(p, c);
        self.current = c;
        self.set_visit(c);
    }

    fn detach(&mut self, id: u64) {
        let p = self.node(id).parent;
        if p == NO_NODE {
            return;
        }
        let next = self.node(id).next_sibling;
        if self.node(p).first_child == id {
            self.node_mut(p).first_child = next;
        } else {
            let mut c = self.node(p).first_child;
            while c != NO_NODE {
                if self.node(c).next_sibling == id {
                    self.node_mut(c).next_sibling = next;
                    break;
                }
                c = self.node(c).next_sibling;
            }
        }
    }

    /// Every log run whose text node `id` keeps: its own, and in a shared buffer its last
    /// undo's and its extra ones.
    pub fn for_each_held(&self, id: u64, mut f: impl FnMut(u32)) {
        for r in self.node(id).runs.clone() {
            f(r);
        }
        if let Some(a) = self.aux.get(&id) {
            a.runs().for_each(f);
        }
    }

    /// The runs of node `id`'s last undo in a shared buffer.
    pub fn undone(&self, id: u64) -> Option<Range<u32>> {
        self.aux.get(&id).and_then(|a| a.undone.clone())
    }

    pub fn set_undone(&mut self, id: u64, v: Option<Range<u32>>) {
        match v {
            Some(r) => self.aux.entry(id).or_default().undone = Some(r),
            None => {
                if let Some(a) = self.aux.get_mut(&id) {
                    a.undone = None;
                    if a.extra.is_empty() {
                        self.aux.remove(&id);
                    }
                }
            }
        }
    }

    pub fn push_extra(&mut self, id: u64, run: u32) {
        self.aux.entry(id).or_default().extra.push(run);
    }

    /// Node `id` is gone: the runs of its `Aux` whose text to release.
    fn take_aux(&mut self, id: u64) -> Vec<u32> {
        self.aux.remove(&id).map(|a| a.runs().collect()).unwrap_or_default()
    }

    /// Remove an off-path leaf. Returns (state id dropped, runs whose text to release:
    /// the node's own, and the ones its `Aux` held).
    fn remove_leaf(&mut self, id: u64) -> (u64, Range<u32>, Vec<u32>) {
        let held = self.take_aux(id);
        let n = self.node(id).clone();
        self.detach(id);
        if n.parent != NO_NODE && self.node(n.parent).mru == id {
            self.node_mut(n.parent).mru = NO_NODE;
        }
        self.bytes -= n.bytes;
        self.alive -= 1;
        self.nodes[id as usize] = None;
        if n.parent != NO_NODE && self.is_leaf(n.parent) && !self.node(n.parent).on_path {
            let v = self.node(n.parent).visit;
            self.push_leaf(v, n.parent);
        }
        self.compact_leaves();
        (n.state, n.runs, held)
    }

    /// One eviction step while over budget: the least recently visited off-path leaf,
    /// else the oldest transaction on the path (its parent state becomes unreachable).
    /// The current transaction is always kept. Returns (state dropped, runs to release).
    pub fn evict_one(&mut self) -> Option<(u64, Range<u32>, Vec<u32>)> {
        while let Some(Reverse((v, id))) = self.leaves.pop() {
            if self.is_evictable(v, id) {
                return Some(self.remove_leaf(id));
            }
        }
        let root = self.root;
        let child = self.node(root).first_child;
        if child == NO_NODE || child == self.current || self.node(child).next_sibling != NO_NODE {
            return None;
        }
        // Strip: `child` becomes the root (its transaction is dropped).
        let dropped = self.node(root).state;
        let rb = self.node(root).bytes;
        self.bytes -= rb;
        self.alive -= 1;
        self.nodes[root as usize] = None;
        let held = self.take_aux(child);
        let runs = {
            let c = self.node_mut(child);
            c.parent = NO_NODE;
            c.next_sibling = NO_NODE;
            c.before = Sels::None;
            c.after = Sels::None;
            c.text = 0;
            std::mem::replace(&mut c.runs, 0..0)
        };
        let old = self.node(child).bytes;
        let nb = self.node(child).cost();
        self.node_mut(child).bytes = nb;
        self.bytes = self.bytes - old + nb;
        self.root = child;
        self.compact_leaves();
        Some((dropped, runs, held))
    }

    /// Recompute the budget bytes of node `id`.
    pub fn recost(&mut self, id: u64) {
        let old = self.node(id).bytes;
        let nb = self.node(id).cost();
        self.node_mut(id).bytes = nb;
        self.bytes = self.bytes - old + nb;
    }

    /// Number of live nodes with id >= `from`.
    pub fn alive_from(&self, from: u64) -> usize {
        self.nodes.iter().skip(from as usize).filter(|n| n.is_some()).count()
    }

    /// Remove every node with id >= `from` (newest first), restoring parents' redo choice.
    pub fn remove_from(&mut self, from: u64) {
        for id in (from..self.next_id()).rev() {
            let Some(n) = self.get(id).cloned() else { continue };
            self.detach(id);
            if n.parent != NO_NODE && self.get(n.parent).is_some() && self.node(n.parent).mru == id {
                self.node_mut(n.parent).mru = n.prev_parent_mru;
            }
            self.bytes -= n.bytes;
            self.alive -= 1;
            self.nodes[id as usize] = None;
            // (A restore removes these nodes: it releases the runs since its checkpoint.)
            self.aux.remove(&id);
            if n.parent != NO_NODE && self.get(n.parent).is_some() && self.is_leaf(n.parent) && !self.node(n.parent).on_path {
                let v = self.node(n.parent).visit;
                self.push_leaf(v, n.parent);
            }
        }
        self.compact_leaves();
    }

    /// Lowest common ancestor of two live nodes (O(distance), by depth).
    pub fn lca(&self, a: u64, b: u64) -> u64 {
        let (mut x, mut y) = (a, b);
        while self.node(x).depth > self.node(y).depth {
            x = self.node(x).parent;
        }
        while self.node(y).depth > self.node(x).depth {
            y = self.node(y).parent;
        }
        while x != y {
            x = self.node(x).parent;
            y = self.node(y).parent;
        }
        x
    }

    /// Make `target` current without applying anything (restore): fix the path flags
    /// and the eviction candidates. O(distance between the two nodes).
    pub fn set_current(&mut self, target: u64) {
        if self.current == target {
            return;
        }
        let top = self.lca(self.current, target);
        let mut x = self.current;
        while x != top {
            self.node_mut(x).on_path = false;
            if self.is_leaf(x) {
                let v = self.node(x).visit;
                self.push_leaf(v, x);
            }
            x = self.node(x).parent;
        }
        let mut y = target;
        while y != top {
            self.node_mut(y).on_path = true;
            y = self.node(y).parent;
        }
        self.current = target;
    }

    /// Undo journal entries back to `len` (restore of an atomic checkpoint).
    pub fn rewind_journal(&mut self, len: usize) {
        while self.journal.len() > len {
            let Some((node, mru, visit)) = self.journal.pop() else { break };
            if self.get(node).is_none() {
                continue;
            }
            let n = self.node_mut(node);
            n.mru = mru;
            n.visit = visit;
            if !n.on_path && n.first_child == NO_NODE {
                self.push_leaf(visit, node);
            }
        }
    }

    /// Renumber the run ranges after a log compaction (`lower[i]` = runs kept before old
    /// index `i`; every run of a live node was kept, so a range stays contiguous).
    pub fn remap_runs(&mut self, lower: &[u32]) {
        for n in self.nodes.iter_mut().flatten() {
            let len = n.runs.end - n.runs.start;
            let start = lower[n.runs.start as usize];
            debug_assert_eq!(lower[n.runs.end as usize] - start, len, "a live node lost runs");
            n.runs = start..start + len;
        }
        for a in self.aux.values_mut() {
            if let Some(u) = a.undone.clone() {
                let len = u.end - u.start;
                let start = lower[u.start as usize];
                debug_assert_eq!(lower[u.end as usize] - start, len, "a node lost the runs of its undo");
                a.undone = Some(start..start + len);
            }
            for r in &mut a.extra {
                *r = lower[*r as usize];
            }
        }
    }

    /// Forget the runs at or after log index `from` (dropped by a restore); `bytes(r)` is
    /// the text a dropped extra run held.
    pub fn forget_runs_from(&mut self, from: u32, bytes: &dyn Fn(u32) -> usize) {
        if self.aux.is_empty() {
            return;
        }
        let ids: Vec<u64> = self.aux.keys().copied().collect();
        for id in ids {
            let Some(a) = self.aux.get_mut(&id) else { continue };
            if a.undone.as_ref().is_some_and(|u| u.end > from || u.start >= from) {
                a.undone = None;
            }
            let gone: usize = a.extra.iter().filter(|&&r| r >= from).map(|&r| bytes(r)).sum();
            a.extra.retain(|&r| r < from);
            if a.undone.is_none() && a.extra.is_empty() {
                self.aux.remove(&id);
            }
            if gone > 0 && self.get(id).is_some() {
                let n = self.node_mut(id);
                n.text = n.text.saturating_sub(gone);
                self.recost(id);
            }
        }
    }

    /// Every live node id (tests, stats).
    pub fn ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.nodes.iter().enumerate().filter(|(_, n)| n.is_some()).map(|(i, _)| i as u64)
    }

    fn is_ancestor_or_self(&self, a: u64, mut x: u64) -> bool {
        loop {
            if x == a {
                return true;
            }
            if x == self.root || x == NO_NODE {
                return false;
            }
            x = self.node(x).parent;
        }
    }

    /// Invariant check for tests: tree links, path flags, leaf set, byte totals.
    pub fn check(&self) -> Result<(), String> {
        let mut total = 0;
        let mut count = 0;
        for id in self.ids() {
            let n = self.node(id);
            count += 1;
            total += n.bytes;
            if id == self.root {
                if n.parent != NO_NODE {
                    return Err(format!("root {id} has a parent"));
                }
            } else {
                let p = self.get(n.parent).ok_or(format!("node {id}: dead parent {}", n.parent))?;
                let mut c = p.first_child;
                let mut found = false;
                while c != NO_NODE {
                    found |= c == id;
                    c = self.node(c).next_sibling;
                }
                if !found {
                    return Err(format!("node {id} missing from its parent's children"));
                }
                if n.parent >= id {
                    return Err(format!("node {id} parent {} is newer", n.parent));
                }
            }
            // reachable from the root
            let mut x = id;
            let mut steps = 0;
            while x != self.root {
                x = self.get(x).ok_or("broken path")?.parent;
                steps += 1;
                if x == NO_NODE || steps > self.nodes.len() {
                    return Err(format!("node {id} not reachable from the root"));
                }
            }
            let off_leaf = !n.on_path && n.first_child == NO_NODE;
            if off_leaf && !self.leaves.iter().any(|Reverse(e)| *e == (n.visit, id)) {
                return Err(format!("node {id}: off-path leaf missing from the eviction heap"));
            }
            if n.on_path != self.is_ancestor_or_self(id, self.current) {
                return Err(format!("node {id}: path flag wrong"));
            }
        }
        let mut x = self.current;
        while x != NO_NODE {
            if !self.node(x).on_path {
                return Err(format!("path node {x} not flagged"));
            }
            x = self.node(x).parent;
        }
        if total != self.bytes {
            return Err(format!("bytes {} != sum {}", self.bytes, total));
        }
        if count != self.alive {
            return Err(format!("alive count {} != {count} live nodes", self.alive));
        }
        if self.leaves.len() > 2 * count + 64 {
            return Err(format!("eviction heap has {} entries for {count} live nodes", self.leaves.len()));
        }
        Ok(())
    }
}
