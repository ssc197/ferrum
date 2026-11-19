//! An independent model of the op log at UNIT level (one char per op), driven through the
//! public Buffer API: direct edits by several authors and groups, coalescing typing and
//! backspace bursts, multi-cursor typing, undo, redo and group reverts.
//!
//! The model never reads the engine's ops to form its expectations. It records every unit
//! op the harness caused (visible char position, char, attribution, group, the unit it
//! inverts or repeats) and derives from that alone:
//! - the text and the per-char attribution (author, group; the same model unit always
//!   maps to the same engine op id, distinct units to distinct ids);
//! - undo / redo as the inverse / repetition of a transaction's units at their recorded
//!   positions (linear history);
//! - revert of a group as "the document had the group's closure never happened", by
//!   replaying the units on a tombstone list, with the conflict rules of
//!   `oplog::revert` stated per unit op.
//!
//! Engine conventions the model states as its spec (not derived from the engine): a
//! multi-range edit applies its changes last to first, each as deletes then inserts at
//! the change's start (a revert: first to last, positions shifted); an insert goes after the deleted chars at its position, except
//! next to a reverted replacement (see the revert docs); undo and redo ops belong to the
//! group of the context they run in and link to the transaction's ORIGINAL units (so an
//! undo after a redo links to the original, not to the redo).
//!
//! Also checked from the engine side: the sink sees each op once, seqs strictly increase
//! per replica, and replaying the delivered + pending ops on the base gives the text.
//! Seeds: `FERRUM_PROPTEST_SEEDS` (default 300).

use ferrum_text::commands as c;
use ferrum_text::oplog::*;
use ferrum_text::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    fn letter(&mut self) -> char {
        (b'a' + self.below(26) as u8) as char
    }
}

fn seeds(default: u64) -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Op>>>);
impl OpSink for Collect {
    fn committed(&mut self, _doc: DocKey, ops: &[Op]) {
        self.0.lock().unwrap().extend_from_slice(ops);
    }
}

/// Who made a char: the base text, or the edit unit that first typed it (undo, redo and
/// revert carry the original attribution along).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MAttr {
    Base,
    Unit(usize),
}

#[derive(Clone, Copy, Debug)]
enum UKind {
    Ins(char, MAttr),
    Del,
}

#[derive(Clone, Copy, Debug)]
struct Unit {
    pos: usize,
    kind: UKind,
    /// The char a delete removed (for undo).
    gone: Option<(char, MAttr)>,
    author: Author,
    group: GroupId,
    /// The unit this one undoes, redoes or reverts (closure link).
    link: Option<usize>,
}

/// A transaction: its unit indices, in order.
type Txn = Vec<usize>;

/// One change of a multi-range edit: `(start, end, inserted (char, attribution, link),
/// links of the deleted chars)`, in visible char positions.
type Change = (usize, usize, Vec<(char, MAttr, Option<usize>)>, Vec<Option<usize>>);

struct Model {
    base: Vec<char>,
    /// Visible chars with attribution.
    doc: Vec<(char, MAttr)>,
    units: Vec<Unit>,
    done: Vec<Txn>,
    /// Undone transactions (top = next redo).
    undone: Vec<Txn>,
}

/// A replay instance for the revert oracle.
#[derive(Clone, Copy)]
struct Inst {
    ch: char,
    attr: MAttr,
    ins: Option<usize>,
    del: Option<usize>,
}

enum Planned {
    Conflict,
    NotFound,
    /// Pieces in document order: (at, Delete of `n` set-inserted chars | Insert of tombs).
    Pieces(Vec<(usize, Piece)>),
}

enum Piece {
    Delete(Vec<usize>),
    Insert(Vec<Inst>),
}

impl Model {
    fn new(base: &str) -> Model {
        Model { base: base.chars().collect(), doc: base.chars().map(|c| (c, MAttr::Base)).collect(), units: Vec::new(), done: Vec::new(), undone: Vec::new() }
    }

    fn text(&self) -> String {
        self.doc.iter().map(|(c, _)| c).collect()
    }

