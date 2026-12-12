//! Randomized model tests of the op log, attribution map, undo tree and selective
//! revert. Seeds: `FERRUM_PROPTEST_SEEDS` (default small, see `seeds`).
//!
//! After every step of a random session (edits, typing commands with multi-cursor
//! selections, undo / redo / branch switches / goto, plain and atomic checkpoints with
//! restore or commit, selective reverts, context switches, budget evictions):
//! 1. replaying the committed + pending ops onto the base text gives the buffer text,
//!    and the sink saw exactly the committed ops, in order, once;
//! 2. the attribution map equals a brute-force per-char model derived from the ops;
//! 3. the undo tree is consistent, undo+redo / goto-and-back are identities, the dirty
//!    flag is sound;
//! 4. every committed op round-trips through the binary encoding;
//! 5. a revert either produces exactly the text of "the log without the group" (a
//!    char-identity model) or reports a conflict — exactly when that model sees one —
//!    and changes nothing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Outcome counters (printed with --nocapture) so a run shows what it exercised.
static REVERT_OK: AtomicUsize = AtomicUsize::new(0);
static REVERT_NOOP: AtomicUsize = AtomicUsize::new(0);
static REVERT_CONFLICT: AtomicUsize = AtomicUsize::new(0);
static ATOMIC_RESTORES: AtomicUsize = AtomicUsize::new(0);
static PLAIN_RESTORES: AtomicUsize = AtomicUsize::new(0);

use ferrum_text::commands as c;
use ferrum_text::oplog::{
    AgentId, Author, DocKey, EditContext, Frontier, GroupId, Op, OpGraph, OpId, OpKind, OpOrigin, OpSink, ReplicaId,
    RevertError, ToolKind, decode, encode, replay, version_at,
};
use ferrum_text::{Buffer, EditKind, Selection, SelectionSet};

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
}

const PIECES: &[&str] = &["a", "b", " ", "\n", "é", "😀", "\t", "x\ny", "日本", "👨‍👩‍👧", "{}", "ab", ""];

fn seeds(default: u64) -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn random_text(rng: &mut Rng, max_pieces: usize) -> String {
    let n = rng.below(max_pieces + 1);
    (0..n).map(|_| PIECES[rng.below(PIECES.len())]).collect()
}

fn boundary(rng: &mut Rng, s: &str) -> usize {
    let mut o = rng.below(s.len() + 1);
    while !s.is_char_boundary(o) {
        o -= 1;
    }
    o
}

#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Op>>>);

impl OpSink for Collect {
    fn committed(&mut self, _doc: DocKey, ops: &[Op]) {
        self.0.lock().unwrap().extend_from_slice(ops);
    }
}

// ------------------------------------------------------------------ attribution model

/// Per char: the unit op that produced it (`None`: base text), plus the per-unit tables
/// the attribution rules need.
#[derive(Clone, Default)]
struct AttrModel {
    chars: Vec<Option<OpId>>,
    /// unit of a delete -> attribution of the char it removed
    removed: HashMap<OpId, Option<OpId>>,
    /// unit of an insert -> attribution it gave
    inserted: HashMap<OpId, Option<OpId>>,
    /// delete runs: (first seq, len, backward)
    deletes: Vec<(u64, u64, bool)>,
    /// every run: (first seq, len)
    runs: Vec<(u64, u64)>,
}

impl AttrModel {
    fn new(base_chars: usize) -> Self {
        AttrModel { chars: vec![None; base_chars], ..Default::default() }
    }

    fn delete_of(&self, unit: OpId) -> (u64, u64, bool) {
        *self.deletes.iter().find(|(s, l, _)| unit.seq >= *s && unit.seq < s + l).expect("target is a delete")
    }

    fn apply(&mut self, op: &Op) {
        let n = op.len;
        self.runs.push((op.id.seq, n));
        let unit = |k: u64| OpId { replica: op.id.replica, seq: op.id.seq + k };
        match &op.kind {
            OpKind::Insert { pos, .. } => {
                let mut new = Vec::with_capacity(n as usize);
                for i in 0..n {
                    let a = match op.origin {
                        OpOrigin::Edit => Some(unit(i)),
                        OpOrigin::Redo(r) => self.inserted[&OpId { replica: r.start.replica, seq: r.start.seq + i }],
                        OpOrigin::Undo(r) | OpOrigin::Revert(r) | OpOrigin::Rollback(r) => {
                            let (_, _, backward) = self.delete_of(r.start);
                            let k = if backward { n - 1 - i } else { i };
                            self.removed[&OpId { replica: r.start.replica, seq: r.start.seq + k }]
                        }
                    };
                    self.inserted.insert(unit(i), a);
                    new.push(a);
                }
                let p = *pos as usize;
                self.chars.splice(p..p, new);
            }
            OpKind::Delete { pos, backward, .. } => {
                let p = *pos as usize;
                let gone: Vec<Option<OpId>> = self.chars.drain(p..p + n as usize).collect();
                for k in 0..n {
                    let doc = if *backward { n - 1 - k } else { k };
                    self.removed.insert(unit(k), gone[doc as usize]);
                }
                self.deletes.push((op.id.seq, n, *backward));
            }
        }
    }

