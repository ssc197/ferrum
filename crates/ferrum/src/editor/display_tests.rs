//! Display map tests: incremental maintenance equals a map built from scratch.

use super::*;
use crate::editor::wrap::WrapIndent;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next() % n }
    }
}

fn word_text(r: &mut Rng, n: usize) -> String {
    let mut s = String::new();
    while s.len() < n {
        match r.below(12) {
            0 => s.push('\n'),
            1 => s.push('\t'),
            2 | 3 => s.push(' '),
            4 => s.push('漢'),
            5 => s.push('.'),
            _ => s.push((b'a' + r.below(26) as u8) as char),
        }
    }
    s
}

/// Compare every query of `dm` with a map built from scratch on the same buffer.
fn check(dm: &mut DisplayMap, buf: &Buffer, ctx: &str) {
    let mut fresh = DisplayMap::default();
    fresh.configure(buf, dm.wrap());
    fresh.set_hidden(buf, dm.hidden().to_vec());
    while fresh.work(buf, usize::MAX) {}
    while dm.work(buf, usize::MAX) {}
    let n = buf.len_lines() as u32;
    assert_eq!(dm.total_rows(n), fresh.total_rows(n), "{ctx}: total");
    for l in 0..n {
        assert_eq!(dm.line_rows(l), fresh.line_rows(l), "{ctx}: rows of line {l}");
        assert_eq!(dm.row_of_line(l), fresh.row_of_line(l), "{ctx}: row of line {l}");
        if !dm.is_hidden(l) {
            let r = dm.row_of_line(l);
            assert_eq!(dm.line_at_row(r, n), (l, 0), "{ctx}: line at row {r}");
            assert_eq!(dm.line_rows_of(buf, l).starts, fresh.line_rows_of(buf, l).starts, "{ctx}: starts of line {l}");
            assert_eq!(dm.line_rows_of(buf, l).starts.len() as u32, dm.line_rows(l), "{ctx}: count of line {l}");
        }
    }
}

fn random_hidden(r: &mut Rng, n: u32) -> Vec<(u32, u32)> {
    let mut v = Vec::new();
    for _ in 0..r.below(4) {
        let a = r.below(n as u64) as u32;
        let b = (a + r.below(6) as u32).min(n.saturating_sub(1));
        if a >= 1 && a <= b {
            v.push((a, b));
        }
    }
    v
}

#[test]
fn incremental_equals_from_scratch_over_random_edits() {
    for seed in 0..40u64 {
        let mut r = Rng(seed * 7919 + 13);
        let n = 400 + r.below(3000) as usize;
        let text = word_text(&mut r, n);
        let mut buf = Buffer::from_str(&text);
        buf.tab_width = 4;
        let width = 4 + r.below(40) as u32;
        let indent = [WrapIndent::None, WrapIndent::Same, WrapIndent::Indent, WrapIndent::DeepIndent][r.below(4) as usize];
        let mut dm = DisplayMap::default();
        dm.configure(&buf, Some(WrapParams { width, tab: 4, indent }));
        let mut hidden = random_hidden(&mut r, buf.len_lines() as u32);
        dm.set_hidden(&buf, hidden.clone());
        hidden = dm.hidden().to_vec();
        for step in 0..30 {
            let len = buf.len_bytes();
            let a = buf.clip_offset(r.below(len as u64 + 1) as usize);
            let b = buf.clip_offset((a + r.below(20) as usize).min(len));
            let k = r.below(12) as usize;
            let ins = word_text(&mut r, k);
            let edits = buf.edit(&[(a..b, ins.as_str())]);
            if edits.is_empty() {
                continue;
            }
            if r.below(5) == 0 {
                hidden = random_hidden(&mut r, buf.len_lines() as u32);
                dm.edit(&buf, &edits, hidden.clone(), true);
                hidden = dm.hidden().to_vec();
            } else {
                // Shift the hidden ranges like folds do (drop the touched ones).
                let e = &edits[0];
                let (s, oe, ne) = (e.start_point.row, e.old_end_point.row, e.new_end_point.row);
                let d = ne as i64 - oe as i64;
                let before = hidden.len();
                hidden.retain(|h| !(s <= h.1 && oe + 1 >= h.0));
                for h in &mut hidden {
                    if h.0 > oe {
                        h.0 = (h.0 as i64 + d) as u32;
                        h.1 = (h.1 as i64 + d) as u32;
                    }
                }
                dm.edit(&buf, &edits, hidden.clone(), hidden.len() != before);
            }
            if step % 3 == 0 {
                // Some steps compare before any progressive work ran.
                let mut copy = dm.clone();
                check(&mut copy, &buf, &format!("seed {seed} step {step} width {width}"));
            }
        }
        check(&mut dm, &buf, &format!("seed {seed} end"));
    }
}

