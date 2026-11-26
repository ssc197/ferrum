//! Each test is named `fNN_...` after its
//! finding and failed before the fix.

use ferrum_text::oplog::*;
use ferrum_text::*;

/// Restoring a checkpoint removes nodes without compacting the lazily
/// cleaned eviction heap, so `debug_check` reported a false "alive count" error.
#[test]
fn restore_after_many_branches_keeps_invariants() {
    let mut b = Buffer::from_str("abc");
    b.edit(&[(0..0, "x")]);
    let cp = b.checkpoint();
    // Every edit + undo pair leaves one off-path leaf in the eviction heap.
    for i in 0..200 {
        b.break_undo_group();
        b.edit(&[(1..1, format!("{i}"))]);
        b.undo();
    }
    b.debug_check().unwrap();
    b.restore(&cp).unwrap();
    assert_eq!(b.text(), "xabc");
    b.debug_check().unwrap();
    // The heap still works: further branches and evictions stay consistent.
    for i in 0..50 {
        b.break_undo_group();
        b.edit(&[(0..0, format!("{i}"))]);
        b.undo();
    }
    b.set_undo_budget(1);
    b.debug_check().unwrap();
}

/// `attribution_runs` merged segments of one run whose units are not
/// consecutive and reported them with the first id, so per-char ids computed by offset
/// were wrong.
#[test]
fn attribution_runs_ids_match_per_char_attribution() {
    let mut b = Buffer::from_str("");
    let mut s = SelectionSet::cursor(0);
    let cfg = commands::EditConfig::default();
    // One run: "abcdef" typed char by char.
    for c in "abcdef".chars() {
        commands::insert_text(&mut b, &mut s, &c.to_string(), &cfg);
    }
    let first = b.attribution_at(0).unwrap().op().unwrap();
    assert_eq!(b.attribution_at(5).unwrap().op().unwrap().seq, first.seq + 5, "typed as one run");
    // Delete "cd": "ab" and "ef" are now adjacent chars of the same run, units 0-1 and 4-5.
    b.edit(&[(2..4, "")]);
    assert_eq!(b.text(), "abef");
    let runs: Vec<_> = b.attribution_runs(0..b.len_bytes()).collect();
    for (range, a) in &runs {
        let AttrSource::Op { id, .. } = a else { panic!("not an op: {a:?}") };
        for (k, off) in range.clone().enumerate() {
            let Some(AttrSource::Op { id: at, .. }) = b.attribution_at(off) else { panic!("no attribution at {off}") };
            assert_eq!(at.seq, id.seq + k as u64, "offset {off} in {range:?}");
        }
    }
    assert_eq!(runs.len(), 2, "{runs:?}");
}

/// `groups()` was O(runs x groups) (22 s at 290k runs) and is polled by the
/// app for every document. It now reads an index maintained on push and truncation.
#[test]
fn group_index_is_incremental_and_survives_truncation() {
    let mut b = Buffer::from_str("");
    let mut expect = Vec::new();
    for i in 0..3000 {
        let g = GroupId::fresh();
        let author = if i % 3 == 0 { Author::Human } else { Author::Tool(ToolKind::LspFormat) };
        b.with_context(EditContext::new(author, g), |b| {
            let end = b.len_bytes();
            b.edit(&[(end..end, "x")]);
        });
        expect.push((g, author));
    }
    let t = std::time::Instant::now();
    for _ in 0..100 {
        assert_eq!(b.groups().len(), 3000);
    }
    assert!(t.elapsed().as_millis() < 500, "100 x groups() over 3000 groups took {:?}", t.elapsed());
    assert_eq!(b.groups(), expect);
    assert!(b.has_group(expect[1234].0));
    b.debug_check().unwrap();

    // An atomic edit adds new groups and an existing one; restoring truncates them away.
    let cp = b.begin_atomic();
    let (g_new, g_old) = (GroupId::fresh(), expect[5].0);
    for g in [g_new, g_old, g_new] {
        b.with_context(EditContext::new(Author::Human, g), |b| b.edit(&[(0..0, "y")]));
    }
    b.debug_check().unwrap();
    assert!(b.has_group(g_new));
    assert_eq!(b.groups().last().unwrap().0, g_new);
    b.restore(&cp).unwrap();
    b.debug_check().unwrap();
    assert!(!b.has_group(g_new));
    assert_eq!(b.groups(), expect);
}