    fn run_of(&self, id: OpId) -> u64 {
        self.runs.iter().find(|(s, l)| id.seq >= *s && id.seq < s + l).map(|(s, _)| *s).expect("unit in a run")
    }
}

fn check_attribution(rng: &mut Rng, b: &Buffer, model: &AttrModel, text: &str) {
    assert_eq!(model.chars.len(), text.chars().count());
    // runs: adjacent chars of consecutive units of the same op run (base chars: one run),
    // reported with the first id
    let mut expect: Vec<(usize, usize, Option<OpId>)> = Vec::new();
    let mut last: Option<(Option<u64>, Option<OpId>)> = None;
    for ((byte, ch), a) in text.char_indices().zip(&model.chars) {
        let run = a.map(|id| model.run_of(id));
        let continues = match (last, a) {
            (Some((r, Some(prev))), Some(id)) => r == run && id.seq == prev.seq + 1,
            (Some((_, None)), None) => true,
            _ => false,
        };
        if continues {
            expect.last_mut().unwrap().1 = byte + ch.len_utf8();
        } else {
            expect.push((byte, byte + ch.len_utf8(), *a));
        }
        last = Some((run, *a));
    }
    let got: Vec<(usize, usize, Option<OpId>)> = b.attribution_runs(0..b.len_bytes()).map(|(r, a)| (r.start, r.end, a.op())).collect();
    assert_eq!(got, expect, "attribution runs");
    for _ in 0..4 {
        if text.is_empty() {
            break;
        }
        let o = boundary(rng, text).min(text.len() - 1);
        let o = (0..=o).rev().find(|&x| text.is_char_boundary(x)).unwrap();
        let ci = text[..o].chars().count();
        assert_eq!(b.attribution_at(o).and_then(|a| a.op()), model.chars[ci], "attribution_at {o}");
    }
}

// ------------------------------------------------------------------ revert oracle

#[derive(Clone, Copy)]
struct IdChar {
    ch: char,
    ins: Option<usize>,
    del: Option<usize>,
}

/// The document without the ops in `set`, and whether a later op conflicts.
fn oracle(base: &str, ops: &[Op], set: &[bool]) -> (String, bool) {
    let mut list: Vec<IdChar> = base.chars().map(|ch| IdChar { ch, ins: None, del: None }).collect();
    let first = set.iter().position(|&x| x).unwrap_or(ops.len());
    let in_set = |o: Option<usize>| o.is_some_and(|i| set[i]);
    let mut conflict = false;
    for (i, op) in ops.iter().enumerate() {
        let vis: Vec<usize> = (0..list.len()).filter(|&k| list[k].del.is_none()).collect();
        let is_tomb = |c: &IdChar| c.del.is_some() && in_set(c.del) && !in_set(c.ins);
        let check = i >= first && !set[i];
        match &op.kind {
            OpKind::Insert { pos, text } => {
                let p = *pos as usize;
                let b0 = if p == 0 { 0 } else { vis[p - 1] + 1 };
                let b1 = if p < vis.len() { vis[p] } else { list.len() };
                let mut at = b1;
                if check {
                    let tomb = list[b0..b1].iter().any(is_tomb);
                    let left = p > 0 && in_set(list[vis[p - 1]].ins);
                    let right = p < vis.len() && in_set(list[vis[p]].ins);
                    // strictly inside set text; or a bare set deletion point. Next to a
                    // set replacement: on that text's outer side.
                    conflict |= (left && right) || (tomb && !left && !right);
                    if tomb && right && !left {
                        at = b0;
                    }
                }
                let new: Vec<IdChar> = text.chars().map(|ch| IdChar { ch, ins: Some(i), del: None }).collect();
                list.splice(at..at, new);
            }
            OpKind::Delete { pos, .. } => {
                let p = *pos as usize;
                let n = op.len as usize;
                let s = vis[p];
                let e = vis[p + n - 1];
                if check {
                    // per unit: only deleting set-inserted text conflicts
                    conflict |= list[s..=e].iter().any(|c| c.del.is_none() && in_set(c.ins));
                }
                for &k in &vis[p..p + n] {
                    list[k].del = Some(i);
                }
            }
        }
    }
    let text = list.iter().filter(|c| !in_set(c.ins) && (c.del.is_none() || in_set(c.del))).map(|c| c.ch).collect();
    (text, conflict)
}