#[test]
fn widths_change_and_rebuild() {
    let mut r = Rng(3);
    let text = word_text(&mut r, 5000);
    let buf = Buffer::from_str(&text);
    let mut dm = DisplayMap::default();
    for w in [10, 40, 7, 80, 1, 2] {
        assert!(dm.configure(&buf, Some(WrapParams { width: w, tab: 4, indent: WrapIndent::Same })));
        check(&mut dm, &buf, &format!("width {w}"));
    }
    assert!(dm.configure(&buf, None));
    assert!(dm.is_identity());
    assert_eq!(dm.total_rows(buf.len_lines() as u32), buf.len_lines() as u64);
}

#[test]
fn long_lines_rewrap_incrementally_and_progressively() {
    for seed in 0..6u64 {
        let mut r = Rng(seed + 99);
        let mut text = String::new();
        for _ in 0..3 {
            text.push_str(&word_text(&mut r, 200).replace('\n', " "));
            text.push('\n');
            // A line longer than LONG_WRAP.
            let n = LONG_WRAP + 5000 + r.below(20000) as usize;
            text.push_str(&word_text(&mut r, n).replace('\n', " "));
            text.push('\n');
        }
        let mut buf = Buffer::from_str(&text);
        buf.tab_width = 4;
        let mut dm = DisplayMap::default();
        dm.configure(&buf, Some(WrapParams { width: 30 + r.below(50) as u32, tab: 4, indent: WrapIndent::Same }));
        check(&mut dm, &buf, "built");
        for step in 0..40 {
            // Edit inside one of the long lines (single-line edits).
            let row = 1 + 2 * r.below(3) as u32;
            let ls = buf.line_start(row);
            let ll = buf.line_len(row);
            let a = buf.clip_offset(ls + r.below(ll as u64) as usize);
            let b = buf.clip_offset((a + r.below(8) as usize).min(ls + ll));
            let k = r.below(10) as usize;
            let ins = word_text(&mut r, k).replace('\n', " ");
            let edits = buf.edit(&[(a..b, ins.as_str())]);
            dm.edit(&buf, &edits, Vec::new(), false);
            assert!(dm.last_cost <= 4 * LONG_EDIT_BUDGET, "an edit wrapped {} bytes", dm.last_cost);
            if step % 5 == 0 {
                let mut copy = dm.clone();
                check(&mut copy, &buf, &format!("seed {seed} step {step}"));
            }
        }
        check(&mut dm, &buf, &format!("seed {seed} end"));
    }
}

#[test]
fn progressive_work_is_bounded() {
    let mut r = Rng(5);
    let text = word_text(&mut r, EAGER_BYTES + (2 << 20));
    let buf = Buffer::from_str(&text);
    let mut dm = DisplayMap::default();
    dm.configure(&buf, Some(WrapParams { width: 20, tab: 4, indent: WrapIndent::None }));
    assert!(dm.pending(), "a big document is wrapped progressively");
    let mut frames = 0;
    while dm.work(&buf, 1 << 20) {
        assert!(dm.last_cost <= (1 << 20) + CHUNK_MAX_BYTES, "frame cost {}", dm.last_cost);
        frames += 1;
        assert!(frames < 100);
    }
    assert!(dm.progress(&buf).is_none());
    check(&mut dm, &buf, "done");
}

#[test]
fn folds_only_rows() {
    let buf = Buffer::from_str(&"x\n".repeat(20));
    let mut dm = DisplayMap::default();
    dm.set_hidden(&buf, vec![(3, 5), (10, 10), (6, 7)]);
    assert_eq!(dm.hidden(), &[(3, 7), (10, 10)]);
    assert_eq!(dm.total_rows(21), 21 - 6);
    assert_eq!(dm.row_of_line(2), 2);
    assert_eq!(dm.row_of_line(8), 3);
    assert_eq!(dm.row_of_line(5), 2, "a hidden line maps to its fold header");
    assert_eq!(dm.line_at_row(3, 21), (8, 0));
    assert_eq!(dm.line_at_row(5, 21), (11, 0));
    for l in 0..21 {
        if !dm.is_hidden(l) {
            assert_eq!(dm.line_at_row(dm.row_of_line(l), 21), (l, 0));
        }
    }
}