    /// Apply one unit and record it; returns its index.
    fn unit(&mut self, pos: usize, kind: UKind, ctx: EditContext, link: Option<usize>) -> usize {
        let idx = self.units.len();
        let gone = match kind {
            UKind::Ins(ch, attr) => {
                let attr = if link.is_none() && attr == MAttr::Unit(usize::MAX) { MAttr::Unit(idx) } else { attr };
                self.doc.insert(pos, (ch, attr));
                self.units.push(Unit { pos, kind: UKind::Ins(ch, attr), gone: None, author: ctx.author, group: ctx.group.unwrap(), link });
                return idx;
            }
            UKind::Del => Some(self.doc.remove(pos)),
        };
        self.units.push(Unit { pos, kind, gone, author: ctx.author, group: ctx.group.unwrap(), link });
        idx
    }

    /// A multi-range edit: changes (sorted, disjoint) applied last to first, each as
    /// deletes then inserts at its start.
    fn edit(&mut self, changes: &[Change], ctx: EditContext) -> Txn {
        let mut txn = Vec::new();
        for (start, end, ins, del_links) in changes.iter().rev() {
            for k in 0..end - start {
                txn.push(self.unit(*start, UKind::Del, ctx, del_links.get(k).copied().flatten()));
            }
            for (k, (ch, attr, link)) in ins.iter().enumerate() {
                txn.push(self.unit(start + k, UKind::Ins(*ch, *attr), ctx, *link));
            }
        }
        txn
    }

    fn commit_txn(&mut self, txn: Txn) {
        if !txn.is_empty() {
            self.done.push(txn);
            self.undone.clear();
        }
    }

    fn undo(&mut self, ctx: EditContext) -> bool {
        let Some(t) = self.done.pop() else { return false };
        for &u in t.iter().rev() {
            let x = self.units[u];
            match x.kind {
                UKind::Ins(..) => {
                    self.unit(x.pos, UKind::Del, ctx, Some(u));
                }
                UKind::Del => {
                    let (ch, attr) = x.gone.unwrap();
                    self.unit(x.pos, UKind::Ins(ch, attr), ctx, Some(u));
                }
            }
        }
        self.undone.push(t);
        true
    }

    fn redo(&mut self, ctx: EditContext) -> bool {
        let Some(t) = self.undone.pop() else { return false };
        for &u in &t {
            let x = self.units[u];
            self.unit(x.pos, x.kind, ctx, Some(u));
        }
        // The transaction is the original one again: a later undo links to its ORIGINAL
        // units (the engine's convention), not to the redo's.
        self.done.push(t);
        true
    }

    fn closure(&self, g: GroupId) -> Vec<bool> {
        let mut set = vec![false; self.units.len()];
        for (i, u) in self.units.iter().enumerate() {
            set[i] = u.group == g || u.link.is_some_and(|l| set[l]);
        }
        set
    }