/// Closure of `base` under undo / redo / revert / rollback links (same rule as the engine).
fn closure(ops: &[Op], base: impl Fn(&Op) -> bool) -> Vec<bool> {
    let mut set = vec![false; ops.len()];
    for i in 0..ops.len() {
        let linked = match ops[i].origin {
            OpOrigin::Undo(r) | OpOrigin::Redo(r) | OpOrigin::Revert(r) | OpOrigin::Rollback(r) => {
                ops[..i].iter().position(|o| o.range().contains(r.start)).is_some_and(|j| set[j])
            }
            _ => false,
        };
        set[i] = base(&ops[i]) || linked;
    }
    set
}

// ------------------------------------------------------------------ the session

struct Session {
    b: Buffer,
    base: String,
    sink: Collect,
    model: AttrModel,
    applied: usize,
    sels: SelectionSet,
    groups: Vec<GroupId>,
    saved_text: Option<String>,
    small_budget: bool,
}

impl Session {
    fn all_ops(&self) -> Vec<Op> {
        // The sink holds a prefix of the committed ops (it is fed at flush points only).
        let mut ops = self.sink.0.lock().unwrap().clone();
        assert!(ops.len() <= self.b.committed_ops(), "sink saw more than the committed ops");
        ops.extend(self.b.ops_from(ops.len()).expect("undelivered ops have text"));
        ops
    }

    fn check(&mut self, rng: &mut Rng, seed: u64, step: usize) {
        let text = self.b.text();
        let ops = self.all_ops();
        // (1) replay
        let r = replay(&self.base, &ops).unwrap_or_else(|e| panic!("seed {seed} step {step}: replay {e:?}"));
        assert_eq!(r.to_string(), text, "seed {seed} step {step}: replay");
        // (4) encoding of newly committed ops; (2) attribution model
        let committed = self.b.committed_ops();
        for op in &ops[self.applied..committed] {
            let mut buf = Vec::new();
            encode(op, &mut buf);
            assert_eq!(decode(&buf).map(|(o, n)| (o, n == buf.len())), Ok((op.clone(), true)));
            self.model.apply(op);
        }
        self.applied = committed;
        let mut m = self.model.clone();
        for op in &ops[committed..] {
            m.apply(op);
        }
        check_attribution(rng, &self.b, &m, &text);
        // (3)
        self.b.debug_check().unwrap_or_else(|e| panic!("seed {seed} step {step}: {e}"));
        if !self.b.is_dirty() {
            assert_eq!(Some(&text), self.saved_text.as_ref(), "seed {seed} step {step}: clean but text differs from the save");
        }
        for s in self.sels.iter() {
            assert!(s.anchor <= text.len() && text.is_char_boundary(s.anchor) && text.is_char_boundary(s.head));
        }
    }

    fn apply_undo(&mut self, r: Option<ferrum_text::UndoResult>) {
        if let Some(r) = r {
            match r.selections {
                Some(s) => self.sels = s,
                None => self.sels.map_through(&r.edits),
            }
        }
        self.sels.clip(&self.b);
    }

    fn random_edit(&mut self, rng: &mut Rng) {
        let text = self.b.text();
        match rng.below(8) {
            0 | 1 => {
                let n = 1 + rng.below(3);
                let mut pts: Vec<usize> = (0..n * 2).map(|_| boundary(rng, &text)).collect();
                pts.sort_unstable();
                let edits: Vec<(std::ops::Range<usize>, String)> =
                    pts.chunks(2).map(|c| (c[0]..c[1], random_text(rng, 2))).collect();
                let te = if rng.below(2) == 0 {
                    let before = self.sels.clone();
                    let kind = [EditKind::Insert, EditKind::Delete, EditKind::Other][rng.below(3)];
                    let t = self.b.edit_with_selections(&edits, kind, &before);
                    self.sels.map_through(&t);
                    self.b.set_selections_after(&self.sels);
                    t
                } else {
                    self.b.edit(&edits)
                };
                self.sels.map_through(&te);
            }
            2 | 3 => {
                let piece = ["a", "b", " ", "é", "😀", "\n", "xy"][rng.below(7)];
                c::insert_text(&mut self.b, &mut self.sels, piece, &c::EditConfig::default());
            }
            4 => c::backspace(&mut self.b, &mut self.sels, &c::EditConfig::default()),
            5 => c::delete_forward(&mut self.b, &mut self.sels),
            6 => {
                let a = boundary(rng, &text);
                let h = boundary(rng, &text);
                self.sels = if rng.below(3) == 0 {
                    SelectionSet::from_vec(vec![Selection::new(a, h), Selection::cursor(boundary(rng, &text))], 0)
                } else {
                    SelectionSet::cursor(a)
                };
            }
            _ => {
                let n = rng.below(4);
                let v: Vec<Selection> = (0..=n).map(|_| Selection::cursor(boundary(rng, &text))).collect();
                self.sels = SelectionSet::from_vec(v, 0);
                c::insert_text(&mut self.b, &mut self.sels, "q", &c::EditConfig::default());
            }
        }
        self.sels.clip(&self.b);
    }

