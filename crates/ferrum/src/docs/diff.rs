//! Recover the `TextEdit`s a command applied by diffing the rope before and after.
//!
//! `ferrum_text::commands` do not return their edits, so after each command we compare
//! the previous rope (an O(1) clone taken before the command) with the new one. Ropes
//! share unchanged leaves structurally, so identical chunks are skipped by pointer
//! comparison; only the changed regions are compared byte-wise. Result: sequential
//! `TextEdit`s exactly like `Buffer::edit` returns (feed them to tree-sitter / LSP).

use ferrum_text::{Point, Rope, RopeSlice, TextEdit};
use std::collections::HashMap;

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && (std::ptr::eq(a.as_ptr(), b.as_ptr()) || a == b)
}

/// Changed regions as (old byte range, new byte range), ascending.
fn regions(old: &Rope, new: &Rope) -> Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let (mut oi, mut o_off) = (old.chunks(), 0usize);
    let (mut ni, mut n_off) = (new.chunks(), 0usize);
    let mut oc = oi.next();
    let mut nc = ni.next();
    loop {
        match (oc, nc) {
            (None, None) => break,
            (Some(a), Some(b)) if same(a, b) => {
                o_off += a.len();
                n_off += b.len();
                oc = oi.next();
                nc = ni.next();
            }
            _ => {
                // Differing region: scan ahead on both sides until a chunk of one side
                // reappears on the other (shared leaf => resynchronised).
                let (os, ns) = (o_off, n_off);
                let mut seen_old: HashMap<(usize, usize), usize> = HashMap::new();
                let mut seen_new: HashMap<(usize, usize), usize> = HashMap::new();
                let (mut po, mut pn) = (o_off, n_off);
                let mut sync: Option<(usize, usize)> = None;
                let key = |s: &str| (s.as_ptr() as usize, s.len());
                loop {
                    if oc.is_none() && nc.is_none() {
                        break;
                    }
                    if let Some(a) = oc {
                        if let Some(&npos) = seen_new.get(&key(a)) {
                            sync = Some((po, npos));
                            break;
                        }
                        seen_old.insert(key(a), po);
                    }
                    if let Some(b) = nc {
                        if let Some(&opos) = seen_old.get(&key(b)) {
                            sync = Some((opos, pn));
                            break;
                        }
                        seen_new.insert(key(b), pn);
                    }
                    if let Some(a) = oc {
                        po += a.len();
                        oc = oi.next();
                    }
                    if let Some(b) = nc {
                        pn += b.len();
                        nc = ni.next();
                    }
                }
                match sync {
                    Some((oe, ne)) => {
                        out.push((os..oe, ns..ne));
                        // Re-seek both iterators to the sync point.
                        let (c, start, _, _) = old.chunks_at_byte(oe);
                        oi = c;
                        o_off = start;
                        oc = oi.next();
                        let (c, start, _, _) = new.chunks_at_byte(ne);
                        ni = c;
                        n_off = start;
                        nc = ni.next();
                        // chunks_at_byte may start before the sync byte only if the sync
                        // point is not a chunk start; it always is, but stay safe:
                        if o_off != oe || n_off != ne {
                            out.pop();
                            out.push((os..old.len_bytes(), ns..new.len_bytes()));
                            break;
                        }
                    }
                    None => {
                        out.push((os..old.len_bytes(), ns..new.len_bytes()));
                        break;
                    }
                }
            }
        }
    }
    out
}

fn common_prefix(a: RopeSlice<'_>, b: RopeSlice<'_>) -> usize {
    let mut n = 0;
    let mut ac = a.chunks();
    let mut bc = b.chunks();
    let (mut x, mut y) = (ac.next().unwrap_or(""), bc.next().unwrap_or(""));
    loop {
        if x.is_empty() {
            match ac.next() {
                Some(c) => x = c,
                None => return n,
            }
            continue;
        }
        if y.is_empty() {
            match bc.next() {
                Some(c) => y = c,
                None => return n,
            }
            continue;
        }
        let k = x
            .as_bytes()
            .iter()
            .zip(y.as_bytes())
            .take_while(|(p, q)| p == q)
            .count();
        n += k;
        if k < x.len().min(y.len()) {
            return n;
        }
        x = &x[k..];
        y = &y[k..];
    }
}

fn common_suffix(a: RopeSlice<'_>, b: RopeSlice<'_>, limit: usize) -> usize {
    let mut n = 0;
    let mut ab = a.bytes_at(a.len_bytes());
    let mut bb = b.bytes_at(b.len_bytes());
    while n < limit {
        match (ab.prev(), bb.prev()) {
            (Some(p), Some(q)) if p == q => n += 1,
            _ => break,
        }
    }
    n
}