    /// Replay every unit on a tombstone list with the revert placement rules for `set`.
    fn plan(&self, g: GroupId) -> Planned {
        let set = self.closure(g);
        let Some(first) = set.iter().position(|&x| x) else { return Planned::NotFound };
        if !self.units.iter().any(|u| u.group == g) {
            return Planned::NotFound;
        }
        let in_set = |o: Option<usize>| o.is_some_and(|i| set[i]);
        let mut list: Vec<Inst> = self.base.iter().map(|&ch| Inst { ch, attr: MAttr::Base, ins: None, del: None }).collect();
        let mut conflict = false;
        for (i, u) in self.units.iter().enumerate() {
            let vis: Vec<usize> = (0..list.len()).filter(|&k| list[k].del.is_none()).collect();
            let check = i >= first && !set[i];
            match u.kind {
                UKind::Ins(ch, attr) => {
                    let p = u.pos;
                    let b0 = if p == 0 { 0 } else { vis[p - 1] + 1 };
                    let b1 = if p < vis.len() { vis[p] } else { list.len() };
                    let mut at = b1;
                    if check {
                        let tomb = list[b0..b1].iter().any(|c| in_set(c.del) && !in_set(c.ins));
                        let left = p > 0 && in_set(list[vis[p - 1]].ins);
                        let right = p < vis.len() && in_set(list[vis[p]].ins);
                        let before = conflict;
                        if left && right {
                            conflict = true;
                        } else if tomb {
                            if right {
                                at = b0;
                            } else if !left {
                                conflict = true;
                            }
                        }
                        if conflict && !before && TRACE.load(std::sync::atomic::Ordering::Relaxed) {
                            eprintln!("  conflict: unit {i} ins {ch:?}@{p} (left {left} right {right} tomb {tomb}) link {:?}", u.link);
                            let chain = |mut x: usize| {
                                let mut v = vec![];
                                loop {
                                    let y = self.units[x];
                                    v.push(format!("{x}:{:?}/{}", y.author, if set[x] { "S" } else { "-" }));
                                    match y.link { Some(l) => x = l, None => break }
                                }
                                v.join(" -> ")
                            };
                            for c in &list[b0..b1] {
                                if in_set(c.del) && !in_set(c.ins) {
                                    eprintln!("    tomb {:?} ins {:?} del chain {}", c.ch, c.ins, chain(c.del.unwrap()));
                                }
                            }
                            if let Some(l) = u.link { eprintln!("    unit chain {}", chain(l)); }
                        }
                    }
                    list.insert(at, Inst { ch, attr, ins: Some(i), del: None });
                }
                UKind::Del => {
                    let k = vis[u.pos];
                    if check && in_set(list[k].ins) {
                        if !conflict && TRACE.load(std::sync::atomic::Ordering::Relaxed) {
                            eprintln!("  conflict: unit {i} del@{} of {:?} in {}", u.pos, list[k].ch, show(&list, &set));
                        }
                        conflict = true;
                    }
                    list[k].del = Some(i);
                }
            }
        }
        if conflict {
            return Planned::Conflict;
        }
        // Pieces in current (visible) coordinates, document order.
        let mut pieces: Vec<(usize, Piece)> = Vec::new();
        let mut cur = 0;
        for c in &list {
            if c.del.is_none() {
                if in_set(c.ins) {
                    match pieces.last_mut() {
                        Some((at, Piece::Delete(v))) if *at + v.len() == cur => v.push(c.ins.unwrap()),
                        _ => pieces.push((cur, Piece::Delete(vec![c.ins.unwrap()]))),
                    }
                }
                cur += 1;
            } else if in_set(c.del) && !in_set(c.ins) {
                match pieces.last_mut() {
                    Some((at, Piece::Insert(v))) if *at == cur => v.push(*c),
                    _ => pieces.push((cur, Piece::Insert(vec![*c]))),
                }
            }
        }
        Planned::Pieces(pieces)
    }

    /// The model's revert: returns `Err(())` on conflict, `Ok(false)` when nothing changes.
    fn revert(&mut self, g: GroupId, ctx: EditContext) -> Result<bool, &'static str> {
        match self.plan(g) {
            Planned::NotFound => Err("not found"),
            Planned::Conflict => Err("conflict"),
            Planned::Pieces(p) if p.is_empty() => Ok(false),
            Planned::Pieces(p) => {
                // As one multi-range edit: a Delete piece is a change over its chars, an
                // Insert piece an empty change with the tombs' chars (original attribution).
                let changes: Vec<_> = p
                    .iter()
                    .map(|(at, piece)| match piece {
                        Piece::Delete(v) => (*at, at + v.len(), Vec::new(), v.iter().map(|&u| Some(u)).collect()),
                        Piece::Insert(v) => (*at, *at, v.iter().map(|c| (c.ch, c.attr, c.del)).collect(), Vec::new()),
                    })
                    .collect();
                // A revert applies its changes in document order (positions shifted by the
                // earlier ones), each as deletes then inserts.
                let mut txn = Vec::new();
                let mut shift: isize = 0;
                for (start, end, ins, del_links) in &changes {
                    let at = (*start as isize + shift) as usize;
                    for &link in &del_links[..end - start] {
                        txn.push(self.unit(at, UKind::Del, ctx, link));
                    }
                    for (k, (ch, attr, link)) in ins.iter().enumerate() {
                        txn.push(self.unit(at + k, UKind::Ins(*ch, *attr), ctx, *link));
                    }
                    shift += ins.len() as isize - (end - start) as isize;
                }
                self.commit_txn(txn);
                Ok(true)
            }
        }
    }
}

