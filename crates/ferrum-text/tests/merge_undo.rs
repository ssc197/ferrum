//! Undo per user in a shared buffer and the lenient selective
//! revert it uses.
//!
//! * With no foreign ops, a shared buffer's undo / redo / branch switches give exactly the
//!   texts of an unshared buffer's plain inverse (property test), and the lenient revert
//!   of a transaction equals the strict one.
//! * Undo never removes foreign text: every char other participants typed (by its op id)
//!   is still there after an undo (an undo may give back foreign chars the user itself had
//!   deleted).
//! * Undo then redo with foreign ops interleaved converges and restores the local chars
//!   that still have a place.
//! * Echo runs are never undone; a remote batch and a shared undo give fresh state ids;
//!   `apply_remote` refuses (`Busy`) inside an atomic hold or a transaction.
//!
//! Seeds: `FERRUM_PROPTEST_SEEDS` (default 400).

use ferrum_text::commands::{self as c, EditConfig};
use ferrum_text::oplog::{Author, MergeError, Op};
use ferrum_text::{Buffer, Selection, SelectionSet};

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
    fn word(&mut self, lo: usize, span: usize) -> String {
        let n = lo + self.below(span);
        (0..n).map(|_| if self.below(12) == 0 { '\n' } else { (b'a' + self.below(26) as u8) as char }).collect()
    }
}

fn seeds() -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(400)
}

/// One random local edit through the editing commands (same effect on any buffer with the
/// same text).
fn random_edit(b: &mut Buffer, rng: &mut Rng) {
    let cfg = EditConfig::default();
    let at = b.clip_offset(rng.below(b.len_bytes() + 1));
    match rng.below(6) {
        0 | 1 => {
            let mut s = SelectionSet::cursor(at);
            for ch in rng.word(1, 5).chars() {
                c::insert_text(b, &mut s, &ch.to_string(), &cfg);
            }
        }
        2 => {
            let mut s = SelectionSet::cursor(at);
            for _ in 0..1 + rng.below(3) {
                c::backspace(b, &mut s, &cfg);
            }
        }
        3 => {
            let mut s = SelectionSet::cursor(at);
            for _ in 0..1 + rng.below(3) {
                c::delete_forward(b, &mut s);
            }
        }
        4 => {
            let e = b.clip_offset((at + rng.below(8)).min(b.len_bytes()));
            let mut s = SelectionSet::single(Selection::new(at, e));
            let w = rng.word(0, 4);
            c::insert_text(b, &mut s, &w, &cfg);
        }
        _ => {
            let a2 = b.clip_offset(rng.below(b.len_bytes() + 1));
            let mut s = SelectionSet::from_vec(vec![Selection::cursor(at), Selection::cursor(a2)], 0);
            for ch in rng.word(1, 3).chars() {
                c::insert_text(b, &mut s, &ch.to_string(), &cfg);
            }
        }
    }
}

#[test]
fn lenient_undo_without_foreign_ops_is_the_plain_inverse() {
    for seed in 1..=seeds() {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let base = "alpha beta\ngamma delta\n";
        let mut plain = Buffer::from_str(base);
        let mut shared = Buffer::from_str(base);
        shared.collab_begin().unwrap();
        let trace = std::env::var("FERRUM_UNDO_TRACE").is_ok();
        for step in 0..40 {
            let k = rng.below(10);
            if trace {
                eprintln!("seed {seed} step {step}: action {k}; text {:?} depth {} redo {}", shared.text(), shared.undo_depth(), shared.redo_depth());
            }
            match k {
                0..=4 => {
                    let state = rng.0;
                    random_edit(&mut plain, &mut rng);
                    rng.0 = state;
                    random_edit(&mut shared, &mut rng);
                }
                5 | 6 => {
                    assert_eq!(plain.undo().is_some(), shared.undo().is_some(), "seed {seed} step {step}: undo availability");
                }
                7 => {
                    assert_eq!(plain.redo().is_some(), shared.redo().is_some(), "seed {seed} step {step}: redo availability");
                }
                8 => {
                    let n = plain.undo_branches().len();
                    assert_eq!(n, shared.undo_branches().len());
                    if n > 0 {
                        let i = rng.below(n);
                        plain.switch_branch(i);
                        shared.switch_branch(i);
                    }
                }
                _ => {
                    // A UI turn ends: the shared buffer seals and hands its ops out.
                    let _ = shared.collab_take_local();
                }
            }
            assert_eq!(plain.text(), shared.text(), "seed {seed} step {step}");
            shared.debug_check().unwrap_or_else(|e| panic!("seed {seed} step {step}: {e}"));
        }
    }
}