    fn random_context(&mut self, rng: &mut Rng) {
        let ctx = match rng.below(6) {
            0 | 1 => EditContext::default(),
            2 => {
                if self.groups.is_empty() || rng.below(3) == 0 {
                    self.groups.push(GroupId::fresh());
                }
                let g = self.groups[rng.below(self.groups.len())];
                EditContext::new(Author::Agent(AgentId(7)), g)
            }
            3 => {
                let g = GroupId::fresh();
                self.groups.push(g);
                EditContext::new(Author::Tool(ToolKind::LspRename), g)
            }
            4 => {
                let g = GroupId::fresh();
                self.groups.push(g);
                EditContext::new(Author::Tool(ToolKind::Search), g)
            }
            _ => EditContext { author: Author::Human, group: None },
        };
        self.b.set_context(ctx);
    }

    fn try_revert(&mut self, rng: &mut Rng, seed: u64, step: usize) {
        let ops = self.all_ops();
        let mut seen: Vec<GroupId> = ops.iter().map(|o| o.group).collect();
        seen.sort_unstable();
        seen.dedup();
        if seen.is_empty() {
            return;
        }
        let g = seen[rng.below(seen.len())];
        let set = closure(&ops, |o| o.group == g);
        let (expected, conflict) = oracle(&self.base, &ops, &set);
        let before = (self.b.text(), self.b.version(), self.b.ops().map(|o| o.len()).unwrap_or(0));
        match self.b.revert_group(g) {
            Ok(edits) => {
                if edits.is_empty() { &REVERT_NOOP } else { &REVERT_OK }.fetch_add(1, Ordering::Relaxed);
                assert!(!conflict, "seed {seed} step {step}: oracle sees a conflict, engine reverted");
                assert_eq!(self.b.text(), expected, "seed {seed} step {step}: revert result");
                self.sels.map_through(&edits);
                self.sels.clip(&self.b);
            }
            Err(RevertError::Conflicts(c)) => {
                REVERT_CONFLICT.fetch_add(1, Ordering::Relaxed);
                assert!(conflict, "seed {seed} step {step}: engine reports {c:?}, oracle none");
                assert!(!c.is_empty());
                let after = (self.b.text(), self.b.version(), self.b.ops().map(|o| o.len()).unwrap_or(0));
                assert_eq!(before, after, "a refused revert changes nothing");
            }
            Err(RevertError::Evicted) => {}
            Err(RevertError::NotFound) => panic!("group {g:?} has ops"),
        }
    }
}

