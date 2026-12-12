//! Minimal edits and line hunks.
//!
//! An agent's `fs/write_text_file` carries the WHOLE new file. Applying it as one
//! replacement would re-attribute every char to the agent and make earlier groups
//! unrevertable; [`minimal_edits`] reduces it to the text that really changes (the same
//! idea as the app's `docs::diff::minimize`, simpler cost model): common prefix / suffix
//! trimmed, a line diff of the rest, equal-sized replaced blocks of up to 64 lines
//! char-diffed per line. Bounded: a 50 ms diff deadline and at most [`MAX_PIECES`]
//! pieces, past which the trimmed middle is replaced as one piece. The result always
//! reproduces `new` exactly (tested).

use std::ops::Range;
use std::time::Duration;

use similar::{DiffOp, TextDiff};

/// Most pieces one call emits.
pub const MAX_PIECES: usize = 5000;

/// Edits (byte ranges in `old`, sorted, non-overlapping) that turn `old` into `new`.
pub fn minimal_edits(old: &str, new: &str) -> Vec<(Range<usize>, String)> {
    if old == new {
        return Vec::new();
    }
    // common prefix / suffix at line granularity
    let pre = common_prefix_lines(old, new);
    let suf = common_suffix_lines(&old[pre..], &new[pre..]);
    let (om, nm) = (&old[pre..old.len() - suf], &new[pre..new.len() - suf]);
    let mut out = Vec::new();
    if !om.contains('\n') && !nm.contains('\n') || om.len() + nm.len() < 256 {
        char_pieces(om, nm, pre, &mut out);
    } else {
        let diff = TextDiff::configure().timeout(Duration::from_millis(50)).diff_lines(om, nm);
        let ostarts = line_starts(om);
        let nstarts = line_starts(nm);
        let oline = |i: usize| ostarts.get(i).copied().unwrap_or(om.len());
        let nline = |i: usize| nstarts.get(i).copied().unwrap_or(nm.len());
        for op in diff.ops() {
            match *op {
                DiffOp::Equal { .. } => {}
                DiffOp::Delete { old_index, old_len, .. } => {
                    out.push((pre + oline(old_index)..pre + oline(old_index + old_len), String::new()));
                }
                DiffOp::Insert { old_index, new_index, new_len } => {
                    let at = pre + oline(old_index);
                    out.push((at..at, nm[nline(new_index)..nline(new_index + new_len)].to_string()));
                }
                DiffOp::Replace { old_index, old_len, new_index, new_len } => {
                    if old_len == new_len && old_len <= 64 {
                        for k in 0..old_len {
                            let (oa, ob) = (oline(old_index + k), oline(old_index + k + 1));
                            let (na, nb) = (nline(new_index + k), nline(new_index + k + 1));
                            if ob - oa > 4000 || nb - na > 4000 {
                                out.push((pre + oa..pre + ob, nm[na..nb].to_string()));
                            } else {
                                char_pieces(&om[oa..ob], &nm[na..nb], pre + oa, &mut out);
                            }
                        }
                    } else {
                        out.push((
                            pre + oline(old_index)..pre + oline(old_index + old_len),
                            nm[nline(new_index)..nline(new_index + new_len)].to_string(),
                        ));
                    }
                }
            }
            if out.len() > MAX_PIECES {
                break;
            }
        }
    }
    if out.len() > MAX_PIECES {
        return vec![(pre..old.len() - suf, nm.to_string())];
    }
    merge_adjacent(out)
}

/// Char diff of two short strings, offsets shifted by `base`.
fn char_pieces(o: &str, n: &str, base: usize, out: &mut Vec<(Range<usize>, String)>) {
    if o == n {
        return;
    }
    // trim common prefix / suffix by chars first (cheap and exact)
    let p = o.char_indices().zip(n.chars()).take_while(|((_, a), b)| a == b).last().map_or(0, |((i, a), _)| i + a.len_utf8());
    let (o2, n2) = (&o[p..], &n[p..]);
    let s = o2
        .chars()
        .rev()
        .zip(n2.chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>()
        .min(o2.len())
        .min(n2.len());
    let (o3, n3) = (&o2[..o2.len() - s], &n2[..n2.len() - s]);
    let base = base + p;
    if o3.is_empty() || n3.is_empty() || o3.len() + n3.len() > 2000 {
        out.push((base..base + o3.len(), n3.to_string()));
        return;
    }
    let diff = TextDiff::configure().timeout(Duration::from_millis(10)).diff_chars(o3, n3);
    let ob: Vec<usize> = o3.char_indices().map(|(i, _)| i).chain(std::iter::once(o3.len())).collect();
    let nb: Vec<usize> = n3.char_indices().map(|(i, _)| i).chain(std::iter::once(n3.len())).collect();
    for op in diff.ops() {
        let (_, or, nr) = op.as_tag_tuple();
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        out.push((base + ob[or.start]..base + ob[or.end], n3[nb[nr.start]..nb[nr.end]].to_string()));
    }
}

/// Merge pieces that touch (end == next start) into one.
fn merge_adjacent(v: Vec<(Range<usize>, String)>) -> Vec<(Range<usize>, String)> {
    let mut out: Vec<(Range<usize>, String)> = Vec::with_capacity(v.len());
    for (r, t) in v {
        if let Some((lr, lt)) = out.last_mut()
            && lr.end == r.start
        {
            lr.end = r.end;
            lt.push_str(&t);
            continue;
        }
        out.push((r, t));
    }
    out
}

fn line_starts(s: &str) -> Vec<usize> {
    let mut v = vec![0];
    v.extend(s.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i + 1).filter(|&i| i < s.len()));
    v
}

