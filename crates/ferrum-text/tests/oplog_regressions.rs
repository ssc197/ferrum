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
/// they invert; evicting that run released the text under them, so version_at of an
/// earlier frontier failed for the rest of the session.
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
    assert_eq!(b.version_at(&f0).unwrap().to_string(), "base\n", "version_at the base after eviction");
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
    let line = "let value = compute(x);\n";
    let mut b = Buffer::from_str(&line.repeat(2_000));
    let g = GroupId::fresh();
    b.with_context(EditContext::new(Author::Agent(AgentId(1)), g), |b| {
        let edits: Vec<_> = (0..1_000).map(|i| (i * line.len() * 2 + 4..i * line.len() * 2 + 9, "VALUE")).collect();
        b.edit(&edits);
    });
    let n = b.len_bytes();
    let mut x: u64 = 99;
    for _ in 0..60_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let at = b.clip_offset((x % n as u64) as usize);
        b.edit(&[(at..at, "q")]);
    }
    let t = std::time::Instant::now();
    let _ = b.revert_group(g);
    let el = t.elapsed();
    // Debug (opt-level 1) profile: 2.6 s before, ~0.05 s after. (No debug_check here:
    // History::check is O(nodes x depth), ~10 s at 60k nodes.)
    assert!(el.as_millis() < 1_000, "revert after 60k later runs took {el:?}");
}