fn is_boundary(r: RopeSlice<'_>, i: usize) -> bool {
    if i == 0 || i >= r.len_bytes() {
        return true;
    }
    // A byte is a char boundary unless it is a UTF-8 continuation byte.
    (r.byte(i) & 0xC0) != 0x80
}

fn point_at(r: &Rope, b: usize) -> Point {
    let line = r.byte_to_line(b);
    Point::new(line as u32, (b - r.line_to_byte(line)) as u32)
}

fn lsp_at(r: &Rope, b: usize) -> (u32, u32) {
    let line = r.byte_to_line(b);
    let c = r.byte_to_char(b);
    let lc = r.line_to_char(line);
    let u = r.char_to_utf16_cu(c) - r.char_to_utf16_cu(lc);
    (line as u32, u as u32)
}

fn extend_point(p: Point, text: &str) -> Point {
    match text.rfind('\n') {
        None => Point::new(p.row, p.col + text.len() as u32),
        Some(i) => Point::new(
            p.row + text.bytes().filter(|&b| b == b'\n').count() as u32,
            (text.len() - i - 1) as u32,
        ),
    }
}

fn extend_lsp(p: (u32, u32), text: &str) -> (u32, u32) {
    let u16len = |s: &str| s.chars().map(char::len_utf16).sum::<usize>() as u32;
    match text.rfind('\n') {
        None => (p.0, p.1 + u16len(text)),
        Some(i) => (
            p.0 + text.bytes().filter(|&b| b == b'\n').count() as u32,
            u16len(&text[i + 1..]),
        ),
    }
}

/// Convert ascending sequential edits (as [`diff_ropes`] returns them) into
/// non-overlapping replacements in *original* coordinates (`Buffer::try_edit` input).
pub fn to_original(edits: &[TextEdit]) -> Vec<(std::ops::Range<usize>, String)> {
    let mut delta: isize = 0;
    edits
        .iter()
        .map(|e| {
            let s = (e.start_byte as isize - delta) as usize;
            let z = (e.old_end_byte as isize - delta) as usize;
            delta += e.new_text.len() as isize - (e.old_end_byte - e.start_byte) as isize;
            (s..z, e.new_text.clone())
        })
        .collect()
}

/// Minimal replacements (original coordinates) turning `old` into `new`.
pub fn replacements(old: &Rope, new: &Rope) -> Vec<(std::ops::Range<usize>, String)> {
    to_original(&diff_ropes(old, new))
}

