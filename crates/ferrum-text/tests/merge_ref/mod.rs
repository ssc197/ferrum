//! A reference implementation of the merge rules, written for the
//! tests and independently of `oplog/merge.rs`: the rules executed naively, per UNIT op,
//! over the complete graph. No runs (every char is its own element), no floors, no fast
//! path, no retreat / advance: each unit's prepare version is materialised from scratch
//! as the set of its ancestors, and a char's state in it is read off that set.
//!
//! Chars of the base text are elements with ids `(0, k)` that every unit knows.

#![allow(dead_code)]

use ferrum_text::oplog::{Op, OpId, OpKind};
use std::collections::{HashMap, HashSet};

/// A char id: `(replica, seq)`; replica 0 is the base text (`seq` = offset).
pub type Cid = (u64, u64);

#[derive(Clone, Debug)]
pub struct RChar {
    pub id: Cid,
    pub ch: char,
    pub left: Option<Cid>,
    pub right: Option<Cid>,
    /// Delete units (op index, unit) that targeted this char.
    pub dels: Vec<(usize, u64)>,
}

/// Every unit applied so far, over the ops of one graph.
pub struct RefDoc<'a> {
    ops: &'a [Op],
    /// replica -> [(first seq, len, op index)]
    by_replica: HashMap<u64, Vec<(u64, u64, usize)>>,
    pub chars: Vec<RChar>,
    /// Applied ops (indices into `ops`).
    applied: HashSet<usize>,
}