const NEW: MAttr = MAttr::Unit(usize::MAX);

struct H {
    b: Buffer,
    m: Model,
    sink: Collect,
    ctxs: Vec<EditContext>,
    /// model unit -> engine op id of the chars it created
    ids: HashMap<usize, OpId>,
    rev_ids: HashMap<OpId, usize>,
    stats: [usize; 4],
    /// The log is compacted aggressively (`Buffer::set_compaction`).
    compacting: bool,
}

impl H {
    fn check(&mut self, seed: u64, step: usize, what: &str) {
        let text = self.b.text();
        assert_eq!(text, self.m.text(), "seed {seed} step {step} ({what}): text");
        // attribution per char
        for (k, (off, _)) in text.char_indices().enumerate() {
            let got = self.b.attribution_at(off).unwrap();
            match (self.m.doc[k].1, got) {
                (MAttr::Base, AttrSource::Base) => {}
                (MAttr::Unit(u), AttrSource::Op { id, author, group, .. }) => {
                    let mu = self.m.units[u];
                    assert_eq!((author, group), (mu.author, mu.group), "seed {seed} step {step} ({what}): attribution of char {k}");
                    let prev = *self.ids.entry(u).or_insert(id);
                    assert_eq!(prev, id, "seed {seed} step {step} ({what}): unit {u} changed op id");
                    let back = *self.rev_ids.entry(id).or_insert(u);
                    assert_eq!(back, u, "seed {seed} step {step} ({what}): op id {id:?} names two units");
                }
                (m, e) => panic!("seed {seed} step {step} ({what}): char {k}: model {m:?}, engine {e:?}"),
            }
        }
        assert_eq!(self.b.can_undo(), !self.m.done.is_empty(), "seed {seed} step {step} ({what}): can_undo");
        assert_eq!(self.b.can_redo(), !self.m.undone.is_empty(), "seed {seed} step {step} ({what}): can_redo");
        // delivery and replay
        self.b.flush_ops();
        let mut ops = self.sink.0.lock().unwrap().clone();
        // (A compacted log holds fewer committed ops than were delivered: the newest
        // committed one is still the last delivered.)
        assert!(ops.len() >= self.b.committed_ops(), "seed {seed} step {step}: sink saw every committed op");
        assert_eq!(ops.last().map(|o| o.last_id()), self.b.committed_frontier().as_slice().first().copied(), "seed {seed} step {step}: last delivered op");
        if !self.compacting {
            assert_eq!(ops.len(), self.b.committed_ops(), "seed {seed} step {step}: sink saw exactly the committed ops");
        }
        for w in ops.windows(2) {
            if w[0].id.replica == w[1].id.replica {
                assert!(w[1].id.seq >= w[0].id.seq + w[0].len, "seed {seed} step {step}: seqs not increasing");
            }
        }
        ops.extend(self.b.ops_from(self.b.committed_ops()).unwrap());
        let base: String = self.m.base.iter().collect();
        assert_eq!(replay(&base, &ops).unwrap().to_string(), text, "seed {seed} step {step}: replay");
        self.b.debug_check().unwrap_or_else(|e| panic!("seed {seed} step {step} ({what}): {e}"));
    }
}