/// `frontier()` and `attribution_at()` expose pending ids (including the open
/// run), and restoring a checkpoint truncated the log and REUSED those seqs for later,
/// different ops. Seqs are now never reused.
#[test]
fn restore_never_reuses_exposed_seqs() {
    use std::collections::HashMap;
    let cfg = commands::EditConfig::default();
    for atomic in [false, true] {
        let mut b = Buffer::from_str("");
        let mut s = SelectionSet::cursor(0);
        // ids seen so far -> the char they named
        let mut seen: HashMap<OpId, char> = HashMap::new();
        let record = |b: &Buffer, seen: &mut HashMap<OpId, char>| {
            for (off, ch) in b.text().char_indices() {
                if let Some(id) = b.attribution_at(off).and_then(|a| a.op()) {
                    let prev = *seen.entry(id).or_insert(ch);
                    assert_eq!(prev, ch, "id {id:?} reused (atomic: {atomic})");
                }
            }
            for id in b.frontier().as_slice() {
                seen.entry(*id).or_insert('?');
            }
        };
        for round in 0..5 {
            let cp = if atomic { b.begin_atomic() } else { b.checkpoint() };
            for c in ['p', 'q', 'r'] {
                let c = char::from_u32(c as u32 + round).unwrap();
                commands::insert_text(&mut b, &mut s, &c.to_string(), &cfg);
                record(&b, &mut seen);
            }
            let f = b.frontier();
            b.restore(&cp).unwrap();
            b.debug_check().unwrap();
            // The id the frontier named is gone for good.
            assert!(f.as_slice().iter().all(|id| b.attribution_runs(0..b.len_bytes()).all(|(_, a)| a.op() != Some(*id))));
            s = SelectionSet::cursor(b.len_bytes());
            for c in ['x', 'y'] {
                let c = char::from_u32(c as u32 - round).unwrap();
                commands::insert_text(&mut b, &mut s, &c.to_string(), &cfg);
                record(&b, &mut seen);
            }
            let next = b.frontier();
            assert!(next.as_slice().iter().all(|id| !f.as_slice().contains(id)), "frontier id reused (atomic: {atomic})");
        }
    }
}

/// When text recorded since a plain checkpoint had been evicted, `restore`
/// fell back to one replacement authored by the current context, so restored Base /
/// other-author text became a "Human rollback" op outside every revert closure. It now
/// refuses with `HistoryChanged` and changes nothing.
#[test]
fn restore_refuses_when_history_text_was_evicted() {
    let mut b = Buffer::from_str("hello world");
    let cp = b.checkpoint();
    b.edit(&[(6..11, "")]); // delete "world": a delete run whose text restore needs
    b.undo();
    b.break_undo_group();
    b.edit(&[(0..5, "")]); // new branch deleting "hello": the first delete's node is an off-path leaf
    // Evict just that leaf (its text goes with it); the nodes before `cp` survive.
    let mut budget = b.history_bytes();
    while b.op_log_stats().evicted_runs == 0 && budget > 0 {
        budget -= 1;
        b.set_undo_budget(budget);
    }
    assert!(b.op_log_stats().evicted_runs > 0, "test setup: nothing evicted");
    let before = (b.text(), b.version(), b.ops().map(|o| o.len()));
    let r = b.restore(&cp);
    let after = (b.text(), b.version(), b.ops().map(|o| o.len()));
    match r {
        Err(RestoreError::HistoryChanged) => assert_eq!(after, before, "a refused restore changes nothing"),
        Ok(_) => {
            // Acceptable only if the restore was exact: every char attributed as at `cp`.
            assert_eq!(b.text(), "hello world");
            assert!(
                b.attribution_runs(0..b.len_bytes()).all(|(_, a)| a == AttrSource::Base),
                "restore re-attributed base text: {:?}",
                b.attribution_runs(0..b.len_bytes()).collect::<Vec<_>>()
            );
        }
        Err(e) => panic!("{e:?}"),
    }
    b.debug_check().unwrap();
}

#[derive(Clone, Default)]
struct Collect(std::sync::Arc<std::sync::Mutex<Vec<Op>>>);

impl OpSink for Collect {
    fn committed(&mut self, _doc: DocKey, ops: &[Op]) {
        self.0.lock().unwrap().extend_from_slice(ops);
    }
}