impl<'a> RefDoc<'a> {
    pub fn new(base: &str, ops: &'a [Op]) -> RefDoc<'a> {
        let mut by_replica: HashMap<u64, Vec<(u64, u64, usize)>> = HashMap::new();
        for (i, op) in ops.iter().enumerate() {
            by_replica.entry(op.id.replica.0).or_default().push((op.id.seq, op.len, i));
        }
        let chars = base.chars().enumerate().map(|(k, ch)| RChar { id: (0, k as u64), ch, left: None, right: None, dels: Vec::new() }).collect();
        RefDoc { ops, by_replica, chars, applied: HashSet::new() }
    }

    /// The op (index) and unit of unit id `id`.
    fn locate(&self, id: OpId) -> Option<(usize, u64)> {
        let v = self.by_replica.get(&id.replica.0)?;
        v.iter().find(|&&(s, l, _)| id.seq >= s && id.seq < s + l).map(|&(s, _, i)| (i, id.seq - s))
    }

    /// The ancestors of unit `k` of op `i` (not including it): op index -> number of its
    /// first units included. Computed from scratch.
    fn ancestors(&self, i: usize, k: u64) -> Result<HashMap<usize, u64>, String> {
        let mut a: HashMap<usize, u64> = HashMap::new();
        if k > 0 {
            a.insert(i, k);
        }
        let mut stack: Vec<OpId> = if k > 0 { Vec::new() } else { self.ops[i].parents.as_slice().to_vec() };
        if k > 0 {
            stack.extend_from_slice(self.ops[i].parents.as_slice());
        }
        while let Some(p) = stack.pop() {
            let (j, u) = self.locate(p).ok_or_else(|| format!("unknown parent {p:?}"))?;
            let e = a.entry(j).or_insert(0);
            if *e < u + 1 {
                // Units 0..=u of op j; the units before u have u's chain as ancestors.
                if *e == 0 {
                    stack.extend_from_slice(self.ops[j].parents.as_slice());
                }
                *e = u + 1;
            }
        }
        Ok(a)
    }

    fn known(&self, a: &HashMap<usize, u64>, c: &RChar) -> bool {
        if c.id.0 == 0 {
            return true;
        }
        match self.locate(OpId { replica: ferrum_text::oplog::ReplicaId(c.id.0), seq: c.id.1 }) {
            Some((j, u)) => a.get(&j).is_some_and(|&n| u < n),
            None => false,
        }
    }

    fn prep_visible(&self, a: &HashMap<usize, u64>, c: &RChar) -> bool {
        self.known(a, c) && !c.dels.iter().any(|&(j, u)| a.get(&j).is_some_and(|&n| u < n))
    }

    fn idx(&self, id: Option<Cid>, none: isize) -> isize {
        match id {
            None => none,
            Some(id) => self.chars.iter().position(|c| c.id == id).expect("origin is in the list") as isize,
        }
    }

    /// Apply op `i` (all its units). Its parents must have been applied.
    pub fn apply(&mut self, i: usize) -> Result<(), String> {
        let op = &self.ops[i];
        for p in op.parents.as_slice() {
            let (j, _) = self.locate(*p).ok_or("unknown parent")?;
            if !self.applied.contains(&j) {
                return Err(format!("op {i} applied before its parent op {j}"));
            }
        }
        let text: Vec<char> = op.text().chars().collect();
        for k in 0..op.len {
            let a = self.ancestors(i, k)?;
            let vis: Vec<usize> = (0..self.chars.len()).filter(|&x| self.prep_visible(&a, &self.chars[x])).collect();
            match &op.kind {
                OpKind::Insert { pos, .. } => {
                    let p = (pos + k) as usize;
                    if p > vis.len() {
                        return Err(format!("insert unit at {p} beyond {} chars", vis.len()));
                    }
                    let left_ix: isize = if p == 0 { -1 } else { vis[p - 1] as isize };
                    let right_ix: isize =
                        ((left_ix + 1) as usize..self.chars.len()).find(|&x| self.known(&a, &self.chars[x])).map_or(self.chars.len() as isize, |x| x as isize);
                    let left = (left_ix >= 0).then(|| self.chars[left_ix as usize].id);
                    let right = ((right_ix as usize) < self.chars.len()).then(|| self.chars[right_ix as usize].id);
                    let new_id = (op.id.replica.0, op.id.seq + k);
                    let dest = self.integrate(new_id, left_ix, right_ix);
                    self.chars.insert(dest, RChar { id: new_id, ch: text[k as usize], left, right, dels: Vec::new() });
                }
                OpKind::Delete { pos, backward, .. } => {
                    let p = if *backward { pos + op.len - 1 - k } else { *pos } as usize;
                    if p >= vis.len() {
                        return Err(format!("delete unit at {p} beyond {} chars", vis.len()));
                    }
                    self.chars[vis[p]].dels.push((i, k));
                }
            }
        }
        self.applied.insert(i);
        Ok(())
    }

    /// The integration rule, over single chars. Returns the index the new


    /// char is inserted at.
    fn integrate(&self, new_id: Cid, left: isize, right: isize) -> usize {
        let n = self.chars.len() as isize;
        let mut dest = (left + 1) as usize;
        let mut scanning = false;
        let mut i = left + 1;
        loop {
            if !scanning {
                dest = i as usize;
            }
            if i >= n || i == right {
                break;
            }
            let o = &self.chars[i as usize];
            let ol = self.idx(o.left, -1);
            let or = self.idx(o.right, n);
            if ol < left {
                break;
            }
            if ol == left {
                if or < right {
                    scanning = true;
                } else if or == right {
                    if new_id < o.id {
                        break;
                    }
                    scanning = false;
                } else {
                    scanning = false;
                }
            }
            i += 1;
        }
        dest
    }

    pub fn text(&self) -> String {
        self.chars.iter().filter(|c| c.dels.is_empty()).map(|c| c.ch).collect()
    }

    pub fn sequence(&self) -> Vec<Cid> {
        self.chars.iter().map(|c| c.id).collect()
    }
}

/// The text of `base` with all `ops` (a causally closed set, in a topological order).
pub fn reference_text(base: &str, ops: &[Op]) -> Result<String, String> {
    let mut d = RefDoc::new(base, ops);
    for i in 0..ops.len() {
        d.apply(i)?;
    }
    Ok(d.text())
}

/// A random topological order of `ops` (parents named by unit ids of other ops).
pub fn random_topo_order(ops: &[Op], mut rnd: impl FnMut(usize) -> usize) -> Vec<usize> {
    let mut idx: HashMap<u64, Vec<(u64, u64, usize)>> = HashMap::new();
    for (i, op) in ops.iter().enumerate() {
        idx.entry(op.id.replica.0).or_default().push((op.id.seq, op.len, i));
    }
    let find = |id: &OpId| idx.get(&id.replica.0).and_then(|v| v.iter().find(|&&(s, l, _)| id.seq >= s && id.seq < s + l).map(|&(_, _, i)| i));
    let deps: Vec<Vec<usize>> = ops.iter().map(|op| op.parents.as_slice().iter().filter_map(find).collect()).collect();
    let mut done = vec![false; ops.len()];
    let mut out = Vec::with_capacity(ops.len());
    while out.len() < ops.len() {
        let ready: Vec<usize> = (0..ops.len()).filter(|&i| !done[i] && deps[i].iter().all(|&d| done[d])).collect();
        let pick = ready[rnd(ready.len())];
        done[pick] = true;
        out.push(pick);
    }
    out
}
