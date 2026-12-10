//! The sync state machines, scenario by scenario, with
//! real `Buffer`s through the simulated network of `common`. The random simulation is
//! `tests/sim.rs`.

mod common;

use common::{DOC, World, path};
use ferrum_collab::sync::{self, GuestDoc, GuestEvent, HostDoc, HostEvent, HostOut, Limits, ResyncReason, split_op};
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_text::{Buffer, TextEdit};

type EditFn = Box<dyn FnOnce(&mut Buffer, u64) -> (Vec<TextEdit>, Option<u64>)>;

fn type_text(t: &'static str) -> EditFn {
    Box::new(move |b: &mut Buffer, c: u64| {
        let off = b.rope().char_to_byte(c as usize);
        let e = b.edit(&[(off..off, t)]);
        (e, Some(c + t.chars().count() as u64))
    })
}

fn delete_range(from: u64, to: u64) -> EditFn {
    Box::new(move |b: &mut Buffer, _c: u64| {
        let r = b.rope();
        let n = r.len_chars() as u64;
        let (s, e) = (r.char_to_byte(from.min(n) as usize), r.char_to_byte(to.min(n) as usize));
        (b.edit(&[(s..e, "")]), None)
    })
}

fn world(text: &str, readonly: &[bool]) -> World {
    World::new(text, readonly, Limits::default(), 42)
}

fn open_all(w: &mut World) {
    for g in 1..=w.guests.len() as u8 {
        w.open(g);
    }
    w.settle().unwrap();
}

#[test]
fn open_type_relay_converge_and_floors() {
    let mut w = world("hello world\n", &[false, false]);
    open_all(&mut w);
    w.check_converged().unwrap();
    w.guest_move(1, 5);
    w.guest_edit(1, type_text(", dear"));
    w.host_move(0);
    w.host_edit(type_text(">> "));
    w.guest_move(2, 11);
    w.guest_edit(2, type_text("!!"));
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert_eq!(w.host.buf.text(), ">> hello, dear world!!\n");
    // Floors: after one more host keystroke (a critical version on top of everything) and
    // the acknowledgements, every graph is empty.
    w.host_edit(type_text("#"));
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert_eq!(w.host.buf.collab_stats().graph_runs, 0, "{:?}", w.host.buf.collab_stats());
    for gu in &w.guests {
        let st = gu.doc.as_ref().unwrap().buffer().unwrap().collab_stats();
        assert_eq!(st.graph_runs, 0, "guest {}: {st:?}", gu.id);
    }
    w.check_presence().unwrap();
    let compared: u64 = w.guests.iter().map(|g| g.doc.as_ref().unwrap().stats().checks_compared).sum();
    assert!(compared > 0);
    assert_eq!(w.stats.convergence_failures, 0);
    assert_eq!(w.stats.resyncs.len(), 0, "{:?}", w.stats.resyncs);
}

#[test]
fn read_only_guest_ops_are_never_applied() {
    let mut w = world("abc\n", &[true, false]);
    w.forbidden = Some('R');
    open_all(&mut w);
    assert!(w.guest_edit(1, type_text("RRR")));
    w.guest_edit(2, type_text("ok "));
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert!(!w.host.buf.text().contains('R'));
    assert!(w.resyncs(1, ResyncReason::ReadOnly) >= 1);
    assert_eq!(w.stats.lost_changes, 1, "the guest is told its one change was not applied");
    assert_eq!(w.resyncs(2, ResyncReason::ReadOnly), 0);
}