/// Evict until at least one run's text is gone (the least recently visited off-path
/// leaf goes first).
fn evict_one_leaf(b: &mut Buffer) {
    let mut budget = b.history_bytes();
    while b.op_log_stats().evicted_runs == 0 && budget > 0 {
        budget -= 1;
        b.set_undo_budget(budget);
    }
    assert!(b.op_log_stats().evicted_runs > 0, "test setup: nothing evicted");
}

/// Finding 4a: undo / redo / rollback ops store their text as a reference to the run
/// they invert; evicting that run used to dangle the reference. Keeping
/// the text for the undo op instead made every undone text immortal, so the retention
/// rule now is that op text lives only while an undo node that can still be reached
/// needs it (or a consumer has not received it): after the eviction the log is
/// consistent, versions after the eviction are exact, and `version_at` of a frontier
/// before the evicted edit honestly reports `Evicted` instead of keeping the text.
#[test]
fn f04a_evicting_an_undone_branch_keeps_the_undo_ops_text() {
    let mut b = Buffer::from_str("base\n");
    let cfg = commands::EditConfig::default();
    let mut s = SelectionSet::cursor(5);
    let f0 = b.frontier();
    for c in ["a", "b", "c"] {
        commands::insert_text(&mut b, &mut s, c, &cfg);
    }
    b.undo(); // a delete op whose text is the insert's text
    b.break_undo_group();
    b.edit(&[(0..0, "x")]); // new branch: the "abc" node is an off-path leaf
    let f1 = b.frontier();
    evict_one_leaf(&mut b);
    b.debug_check().unwrap();
    assert_eq!(b.text(), "xbase\n");
    assert_eq!(b.version_at(&f1).unwrap().to_string(), "xbase\n");
    assert_eq!(b.version_at(&f0).map(|r| r.to_string()), Err(LogError::Evicted), "version_at the base after eviction");
    assert_eq!(b.op_log_stats().text_bytes, 1, "only the live node's text (\"x\") is kept");
}

/// Finding 4b: begin_atomic -> undo -> clear_history -> commit: clear_history evicted
/// the undone run's text, so the pending undo op had no text and was silently not
/// delivered (replay of the delivered ops no longer matched the buffer).
#[test]
fn f04b_pending_undo_op_survives_clear_history() {
    let sink = Collect::default();
    let mut b = Buffer::from_str("base\n");
    b.set_op_sink(Some(Box::new(sink.clone())));
    b.edit(&[(0..0, "hello ")]);
    b.flush_ops();
    let cp = b.begin_atomic();
    b.undo();
    b.clear_history();
    b.commit(&cp);
    b.flush_ops();
    b.debug_check().unwrap();
    let got = sink.0.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(replay("base\n", &got).unwrap().to_string(), b.text());
}

fn agent(n: u64) -> Author {
    Author::Agent(AgentId(n))
}

/// Dropping delete + re-insert pairs made "revert the agent's group" a no-op
/// that logged nothing, so reverting the human's undo group afterwards silently deleted
/// the restored text again.
#[test]
fn noop_revert_is_logged_so_later_reverts_see_it() {
    let mut b = Buffer::from_str("keep THIS text\n");
    let g = GroupId::fresh();
    b.with_context(EditContext::new(agent(1), g), |b| b.edit(&[(5..10, "")]));
    assert_eq!(b.text(), "keep text\n");
    let h = GroupId::fresh();
    b.with_context(EditContext::new(Author::Human, h), |b| b.undo());
    assert_eq!(b.text(), "keep THIS text\n");
    // Reverting the agent's group: its delete was already undone, the text stays.
    b.revert_group(g).unwrap();
    assert_eq!(b.text(), "keep THIS text\n");
    // The human's undo is part of what was just reverted: reverting it must not
    // delete "THIS " behind the user's back.
    match b.revert_group(h) {
        Ok(_) => assert_eq!(b.text(), "keep THIS text\n", "revert of the undo group deleted text"),
        Err(RevertError::Conflicts(_)) => assert_eq!(b.text(), "keep THIS text\n"),
        Err(e) => panic!("{e:?}"),
    }
    b.debug_check().unwrap();
}