#[test]
fn lenient_revert_without_later_ops_equals_the_strict_revert() {
    for seed in 1..=seeds() {
        let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
        let base = "one two three\nfour five\n";
        let mut a = Buffer::from_str(base);
        for _ in 0..1 + rng.below(6) {
            random_edit(&mut a, &mut rng);
            a.break_undo_group();
        }
        let node = a.current_undo_node();
        let mut b = Buffer::from_str(base);
        let mut rng2 = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
        for _ in 0..1 + rng2.below(6) {
            random_edit(&mut b, &mut rng2);
            b.break_undo_group();
        }
        assert_eq!(a.text(), b.text());
        let strict = a.revert_transaction(node);
        let lenient = b.revert_transaction_lenient(b.current_undo_node());
        match (strict, lenient) {
            (Ok(_), Ok(_)) => assert_eq!(a.text(), b.text(), "seed {seed}"),
            (Err(e), Err(f)) => assert_eq!(e, f, "seed {seed}"),
            (s, l) => panic!("seed {seed}: strict {s:?}, lenient {l:?}"),
        }
    }
}

/// Host and one guest exchanging everything (no floors).
struct Pair {
    h: Buffer,
    g: Buffer,
    sent: u64,
}

impl Pair {
    fn new(base: &str) -> Pair {
        let mut h = Buffer::from_str(base);
        h.collab_begin().unwrap();
        let mut g = Buffer::from_str(base);
        g.collab_begin_from(None, base.chars().count() as u64, &[]).unwrap();
        Pair { h, g, sent: 0 }
    }

    fn sync(&mut self) {
        let ops = self.g.collab_take_local();
        self.h.apply_remote(&ops).unwrap();
        let n = self.h.collab_index();
        let rep = self.g.replica();
        let back: Vec<Op> = self.h.collab_ops_since(self.sent).unwrap().into_iter().filter(|o| o.id.replica != rep).collect();
        self.g.apply_remote(&back).unwrap();
        self.sent = n;
        assert_eq!(self.h.text(), self.g.text(), "the pair converges");
        self.h.debug_check().unwrap();
        self.g.debug_check().unwrap();
    }
}

fn type_at(b: &mut Buffer, at: usize, s: &str) {
    let cfg = EditConfig::default();
    let mut sels = SelectionSet::cursor(at);
    for ch in s.chars() {
        c::insert_text(b, &mut sels, &ch.to_string(), &cfg);
    }
}

/// The ids of the unit ops that inserted the chars `b` attributes to `author`, sorted.
fn ids_of(b: &Buffer, author: Author) -> Vec<ferrum_text::oplog::OpId> {
    let mut out = Vec::new();
    for (r, a) in b.attribution_runs(0..b.len_bytes()) {
        if let ferrum_text::oplog::AttrSource::Op { id, author: au, .. } = a
            && au == author
        {
            let n = b.slice(r).chars().count() as u64;
            out.extend((0..n).map(|k| ferrum_text::oplog::OpId { replica: id.replica, seq: id.seq + k }));
        }
    }
    out.sort_unstable();
    out
}

/// The text `b` attributes to `author`, in document order.
fn text_of(b: &Buffer, author: Author) -> String {
    b.ranges_of_author(author).into_iter().map(|r| b.slice(r).into_owned()).collect()
}

