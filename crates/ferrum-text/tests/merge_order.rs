//! Order independence of the insert-ordering rule,
//! tested on the rule itself: the reference implementation (`merge_ref`, per unit, no
//! runs) applied to the same event graph in 16 random topological orders must give the
//! same sequence of chars (tombstones included) every time.
//!
//! Graphs: up to 5 replicas over a short base text, inserting 1-3 chars at the same and
//! at adjacent positions (hot spots shared by all replicas), deleting forward and
//! backward, and merging each other's ops at random points.
//! Seeds: `FERRUM_MERGE_ORDER_SEEDS` (default 5 000).

mod merge_ref;

use ferrum_text::oplog::{Author, Frontier, GroupId, Op, OpId, OpKind, OpOrigin, ReplicaId};
use merge_ref::{RefDoc, random_topo_order};
use std::collections::HashSet;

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

fn seeds(var: &str, default: u64) -> u64 {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

struct Rep {
    id: u64,
    next_seq: u64,
    /// Known ops (indices into the global list), in arrival order (topological).
    known: Vec<usize>,
}

fn heads(ops: &[Op], known: &[usize]) -> Frontier {
    let named: HashSet<OpId> = known.iter().flat_map(|&i| ops[i].parents.as_slice().iter().copied()).collect();
    Frontier::from_ids(known.iter().map(|&i| ops[i].last_id()).filter(|id| !named.contains(id)).collect())
}

fn text_of(base: &str, ops: &[Op], known: &[usize]) -> String {
    let mut d = RefDoc::new(base, ops);
    for &i in known {
        d.apply(i).expect("generated graph applies");
    }
    d.text()
}

/// A random event graph (ops in a topological order).
fn gen_graph(rng: &mut Rng, base: &str) -> Vec<Op> {
    let n_reps = 2 + rng.below(4);
    let mut reps: Vec<Rep> = (0..n_reps).map(|r| Rep { id: 10 + r as u64, next_seq: rng.below(3) as u64, known: Vec::new() }).collect();
    let mut ops: Vec<Op> = Vec::new();
    let steps = 4 + rng.below(14);
    let mut hot: Vec<usize> = vec![0, base.chars().count() / 2];
    for _ in 0..steps {
        let r = rng.below(n_reps);
        if rng.below(4) == 0 && n_reps > 1 {
            // Merge another replica's knowledge (its order is topological).
            let o = (r + 1 + rng.below(n_reps - 1)) % n_reps;
            let have: HashSet<usize> = reps[r].known.iter().copied().collect();
            let add: Vec<usize> = reps[o].known.iter().copied().filter(|i| !have.contains(i)).collect();
            reps[r].known.extend(add);
            continue;
        }
        let text = text_of(base, &ops, &reps[r].known);
        let len = text.chars().count();
        let parents = heads(&ops, &reps[r].known);
        let seq = reps[r].next_seq;
        let kind = if len == 0 || rng.below(3) != 0 {
            let pos = match rng.below(4) {
                0 | 1 => hot[rng.below(hot.len())].min(len),
                2 => (hot[rng.below(hot.len())] + 1).min(len),
                _ => rng.below(len + 1),
            };
            hot.push(pos);
            let n = 1 + rng.below(3);
            let s: String = (0..n).map(|_| (b'a' + rng.below(26) as u8) as char).collect();
            OpKind::Insert { pos: pos as u64, text: s }
        } else {
            let pos = rng.below(len);
            let n = 1 + rng.below((len - pos).min(3));
            let removed: String = text.chars().skip(pos).take(n).collect();
            OpKind::Delete { pos: pos as u64, text: removed, backward: rng.below(2) == 0 }
        };
        let n = match &kind {
            OpKind::Insert { text, .. } | OpKind::Delete { text, .. } => text.chars().count() as u64,
        };
        let op = Op {
            id: OpId { replica: ReplicaId(reps[r].id), seq },
            len: n,
            parents,
            author: Author::Human,
            group: GroupId::default(),
            kind,
            origin: OpOrigin::Edit,
            time_ms: 0,
        };
        op.validate().expect("generated op is valid");
        reps[r].next_seq = seq + n + rng.below(2) as u64;
        ops.push(op);
        reps[r].known.push(ops.len() - 1);
    }
    ops
}

#[test]
fn insert_ordering_rule_is_order_independent() {
    let n = seeds("FERRUM_MERGE_ORDER_SEEDS", 5000);
    let mut max_ops = 0;
    let mut concurrent_graphs = 0;
    for seed in 1..=n {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let base = ["", "x", "abcdef", "hello world"][rng.below(4)];
        let ops = gen_graph(&mut rng, base);
        max_ops = max_ops.max(ops.len());
        if ops.iter().filter(|o| o.parents.len() > 1).count() > 0 {
            concurrent_graphs += 1;
        }
        let mut first: Option<(Vec<merge_ref::Cid>, Vec<usize>)> = None;
        for _ in 0..16 {
            let order = random_topo_order(&ops, |k| rng.below(k));
            let mut d = RefDoc::new(base, &ops);
            for &i in &order {
                d.apply(i).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
            }
            let seq = d.sequence();
            match &first {
                None => first = Some((seq, order)),
                Some((s0, o0)) => {
                    if *s0 != seq {
                        panic!(
                            "seed {seed}: the sequence depends on the order\n base {base:?}\n ops {:#?}\n order {o0:?} -> {s0:?}\n order {order:?} -> {seq:?}",
                            ops
                        );
                    }
                }
            }
        }
    }
    eprintln!("order independence: {n} seeds, up to {max_ops} ops per graph, {concurrent_graphs} graphs with merges");
}

/// Typing of one word by one replica, each char its own op: forward (each char after the
/// previous one) or backward (each char before the previous one, the word read left to
/// right at the end).
fn type_word(replica: u64, word: &str, at: u64, backward: bool, start: Frontier) -> Vec<Op> {
    let chars: Vec<char> = word.chars().collect();
    let mut out: Vec<Op> = Vec::new();
    let mut parents = start;
    let order: Vec<usize> = if backward { (0..chars.len()).rev().collect() } else { (0..chars.len()).collect() };
    for (k, &ci) in order.iter().enumerate() {
        let pos = if backward { at } else { at + k as u64 };
        let op = Op {
            id: OpId { replica: ReplicaId(replica), seq: k as u64 },
            len: 1,
            parents: parents.clone(),
            author: Author::Human,
            group: GroupId::default(),
            kind: OpKind::Insert { pos, text: chars[ci].to_string() },
            origin: OpOrigin::Edit,
            time_ms: 0,
        };
        parents = Frontier::one(op.last_id());
        out.push(op);
    }
    out
}

/// Two or three replicas type words concurrently at the same place, each direction
/// forward or backward: in every application order the result holds each word whole.
/// (The order-independence test cannot tell the rule of 5.5 from its mirror image, which
/// starts scanning on `or > idx(right)`: both converge, but the mirror interleaves
/// backward typing. This test does.)
#[test]
fn concurrent_words_never_interleave() {
    let base = "[]";
    for dirs in 0..8u32 {
        for n in [2usize, 3] {
            let words = ["hello", "WORLD", "12345"];
            let mut ops = Vec::new();
            for (r, w) in words.iter().take(n).enumerate() {
                ops.extend(type_word(20 + r as u64, w, 1, dirs >> r & 1 == 1, Frontier::empty()));
            }
            let mut rng = Rng(0x1234_5678 + dirs as u64 * 7 + n as u64);
            for _ in 0..32 {
                let order = random_topo_order(&ops, |k| rng.below(k));
                let mut d = RefDoc::new(base, &ops);
                for &i in &order {
                    d.apply(i).unwrap();
                }
                let t = d.text();
                for w in words.iter().take(n) {
                    assert!(t.contains(w), "directions {dirs:03b}, {n} words: {t:?} interleaves {w:?}");
                }
                assert!(t.starts_with('[') && t.ends_with(']'), "{t:?}");
            }
        }
    }
}
