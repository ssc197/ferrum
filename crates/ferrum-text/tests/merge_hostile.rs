//! Received ops are hostile input: `decode` + `apply_remote`
//! never panic, never allocate beyond a bound, and never change the buffer when they
//! refuse. Plus the targeted refusals (forged replica, mid-run and unknown parents, out
//! of bounds positions on both paths, carriage returns, partial overlaps, parents before
//! the floor, a wrong floor, a wrong snapshot tail, the graph window) and the journal
//! round trip of a shared buffer (echo runs included).
//!
//! Fuzz iterations: `FERRUM_MERGE_FUZZ` (default 2 000 000).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use ferrum_text::Buffer;
use ferrum_text::oplog::*;

struct Counting;

thread_local! {
    /// Largest single allocation (bytes) since the last reset, on this thread.
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.try_with(|p| p.set(p.get().max(l.size()))).ok();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        PEAK.try_with(|x| x.set(x.get().max(n))).ok();
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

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

const BASE: &str = "fn main() {\n    println!(\"hello\");\n}\n";

fn shared_host() -> Buffer {
    let mut h = Buffer::from_str(BASE);
    h.collab_begin().unwrap();
    h
}

fn guest_from(h: &mut Buffer) -> Buffer {
    h.collab_index();
    let (floor, fc, tail) = h.collab_tail();
    let mut g = Buffer::from_str(&h.text());
    g.collab_begin_from(floor, fc, &tail).unwrap();
    g
}

/// Valid wire ops of two guests editing concurrently (with chains, so both the fast and
/// the slow path have work), in an order where each op's parents come first.
fn corpus() -> Vec<Op> {
    let mut h = shared_host();
    let mut a = guest_from(&mut h);
    let mut b = guest_from(&mut h);
    let mut out = Vec::new();
    let mut rng = Rng(77);
    for round in 0..40 {
        for (k, g) in [&mut a, &mut b].into_iter().enumerate() {
            let len = g.len_bytes();
            let at = g.clip_offset(rng.below(len + 1));
            if rng.below(3) == 0 && len > 2 {
                let e = g.clip_offset((at + 1 + rng.below(3)).min(len));
                g.edit(&[(at..e, "")]);
            } else {
                g.edit(&[(at..at, format!("{}{round}", ["x", "yé", "zz"][k + rng.below(2)]))]);
            }
            out.extend(g.collab_take_local());
        }
    }
    out
}

/// Everything that must not change when an op is refused. (Not the walker: a refused op
/// may build it or move its prepare version, a cache of the graph.)
fn fingerprint(b: &Buffer) -> (String, u64, (u64, Option<u64>), CollabStats, usize) {
    let mut st = b.collab_stats();
    st.walker_records = 0;
    (b.text(), b.version(), b.state_ids(), st, b.committed_ops())
}

fn mutate(op: &Op, rng: &mut Rng, known: &[Op], own: ReplicaId) -> Op {
    let mut m = op.clone();
    for _ in 0..1 + rng.below(3) {
        match rng.below(14) {
            0 => {
                let p = match rng.below(4) {
                    0 => rng.below(200) as u64,
                    1 => u64::MAX - rng.below(4) as u64,
                    2 => m.pos().saturating_add(1 + rng.below(3) as u64),
                    _ => m.pos().saturating_sub(1),
                };
                match &mut m.kind {
                    OpKind::Insert { pos, .. } | OpKind::Delete { pos, .. } => *pos = p,
                }
            }
            1 => {
                let t: String = (0..rng.below(5)).map(|_| ['a', '\r', '\n', 'é', '😀'][rng.below(5)]).collect();
                match &mut m.kind {
                    OpKind::Insert { text, .. } | OpKind::Delete { text, .. } => *text = t.clone(),
                }
                if rng.below(2) == 0 {
                    m.len = t.chars().count() as u64;
                }
            }
            2 => m.len = [0, 1, m.len.saturating_add(1), m.len.saturating_sub(1), u64::MAX][rng.below(5)],
            3 => m.id.replica = [own, ReplicaId::local(), ReplicaId(0), ReplicaId(rng.next() | 1)][rng.below(4)],
            4 => m.id.seq = [0, m.id.seq.saturating_sub(1), m.id.seq.saturating_add(1), u64::MAX - 1, rng.next()][rng.below(5)],
            5 => m.parents = Frontier::empty(),
            6 => {
                // An unknown or a mid-run parent, or a known one.
                let k = &known[rng.below(known.len())];
                let id = match rng.below(3) {
                    0 => OpId { replica: k.id.replica, seq: k.id.seq },
                    1 => OpId { replica: ReplicaId(rng.next() | 1), seq: rng.below(9) as u64 },
                    _ => k.last_id(),
                };
                let mut ps = m.parents.as_slice().to_vec();
                ps.push(id);
                m.parents = Frontier::from_ids(ps);
            }
            7 => m.parents = Frontier::from_ids((0..70).map(|s| OpId { replica: ReplicaId(5), seq: s }).collect()),
            8 => {
                m.kind = match &m.kind {
                    OpKind::Insert { pos, text } => OpKind::Delete { pos: *pos, text: text.clone(), backward: rng.below(2) == 0 },
                    OpKind::Delete { pos, text, .. } => OpKind::Insert { pos: *pos, text: text.clone() },
                }
            }
            9 => m.author = Author::Agent(AgentId(rng.next())),
            10 => m.group = GroupId { replica: ReplicaId(rng.next()), counter: rng.next() },
            11 => m.origin = OpOrigin::Undo(OpRange { start: OpId { replica: ReplicaId(rng.next()), seq: 0 }, len: m.len }),
            12 => {
                // A big but bounded text.
                let t = "q".repeat(rng.below(64 << 10));
                m.len = t.chars().count() as u64;
                m.kind = OpKind::Insert { pos: m.pos(), text: t };
            }
            _ => {}
        }
    }
    m
}

#[test]
fn mutated_ops_never_panic_overallocate_or_change_a_refusing_buffer() {
    let n: u64 = std::env::var("FERRUM_MERGE_FUZZ").ok().and_then(|v| v.parse().ok()).unwrap_or(2_000_000);
    let corpus = corpus();
    let mut rng = Rng(0xDEAD_BEEF);
    let mut target = shared_host();
    let own = target.replica();
    let (mut ok, mut refused, mut undecodable) = (0u64, 0u64, 0u64);
    let mut buf = Vec::new();
    for i in 0..n {
        if i % 4096 == 0 || target.collab_stats().graph_runs > 2000 {
            target.debug_check().unwrap_or_else(|e| panic!("iteration {i}: {e}"));
            if i % 16384 == 0 || target.collab_stats().graph_runs > 2000 {
                target = shared_host();
            }
        }
        let base = &corpus[rng.below(corpus.len())];
        let op = if rng.below(4) == 0 { base.clone() } else { mutate(base, &mut rng, &corpus, own) };
        buf.clear();
        encode(&op, &mut buf);
        if rng.below(3) == 0 {
            // Raw damage too (mostly caught by the checksum).
            for _ in 0..1 + rng.below(3) {
                if buf.is_empty() {
                    break;
                }
                let k = rng.below(buf.len());
                buf[k] ^= 1 << rng.below(8);
            }
            if rng.below(4) == 0 {
                buf.truncate(rng.below(buf.len() + 1));
            }
        }
        let before = fingerprint(&target);
        PEAK.with(|p| p.set(0));
        // Half through the wire codec, half straight in (in-process callers can pass an
        // unvalidated op).
        let direct = rng.below(2) == 0;
        let decoded = if direct { Ok((op.clone(), 0)) } else { decode(&buf) };
        let res = decoded.as_ref().ok().map(|(op, _)| target.apply_remote(std::slice::from_ref(op)));
        let peak = PEAK.with(Cell::get);
        // Bound: a few times the input plus the document (both small here).
        let bound = 4 * buf.len() + 4 * target.len_bytes() + (256 << 10);
        assert!(peak <= bound, "iteration {i}: a single allocation of {peak} bytes for an input of {} bytes", buf.len());
        match res {
            None => undecodable += 1,
            Some(Ok(_)) => ok += 1,
            Some(Err(e)) => {
                refused += 1;
                assert!(!matches!(e, MergeError::Internal(_) | MergeError::Busy), "iteration {i}: {e:?} for {:?}", decoded.unwrap().0);
                assert_eq!(fingerprint(&target), before, "iteration {i}: a refused op ({e}) changed the buffer");
            }
        }
    }
    target.debug_check().unwrap();
    eprintln!("hostile ops: {n} iterations, {ok} applied (or duplicates), {refused} refused, {undecodable} not decodable");
}

fn insert(id: OpId, parents: Frontier, pos: u64, text: &str) -> Op {
    Op {
        id,
        len: text.chars().count() as u64,
        parents,
        author: Author::Human,
        group: GroupId::default(),
        kind: OpKind::Insert { pos, text: text.into() },
        origin: OpOrigin::Edit,
        time_ms: 0,
    }
}

fn delete(id: OpId, parents: Frontier, pos: u64, text: &str) -> Op {
    Op {
        id,
        len: text.chars().count() as u64,
        parents,
        author: Author::Human,
        group: GroupId::default(),
        kind: OpKind::Delete { pos, text: text.into(), backward: false },
        origin: OpOrigin::Edit,
        time_ms: 0,
    }
}

fn refuse(b: &mut Buffer, op: &Op, want: fn(&MergeError) -> bool, what: &str) {
    let before = fingerprint(b);
    let r = b.apply_remote(std::slice::from_ref(op));
    match r {
        Err(e) if want(&e) => {}
        other => panic!("{what}: {other:?}"),
    }
    assert_eq!(fingerprint(b), before, "{what}: the buffer changed");
}

#[test]
fn targeted_refusals() {
    let r7 = ReplicaId(7);
    let mut h = shared_host();
    let len = BASE.chars().count() as u64;
    let invalid = |e: &MergeError| matches!(e, MergeError::Invalid(_));
    // Forged replicas.
    let own = h.replica();
    refuse(&mut h, &insert(OpId { replica: own, seq: 99 }, Frontier::empty(), 0, "a"), invalid, "own replica");
    refuse(&mut h, &insert(OpId { replica: ReplicaId::local(), seq: 0 }, Frontier::empty(), 0, "a"), invalid, "process replica");
    refuse(&mut h, &insert(OpId { replica: ReplicaId(0), seq: 0 }, Frontier::empty(), 0, "a"), invalid, "replica 0");
    // Carriage return, out of bounds on the fast path.
    refuse(&mut h, &insert(OpId { replica: r7, seq: 0 }, Frontier::empty(), 0, "a\r\n"), invalid, "CR");
    refuse(&mut h, &insert(OpId { replica: r7, seq: 0 }, Frontier::empty(), len + 1, "a"), invalid, "insert past the end");
    refuse(&mut h, &delete(OpId { replica: r7, seq: 0 }, Frontier::empty(), len - 1, "ab"), invalid, "delete past the end");
    // A valid run, then parents naming its middle, and unknown parents.
    let run = insert(OpId { replica: r7, seq: 0 }, Frontier::empty(), 0, "abc");
    h.apply_remote(std::slice::from_ref(&run)).unwrap();
    refuse(&mut h, &insert(OpId { replica: r7, seq: 3 }, Frontier::one(OpId { replica: r7, seq: 1 }), 0, "x"), invalid, "mid-run parent");
    refuse(
        &mut h,
        &insert(OpId { replica: r7, seq: 3 }, Frontier::one(OpId { replica: ReplicaId(8), seq: 0 }), 0, "x"),
        |e| matches!(e, MergeError::MissingParents(_)),
        "unknown parent",
    );
    // Duplicates are skipped; a partial overlap is refused.
    let before = fingerprint(&h);
    assert_eq!(h.apply_remote(std::slice::from_ref(&run)).unwrap(), vec![]);
    assert_eq!(fingerprint(&h), before, "a duplicate changes nothing");
    refuse(&mut h, &insert(OpId { replica: r7, seq: 1 }, Frontier::one(OpId { replica: r7, seq: 2 }), 0, "xy"), invalid, "partial overlap");
    // Slow path: a concurrent op beyond the end of ITS version (the base), within the
    // current document.
    let local = h.text().len();
    h.edit(&[(local..local, "LOCAL")]);
    h.collab_index();
    refuse(&mut h, &insert(OpId { replica: ReplicaId(9), seq: 0 }, Frontier::empty(), len + 2, "q"), invalid, "slow path past its version");
    refuse(&mut h, &delete(OpId { replica: ReplicaId(9), seq: 0 }, Frontier::empty(), len, "qq"), invalid, "slow path delete past its version");
    // The graph frontier stays what the honest ops made it.
    h.apply_remote(&[insert(OpId { replica: ReplicaId(9), seq: 0 }, Frontier::empty(), len, "!")]).unwrap();
    h.debug_check().unwrap();

    // Floors: a floor that is not a critical version is refused; parents before the
    // floor are refused afterwards.
    let mut h = shared_host();
    let a = insert(OpId { replica: r7, seq: 0 }, Frontier::empty(), 0, "a");
    let b = insert(OpId { replica: ReplicaId(8), seq: 0 }, Frontier::empty(), 0, "b");
    h.apply_remote(&[a.clone(), b.clone()]).unwrap();
    // `a` and `b` are concurrent: neither is a floor.
    assert!(matches!(h.collab_set_floor(a.last_id()), Err(MergeError::Invalid(_))));
    let c = insert(OpId { replica: r7, seq: 1 }, Frontier::from_ids(vec![a.last_id(), b.last_id()]), 0, "c");
    h.apply_remote(std::slice::from_ref(&c)).unwrap();
    h.collab_set_floor(c.last_id()).unwrap();
    assert_eq!(h.collab_stats().graph_runs, 0);
    refuse(&mut h, &insert(OpId { replica: ReplicaId(8), seq: 1 }, Frontier::one(b.last_id()), 0, "x"), invalid, "parent before the floor");
    refuse(&mut h, &insert(OpId { replica: ReplicaId(9), seq: 0 }, Frontier::empty(), 0, "x"), invalid, "base parents after a floor");
    h.apply_remote(&[insert(OpId { replica: ReplicaId(9), seq: 0 }, Frontier::one(c.last_id()), 0, "ok")]).unwrap();
    h.debug_check().unwrap();

    // A snapshot whose tail does not give its text is refused.
    let mut h = shared_host();
    h.apply_remote(std::slice::from_ref(&a)).unwrap();
    h.collab_index();
    let (floor, fc, tail) = h.collab_tail();
    let mut g = Buffer::from_str(&h.text());
    assert!(matches!(g.collab_begin_from(floor, fc + 1, &tail), Err(MergeError::Invalid(_))));
    assert!(!g.is_shared());
    let mut g = Buffer::from_str(BASE);
    assert!(matches!(g.collab_begin_from(floor, fc, &tail), Err(MergeError::Invalid(_))));
    let mut g = Buffer::from_str(&h.text());
    g.collab_begin_from(floor, fc, &tail).unwrap();
}

#[test]
fn the_graph_window_is_bounded() {
    let mut h = shared_host();
    let r = ReplicaId(7);
    let mut parents = Frontier::empty();
    let batch: Vec<Op> = (0..GRAPH_MAX_RUNS as u64)
        .map(|s| {
            let op = insert(OpId { replica: r, seq: s }, parents.clone(), 0, "x");
            parents = Frontier::one(op.last_id());
            op
        })
        .collect();
    h.apply_remote(&batch).unwrap();
    let before = fingerprint(&h);
    let next = insert(OpId { replica: r, seq: GRAPH_MAX_RUNS as u64 }, parents, 0, "y");
    assert_eq!(h.apply_remote(&[next]), Err(MergeError::Window));
    assert_eq!(fingerprint(&h), before);
}

#[test]
fn journal_of_a_shared_buffer_recovers_its_text() {
    let mut h = Buffer::from_str(BASE);
    let mut hd = JournalHeader::new(h.document_id(), h.replica(), h.rope(), BaseSource::Disk);
    hd.disk = Some(DiskIdentity::of_bytes(BASE.as_bytes()));
    hd.path = "/work/main.rs".into();
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&hd, &mut file).unwrap();
    // The journal pulls from the document's open on (as the app's does).
    assert_eq!(h.take_committed().count(), 0);
    h.collab_begin().unwrap();
    let mut g = guest_from(&mut h);
    let mut sent = h.collab_index();
    let mut rng = Rng(5);
    for step in 0..200 {
        let (b, who) = if rng.below(2) == 0 { (&mut h, "host") } else { (&mut g, "guest") };
        let at = b.clip_offset(rng.below(b.len_bytes() + 1));
        match rng.below(5) {
            0 if b.len_bytes() > 3 => {
                let e = b.clip_offset((at + 2).min(b.len_bytes()));
                b.edit(&[(at..e, "")]);
            }
            1 if who == "host" => {
                b.undo();
            }
            _ => {
                b.edit(&[(at..at, format!("<{step}>"))]);
            }
        }
        if rng.below(3) == 0 {
            let ops = g.collab_take_local();
            h.apply_remote(&ops).unwrap();
            let n = h.collab_index();
            let rep = g.replica();
            let back: Vec<Op> = h.collab_ops_since(sent).unwrap().into_iter().filter(|o| o.id.replica != rep).collect();
            g.apply_remote(&back).unwrap();
            sent = n;
        }
        // The journal's flush: every committed op (echo runs included), then a checkpoint.
        let mut n = 0;
        for op in h.take_committed() {
            w.write_op(&op.unwrap(), &mut file).unwrap();
            n += 1;
        }
        if n > 0 {
            let t = h.text();
            w.write_checkpoint(&h.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut file).unwrap();
        }
    }
    let ops = g.collab_take_local();
    h.apply_remote(&ops).unwrap();
    for op in h.take_committed() {
        w.write_op(&op.unwrap(), &mut file).unwrap();
    }
    let t = h.text();
    w.write_checkpoint(&h.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut file).unwrap();
    let echo = h.ranges_of_author(Author::Remote(g.replica()));
    assert!(!echo.is_empty(), "the journal holds echo runs");
    let r = recover(&file[..], Some(BASE.as_bytes()));
    assert_eq!(r.status, RecoveryStatus::Exact, "{:?}", r.status);
    assert_eq!(r.text.as_deref(), Some(t.as_str()));
}

/// In a shared buffer a paste over 4 MiB is sealed into runs of at most

/// 4 MiB in the log itself, so every replica's graph has the same run boundaries as the
/// wire ops (no op of another replica can then name a unit inside a split run), and the
/// guest integrates them with an undo that still removes the whole paste.
#[test]
fn a_big_paste_in_a_shared_buffer_is_sealed_at_4_mib() {
    let mut h = shared_host();
    let mut g = guest_from(&mut h);
    let paste: String = "é123456789".repeat((9 << 20) / 11);
    let end = g.len_bytes();
    g.edit(&[(end..end, paste.clone())]);
    let ops = g.collab_take_local();
    assert_eq!(ops.len(), 3, "{:?}", ops.iter().map(|o| o.text().len()).collect::<Vec<_>>());
    assert!(ops.iter().all(|o| o.text().len() <= 4 << 20));
    assert_eq!(ops.iter().map(|o| o.text().len()).sum::<usize>(), paste.len());
    h.apply_remote(&ops).unwrap();
    assert_eq!(h.text(), g.text());
    g.undo();
    assert_eq!(g.text(), BASE);
}
