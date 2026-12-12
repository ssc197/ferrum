//! The presence model: clamping, replacement in the host's relay,
//! the re-publish rule, caret mapping through edits, names. The end-to-end property
//! ("remote carets are exact once things settle") is checked by the simulated session
//! (`tests/sim.rs`) on every seed without a hostile network.

use ferrum_collab::presence::{self, CharEdit, MAX_SELECTIONS, Publisher, Relay, RemoteCarets, char_edits, map_pos, sanitize_name};
use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{Msg, PresenceW};
use ferrum_text::{Buffer, Rope};

fn at(doc: u32, sels: &[(u64, u64)]) -> PresenceW {
    PresenceW { doc: Some(doc), path: Some(RemotePath::parse("/proj/a.rs").unwrap()), sels: sels.to_vec(), top_line: 3, lines: 40 }
}

#[test]
fn positions_move_with_edits() {
    let ins = |at, n| CharEdit { at, removed: 0, inserted: n };
    let del = |at, n| CharEdit { at, removed: n, inserted: 0 };
    // An insert exactly at a caret leaves the caret before the inserted text.
    assert_eq!(map_pos(5, &ins(5, 3)), 5);
    assert_eq!(map_pos(6, &ins(5, 3)), 9);
    assert_eq!(map_pos(4, &ins(5, 3)), 4);
    // Deletes: inside collapses to the start, after shifts.
    assert_eq!(map_pos(7, &del(5, 4)), 5);
    assert_eq!(map_pos(9, &del(5, 4)), 5);
    assert_eq!(map_pos(10, &del(5, 4)), 6);
    assert_eq!(map_pos(5, &del(5, 4)), 5);
    // A replacement: a caret right after the replaced text stays after the new text.
    let rep = CharEdit { at: 2, removed: 3, inserted: 1 };
    assert_eq!(map_pos(5, &rep), 3);
    assert_eq!(map_pos(3, &rep), 2);
}

#[test]
fn char_edits_follow_the_buffer() {
    let mut b = Buffer::from_str("héllo wörld\nsecond line");
    let before: Rope = b.rope().clone();
    let e = b.edit(&[(0..1, "HHH"), (7..9, "ö!"), (13..14, "")]);
    let ce = char_edits(&before, &e);
    // Replaying the char edits on the old text gives the new text.
    let mut r = before.clone();
    let texts: Vec<String> = e.iter().map(|x| x.new_text.clone()).collect();
    for (c, t) in ce.iter().zip(&texts) {
        r.remove(c.at as usize..(c.at + c.removed) as usize);
        r.insert(c.at as usize, t);
        assert_eq!(c.inserted, t.chars().count() as u64);
    }
    assert_eq!(r.to_string(), b.text());
}

#[test]
fn selections_are_clamped_to_64_and_to_the_document() {
    let many: Vec<(u64, u64)> = (0..100).map(|i| (i, i + 1)).collect();
    let mut p = at(1, &many);
    presence::clamp(&mut p);
    assert_eq!(p.sels.len(), MAX_SELECTIONS);
    let mut rc = RemoteCarets::default();
    rc.receive(4, at(1, &[(3, 900), (u64::MAX, 2)]), |d| (d == 1).then_some(10));
    assert_eq!(rc.get(4).unwrap().sels, vec![(3, 10), (10, 2)]);
    // A document the receiver does not have open: stored as sent (only clamped when known).
    rc.receive(5, at(2, &[(3, 900)]), |d| (d == 1).then_some(10));
    assert_eq!(rc.get(5).unwrap().sels, vec![(3, 900)]);
    // Too many from a hostile peer: cut at 64 on receipt too.
    rc.receive(6, at(1, &many), |_| Some(1000));
    assert_eq!(rc.get(6).unwrap().sels.len(), MAX_SELECTIONS);
}

#[test]
fn remote_carets_move_with_edits_and_reloads() {
    let mut rc = RemoteCarets::default();
    rc.receive(2, at(1, &[(5, 5), (2, 8)]), |_| Some(20));
    rc.receive(3, at(9, &[(5, 5)]), |_| Some(20));
    rc.edited(1, &[CharEdit { at: 5, removed: 0, inserted: 4 }, CharEdit { at: 0, removed: 1, inserted: 0 }]);
    assert_eq!(rc.get(2).unwrap().sels, vec![(4, 4), (1, 11)]);
    assert_eq!(rc.get(3).unwrap().sels, vec![(5, 5)], "another document is not touched");
    // After a reload (snapshot) the positions mean nothing: dropped until re-sent.
    rc.reloaded(1);
    assert!(rc.get(2).unwrap().sels.is_empty());
    assert_eq!(rc.get(2).unwrap().doc, Some(1), "still in that document");
    rc.remove(2);
    assert!(rc.get(2).is_none());
}