fn run(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let base: String = (0..rng.below(12)).map(|_| rng.letter()).collect();
    let mut b = Buffer::from_str(&base);
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    let compacting = seed % 2 == 1 && std::env::var("FERRUM_MODEL_NO_COMPACT").is_err();
    if compacting {
        // Compact the op log every few runs, keeping almost no unreferenced history:
        // reverts may then refuse with Evicted, everything else must be unaffected.
        b.set_compaction(8, Some(4));
    }
    let sink = Collect::default();
    b.set_op_sink(Some(Box::new(sink.clone())));
    let ctxs = vec![
        EditContext::new(Author::Human, GroupId::fresh()),
        EditContext::new(Author::Agent(AgentId(1)), GroupId::fresh()),
        EditContext::new(Author::Tool(ToolKind::LspRename), GroupId::fresh()),
        EditContext::new(Author::Agent(AgentId(2)), GroupId::fresh()),
    ];
    let mut h = H { b, m: Model::new(&base), sink, ctxs, ids: HashMap::new(), rev_ids: HashMap::new(), stats: [0; 4], compacting };
    let cfg = c::EditConfig::default();
    let trace = std::env::var("FERRUM_MODEL_TRACE").is_ok_and(|v| v == seed.to_string());
    TRACE.store(trace, std::sync::atomic::Ordering::Relaxed);
    for step in 0..120 {
        let ctx = h.ctxs[rng.below(h.ctxs.len())];
        h.b.break_undo_group();
        let len = h.m.doc.len();
        let what;
        match rng.below(10) {
            0..=2 => {
                what = "edit";
                // 1-3 disjoint changes
                let mut cuts: Vec<usize> = (0..2 * (1 + rng.below(3))).map(|_| rng.below(len + 1)).collect();
                cuts.sort_unstable();
                let mut changes = Vec::new();
                for pair in cuts.chunks(2) {
                    let (s, e) = (pair[0], pair[1]);
                    if changes.last().is_some_and(|(_, pe, _, _): &(usize, usize, _, _)| *pe > s) {
                        continue;
                    }
                    let ins: Vec<(char, MAttr, Option<usize>)> = (0..rng.below(4)).map(|_| (rng.letter(), NEW, None)).collect();
                    if s == e && ins.is_empty() {
                        continue;
                    }
                    changes.push((s, e, ins, Vec::new()));
                }
                if changes.is_empty() {
                    continue;
                }
                let edits: Vec<(std::ops::Range<usize>, String)> =
                    changes.iter().map(|(s, e, ins, _)| (*s..*e, ins.iter().map(|x| x.0).collect())).collect();
                h.b.with_context(ctx, |b| b.edit(&edits));
                let txn = h.m.edit(&changes, ctx);
                h.m.commit_txn(txn);
            }
            3 | 4 => {
                // a burst of typing, or of backspaces, at one cursor: one transaction
                let mut at = rng.below(len + 1);
                let typing = rng.below(3) != 0 || at == 0;
                what = if typing { "typing" } else { "backspace" };
                let mut s = SelectionSet::cursor(at);
                let mut txn = Vec::new();
                for _ in 0..1 + rng.below(5) {
                    if typing {
                        let ch = rng.letter();
                        h.b.with_context(ctx, |b| c::insert_text(b, &mut s, &ch.to_string(), &cfg));
                        txn.push(h.m.unit(at, UKind::Ins(ch, NEW), ctx, None));
                        at += 1;
                    } else if at > 0 {
                        h.b.with_context(ctx, |b| c::backspace(b, &mut s, &cfg));
                        at -= 1;
                        txn.push(h.m.unit(at, UKind::Del, ctx, None));
                    }
                }
                h.m.commit_txn(txn);
            }
            5 => {
                // multi-cursor typing: every keystroke inserts at each cursor (last first)
                what = "multi-cursor";
                let mut cur: Vec<usize> = (0..2 + rng.below(2)).map(|_| rng.below(len + 1)).collect();
                cur.sort_unstable();
                cur.dedup();
                let mut s = SelectionSet::from_vec(cur.iter().map(|&p| Selection::cursor(p)).collect(), 0);
                let mut txn = Vec::new();
                for _ in 0..1 + rng.below(3) {
                    let ch = rng.letter();
                    h.b.with_context(ctx, |b| c::insert_text(b, &mut s, &ch.to_string(), &cfg));
                    for &p in cur.iter().rev() {
                        txn.push(h.m.unit(p, UKind::Ins(ch, NEW), ctx, None));
                    }
                    for (k, p) in cur.iter_mut().enumerate() {
                        *p += k + 1;
                    }
                }
                h.m.commit_txn(txn);
            }
            6 => {
                what = "undo";
                let r = h.b.with_context(ctx, |b| b.undo());
                assert_eq!(r.is_some(), h.m.undo(ctx), "seed {seed} step {step}: undo availability");
            }
            7 => {
                what = "redo";
                let r = h.b.with_context(ctx, |b| b.redo());
                assert_eq!(r.is_some(), h.m.redo(ctx), "seed {seed} step {step}: redo availability");
            }
            _ => {
                what = "revert";
                let g = h.ctxs[rng.below(h.ctxs.len())].group.unwrap();
                let before = (h.b.text(), h.b.version());
                let got = h.b.with_context(ctx, |b| b.revert_group(g));
                if trace {
                    eprintln!("  revert group of {:?}", h.ctxs.iter().find(|c| c.group == Some(g)).map(|c| c.author));
                }
                if compacting && got == Err(RevertError::Evicted) {
                    // The group is older than the compacted log's reach: refused, no change.
                    assert_eq!((h.b.text(), h.b.version()), before, "seed {seed} step {step}: a refused revert changes nothing");
                    h.check(seed, step, what);
                    continue;
                }
                let want = h.m.revert(g, ctx);
                match (&got, want) {
                    (Ok(e), Ok(changed)) => {
                        assert_eq!(!e.is_empty(), changed, "seed {seed} step {step}: revert changed");
                        h.stats[usize::from(changed)] += 1;
                    }
                    (Err(RevertError::Conflicts(_)), Err("conflict")) => {
                        assert_eq!((h.b.text(), h.b.version()), before, "seed {seed} step {step}: a refused revert changes nothing");
                        h.stats[2] += 1;
                    }
                    (Err(RevertError::NotFound), Err("not found")) => h.stats[3] += 1,

                    (_, w) => panic!("seed {seed} step {step}: revert of {g:?}: engine {got:?}, model {w:?}"),
                }
            }
        }
        if trace {
            eprintln!("step {step} {what} ctx {:?} group {:?}: {:?} units {}", ctx.author, ctx.group.map(|g| g.counter), h.b.text(), h.m.units.len());
            if let Ok(ops) = h.b.ops() { for o in ops { eprintln!("    op {} {:?} g{} {:?} {:?}", o.id.seq, o.kind, o.group.counter, o.origin, o.parents.as_slice().iter().map(|p| p.seq).collect::<Vec<_>>()); } } else { eprintln!("    ops evicted"); }
        }
        h.check(seed, step, what);
        // Sometimes a fresh group for one of the authors.
        if rng.below(15) == 0 {
            let k = rng.below(h.ctxs.len());
            h.ctxs[k].group = Some(GroupId::fresh());
        }
    }
    let mut t = TOTALS.lock().unwrap();
    for (a, b) in t.iter_mut().zip(h.stats) {
        *a += b;
    }
}

static TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn show(list: &[Inst], set: &[bool]) -> String {
    let in_set = |o: Option<usize>| o.is_some_and(|i| set[i]);
    list.iter()
        .map(|c| {
            match (in_set(c.ins), c.del.is_some(), in_set(c.del)) {
                (true, false, _) => format!("{}+", c.ch),
                (_, false, _) => c.ch.to_string(),
                (false, true, true) => format!("[{}]", c.ch),
                (true, true, _) => format!("<{}+>", c.ch),
                (false, true, false) => format!("<{}>", c.ch),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

static TOTALS: Mutex<[usize; 4]> = Mutex::new([0; 4]);

#[test]
fn unit_model_agrees_with_the_engine() {
    let n = seeds(300);
    for seed in 1..=n {
        run(seed);
    }
    let t = *TOTALS.lock().unwrap();
    println!("{n} seeds: reverts no-op {} / changed {} / conflict {} / not found {}", t[0], t[1], t[2], t[3]);
    assert!(t[1] > 0 && t[2] > 0, "the model never exercised a successful and a conflicting revert: {t:?}");
}

/// Seeds that once disagreed, kept as regressions.
#[test]
fn unit_model_regression_seeds() {
    // 3154: a revert restored one block of text as several same-position pieces applied
    // last to first; a later revert then saw the block's units in reverse order.
    run(3154);
}