fn run_seed(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let base = random_text(&mut rng, 30).replace("\r\n", "\n");
    let mut b = Buffer::from_str(&base);
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    let sink = Collect::default();
    b.set_op_sink(Some(Box::new(sink.clone())));
    let model = AttrModel::new(base.chars().count());
    let mut s = Session { b, base: base.clone(), sink, model, applied: 0, sels: SelectionSet::cursor(0), groups: Vec::new(), saved_text: Some(base), small_budget: false };
    let trace = std::env::var("FERRUM_OPLOG_TRACE").is_ok_and(|v| v == seed.to_string());
    for step in 0..160 {
        let action = rng.below(24);
        if trace {
            eprintln!("step {step}: action {action} text {:?} node {:?}", s.b.text(), s.b.current_undo_node());
        }
        match action {
            0..=8 => s.random_edit(&mut rng),
            9 => {
                let r = s.b.undo();
                s.apply_undo(r);
            }
            10 => {
                let r = s.b.redo();
                s.apply_undo(r);
            }
            11 => {
                let n = s.b.undo_branches().len();
                if n > 0 {
                    let r = s.b.switch_branch(rng.below(n));
                    s.apply_undo(r);
                }
            }
            12 => {
                let nodes = s.b.undo_nodes();
                let t = nodes[rng.below(nodes.len())];
                let r = s.b.goto(t);
                assert!(r.is_some());
                assert_eq!(s.b.current_undo_node(), t);
                s.apply_undo(r);
            }
            13 => {
                // plain checkpoint, a few changes, restore: exact
                let cp = s.b.checkpoint();
                let (text, ids, ud, rd, node) = (s.b.text(), s.b.state_ids(), s.b.undo_depth(), s.b.redo_depth(), s.b.current_undo_node());
                let sels = s.sels.clone();
                for _ in 0..1 + rng.below(3) {
                    match rng.below(4) {
                        0 => {
                            let r = s.b.undo();
                            s.apply_undo(r);
                        }
                        _ => s.random_edit(&mut rng),
                    }
                }
                match s.b.restore(&cp) {
                    Ok(_) => {
                        PLAIN_RESTORES.fetch_add(1, Ordering::Relaxed);
                        s.sels = sels;
                        assert_eq!(
                            (s.b.text(), s.b.state_ids(), s.b.undo_depth(), s.b.redo_depth(), s.b.current_undo_node()),
                            (text, ids, ud, rd, node),
                            "seed {seed} step {step}: plain restore"
                        );
                    }
                    // the budget evicted history the checkpoint needs (as before the op log)
                    Err(ferrum_text::RestoreError::HistoryChanged) if s.small_budget => {}
                    Err(e) => panic!("seed {seed} step {step}: {e:?}"),
                }
            }
            14 => {
                // atomic: pending ops, then commit or restore (dropped from the log)
                s.b.flush_ops(); // deliver what is committed so far
                let ops_before = s.b.ops().map(|o| o.len()).ok();
                let cp = s.b.begin_atomic();
                let committed_before = s.sink.0.lock().unwrap().len();
                let (text, ids, ud, rd, node) = (s.b.text(), s.b.state_ids(), s.b.undo_depth(), s.b.redo_depth(), s.b.current_undo_node());
                let sels = s.sels.clone();
                for _ in 0..1 + rng.below(3) {
                    let sub = rng.below(5);
                    if trace {
                        eprintln!("  atomic sub {sub}");
                    }
                    match sub {
                        0 => {
                            let r = s.b.undo();
                            s.apply_undo(r);
                        }
                        1 => {
                            let r = s.b.redo();
                            s.apply_undo(r);
                        }
                        _ => s.random_edit(&mut rng),
                    }
                    s.b.flush_ops();
                    assert_eq!(s.sink.0.lock().unwrap().len(), committed_before, "nothing commits while held");
                }
                s.check(&mut rng, seed, step);
                if trace {
                    eprintln!("  atomic checked");
                }
                if rng.below(2) == 0 {
                    ATOMIC_RESTORES.fetch_add(1, Ordering::Relaxed);
                    s.b.restore(&cp).unwrap();
                    s.sels = sels;
                    assert_eq!(
                        (s.b.text(), s.b.state_ids(), s.b.undo_depth(), s.b.redo_depth(), s.b.current_undo_node()),
                        (text, ids, ud, rd, node),
                        "seed {seed} step {step}: atomic restore"
                    );
                    if let Some(n) = ops_before {
                        assert_eq!(s.b.ops().map(|o| o.len()).ok(), Some(n), "pending ops dropped");
                    }
                } else {
                    s.b.commit(&cp);
                }
            }
            15 | 16 => s.try_revert(&mut rng, seed, step),
            17 => {
                let nodes = s.b.undo_nodes();
                let t = nodes[rng.below(nodes.len())];
                let before = (s.b.text(), s.b.version());
                match s.b.revert_transaction(t) {
                    Ok(edits) => {
                        s.sels.map_through(&edits);
                        s.sels.clip(&s.b);
                    }
                    Err(RevertError::Conflicts(_)) => assert_eq!((s.b.text(), s.b.version()), before),
                    Err(_) => {}
                }
            }
            18 => s.random_context(&mut rng),
            19 => s.b.flush_ops(),
            20 => {
                let id = s.b.state_ids().0;
                s.b.mark_saved(id);
                s.saved_text = Some(s.b.text());
            }
            21 => {
                // budget pressure now and then
                s.small_budget = rng.below(2) == 0;
                s.b.set_undo_budget(if s.small_budget { 1500 } else { 64 << 20 });
            }
            22 => {
                // undo then redo is the identity (text and selections)
                if s.b.can_undo() {
                    let t0 = s.b.text();
                    let n0 = s.b.current_undo_node();
                    let r1 = s.b.undo().unwrap();
                    let t1 = s.b.text();
                    s.b.redo().unwrap();
                    assert_eq!((s.b.text(), s.b.current_undo_node()), (t0, n0), "seed {seed}: undo+redo");
                    let r3 = s.b.undo().unwrap();
                    assert_eq!((s.b.text(), r3.selections), (t1, r1.selections), "seed {seed}: undo again");
                    let r = s.b.redo();
                    s.apply_undo(r);
                }
            }
            _ => {
                // goto somewhere and back is the identity
                let nodes = s.b.undo_nodes();
                let t = nodes[rng.below(nodes.len())];
                let (t0, n0, dirty) = (s.b.text(), s.b.current_undo_node(), s.b.is_dirty());
                s.b.goto(t).unwrap();
                s.b.goto(n0).unwrap();
                assert_eq!((s.b.text(), s.b.current_undo_node(), s.b.is_dirty()), (t0, n0, dirty), "seed {seed}: goto and back");
                s.sels.clip(&s.b);
            }
        }
        s.check(&mut rng, seed, step);
    }
    // Every version of the log can be rebuilt, from the base forwards and from the
    // current text backwards.
    s.b.flush_ops();
    let ops = s.all_ops();
    for _ in 0..8 {
        if ops.is_empty() {
            break;
        }
        let op = &ops[rng.below(ops.len())];
        let unit = OpId { replica: op.id.replica, seq: op.id.seq + rng.below(op.len as usize) as u64 };
        let f = Frontier::one(unit);
        let fwd = version_at(&s.base, &ops, &f).unwrap();
        match s.b.version_at(&f) {
            Ok(back) => assert_eq!(back, fwd, "seed {seed}: version_at"),
            Err(ferrum_text::oplog::LogError::Evicted) => {}
            Err(e) => panic!("{e:?}"),
        }
    }
    if let Ok(v) = s.b.version_at(&Frontier::empty()) {
        assert_eq!(v.to_string(), s.base);
    }
    assert_eq!(version_at(&s.base, &ops, &s.b.frontier()).unwrap().to_string(), s.b.text());
}