#[test]
fn a_known_replica_is_refused_and_the_guest_starts_over() {
    let mut host = Buffer::from_str("text\n");
    let mut hd = HostDoc::new(DOC, Limits::default());
    hd.open(1, 9, path(), false);
    hd.flush(&mut host);
    let (mut gd, _) = GuestDoc::open(9, path(), Limits::default());
    for o in hd.take_out() {
        match o {
            HostOut::Msg(_, m) => gd.on_message(m),
            HostOut::Snapshot(_, s) => s.messages().into_iter().for_each(|m| gd.on_message(m)),
        }
    }
    assert!(gd.is_live());
    let ready = gd.take_out();
    let Some(Msg::DocReady(r)) = ready.first().cloned() else { panic!("{ready:?}") };
    // A forged DocReady naming the host's own replica.
    let hr = host.replica().0;
    hd.on_message(&mut host, 1, Msg::DocReady(msg::DocReady { replica: hr, ..r.clone() }));
    let out = hd.take_out();
    let Some(HostOut::Msg(1, refused @ Msg::DocReplicaRefused(_))) = out.first().cloned() else { panic!("{out:?}") };
    gd.on_message(refused);
    let asks = gd.take_out();
    assert!(matches!(asks.as_slice(), [Msg::DocResync(_)]), "{asks:?}");
    // Replica 0 is refused too.
    hd.on_message(&mut host, 1, Msg::DocReady(msg::DocReady { replica: 0, ..r }));
    assert!(matches!(hd.take_out().as_slice(), [HostOut::Msg(1, Msg::DocReplicaRefused(_))]));
}

#[test]
fn a_corrupted_convergence_hash_resyncs() {
    let mut w = world("one two three\n", &[false]);
    open_all(&mut w);
    w.corrupt_next_check = true;
    w.host_edit(type_text("x"));
    w.settle().unwrap();
    assert_eq!(w.stats.injected_corruptions, 1);
    assert_eq!(w.stats.convergence_failures, 1);
    assert_eq!(w.resyncs(1, ResyncReason::Requested), 1);
    w.check_converged().unwrap();
    w.host_edit(type_text("y"));
    w.settle().unwrap();
    assert_eq!(w.stats.convergence_failures, 1, "no further failure");
    w.check_presence().unwrap();
}

#[test]
fn a_guest_that_never_acknowledges_is_resynced_by_the_window() {
    let limits = Limits { window_runs: 40, ..Limits::default() };
    let mut w = World::new("base\n", &[false, false], limits, 7);
    open_all(&mut w);
    w.guests[0].never_ack = true;
    for i in 0..300u64 {
        w.host_edit(type_text("a"));
        if i % 3 == 0 {
            w.guest_edit(2, type_text("b"));
        }
        if i % 5 == 0 {
            // A pause: everyone integrates everything, then a keystroke on top of it is a
            // critical version (a floor can only be put on one).
            w.settle().unwrap();
            w.host_edit(type_text("."));
            w.settle().unwrap();
        }
    }
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert!(w.resyncs(1, ResyncReason::Window) >= 3, "{:?}", w.stats.resyncs);
    assert_eq!(w.stats.resyncs.keys().filter(|(g, _)| *g == 2).count(), 0, "the other guest is unaffected: {:?}", w.stats.resyncs);
    assert!(w.stats.max_graph_runs <= 40 + 12, "the graph stays bounded: {}", w.stats.max_graph_runs);
    assert_eq!(w.host.doc.stats().restarts, 0);
}

#[test]
fn without_a_pause_no_floor_exists_and_the_graph_restarts() {
    // Two participants typing concurrently all the time: every op is concurrent with a
    // recent one, so no version is critical and no floor can be put down. The host
    // restarts the graph at `restart_runs` instead of failing at GRAPH_MAX.
    let limits = Limits { window_runs: 100, restart_runs: 160, ..Limits::default() };
    let mut w = World::new("base\n", &[false], limits, 9);
    open_all(&mut w);
    for _ in 0..400u64 {
        w.host_edit(type_text("a"));
        w.guest_edit(1, type_text("b"));
        w.now += 1;
        w.deliver(1, true, usize::MAX);
        w.deliver(1, false, usize::MAX);
    }
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert!(w.host.doc.stats().restarts >= 1, "{:?} {:?}", w.host.doc.stats(), w.stats.resyncs);
    assert!(w.stats.max_graph_runs <= 160 + 4, "{}", w.stats.max_graph_runs);
}