/// The outcome depended on run coalescing: two backspaces across a group's
/// deletion point conflicted as one coalesced run and succeeded as two runs.
#[test]
fn revert_does_not_depend_on_coalescing() {
    let cfg = commands::EditConfig::default();
    let mut results = Vec::new();
    for coalesce in [true, false] {
        let mut b = Buffer::from_str("abXYcd\n");
        b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
        let g = GroupId::fresh();
        b.with_context(EditContext::new(agent(1), g), |b| b.edit(&[(2..4, "")]));
        assert_eq!(b.text(), "abcd\n");
        // Backspace "c", then "b": the deletion point of "XY" lies between them.
        let mut s = SelectionSet::cursor(3);
        commands::backspace(&mut b, &mut s, &cfg);
        if !coalesce {
            b.break_undo_group();
        }
        commands::backspace(&mut b, &mut s, &cfg);
        assert_eq!(b.text(), "ad\n");
        let runs = b.op_log_stats().runs;
        results.push((runs, b.revert_group(g).map(|_| b.text())));
    }
    assert_ne!(results[0].0, results[1].0, "setup: one run vs two runs");
    assert_eq!(results[0].1, results[1].1, "coalescing changed the revert: {results:?}");
    assert_eq!(results[0].1, Ok("aXYd\n".to_string()));
}

/// Typing immediately before a group's replacement conflicted, typing
/// immediately after it succeeded.
#[test]
fn typing_on_either_side_of_a_replacement_reverts() {
    for (at, expect) in [(4, "let self.foo = 1;\n"), (7, "let fooself. = 1;\n")] {
        let mut b = Buffer::from_str("let foo = 1;\n");
        let g = GroupId::fresh();
        b.with_context(EditContext::new(Author::Tool(ToolKind::LspRename), g), |b| b.edit(&[(4..7, "bar")]));
        assert_eq!(b.text(), "let bar = 1;\n");
        b.edit(&[(at..at, "self.")]);
        match b.revert_group(g) {
            Ok(_) => assert_eq!(b.text(), expect, "typing at {at}"),
            Err(e) => panic!("typing at {at}: {e:?}"),
        }
        b.debug_check().unwrap();
    }
    // Typing at a bare deletion point (no replacement text next to it) stays a conflict.
    let mut b = Buffer::from_str("a foo b\n");
    let g = GroupId::fresh();
    b.with_context(EditContext::new(agent(1), g), |b| b.edit(&[(2..5, "")]));
    b.edit(&[(2..2, "bar")]);
    assert!(matches!(b.revert_group(g), Err(RevertError::Conflicts(_))));
}

/// Revert replayed the later ops on a flat span list (linear search + Vec
/// insert per op): 1.4 s (release) for a 2000-replacement group after 29k later edits,
/// 117 s after 290k (tests/oplog_bench.rs `revert_cost_after_many_later_runs`). Now an implicit treap with periodic compaction: O(later ops · log n).
#[test]
fn revert_cost_is_not_quadratic_in_later_ops() {
    // Load-independent: the cost is compared between two sizes of the same scenario (a
    // ratio), each the minimum of several runs (load only ever adds time). Quadratic
    // growth would multiply the cost of 4x the later ops by ~16, the treap by ~4-5; the
    // bound sits between at 9.
    fn revert_cost(later: usize) -> std::time::Duration {
        let line = "let value = compute(x);\n";
        let mut b = Buffer::from_str(&line.repeat(2_000));
        let g = GroupId::fresh();
        b.with_context(EditContext::new(Author::Agent(AgentId(1)), g), |b| {
            let edits: Vec<_> = (0..1_000).map(|i| (i * line.len() * 2 + 4..i * line.len() * 2 + 9, "VALUE")).collect();
            b.edit(&edits);
        });
        let n = b.len_bytes();
        let mut x: u64 = 99;
        for _ in 0..later {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let at = b.clip_offset((x % n as u64) as usize);
            b.edit(&[(at..at, "q")]);
        }
        // (No debug_check here: History::check is O(nodes x depth), ~10 s at 60k nodes.)
        let t = std::time::Instant::now();
        let _ = b.revert_group(g);
        t.elapsed()
    }
    let best = |later: usize| (0..3).map(|_| revert_cost(later)).min().unwrap();
    let (small, large) = (best(15_000), best(60_000));
    let ratio = large.as_secs_f64() / small.as_secs_f64().max(1e-4);
    eprintln!("revert after 15k later runs {small:?}, after 60k {large:?}: ratio {ratio:.2} (4x the ops; quadratic ~16, treap ~4-5)");
    assert!(ratio < 9.0, "revert cost grew {ratio:.1}x for 4x the later ops ({small:?} -> {large:?}): not O(later ops * log n)");
}