fn common_prefix_lines(a: &str, b: &str) -> usize {
    let mut last_nl = 0;
    for (i, (x, y)) in a.bytes().zip(b.bytes()).enumerate() {
        if x != y {
            return last_nl;
        }
        if x == b'\n' {
            last_nl = i + 1;
        }
    }
    let n = a.len().min(b.len());
    // one is a prefix of the other: keep whole lines only
    if a.len() == b.len() { n } else { last_nl }
}

fn common_suffix_lines(a: &str, b: &str) -> usize {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let mut n = 0;
    let mut last = 0;
    while n < ab.len() && n < bb.len() && ab[ab.len() - 1 - n] == bb[bb.len() - 1 - n] {
        n += 1;
        // a suffix that starts right after a newline (or at a line start) is whole lines
        let ai = ab.len() - n;
        if ai == 0 || ab[ai - 1] == b'\n' {
            let bi = bb.len() - n;
            if bi == 0 || bb[bi - 1] == b'\n' {
                last = n;
            }
        }
    }
    last
}

/// Apply sorted, non-overlapping edits to `text`.
pub fn apply(text: &str, edits: &[(Range<usize>, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (r, t) in edits {
        out.push_str(&text[at..r.start]);
        out.push_str(t);
        at = r.end;
    }
    out.push_str(&text[at..]);
    out
}

/// A changed block of lines (0-based, half-open line ranges).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineHunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// Line hunks between two texts (250 ms deadline: a huge diff degrades to coarser hunks,
/// never to a wrong one).
pub fn line_hunks(old: &str, new: &str) -> Vec<LineHunk> {
    if old == new {
        return Vec::new();
    }
    let diff = TextDiff::configure().timeout(Duration::from_millis(250)).diff_lines(old, new);
    let mut out: Vec<LineHunk> = Vec::new();
    for op in diff.ops() {
        let (_, o, n) = op.as_tag_tuple();
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.old.end == o.start
            && last.new.end == n.start
        {
            last.old.end = o.end;
            last.new.end = n.end;
            continue;
        }
        out.push(LineHunk { old: o, new: n });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::XorShift;

    fn check(old: &str, new: &str) -> Vec<(Range<usize>, String)> {
        let e = minimal_edits(old, new);
        assert_eq!(apply(old, &e), new, "old={old:?} new={new:?} edits={e:?}");
        for w in e.windows(2) {
            assert!(w[0].0.end <= w[1].0.start);
        }
        e
    }

    #[test]
    fn small_and_exact() {
        assert!(check("abc", "abc").is_empty());
        assert_eq!(check("fn a() {}\nfn b() {}\n", "fn a() {}\nfn c() {}\n"), vec![(13..14, "c".into())]);
        let e = check("line1\nline2\nline3\n", "line1\nLINE2\nline3\nline4\n");
        assert!(e.iter().all(|(r, _)| r.start >= 6), "{e:?}");
        check("", "new file\n");
        check("old\n", "");
        check("a\nb\nc", "a\nb\nc\n");
        check("héllo wörld\n", "hello world\n");
    }

    #[test]
    fn whole_file_rewrite_keeps_untouched_lines() {
        let old: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let mut new = old.replace("line 50\n", "line fifty\n");
        new.push_str("tail\n");
        let e = check(&old, &new);
        let touched: usize = e.iter().map(|(r, _)| r.len()).sum();
        assert!(touched < 10, "{e:?}");
    }

    #[test]
    fn random_texts_roundtrip() {
        let mut rng = XorShift::new(7);
        let alphabet = ["a", "b", "\n", "é", " ", "fn ", "{", "}", "日本"];
        for _ in 0..2000 {
            let mk = |rng: &mut XorShift| -> String { (0..rng.below(60)).map(|_| alphabet[rng.below(alphabet.len())]).collect() };
            let a = mk(&mut rng);
            let b = if rng.below(3) == 0 { mk(&mut rng) } else {
                let mut b = a.clone();
                for _ in 0..rng.below(4) {
                    let mut i = rng.below(b.len() + 1);
                    while !b.is_char_boundary(i) {
                        i -= 1;
                    }
                    b.insert_str(i, alphabet[rng.below(alphabet.len())]);
                }
                b
            };
            check(&a, &b);
        }
    }

    #[test]
    fn hunks() {
        let h = line_hunks("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(h, vec![LineHunk { old: 1..2, new: 1..2 }, LineHunk { old: 3..3, new: 3..4 }]);
    }
}