#[test]
fn random_sessions_keep_log_attribution_tree_and_revert_exact() {
    let n = seeds(100);
    for seed in 1..=n {
        run_seed(seed);
    }
    println!(
        "{n} seeds: reverts ok {} / no-op {} / conflict {}; restores plain {} / atomic {}",
        REVERT_OK.load(Ordering::Relaxed),
        REVERT_NOOP.load(Ordering::Relaxed),
        REVERT_CONFLICT.load(Ordering::Relaxed),
        PLAIN_RESTORES.load(Ordering::Relaxed),
        ATOMIC_RESTORES.load(Ordering::Relaxed)
    );
}

/// Seeds that once failed (beyond the default seed count), kept as regressions.
#[test]
fn random_session_regression_seeds() {
    // 215: a plain restore under a small undo budget inverted an insert whose text was
    // evicted; the Rollback delete op borrowed the missing text and was not delivered.
    run_seed(215);
}

// ------------------------------------------------------------------ focused cases

fn attr_authors(b: &Buffer) -> Vec<(String, Option<Author>)> {
    b.attribution_runs(0..b.len_bytes()).map(|(r, a)| (b.slice(r).into_owned(), a.author())).collect()
}

#[test]
fn typing_coalesces_into_runs_and_backspace_runs_go_backward() {
    let mut b = Buffer::from_str("hello\n");
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    let mut s = SelectionSet::cursor(5);
    let cfg = c::EditConfig::default();
    for ch in [" ", "w", "o", "r", "l", "d"] {
        c::insert_text(&mut b, &mut s, ch, &cfg);
    }
    assert_eq!(b.text(), "hello world\n");
    assert_eq!(b.op_log_stats().runs, 1, "typing one word = one run");
    for _ in 0..3 {
        c::backspace(&mut b, &mut s, &cfg);
    }
    b.flush_ops();
    let ops = b.ops().unwrap();
    assert_eq!(ops.len(), 2);
    assert_eq!(ops[1].kind, OpKind::Delete { pos: 8, text: "rld".into(), backward: true });
    assert_eq!(ops[1].parents, Frontier::one(ops[0].last_id()));
    // replace = delete + insert of the same group
    let s2 = SelectionSet::single(Selection::new(0, 5));
    let before = s2.clone();
    b.edit_with_selections(&[(0..5, "HEY")], EditKind::Other, &before);
    b.flush_ops();
    let ops = b.ops().unwrap();
    let n = ops.len();
    assert!(matches!(ops[n - 2].kind, OpKind::Delete { pos: 0, .. }));
    assert!(matches!(ops[n - 1].kind, OpKind::Insert { pos: 0, .. }));
    assert_eq!(ops[n - 2].group, ops[n - 1].group);
    assert_eq!(replay("hello\n", &ops).unwrap().to_string(), b.text());
}