/// Sequential edits transforming `old` into `new`.
pub fn diff_ropes(old: &Rope, new: &Rope) -> Vec<TextEdit> {
    let mut edits = Vec::new();
    let mut delta: isize = 0;
    for (or, nr) in regions(old, new) {
        let os = old.byte_slice(or.clone());
        let ns = new.byte_slice(nr.clone());
        let mut pre = common_prefix(os, ns);
        while pre > 0 && !(is_boundary(os, pre) && is_boundary(ns, pre)) {
            pre -= 1;
        }
        let limit = os.len_bytes().min(ns.len_bytes()) - pre;
        let mut suf = common_suffix(os, ns, limit);
        while suf > 0
            && !(is_boundary(os, os.len_bytes() - suf) && is_boundary(ns, ns.len_bytes() - suf))
        {
            suf -= 1;
        }
        let o0 = or.start + pre;
        let o1 = or.end - suf;
        let n0 = nr.start + pre;
        let n1 = nr.end - suf;
        if o0 == o1 && n0 == n1 {
            continue;
        }
        let old_text = old.byte_slice(o0..o1).to_string();
        let new_text = new.byte_slice(n0..n1).to_string();
        // Sequential coordinates: earlier edits applied, later not yet.
        let start = (o0 as isize + delta) as usize;
        debug_assert_eq!(start, n0);
        let start_point = point_at(new, n0);
        let start_lsp = lsp_at(new, n0);
        edits.push(TextEdit {
            start_byte: start,
            old_end_byte: start + old_text.len(),
            new_end_byte: start + new_text.len(),
            start_point,
            old_end_point: extend_point(start_point, &old_text),
            new_end_point: point_at(new, n1),
            start_lsp,
            old_end_lsp: extend_lsp(start_lsp, &old_text),
            new_text,
        });
        delta += (n1 - n0) as isize - (o1 - o0) as isize;
    }
    edits
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_text::{Buffer, SelectionSet, commands};

    fn apply(old: &str, edits: &[TextEdit]) -> String {
        // Sequential application.
        let mut s = old.to_string();
        for e in edits {
            s.replace_range(e.start_byte..e.old_end_byte, &e.new_text);
        }
        s
    }

    #[test]
    fn replacements_in_original_coordinates_rebuild_the_new_text() {
        let old = Buffer::from_str("alpha\nbeta\ngamma\ndelta\n");
        let mut b = Buffer::from_str("alpha\nbeta\ngamma\ndelta\n");
        b.edit(&[(0..5, "A"), (11..16, "GAMMA!!"), (23..23, "end")]);
        let reps = replacements(old.rope(), b.rope());
        let mut fresh = Buffer::from_str("alpha\nbeta\ngamma\ndelta\n");
        fresh.try_edit(&reps).expect("valid replacements");
        assert_eq!(fresh.text(), b.text());
    }

    #[test]
    fn single_and_multi_edits() {
        let text: String = (0..5000).map(|i| format!("line {i} with some text\n")).collect();
        let mut buf = Buffer::from_str(&text);
        let before = buf.rope().clone();
        // Two far-apart carets.
        let a = buf.line_start(10) + 3;
        let b = buf.line_start(4000) + 2;
        let mut sels = SelectionSet::from_vec(
            vec![ferrum_text::Selection::cursor(a), ferrum_text::Selection::cursor(b)],
            0,
        );
        commands::insert_text(&mut buf, &mut sels, "XY", &Default::default());
        let edits = diff_ropes(&before, buf.rope());
        assert_eq!(edits.len(), 2, "{edits:?}");
        assert_eq!(apply(&text, &edits), buf.text());
        assert_eq!(edits[0].start_point, Point::new(10, 3));
        assert_eq!(edits[1].start_point, Point::new(4000, 2));
        assert_eq!(edits[1].new_text, "XY");
    }

    #[test]
    fn deletes_unicode_and_lines() {
        let text = "héllo wörld\nsecond 世界 line\nthird\n".repeat(50);
        let mut buf = Buffer::from_str(&text);
        let before = buf.rope().clone();
        let mut sels = SelectionSet::cursor(buf.line_start(1) + 2);
        commands::delete_line(&mut buf, &mut sels);
        let edits = diff_ropes(&before, buf.rope());
        assert_eq!(apply(&text, &edits), buf.text());
        let before = buf.rope().clone();
        let mut sels = SelectionSet::cursor(buf.line_start(3) + 1);
        commands::move_lines(&mut buf, &mut sels, true);
        let edits = diff_ropes(&before, buf.rope());
        assert_eq!(apply(&before.to_string(), &edits), buf.text());
        for e in &edits {
            assert!(before.to_string().is_char_boundary(e.start_byte));
        }
        // No change.
        assert!(diff_ropes(buf.rope(), &buf.rope().clone()).is_empty());
    }

    #[test]
    fn whole_replace() {
        let old = Rope::from_str("abc");
        let new = Rope::from_str("xyz123");
        let e = diff_ropes(&old, &new);
        assert_eq!(apply("abc", &e), "xyz123");
        let e = diff_ropes(&new, &Rope::new());
        assert_eq!(apply("xyz123", &e), "");
    }

    /// `cargo test -p ferrum --release --lib diff_cost_on_an_80mb_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn diff_cost_on_an_80mb_file() {
        let line = "the quick brown fox jumps over the lazy dog 0123456789\n";
        let text = line.repeat(80 * 1024 * 1024 / line.len());
        let old = Rope::from_str(&text);
        for (name, at) in [("start", 10usize), ("middle", text.len() / 2), ("end", text.len() - 10)] {
            let mut new = old.clone();
            new.insert(at, "x");
            let mut times = Vec::new();
            for _ in 0..30 {
                let t0 = std::time::Instant::now();
                let e = diff_ropes(&old, &new);
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(e.len(), 1);
            }
            times.sort_by(|a, b| a.total_cmp(b));
            println!("diff_ropes 80 MB, 1-char insert at {name}: median {:.3} ms, max {:.3} ms", times[15], times[29]);
        }
        // What typing costs now: the buffer reports its own edits (no diff at all).
        let mut buf = Buffer::from_str(&text);
        for (name, at) in [("start", 10usize), ("middle", text.len() / 2), ("end", text.len() - 10)] {
            let mut times = Vec::new();
            for _ in 0..30 {
                let mut sels = SelectionSet::cursor(buf.clip_offset(at));
                let t0 = std::time::Instant::now();
                buf.begin_capture();
                commands::insert_text(&mut buf, &mut sels, "x", &Default::default());
                let (e, _) = buf.end_capture();
                times.push(t0.elapsed().as_secs_f64() * 1000.0);
                assert_eq!(e.len(), 1);
            }
            times.sort_by(|a, b| a.total_cmp(b));
            println!("captured typing 80 MB, 1-char insert at {name}: median {:.3} ms, max {:.3} ms", times[15], times[29]);
        }
    }
}