#[test]
fn disconnect_and_resume_with_unsent_ops() {
    let mut w = world("0123456789\n", &[false, false]);
    open_all(&mut w);
    w.guest_move(1, 3);
    w.guest_edit(1, type_text("[sent]"));
    // Typed in the turn the connection broke: in the buffer, not taken yet.
    let b = w.guests[0].doc.as_mut().unwrap().buffer_mut().unwrap();
    let at = b.rope().char_to_byte(9);
    b.edit(&[(at..at, "[unsent]")]);
    // The connection drops with "[sent]" in flight. A disconnected guest's documents are
    // read-only; the host and the other guest keep typing.


    w.disconnect(1);
    assert!(!w.guest_edit(1, type_text("[offline]")));
    w.host_edit(type_text("H"));
    w.guest_edit(2, type_text("G"));
    w.settle().unwrap();
    w.reconnect(1);
    w.settle().unwrap();
    w.check_converged().unwrap();
    let t = w.host.buf.text();
    assert!(t.contains("[sent][unsent]"), "{t}");
    assert_eq!(w.stats.lost_changes, 0);
    assert_eq!(w.stats.resyncs.len(), 0, "{:?}", w.stats.resyncs);
    w.check_presence().unwrap();
    // Twice in a row, with nothing typed while away.
    w.disconnect(1);
    w.reconnect(1);
    w.settle().unwrap();
    w.check_converged().unwrap();
    // Duplicates: the op that did arrive before a drop is sent again with the resume and
    // skipped by the host.
    w.guest_edit(1, type_text("[dup]"));
    w.settle().unwrap();
    // Deliver the host's relay of it to nobody: drop right after the host integrated it.
    w.guest_edit(1, type_text("[again]"));
    let n = w.deliver_all_up(1);
    assert!(n > 0);
    w.disconnect(1);
    w.reconnect(1);
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert_eq!(w.host.buf.text().matches("[again]").count(), 1);
    assert_eq!(w.stats.lost_changes, 0);
}

#[test]
fn a_resume_the_host_cannot_honour_resets_and_counts_the_lost_changes() {
    let mut w = world("abc\n", &[false]);
    open_all(&mut w);
    // In flight when the connection drops: lost on the way.
    w.guest_edit(1, type_text("lost"));
    w.disconnect(1);
    // The resume window passed: the host dropped the subscription.
    w.host.doc.close(&mut w.host.buf, 1);
    w.reconnect(1);
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert_eq!(w.host.buf.text(), "abc\n");
    assert_eq!(w.stats.lost_changes, 1);
    assert_eq!(w.resyncs(1, ResyncReason::Rejoin), 1);
}

#[test]
fn big_ops_are_split_and_messages_bounded() {
    let limits = Limits { max_op_text: 1000, max_ops_msg: 2500, ..Limits::default() };
    let mut w = World::new("start\n", &[false, false], limits, 3);
    open_all(&mut w);
    let big: &'static str = Box::leak("é-paste-line 0123456789\n".repeat(400).into_boxed_str());
    w.guest_edit(1, type_text(big));
    w.host_edit(type_text(big));
    w.settle().unwrap();
    w.check_converged().unwrap();
    // A large forward delete and a large backward one (Backspace over a selection).
    w.guest_edit(2, delete_range(100, 6000));
    w.guest_edit(1, Box::new(|b: &mut Buffer, _| {
        let n = b.rope().len_chars();
        let mut sels = ferrum_text::SelectionSet::single(ferrum_text::Selection::new(b.rope().char_to_byte(n / 3), b.rope().char_to_byte(n - 2)));
        let before = b.rope().clone();
        ferrum_text::commands::backspace(b, &mut sels, &ferrum_text::commands::EditConfig::default());
        let _ = before;
        (Vec::new(), Some(0))
    }));
    w.settle().unwrap();
    w.check_converged().unwrap();
    let st = w.host.doc.stats();
    assert!(st.max_op_text <= 1000 && st.max_ops_msg <= 2500 && st.max_relay_msg <= 2500, "{st:?}");
    assert!(st.integrated_ops > 20);
}