#[test]
fn publisher_sends_only_changes_at_most_once_per_turn() {
    let mut p = Publisher::default();
    assert_eq!(p.take(), None, "nothing to say");
    p.set(at(1, &[(1, 1)]));
    p.set(at(1, &[(2, 2)]));
    assert_eq!(p.take(), Some(at(1, &[(2, 2)])), "the last state of the turn");
    assert_eq!(p.take(), None);
    p.set(at(1, &[(2, 2)]));
    assert_eq!(p.take(), None, "unchanged");
    // Blur: one presence with no selections.
    p.blur();
    assert_eq!(p.take().unwrap().sels, vec![]);
    assert_eq!(p.take(), None);
}

#[test]
fn republish_after_a_remote_batch_that_changed_a_document_with_a_selection() {
    let mut p = Publisher::default();
    p.set(at(1, &[(4, 4)]));
    p.take();
    // A batch in another document, or one that changed nothing: no presence.
    p.remote_batch(2, true);
    p.remote_batch(1, false);
    assert_eq!(p.take(), None);
    // A batch that changed this document: the same position is sent again, now in the
    // version after the batch.
    p.remote_batch(1, true);
    assert_eq!(p.take(), Some(at(1, &[(4, 4)])));
    assert_eq!(p.take(), None);
    // No selection there (blurred): nothing to correct.
    p.blur();
    p.take();
    p.remote_batch(1, true);
    assert_eq!(p.take(), None);
}

#[test]
fn relay_replaces_unsent_presence_and_filters_by_receiver() {
    let mut r = Relay::default();
    let allow_all = |_: u8, _: &PresenceW| true;
    r.publish(1, at(7, &[(1, 1)]), &[0, 2, 3], &allow_all);
    r.publish(1, at(7, &[(2, 2)]), &[0, 2, 3], &allow_all);
    r.publish(2, at(7, &[(9, 9)]), &[0, 1, 3], &allow_all);
    let out = r.take();
    // Receiver 0 is the host itself: the relay never addresses it.
    let to = |g: u8| out.iter().filter(|(x, _)| *x == g).map(|(_, m)| m.clone()).collect::<Vec<_>>();
    assert!(to(0).is_empty());
    let pof = |m: &Msg| match m {
        Msg::PresenceOf(p) => (p.participant, p.presence.sels.clone()),
        other => panic!("{other:?}"),
    };
    assert_eq!(to(2).iter().map(pof).collect::<Vec<_>>(), vec![(1, vec![(2, 2)])], "replaced, not queued");
    assert_eq!(to(3).iter().map(pof).collect::<Vec<_>>(), vec![(1, vec![(2, 2)]), (2, vec![(9, 9)])]);
    assert!(r.take().is_empty());
    // A receiver that may not open the document sees "not in a shared file".
    r.publish(1, at(7, &[(5, 5)]), &[2, 3], &|g: u8, _: &PresenceW| g != 3);
    let out = r.take();
    let p3 = out.iter().find(|(g, _)| *g == 3).map(|(_, m)| m.clone()).unwrap();
    match p3 {
        Msg::PresenceOf(p) => {
            assert_eq!(p.presence.doc, None);
            assert_eq!(p.presence.path, None);
            assert!(p.presence.sels.is_empty());
        }
        other => panic!("{other:?}"),
    }
    // The host clamps what it relays.
    let many: Vec<(u64, u64)> = (0..100).map(|i| (i, i)).collect();
    r.publish(1, at(7, &many), &[2], &allow_all);
    match &r.take()[0].1 {
        Msg::PresenceOf(p) => assert_eq!(p.presence.sels.len(), MAX_SELECTIONS),
        other => panic!("{other:?}"),
    }
    // After a snapshot the receiver gets everyone's last presence again.
    r.resend_to(2, &allow_all);
    let again: Vec<u8> = r.take().iter().map(|(_, m)| if let Msg::PresenceOf(p) = m { p.participant } else { 255 }).collect();
    assert_eq!(again, vec![1], "the last presence of every participant but the receiver");
    r.forget(1);
    r.resend_to(2, &allow_all);
    assert!(r.take().is_empty());
}

#[test]
fn names_are_sanitised() {
    assert_eq!(sanitize_name("Sam", 32), "Sam");
    assert_eq!(sanitize_name("a\u{202e}b\u{2066}c\u{0007}d\n", 32), "abcd");
    assert_eq!(sanitize_name(&"x".repeat(100), 32).chars().count(), 32);
    assert_eq!(sanitize_name("日本語の名前", 3), "日本語");
    // Zero-width and format characters, line and paragraph separators.
    assert_eq!(sanitize_name("A\u{200B}l\u{200C}i\u{200D}c\u{2060}e\u{FEFF}\u{2028}x\u{2029}\u{00AD}", 32), "Alicex");
    assert_eq!(sanitize_name("\u{200f}\u{061c}\u{200e}", 64), "");
}