#[derive(Clone, Default)]
struct Calls(std::sync::Arc<std::sync::Mutex<Vec<usize>>>, std::sync::Arc<std::sync::atomic::AtomicBool>);

impl OpSink for Calls {
    fn committed(&mut self, _doc: DocKey, ops: &[Op]) {
        self.0.lock().unwrap().push(ops.len());
        if self.1.swap(false, std::sync::atomic::Ordering::SeqCst) {
            panic!("sink fails once");
        }
    }
}

/// The sink ran on the editing thread at every seal (with a String copy per
/// op), and a panicking sink left the cursor unchanged so its ops came again. Now:
/// batches only at flush_ops / commit, at-most-once, and a borrowed pull API.
#[test]
fn sink_batches_at_flush_points_and_never_redelivers() {
    let calls = Calls::default();
    let mut b = Buffer::from_str("");
    b.set_op_sink(Some(Box::new(calls.clone())));
    let mut s = SelectionSet::cursor(0);
    let cfg = commands::EditConfig::default();
    for i in 0..50 {
        b.break_undo_group(); // every keystroke its own transaction: a seal each time
        commands::insert_text(&mut b, &mut s, if i % 2 == 0 { "a" } else { "b" }, &cfg);
    }
    assert!(b.committed_ops() >= 49);
    assert!(calls.0.lock().unwrap().is_empty(), "sink called while typing: {:?}", calls.0.lock().unwrap());
    b.flush_ops();
    assert_eq!(*calls.0.lock().unwrap(), vec![50], "one batch with every op");
    // A sink that panics loses that batch; the next flush delivers only newer ops.
    b.edit(&[(0..0, "x")]);
    calls.1.store(true, std::sync::atomic::Ordering::SeqCst);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| b.flush_ops()));
    assert!(r.is_err());
    b.edit(&[(0..0, "y")]);
    b.flush_ops();
    assert_eq!(*calls.0.lock().unwrap(), vec![50, 1, 1], "nothing delivered twice");
}

/// The pull API and delivery vs eviction: `take_committed` borrows the ops (no
/// copy until encoded) and shares the cursor; text of undelivered ops survives the undo
/// budget until it is handed out.
#[test]
fn take_committed_borrows_and_keeps_undelivered_text() {
    let mut b = Buffer::from_str("base\n");
    let _ = b.take_committed().count(); // start pulling
    for i in 0..20 {
        b.break_undo_group();
        b.edit(&[(0..4, format!("w{i:02}x"))]);
    }
    b.set_undo_budget(1); // evicts history text, but these ops were not handed out yet
    let all = b.ops_from(0).expect("undelivered ops keep their text");
    let got: Vec<OpRef<'_>> = b.take_committed().collect::<Result<_, _>>().unwrap();
    assert_eq!(got.len(), all.len());
    for (r, op) in got.iter().zip(&all) {
        assert_eq!(&r.to_op(), op);
        let (mut x, mut y) = (Vec::new(), Vec::new());
        encode_ref(r, &mut x);
        encode(op, &mut y);
        assert_eq!(x, y);
    }
    drop(got);
    assert_eq!(b.take_committed().len(), 0, "handed out once");
    // Now the deferred evictions happen.
    let _ = b.take_committed().count();
    assert!(b.op_log_stats().evicted_runs > 0);
    b.debug_check().unwrap();
}