#[test]
fn undo_never_touches_foreign_text() {
    for seed in 1..=seeds() {
        let mut rng = Rng(seed.wrapping_mul(0x5851_F42D_4C95_7F2D) | 1);
        let mut p = Pair::new("shared base text\nsecond line\n");
        let trace = std::env::var("FERRUM_UNDO_TRACE").is_ok();
        // Interleave edits of both sides with partial syncs.
        for _ in 0..12 {
            let k = rng.below(4);
            if trace {
                eprintln!("seed {seed}: action {k}: host {:?} guest {:?} host-foreign {:?}", p.h.text(), p.g.text(), text_of(&p.h, Author::Remote(p.g.replica())));
            }
            match k {
                0 => random_edit(&mut p.h, &mut rng),
                1 => random_edit(&mut p.g, &mut rng),
                2 => p.sync(),
                _ => {
                    p.h.undo();
                }
            }
        }
        p.sync();
        let guest = Author::Remote(p.g.replica());
        // The guest's edits not synced yet are concurrent with the host's undo.
        random_edit(&mut p.g, &mut rng);
        while p.h.can_undo() {
            let before = ids_of(&p.h, guest);
            p.h.undo().unwrap();
            let after = ids_of(&p.h, guest);
            if trace {
                eprintln!("seed {seed}: undo -> host {:?} foreign {:?}", p.h.text(), text_of(&p.h, guest));
            }
            // An undo may give back foreign chars the host itself deleted (and put chars the
            // host deleted and restored back where they were), never remove one.
            let missing: Vec<_> = before.iter().filter(|id| after.binary_search(id).is_err()).collect();
            assert!(missing.is_empty(), "seed {seed}: the host's undo removed guest chars {missing:?}");
            p.h.debug_check().unwrap();
        }
        p.sync();
    }
}

#[test]
fn undo_redo_with_foreign_ops_interleaved_converges_and_restores_what_has_a_place() {
    // 1. The guest deletes part of the host's word and the host integrates that BEFORE it
    //    undoes: the deleted chars have no place any more; redo restores the rest.
    let mut p = Pair::new("[]\n");
    type_at(&mut p.h, 1, "hello");
    p.h.break_undo_group();
    p.sync();
    assert_eq!(p.h.text(), "[hello]\n");
    p.g.edit(&[(3..5, "")]);
    p.g.edit(&[(4..4, "!")]);
    assert_eq!(p.g.text(), "[heo!]\n");
    p.sync();
    p.h.undo().unwrap();
    assert_eq!(p.h.text(), "[!]\n", "lenient: the deleted chars are skipped, the guest's ! stays");
    // The guest types at the word's place while the undo is in flight.
    p.g.edit(&[(1..1, "x")]);
    p.sync();
    assert_eq!(p.h.text(), "[x!]\n");
    p.h.redo().unwrap();
    p.sync();
    // Restored text goes before foreign text typed at its deletion point.
    assert_eq!(p.h.text(), "[heox!]\n");

    // 2. A delete CONCURRENT with the undo of the same chars: in the undoer's log the undo
    //    removed them first and the delete changed nothing, so the redo restores them
    //    (the documented behaviour). Both replicas agree.


    let mut p = Pair::new("[]\n");
    type_at(&mut p.h, 1, "hello");
    p.h.break_undo_group();
    p.sync();
    p.g.edit(&[(3..5, "")]);
    p.h.undo().unwrap();
    p.sync();
    assert_eq!(p.h.text(), "[]\n");
    p.h.redo().unwrap();
    p.sync();
    assert_eq!(p.h.text(), "[hello]\n");

    // Random: both sides edit, undo and redo with partial syncs; always converges.
    for seed in 1..=seeds() {
        let mut rng = Rng(seed.wrapping_mul(0x1405_7B7E_F767_814F) | 1);
        let mut p = Pair::new("abc def\nghi\n");
        for _ in 0..30 {
            match rng.below(8) {
                0 | 1 => random_edit(&mut p.h, &mut rng),
                2 | 3 => random_edit(&mut p.g, &mut rng),
                4 => {
                    p.h.undo();
                }
                5 => {
                    p.g.undo();
                }
                6 => {
                    if rng.below(2) == 0 { p.h.redo() } else { p.g.redo() };
                }
                _ => p.sync(),
            }
        }
        p.sync();
        p.sync();
    }
}