#[test]
fn undo_and_redo_restore_attribution_not_launder_it() {
    let mut b = Buffer::from_str("fn old() {}\nold();\n");
    let g = GroupId::fresh();
    b.with_context(EditContext::new(Author::Tool(ToolKind::LspRename), g), |b| {
        b.edit(&[(3..6, "renamed"), (12..15, "renamed")]);
    });
    assert_eq!(b.text(), "fn renamed() {}\nrenamed();\n");
    assert_eq!(b.ranges_of_group(g), vec![3..10, 16..23]);
    b.edit(&[(0..0, "// x\n")]);
    assert_eq!(b.attribution_at(0).unwrap().author(), Some(Author::Human));
    b.undo();
    b.undo();
    assert_eq!(b.text(), "fn old() {}\nold();\n");
    assert!(b.ranges_of_group(g).is_empty(), "undo of the rename removes its attribution");
    assert!(attr_authors(&b).iter().all(|(_, a)| a.is_none()), "restored text is base again: {:?}", attr_authors(&b));
    b.redo();
    assert_eq!(b.ranges_of_group(g), vec![3..10, 16..23], "redo restores the tool's attribution");
    assert_eq!(b.attribution_at(4).unwrap().author(), Some(Author::Tool(ToolKind::LspRename)));
    // the undo / redo ops themselves are authored by whoever pressed them
    let ops = b.ops().unwrap();
    assert!(ops.iter().any(|o| matches!(o.origin, OpOrigin::Undo(_)) && o.author == Author::Human));
    assert!(ops.iter().any(|o| matches!(o.origin, OpOrigin::Redo(_))));
    let la = b.line_attribution(0);
    assert!(la.has_base && la.authors == vec![Author::Tool(ToolKind::LspRename)]);
}

