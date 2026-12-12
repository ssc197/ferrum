//! The incremental display map vs one built from scratch, with what the
//! crate's own test leaves out: CRLF, emoji (modifiers, ZWJ sequences), combining marks,
//! multi-range edits (multi-cursor), undo/redo, progressive work interrupted by edits,
//! tiny widths.

use ferrum::editor::display::DisplayMap;
use ferrum::editor::wrap::{WrapIndent, WrapParams};
use ferrum_text::Buffer;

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

const PIECES: &[&str] = &["\n", "\r\n", "\t", " ", " ", "漢", "👍🏽", "👨\u{200d}👩\u{200d}👧", "e\u{301}", "\u{300}", "a", "b", "word", ".", "\u{feff}", "ｗ", "\u{200b}"];

fn text(r: &mut Rng, n: usize) -> String {
    let mut s = String::new();
    while s.len() < n {
        s.push_str(PIECES[r.below(PIECES.len() as u64) as usize]);
    }
    s
}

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
            let a = dm.line_rows_of(buf, l).starts;
            let b = fresh.line_rows_of(buf, l).starts;
            if a != b {
                let i = a.iter().zip(b.iter()).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
                let ls = buf.line_start(l);
                let lo = a.get(i.saturating_sub(1)).map_or(0, |x| x.byte as usize);
                let snippet = buf.slice(ls + lo..(ls + lo + 160).min(ls + buf.line_len(l)));
                panic!("{ctx}: starts of line {l} differ at row {i} of {}/{}: incremental {:?} fresh {:?} (prev {:?}); text from prev start: {:?}", a.len(), b.len(), a.get(i), b.get(i), a.get(i.saturating_sub(1)), snippet);
            }
            assert_eq!(a.len() as u32, dm.line_rows(l), "{ctx}: count of line {l}");
            // every row start is on a char boundary of the line
            let line_start = buf.line_start(l);
            for s in &a {
                let off = line_start + s.byte as usize;
                assert_eq!(buf.clip_offset(off), off, "{ctx}: row start inside a character, line {l}");
            }
        }
    }
    // every row maps back into a visible line
    let total = dm.total_rows(n);
    let mut r = 0;
    while r < total {
        let (l, sub) = dm.line_at_row(r, n);
        assert!(!dm.is_hidden(l), "{ctx}: row {r} -> hidden line {l}");
        assert!(sub < dm.line_rows(l), "{ctx}: row {r} sub {sub}");
        r += 1 + total / 500;
    }
}

fn hidden_random(r: &mut Rng, n: u32) -> Vec<(u32, u32)> {
    let mut v = Vec::new();
    for _ in 0..r.below(5) {
        let a = r.below(n as u64) as u32;
        let b = (a + r.below(8) as u32).min(n.saturating_sub(1));
        if a >= 1 && a <= b {
            v.push((a, b));
        }
    }
    v
}

fn run_seed(seed: u64, size: usize, steps: usize, budget: usize) {
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0xabcdef);
    let t = text(&mut r, size);
    let mut buf = Buffer::from_str(&t);
    buf.tab_width = 1 + r.below(8) as u32;
    let width = 1 + r.below(30) as u32;
    let indent = [WrapIndent::None, WrapIndent::Same, WrapIndent::Indent, WrapIndent::DeepIndent][r.below(4) as usize];
    let mut dm = DisplayMap::default();
    dm.configure(&buf, Some(WrapParams { width, tab: buf.tab_width, indent }));
    dm.set_hidden(&buf, hidden_random(&mut r, buf.len_lines() as u32));
    for step in 0..steps {
        // progressive work, sometimes interrupted
        if r.below(2) == 0 {
            dm.work(&buf, budget);
        }
        let op = r.below(10);
        let edits = if op == 0 {
            buf.undo().map(|u| u.edits).unwrap_or_default()
        } else if op == 1 {
            buf.redo().map(|u| u.edits).unwrap_or_default()
        } else {
            // 1..5 non-overlapping ranges (multi-cursor)
            let len = buf.len_bytes();
            let k = 1 + r.below(5) as usize;
            let mut pts: Vec<usize> = (0..2 * k).map(|_| buf.clip_offset(r.below(len as u64 + 1) as usize)).collect();
            pts.sort();
            let ins: Vec<String> = (0..k).map(|_| { let n = r.below(6) as usize; text(&mut r, n) }).collect();
            let mut ranges: Vec<(std::ops::Range<usize>, &str)> = Vec::new();
            for i in 0..k {
                let (a, mut b) = (pts[2 * i], pts[2 * i + 1]);
                if b - a > 40 {
                    b = buf.clip_offset(a + 40);
                }
                ranges.push((a..b, ins[i].as_str()));
            }
            let e = buf.edit(&ranges);
            if r.below(4) == 0 {
                buf.break_undo_group();
            }
            e
        };
        if edits.is_empty() {
            continue;
        }
        let n = buf.len_lines() as u32;
        let hidden: Vec<(u32, u32)> = if r.below(4) == 0 {
            hidden_random(&mut r, n)
        } else {
            dm.hidden().iter().copied().filter(|h| h.1 < n && h.0 >= 1).collect()
        };
        dm.edit(&buf, &edits, hidden, true);
        if step % 4 == 0 {
            let mut copy = dm.clone();
            check(&mut copy, &buf, &format!("seed {seed} step {step} width {width} tab {} indent {indent:?}", buf.tab_width));
        }
    }
    check(&mut dm, &buf, &format!("seed {seed} end"));
}