#[test]
fn echo_runs_are_never_undone_and_states_are_fresh() {
    let mut p = Pair::new("base\n");
    p.h.mark_saved(p.h.state_ids().0);
    assert!(!p.h.is_dirty());
    type_at(&mut p.g, 4, "!");
    p.sync();
    assert_eq!(p.h.text(), "base!\n");
    assert!(p.h.is_dirty(), "a remote batch makes the document dirty");
    // The host has nothing of its own to undo.
    assert!(p.h.undo().is_none());
    assert_eq!(p.h.text(), "base!\n");
    // Host types, saves, undoes: never clean by undo in a shared buffer.
    type_at(&mut p.h, 0, ">");
    p.h.mark_saved(p.h.state_ids().0);
    p.h.undo().unwrap();
    p.h.redo().unwrap();
    assert_eq!(p.h.text(), ">base!\n");
    assert!(p.h.is_dirty(), "undo / redo in a shared buffer always gives a fresh state");
    p.sync();
}

#[test]
fn apply_remote_is_busy_inside_a_hold_or_a_transaction() {
    let mut p = Pair::new("x\n");
    type_at(&mut p.g, 0, "a");
    let ops = p.g.collab_take_local();
    assert_eq!(ops.len(), 1);
    let cp = p.h.begin_atomic();
    let before = p.h.text();
    assert_eq!(p.h.apply_remote(&ops), Err(MergeError::Busy));
    assert_eq!(p.h.text(), before);
    p.h.commit(&cp);
    p.h.start_transaction();
    assert_eq!(p.h.apply_remote(&ops), Err(MergeError::Busy));
    p.h.end_transaction();
    p.h.apply_remote(&ops).unwrap();
    assert_eq!(p.h.text(), "ax\n");
    // While a hold is open nothing is taken.
    let cp = p.g.begin_atomic();
    type_at(&mut p.g, 0, "b");
    assert!(p.g.collab_take_local().is_empty());
    p.g.restore(&cp).unwrap();
    assert!(p.g.collab_take_local().is_empty(), "a restored hold sends nothing");
    // collab_begin refuses inside a hold.
    let mut q = Buffer::from_str("y");
    let cp = q.begin_atomic();
    assert_eq!(q.collab_begin(), Err(MergeError::Busy));
    q.commit(&cp);
    q.collab_begin().unwrap();
}

/// After `collab_end` the undo tree still holds transactions with echo runs
/// (other participants' edits) behind them in the log; the plain inverse would undo them at
/// stale positions (a panic in the rope, or the wrong chars). A buffer that was shared keeps
/// the lenient undo of 5.10.
#[test]
fn undo_after_sharing_ended_keeps_foreign_text() {
    for end_first in [false, true] {
        let mut p = Pair::new("0123456789\n");
        type_at(&mut p.h, 10, "HOST");
        p.sync();
        // A remote insert before the host's text, and a remote delete after it.
        type_at(&mut p.g, 0, "GUEST-");
        let n = p.g.text().chars().count();
        let mut sels = SelectionSet::single(Selection::new(n - 1, n - 1));
        c::backspace(&mut p.g, &mut sels, &EditConfig::default());
        p.sync();
        assert_eq!(p.h.text(), "GUEST-0123456789HOS\n");
        p.h.collab_end();
        if end_first {
            // A transaction made after sharing ended undoes first, as usual.
            type_at(&mut p.h, 0, "L");
            p.h.undo().expect("the later transaction");
            assert_eq!(p.h.text(), "GUEST-0123456789HOS\n");
        }
        let before = p.h.text();
        let u = p.h.undo().expect("the host's own transaction");
        assert!(!u.edits.is_empty());
        assert_eq!(p.h.text(), "GUEST-0123456789\n", "from {before:?}: only the host's chars go");
        p.h.redo().expect("redo");
        assert_eq!(p.h.text(), before);
        p.h.debug_check().unwrap();
    }
}