#[test]
fn split_ops_apply_like_the_whole_op() {
    for (kind, edit) in [("insert", 0), ("forward delete", 1), ("backward delete", 2)] {
        let base = "abcdefghij".repeat(50);
        let mut author = Buffer::from_str(&base);
        author.collab_begin().unwrap();
        let mut other = Buffer::from_str(&base);
        other.collab_begin().unwrap();
        match edit {
            0 => {
                author.edit(&[(10..10, "xyzé".repeat(100))]);
            }
            1 => {
                author.edit(&[(20..400, "")]);
            }
            _ => {
                let mut sels = ferrum_text::SelectionSet::single(ferrum_text::Selection::new(20, 400));
                ferrum_text::commands::backspace(&mut author, &mut sels, &ferrum_text::commands::EditConfig::default());
            }
        }
        let ops = author.collab_take_local();
        assert_eq!(ops.len(), 1, "{kind}");
        let pieces = split_op(&ops[0], 37);
        assert!(pieces.len() > 5, "{kind}");
        assert!(pieces.iter().all(|p| p.text().len() <= 37 && p.validate().is_ok()), "{kind}");
        other.apply_remote(&pieces).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!(other.text(), author.text(), "{kind}");
    }
}

#[test]
fn dirty_state_follows_the_host() {
    let mut w = world("text\n", &[false, false]);
    open_all(&mut w);
    let dirty = |w: &mut World| -> Vec<bool> { w.guests.iter_mut().map(|g| g.doc.as_mut().unwrap().dirty()).collect() };
    assert!(!w.host.buf.is_dirty());
    assert_eq!(dirty(&mut w), vec![false, false]);
    w.guest_edit(1, type_text("a"));
    assert!(dirty(&mut w)[0], "its own unconfirmed edit");
    w.settle().unwrap();
    assert!(w.host.buf.is_dirty());
    assert_eq!(dirty(&mut w), vec![true, true]);
    w.host_save();
    w.settle().unwrap();
    assert_eq!(dirty(&mut w), vec![false, false]);
    // The host types and undoes: its state id is fresh, so it is dirty, and so are guests.
    w.host_edit(type_text("z"));
    w.host_edit(Box::new(|b: &mut Buffer, _| (b.undo().map(|u| u.edits).unwrap_or_default(), None)));
    w.settle().unwrap();
    assert!(w.host.buf.is_dirty());
    assert_eq!(dirty(&mut w), vec![true, true]);
    w.host_save();
    w.settle().unwrap();
    assert_eq!(dirty(&mut w), vec![false, false]);
    w.check_converged().unwrap();
}

#[test]
fn host_buffer_replacement_resyncs_everyone() {
    let mut w = world("same text\n", &[false, true]);
    open_all(&mut w);
    w.guest_edit(1, type_text("1"));
    w.settle().unwrap();
    w.replace_host_buffer();
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert_eq!(w.resyncs(1, ResyncReason::Replaced), 1);
    assert_eq!(w.resyncs(2, ResyncReason::Replaced), 1);
    w.guest_edit(1, type_text("2"));
    w.host_edit(type_text("3"));
    w.settle().unwrap();
    w.check_converged().unwrap();
    w.check_presence().unwrap();
}

#[test]
fn close_unshares_and_reopen_works() {
    let mut w = world("abc\n", &[false]);
    open_all(&mut w);
    assert!(w.host.buf.is_shared());
    w.close(1);
    w.settle().unwrap();
    assert!(!w.host.buf.is_shared(), "no guest: the buffer is no longer shared");
    w.host_edit(type_text("local "));
    w.open(1);
    w.settle().unwrap();
    w.check_converged().unwrap();
    w.guest_edit(1, type_text("again "));
    w.settle().unwrap();
    w.check_converged().unwrap();
}