#[test]
fn display_map_random_edits_wide_chars_crlf_multi_cursor_undo() {
    let seeds: u64 = std::env::var("R6_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    for seed in 0..seeds {
        run_seed(seed, 200 + (seed as usize * 37) % 4000, 40, 1 << 12);
    }
}

/// Edits while a big document is still being wrapped progressively (above the eager size).
#[test]
fn display_map_edits_during_progressive_wrap() {
    for seed in 0..3u64 {
        run_seed(1000 + seed, (4 << 20) + (1 << 20), 12, 1 << 18);
    }
}

/// Very long single lines (beyond LONG_WRAP) with wide characters and edits.
#[test]
fn display_map_long_lines_wide_chars() {
    for seed in 0..std::env::var("R6_LONG_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(6u64) {
        if std::env::var("R6_SEED").ok().is_some_and(|v| v != seed.to_string()) { continue; }
        let mut r = Rng(seed + 7);
        let mut t = String::new();
        for _ in 0..2 {
            t.push_str(&text(&mut r, 100).replace(['\n', '\r'], " "));
            t.push('\n');
            let n = 80_000 + r.below(40_000) as usize;
            t.push_str(&text(&mut r, n).replace(['\n', '\r'], " "));
            t.push('\n');
        }
        let mut buf = Buffer::from_str(&t);
        buf.tab_width = 4;
        let mut dm = DisplayMap::default();
        dm.configure(&buf, Some(WrapParams { width: 3 + r.below(60) as u32, tab: 4, indent: WrapIndent::Same }));
        for step in 0..30 {
            let row = 1 + 2 * r.below(2) as u32;
            let ls = buf.line_start(row);
            let ll = buf.line_len(row);
            let a = buf.clip_offset(ls + r.below(ll as u64) as usize);
            let b = buf.clip_offset((a + r.below(12) as usize).min(ls + ll));
            let n = r.below(8) as usize;
            let ins = text(&mut r, n).replace(['\n', '\r'], " ");
            let edits = buf.edit(&[(a..b, ins.as_str())]);
            dm.edit(&buf, &edits, Vec::new(), false);
            if step % 6 == 0 || std::env::var_os("R6_EVERY").is_some() {
                let mut copy = dm.clone();
                check(&mut copy, &buf, &format!("long seed {seed} step {step} edit {a}..{b} -> {ins:?} width {:?}", dm.wrap()));
            }
        }
        check(&mut dm, &buf, &format!("long seed {seed} end"));
    }
}

/// The same with ASCII only (words, spaces, tabs): the long-line column bookkeeping.
#[test]
fn display_map_long_lines_ascii_tabs() {
    for seed in 0..12u64 {
        let mut r = Rng(seed + 70);
        let gen_ = |r: &mut Rng, n: usize| {
            let mut s = String::new();
            while s.len() < n {
                s.push_str(["a", "word", " ", "\t"][r.below(4) as usize]);
            }
            s
        };
        let mut t = String::from("x\n");
        let n = 80_000 + r.below(40_000) as usize;
        t.push_str(&gen_(&mut r, n));
        t.push('\n');
        let mut buf = Buffer::from_str(&t);
        buf.tab_width = 4;
        let mut dm = DisplayMap::default();
        dm.configure(&buf, Some(WrapParams { width: 3 + r.below(60) as u32, tab: 4, indent: WrapIndent::Same }));
        for step in 0..30 {
            let ls = buf.line_start(1);
            let ll = buf.line_len(1);
            let a = buf.clip_offset(ls + r.below(ll as u64) as usize);
            let b = buf.clip_offset((a + r.below(12) as usize).min(ls + ll));
            let k = r.below(8) as usize;
            let ins = gen_(&mut r, k);
            let edits = buf.edit(&[(a..b, ins.as_str())]);
            dm.edit(&buf, &edits, Vec::new(), false);
            let mut copy = dm.clone();
            check(&mut copy, &buf, &format!("ascii seed {seed} step {step} edit {a}..{b} -> {ins:?}"));
        }
    }
}