#[test]
fn revert_group_keeps_unrelated_edits_and_refuses_dependent_ones() {
    let mut b = Buffer::from_str("let a = 1;\nlet b = 2;\n");
    let g = GroupId::fresh();
    b.with_context(EditContext::new(Author::Agent(AgentId(1)), g), |b| {
        b.edit(&[(4..5, "alpha")]);
        b.edit(&[(19..20, "beta")]);
    });
    assert_eq!(b.text(), "let alpha = 1;\nlet beta = 2;\n");
    b.edit(&[(0..0, "// top\n")]); // unrelated human edit before both
    let edits = b.revert_group(g).unwrap();
    assert_eq!(b.text(), "// top\nlet a = 1;\nlet b = 2;\n");
    assert!(!edits.is_empty());
    // the revert is undoable
    b.undo();
    assert_eq!(b.text(), "// top\nlet alpha = 1;\nlet beta = 2;\n");
    // typing inside the agent's text: conflict, nothing changes
    b.edit(&[(13..13, "X")]); // "alXpha"
    let before = (b.text(), b.version());
    match b.revert_group(g) {
        Err(RevertError::Conflicts(c)) => {
            assert_eq!(c[0].author, Author::Human);
            assert!(c[0].range.start <= 13 && c[0].range.end >= 14, "{c:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!((b.text(), b.version()), before);
}

#[test]
fn atomic_restore_drops_pending_ops_and_sink_sees_commits_once() {
    let sink = Collect::default();
    let mut b = Buffer::from_str("abc");
    b.set_op_sink(Some(Box::new(sink.clone())));
    b.edit(&[(0..0, "1")]);
    b.flush_ops();
    assert_eq!(sink.0.lock().unwrap().len(), 1);
    let cp = b.begin_atomic();
    b.edit(&[(1..1, "2")]);
    b.edit(&[(2..2, "3")]);
    b.flush_ops();
    assert_eq!(sink.0.lock().unwrap().len(), 1, "pending until committed");
    b.restore(&cp).unwrap();
    assert_eq!(b.text(), "1abc");
    assert_eq!(b.ops().unwrap().len(), 1, "rolled-back ops are gone from the log");
    let cp = b.begin_atomic();
    b.edit(&[(1..1, "Z")]);
    b.commit(&cp);
    b.flush_ops();
    let got = sink.0.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    // The dropped ops had seqs 1 and 2 (visible through frontier() while pending): they
    // are a gap now, never reused.
    assert_eq!(got[1].id.seq, 3, "seqs of dropped ops are not reused");
    assert_eq!(replay("abc", &got).unwrap().to_string(), "1Zabc");
    // a plain checkpoint over committed ops: compensated, log append-only
    let cp = b.checkpoint();
    b.edit(&[(0..1, "")]);
    b.flush_ops();
    b.restore(&cp).unwrap();
    b.flush_ops();
    let got = sink.0.lock().unwrap().clone();
    assert!(matches!(got.last().unwrap().origin, OpOrigin::Rollback(_)));
    assert_eq!(replay("abc", &got).unwrap().to_string(), b.text());
    assert_eq!(b.text(), "1Zabc");
}

#[test]
fn undo_tree_keeps_branches() {
    let mut b = Buffer::from_str("");
    b.edit(&[(0..0, "A")]);
    b.undo();
    b.edit(&[(0..0, "B")]);
    assert!(!b.can_redo());
    b.undo();
    let br = b.undo_branches();
    assert_eq!(br.len(), 2);
    assert_eq!(br[0].preview, "+A");
    assert_eq!(br[1].preview, "+B");
    assert!(br[1].marked, "redo follows the most recent branch");
    b.redo();
    assert_eq!(b.text(), "B");
    b.undo();
    b.switch_branch(0);
    assert_eq!(b.text(), "A");
    let a = b.current_undo_node();
    b.undo();
    b.redo();
    assert_eq!(b.text(), "A", "redo now follows A");
    b.goto(br[1].node);
    assert_eq!(b.text(), "B");
    b.goto(a);
    assert_eq!(b.text(), "A");
    assert_eq!(b.sibling_branches().len(), 2);
    // saved node anywhere in the tree
    let st = b.state_ids().0;
    b.mark_saved(st);
    b.goto(br[1].node);
    assert!(b.is_dirty());
    b.goto(a);
    assert!(!b.is_dirty());
}

#[test]
fn two_divergent_logs_replay_and_meet_at_their_fork() {
    let base = "shared base\n";
    let mut a = Buffer::from_str(base);
    a.edit(&[(0..0, "common ")]);
    a.flush_ops();
    let fork = a.ops().unwrap();
    // replica B starts from the same ops (as a peer would) under another replica id
    let mut b_ops = fork.clone();
    a.edit(&[(7..7, "A1 ")]);
    a.edit(&[(0..6, "")]);
    a.flush_ops();
    let a_ops = a.ops().unwrap();
    let rb = ReplicaId(0xB0B);
    let last = fork.last().unwrap().last_id();
    let b1 = Op {
        id: OpId { replica: rb, seq: 0 },
        len: 2,
        parents: Frontier::one(last),
        author: Author::Remote(rb),
        group: GroupId { replica: rb, counter: 1 },
        kind: OpKind::Insert { pos: 7, text: "B!".into() },
        origin: OpOrigin::Edit,
        time_ms: 0,
    };
    let b2 = Op {
        id: OpId { replica: rb, seq: 2 },
        len: 1,
        parents: Frontier::one(b1.last_id()),
        author: Author::Remote(rb),
        group: GroupId { replica: rb, counter: 1 },
        kind: OpKind::Delete { pos: 0, text: "c".into(), backward: false },
        origin: OpOrigin::Edit,
        time_ms: 0,
    };
    b_ops.push(b1.clone());
    b_ops.push(b2.clone());
    assert_eq!(replay(base, &a_ops).unwrap().to_string(), a.text());
    assert_eq!(replay(base, &b_ops).unwrap().to_string(), "ommon B!shared base\n");
    let g = OpGraph::new(a_ops.iter().chain(b_ops.iter()));
    let a_last = a_ops.last().unwrap().last_id();
    assert_eq!(g.common_ancestors(a_last, b2.last_id()), vec![last], "the divergence point");
    assert!(g.happened_before(last, b1.id) && g.happened_before(last, a_last));
    let conc = g.concurrent_with(b1.id);
    let a_after: Vec<_> = a_ops[fork.len()..].iter().map(|o| o.range()).collect();
    assert_eq!(conc.len(), a_after.len());
    assert!(a_after.iter().all(|r| conc.contains(r)));
    assert!(g.concurrent_with(last).is_empty());
    // any past version of either log
    for (i, op) in a_ops.iter().enumerate() {
        let v = version_at(base, &a_ops, &Frontier::one(op.last_id())).unwrap();
        assert_eq!(v.to_string(), replay(base, &a_ops[..=i]).unwrap().to_string());
        assert_eq!(a.version_at(&Frontier::one(op.last_id())).unwrap(), v);
    }
}