/// Seq started at 0 in every Buffer while the replica was per process, so two
/// windows on one file, or reopening it, produced identical OpIds for different ops; a
/// per-install replica (set_local) would have repeated them across restarts too. Now
/// every Buffer (editing session) has its own random replica, groups are
/// (process-session replica, counter), and pending/discarded ids are distinguishable.
#[test]
fn identity_is_unique_per_editing_session() {
    use std::collections::HashSet;
    let mut ids: HashSet<OpId> = HashSet::new();
    let mut replicas = HashSet::new();
    // Two windows on the same file, then the file reopened twice: four sessions.
    for _ in 0..4 {
        let mut b = Buffer::from_str("same file\n");
        assert!(replicas.insert(b.replica()), "a replica id repeated");
        for i in 0..5 {
            b.break_undo_group();
            b.edit(&[(i..i, "x")]);
        }
        b.flush_ops();
        for op in b.ops().unwrap() {
            for k in 0..op.len {
                assert!(ids.insert(OpId { replica: op.id.replica, seq: op.id.seq + k }), "op id {:?} repeated", op.id);
            }
            assert_eq!(op.id.replica, b.replica());
        }
    }
    let groups: HashSet<GroupId> = (0..1000).map(|_| GroupId::fresh()).collect();
    assert_eq!(groups.len(), 1000);
    assert!(groups.iter().all(|g| g.replica == ReplicaId::local()));

    // Document identity: random per buffer, adoptable only before the first edit.
    let mut b = Buffer::from_str("x\n");
    let a = Buffer::from_str("x\n").document_id();
    assert_ne!(a, b.document_id());
    assert!(b.set_document_id(a));
    assert_eq!(b.document_id(), a);
    b.edit(&[(0..0, "y")]);
    assert!(!b.set_document_id(DocumentId::random()));
    assert_eq!(b.document_id(), a);

    // Op status: committed / pending / discarded / unknown.
    b.flush_ops();
    let committed = b.frontier().as_slice()[0];
    assert_eq!(b.op_status(committed), OpStatus::Committed);
    assert_eq!(b.committed_frontier(), b.frontier());
    let cp = b.begin_atomic();
    b.edit(&[(0..0, "z")]);
    let pending = b.frontier().as_slice()[0];
    assert_eq!(b.op_status(pending), OpStatus::Pending);
    assert_ne!(b.committed_frontier(), b.frontier());
    b.restore(&cp).unwrap();
    assert_eq!(b.op_status(pending), OpStatus::Discarded);
    assert_eq!(b.op_status(OpId { replica: ReplicaId(12345), seq: 0 }), OpStatus::Unknown);
    assert_eq!(b.op_status(OpId { replica: b.replica(), seq: 1 << 40 }), OpStatus::Unknown);
}