#[test]
fn hostile_guest_messages_resync_only_that_guest() {
    let mut w = world("abc\n", &[false, false]);
    open_all(&mut w);
    let gen1 = w.host.doc.sub_info(1).unwrap().generation;
    // Ops of another replica (forged), undecodable ops, and a stale generation.
    let mut other = Buffer::from_str("abc\n");
    other.collab_begin().unwrap();
    other.edit(&[(0..0, "forged")]);
    let forged = other.collab_take_local().iter().map(sync::encode_op).collect();
    w.host_receive(1, Msg::DocOps(msg::DocOps { doc: DOC, generation: gen1, ops: forged, ack: 0 }));
    assert_eq!(w.resyncs(1, ResyncReason::MergeError), 1);
    w.host_turn();
    let gen2 = w.host.doc.sub_info(1).unwrap().generation;
    assert!(gen2 > gen1);
    w.host_receive(1, Msg::DocOps(msg::DocOps { doc: DOC, generation: gen1, ops: vec![ferrum_remote_proto::wire::Bytes(vec![1, 2, 3])], ack: 0 }));
    assert_eq!(w.resyncs(1, ResyncReason::MergeError), 1, "a stale generation is ignored");
    w.settle().unwrap();
    let gen3 = w.host.doc.sub_info(1).unwrap().generation;
    w.host_receive(1, Msg::DocOps(msg::DocOps { doc: DOC, generation: gen3, ops: vec![ferrum_remote_proto::wire::Bytes(vec![1, 2, 3])], ack: 0 }));
    assert_eq!(w.resyncs(1, ResyncReason::MergeError), 2);
    assert!(w.stats.protocol_errors >= 2);
    w.settle().unwrap();
    w.check_converged().unwrap();
    assert!(!w.host.buf.text().contains("forged"));
    assert_eq!(w.stats.resyncs.keys().filter(|(g, _)| *g == 2).count(), 0);
}

#[test]
fn hostile_host_messages_never_break_a_guest() {
    // A guest fed garbage in every documents-channel message type never panics and ends
    // up asking for a resync or ignoring it.
    let mut g = ferrum_remote_proto::arb::Gen::new(11);
    let types: Vec<u16> = ferrum_remote_proto::msg::ALL_TYPES.iter().copied().filter(|t| (0x0D20..=0x0D2D).contains(t)).collect();
    let mut host = Buffer::from_str("abc\n");
    let mut hd = HostDoc::new(DOC, Limits::default());
    hd.open(1, 1, path(), false);
    hd.flush(&mut host);
    for round in 0..20_000 {
        let (mut gd, _) = GuestDoc::open(1, path(), Limits::default());
        if round % 2 == 0 {
            for o in hd.take_out().into_iter().chain(std::iter::empty()) {
                if let HostOut::Snapshot(_, s) = o {
                    s.messages().into_iter().for_each(|m| gd.on_message(m));
                }
            }
        }
        for _ in 0..4 {
            let ty = types[g.below(types.len())];
            let mut m = ferrum_remote_proto::msg::arb_of_type(ty, &mut g).unwrap();
            // Aim some at the right document and generation.
            if let Msg::DocRelay(r) = &mut m {
                r.doc = DOC;
                r.generation = gd.generation();
            }
            gd.on_message(m);
            gd.flush();
            let _ = gd.take_out();
            let _ = gd.take_events();
        }
    }
    let _ = (GuestEvent::Loaded, HostEvent::Unshared);
}

/// A host cannot make a guest hold more than the host's own largest

/// document (1 GiB): a larger announced snapshot ends the document instead of loading it.
#[test]
fn a_snapshot_larger_than_a_gib_is_refused() {
    let (mut gd, open) = GuestDoc::open(9, path(), Limits::default());
    let Msg::DocOpen(o) = open else { panic!("{open:?}") };
    gd.on_message(Msg::DocOpened(msg::DocOpened { id: o.id, doc: DOC, generation: 1, canonical: path(), size: 1 << 40 }));
    assert_eq!(gd.phase(), sync::GuestPhase::Closed);
    assert!(gd.take_events().iter().any(|e| matches!(e, GuestEvent::OpenFailed { .. })));
    // The same through a reset of a live document.
    let mut host = Buffer::from_str("text\n");
    let mut hd = HostDoc::new(DOC, Limits::default());
    hd.open(1, 9, path(), false);
    hd.flush(&mut host);
    let (mut gd, _) = GuestDoc::open(9, path(), Limits::default());
    for o in hd.take_out() {
        match o {
            HostOut::Msg(_, m) => gd.on_message(m),
            HostOut::Snapshot(_, s) => s.messages().into_iter().for_each(|m| gd.on_message(m)),
        }
    }
    assert!(gd.is_live());
    gd.on_message(Msg::DocReset(msg::DocReset { doc: DOC, generation: 50, reason: ResyncReason::Requested as u8, size: 1 << 40 }));
    assert_eq!(gd.phase(), sync::GuestPhase::Closed);
}