/// The journal (format v3), end to end: a session's committed ops pulled with
/// `take_committed`, written with checkpoints, read back (also after a crash cut the
/// last frame), replay to the buffer's text, and the checkpoint hashes match.
#[test]
fn journal_round_trip_from_a_session() {
    let base = "fn main() {\n    println!(\"hi\");\n}\n";
    let mut b = Buffer::from_str(base);
    let header = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Empty);
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&header, &mut file).unwrap();
    let cfg = commands::EditConfig::default();
    let mut s = SelectionSet::cursor(11);
    let agent = EditContext::new(Author::Agent(AgentId(3)), GroupId::fresh());
    for round in 0..30 {
        match round % 4 {
            0 => commands::insert_text(&mut b, &mut s, "x", &cfg),
            1 => {
                b.with_context(agent, |b| b.edit(&[(0..2, "FN")]));
            }
            2 => {
                b.undo();
            }
            _ => commands::backspace(&mut b, &mut s, &cfg),
        }
        for op in b.take_committed() {
            w.write_op(&op.unwrap(), &mut file).unwrap();
        }
        if round % 10 == 9 {
            let t = b.text();
            w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut file).unwrap();
        }
    }
    for op in b.take_committed() {
        w.write_op(&op.unwrap(), &mut file).unwrap();
    }
    let rec = read_journal(&file);
    assert_eq!(rec.header.as_ref(), Some(&header));
    assert_eq!(rec.report.first_loss, None);
    let ops: Vec<Op> = rec.ops().cloned().collect();
    assert_eq!(ops, b.ops().unwrap());
    assert_eq!(replay(base, &ops).unwrap().to_string(), b.text());
    // Each checkpoint matches the replay of the ops before it.
    let mut n = 0;
    for item in &rec.items {
        match item {
            JournalItem::Op(_) => n += 1,
            JournalItem::Checkpoint(cp) => {
                let t = replay(base, &ops[..n]).unwrap().to_string();
                assert_eq!((t.chars().count() as u64, Some(text_hash(&t))), (cp.text_chars, cp.text_hash));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    // A crash in the middle of the last write: everything before it survives.
    let cut = read_journal(&file[..file.len() - 3]);
    assert!(cut.report.first_loss.as_ref().is_some_and(Loss::is_torn_tail), "{:?}", cut.report);
    assert_eq!(cut.items, rec.items[..rec.items.len() - 1]);
}

/// Multi-cursor typing recorded one run (and one attribution segment) per
/// cursor per keystroke (100 cursors x 10k keystrokes = 1M runs, ~140 MB). Now one open
/// run per cursor per burst (each growing in a reserved seq block).
#[test]
fn multi_cursor_typing_keeps_one_run_per_cursor() {
    let cursors = 100;
    let line = "fn f() {}\n";
    let base = line.repeat(cursors);
    let mut b = Buffer::from_str(&base);
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    let sink = Collect::default();
    b.set_op_sink(Some(Box::new(sink.clone())));
    let sels: Vec<Selection> = (0..cursors).map(|i| Selection::cursor(i * line.len() + 8)).collect();
    let mut s = SelectionSet::from_vec(sels, 0);
    let cfg = commands::EditConfig::default();
    let keys = 200;
    for k in 0..keys {
        let ch = (b'a' + (k % 26) as u8) as char;
        commands::insert_text(&mut b, &mut s, &ch.to_string(), &cfg);
    }
    b.flush_ops();
    let runs = b.op_log_stats().runs;
    assert!(runs <= cursors + 1, "{runs} runs for {cursors} cursors x {keys} keystrokes");
    let typed: String = (0..keys).map(|k| (b'a' + (k % 26) as u8) as char).collect();
    let expect = format!("fn f() {{{typed}}}\n").repeat(cursors);
    assert_eq!(b.text(), expect);
    // The log is a valid history: replay, per-char ids distinct and consecutive per cursor.
    let ops = sink.0.lock().unwrap().clone();
    assert_eq!(replay(&base, &ops).unwrap().to_string(), expect);
    let mut seen = std::collections::HashSet::new();
    for c in 0..cursors {
        let at = c * (line.len() + keys) + 8;
        let first = b.attribution_at(at).unwrap().op().unwrap();
        for k in 0..keys {
            let id = b.attribution_at(at + k).unwrap().op().unwrap();
            assert_eq!(id.seq, first.seq + k as u64, "cursor {c} char {k}");
            assert!(seen.insert(id));
        }
    }
    assert_eq!(b.version_at(&Frontier::empty()).unwrap().to_string(), base);
    b.debug_check().unwrap();
    // One undo removes the whole burst; redo brings it back.
    b.undo();
    assert_eq!(b.text(), base);
    b.redo();
    assert_eq!(b.text(), expect);
    b.debug_check().unwrap();
}

/// Releasing one atomic hold released every hold opened after it, so one
/// edit job's commit silently committed a concurrent job's held ops. Holds are released
/// individually now: ops stay pending until EVERY open hold is committed or restored, and
/// restoring the later hold after the earlier one committed drops only its own ops.
#[test]
fn holds_are_released_individually() {
    let mut b = Buffer::from_str("abc");
    let first = b.begin_atomic();
    b.edit(&[(0..0, "1")]);
    let one = b.frontier().as_slice()[0];
    let second = b.begin_atomic();
    b.edit(&[(4..4, "2")]);
    let two = b.frontier().as_slice()[0];
    b.commit(&first);
    b.flush_ops();
    // The second job's hold is still open: nothing is committed behind its back.
    assert_eq!(b.op_status(one), OpStatus::Pending);
    assert_eq!(b.op_status(two), OpStatus::Pending);
    assert_eq!(b.committed_ops(), 0);
    b.restore(&second).unwrap();
    assert_eq!(b.text(), "1abc");
    assert_eq!(b.op_status(two), OpStatus::Discarded);
    assert_eq!(b.op_status(one), OpStatus::Committed, "the first job's op commits once no hold is open");
    b.debug_check().unwrap();

    // Committed in the other order: the later commit alone keeps everything pending.
    let mut b = Buffer::from_str("abc");
    let first = b.begin_atomic();
    b.edit(&[(0..0, "1")]);
    let second = b.begin_atomic();
    b.edit(&[(4..4, "2")]);
    let two = b.frontier().as_slice()[0];
    b.commit(&second);
    b.flush_ops();
    assert_eq!(b.op_status(two), OpStatus::Pending, "the first hold is still open");
    b.commit(&first);
    b.flush_ops(); // seal the still-open run
    assert_eq!(b.op_status(two), OpStatus::Committed);
    assert_eq!(b.text(), "1abc2");
    // No consumer attached: nothing is retained for one.
    assert_eq!(b.op_log_stats().retained_bytes, 0);
    b.debug_check().unwrap();
}
