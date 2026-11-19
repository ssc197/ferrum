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

// ---------------------------------------------------------------------------- minimal edits
//
// Cost model. A piece (one replacement the buffer applies) costs about a run record plus an
// attribution split in the op log (~150 B) whatever its size; text that is deleted and
// re-inserted costs its bytes twice and loses its attribution. So small edits inside mostly
// unchanged text are worth finding exactly, and a region where most of the text changed is
// cheaper — and no less truthful — as a few coarse replacements:
// - a region whose changed lines are paired one to one is char-diffed only when at most
//   half of its lines changed; past that each changed line is one (trimmed) replacement,
//   and when nearly every byte of the changed lines differs, the block is one replacement;
// - a chain of `SHORT_CHAIN`+ pieces separated by equal runs of at most `SHORT_GAP` chars on
//   one line is merged (a shredded line is one piece, not a dozen; spacing fixes around a
//   few operators stay exact);
// - the pieces of one call never cost more than `MAX_PIECES` ops (an insertion or deletion
//   is one, a replacement two), nor more than `PIECES_PER_KB` per KB of the replacement
//   given: past that, pieces separated by the shortest equal runs are merged until it fits;
// - the wall-clock budget is checked every few thousand units of work (a snake step, a
//   diagonal, a line); once it passes nothing more is refined: the rest of the input is
//   emitted as trimmed per-line or whole-block replacements (linear time);
// - a piece boundary never falls inside a grapheme cluster (a base char and its combining
//   marks, emoji modifier / ZWJ sequences, flags) unless the caller's own edit does.

/// Replacements larger than this (old or new side, bytes) are applied as given.
pub const MAX_MINIMIZE_BYTES: usize = 16 << 20;
/// Line-level diff gives up beyond this many inserted + deleted lines (positional pairing
/// or the trimmed replacement is used instead). Bounds the transient trace to ~4 MB.
const MAX_LINE_D: usize = 1000;
/// Char-level diff inside a changed line (or a small changed block).
const MAX_CHAR_D: usize = 256;
/// Longest line / block (chars) that is diffed char by char; longer ones are trimmed.
const MAX_CHAR_TOKENS: usize = 4000;
/// Wall-clock budget of one [`minimize`] call; past it, replacements are only trimmed.
const BUDGET: std::time::Duration = std::time::Duration::from_millis(50);
/// Most ops (a pure insertion or deletion is one, a replacement two) the pieces of one call
/// cost in the log, beyond two per edit given.
pub const MAX_PIECES: usize = 5000;
/// Most ops per KB of a replacement (old + new bytes), and the least ever allowed.
const PIECES_PER_KB: usize = 100;
const MIN_PIECES: usize = 32;
/// A chain of at least `SHORT_CHAIN` pieces separated by at most `SHORT_GAP` equal chars
/// (no newline) becomes one piece.
const SHORT_GAP: usize = 3;
const SHORT_CHAIN: usize = 6;
/// Above this share (per mille) of changed lines in a region, lines are replaced
/// whole (trimmed) instead of char-diffed.
const LINES_COARSE: usize = 500;
/// Above this share (per mille) of changed bytes in the changed lines, the block is one
/// replacement.
const BYTES_WHOLE: usize = 900;
/// Work units between two clock reads.
const TICK: u32 = 4096;

/// The wall-clock budget of one call, read every `TICK` units of work.
struct Budget {
    deadline: std::time::Instant,
    work: u32,
    expired: bool,
}

impl Budget {
    fn new(d: std::time::Duration) -> Budget {
        Budget { deadline: std::time::Instant::now() + d, work: 0, expired: false }
    }

    /// Account `n` units of work; true once the budget is spent.
    #[inline]
    fn tick(&mut self, n: usize) -> bool {
        if !self.expired {
            self.work = self.work.saturating_add(n as u32 + 1);
            if self.work >= TICK {
                self.work = 0;
                self.expired = std::time::Instant::now() > self.deadline;
            }
        }
        self.expired
    }
}

/// Equal runs `(a_start, b_start, len)` of a shortest edit script turning `a` into `b`
/// (Myers' O(ND) greedy algorithm), or `None` when more than `max_d` insertions +
/// deletions are needed or the budget ran out. Memory: `(D + 1)²` 4-byte entries.
fn myers<T: PartialEq>(a: &[T], b: &[T], max_d: usize, budget: &mut Budget) -> Option<Vec<(usize, usize, usize)>> {
    if a.len() >= i32::MAX as usize / 2 || b.len() >= i32::MAX as usize / 2 || budget.tick(0) {
        return None;
    }
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max_d = max_d.min(a.len() + b.len()) as isize;
    let off = max_d + 1;
    let at = |k: isize| (k + off) as usize;
    let snake = |mut x: isize, mut y: isize| {
        while x < n && y < m && a[x as usize] == b[y as usize] {
            x += 1;
            y += 1;
        }
        x
    };
    // The x after the move into diagonal `k` at step `d` (before the snake) and the
    // diagonal it came from, given the furthest x of step d - 1 (`get`, -1 = unreachable).
    let pick = |get: &dyn Fn(isize) -> isize, k: isize, d: isize| -> Option<(isize, isize)> {
        let down = (k < d).then(|| get(k + 1)).filter(|&px| px >= 0 && px - (k + 1) < m);
        let right = (k > -d).then(|| get(k - 1)).filter(|&px| px >= 0 && px < n).map(|px| px + 1);
        match (down, right) {
            (Some(dx), Some(rx)) if dx >= rx => Some((dx, k + 1)),
            (_, Some(rx)) => Some((rx, k - 1)),
            (Some(dx), None) => Some((dx, k + 1)),
            (None, None) => None,
        }
    };
    let mut v = vec![-1isize; (2 * max_d + 3) as usize];
    // Step d's furthest x for k in -d..=d, concatenated (step d starts at d²).
    let mut trace: Vec<i32> = Vec::new();
    let mut end = None;
    for d in 0..=max_d {
        let mut k = -d;
        while k <= d {
            let (x, from) = if d == 0 {
                (snake(0, 0), 0)
            } else {
                match pick(&|kk| v[at(kk)], k, d) {
                    Some((x0, _)) => (snake(x0, x0 - k), x0),
                    None => (-1, -1),
                }
            };
            // Every diagonal and snake step is work: the budget is honoured mid-round.
            if budget.tick((x - from).max(0) as usize) {
                return None;
            }
            v[at(k)] = x;
            k += 2;
        }
        trace.extend(v[at(-d)..=at(d)].iter().map(|&x| x as i32));
        let ke = n - m;
        if ke.abs() <= d && (d - ke) % 2 == 0 && v[at(ke)] == n {
            end = Some(d);
            break;
        }
    }
    let end = end?;
    let mut out = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (1..=end).rev() {
        let base = ((d - 1) * (d - 1)) as usize;
        let get = |kk: isize| trace[base + (kk + d - 1) as usize] as isize;
        let k = x - y;
        let (x0, from) = pick(&get, k, d)?;
        let y0 = x0 - k;
        if x > x0 {
            out.push((x0 as usize, y0 as usize, (x - x0) as usize));
        }
        x = get(from);
        y = x - from;
    }
    if x > 0 {
        out.push((0, 0, x as usize));
    }
    out.reverse();
    Some(out)
}

/// Changed blocks `(a range, b range)` between consecutive equal runs.
fn hunks(eq: &[(usize, usize, usize)], n: usize, m: usize) -> Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let (mut ai, mut bi) = (0, 0);
    for &(ea, eb, len) in eq {
        if ea > ai || eb > bi {
            out.push((ai..ea, bi..eb));
        }
        ai = ea + len;
        bi = eb + len;
    }
    if ai < n || bi < m {
        out.push((ai..n, bi..m));
    }
    out
}

fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

/// Whether byte `i` of `s` (a char boundary) is a grapheme cluster boundary, with the
/// engine's cluster rules (`ferrum_text::chars`): not before a combining mark / variation
/// selector / emoji modifier / ZWJ, not after a ZWJ, not inside a run of regional
/// indicators (flags).
/// The ends of `s` are boundaries.
fn is_cluster_boundary(s: &str, i: usize) -> bool {
    if i == 0 || i >= s.len() {
        return true;
    }
    let (Some(p), Some(n)) = (s[..i].chars().next_back(), s[i..].chars().next()) else { return true };
    if n == '\n' || p == '\n' {
        return true;
    }
    if ferrum_text::chars::is_extend(n) || n == '\u{200D}' || p == '\u{200D}' {
        return false;
    }
    // Never between two regional indicators: which of them pair into flags depends on
    // text before `s` (a substring), so a run of them is kept whole.
    !(is_regional_indicator(p) && is_regional_indicator(n))
}

/// Common prefix / suffix (bytes) of `a` and `b`, not overlapping, ending on grapheme
/// cluster boundaries of both (so no piece starts or ends inside a cluster).
fn trim_common(a: &str, b: &str) -> (usize, usize) {
    let mut p = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    while !(a.is_char_boundary(p) && b.is_char_boundary(p) && is_cluster_boundary(a, p) && is_cluster_boundary(b, p)) {
        p -= 1;
    }
    let limit = a.len().min(b.len()) - p;
    let mut s = a.bytes().rev().zip(b.bytes().rev()).take(limit).take_while(|(x, y)| x == y).count();
    while !(a.is_char_boundary(a.len() - s)
        && b.is_char_boundary(b.len() - s)
        && is_cluster_boundary(a, a.len() - s)
        && is_cluster_boundary(b, b.len() - s))
    {
        s -= 1;
    }
    (p, s)
}

/// A line with its hash (compared by hash first, then by text: never a false match).
struct Line<'a> {
    h: u64,
    s: &'a str,
}

impl PartialEq for Line<'_> {
    fn eq(&self, o: &Self) -> bool {
        self.h == o.h && self.s == o.s
    }
}

fn lines_of(s: &str) -> Vec<Line<'_>> {
    s.split_inclusive('\n')
        .map(|l| {
            // FNV-1a
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for &b in l.as_bytes() {
                h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
            }
            Line { h, s: l }
        })
        .collect()
}

type Piece = (std::ops::Range<usize>, String);

/// Minimal-edit builder for one replacement of `old` (at byte `base`) by `new`.
struct Minimizer<'o> {
    out: &'o mut Vec<Piece>,
    budget: &'o mut Budget,
}

impl Minimizer<'_> {
    /// `old` at `base` becomes `new`, as one piece trimmed to what differs.
    fn trimmed(&mut self, base: usize, old: &str, new: &str) {
        let (p, s) = trim_common(old, new);
        let (o, n) = (&old[p..old.len() - s], &new[p..new.len() - s]);
        if !(o.is_empty() && n.is_empty()) {
            self.out.push((base + p..base + p + o.len(), n.to_string()));
        }
    }

    /// `old` at `base` becomes `new`: trimmed, then char-diffed when small enough and the
    /// budget allows.
    fn chars(&mut self, base: usize, old: &str, new: &str) {
        let (p, s) = trim_common(old, new);
        let (o, n) = (&old[p..old.len() - s], &new[p..new.len() - s]);
        let base = base + p;
        if o.is_empty() || n.is_empty() {
            if !(o.is_empty() && n.is_empty()) {
                self.out.push((base..base + o.len(), n.to_string()));
            }
            return;
        }
        let (oc, nc): (Vec<char>, Vec<char>) = (o.chars().collect(), n.chars().collect());
        let eq = (oc.len() <= MAX_CHAR_TOKENS && nc.len() <= MAX_CHAR_TOKENS)
            .then(|| myers(&oc, &nc, MAX_CHAR_D, self.budget))
            .flatten();
        let Some(eq) = eq else {
            self.out.push((base..base + o.len(), n.to_string()));
            return;
        };
        // Byte offset of every char boundary (index = char index).
        let bytes = |s: &str| s.char_indices().map(|(i, _)| i).chain(std::iter::once(s.len())).collect::<Vec<_>>();
        let (ob, nb) = (bytes(o), bytes(n));
        // Widen every hunk over the equal chars around it to cluster boundaries of both
        // sides (merging hunks that meet): a hunk never splits a cluster.
        // Widening only crosses equal chars: it stops at the neighbouring hunk, and a hunk
        // that reaches its neighbour without finding a boundary is merged with it.
        let raw = hunks(&eq, oc.len(), nc.len());
        let mut hs: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> = Vec::new();
        for (k, (ar0, br0)) in raw.iter().enumerate() {
            let (mut ar, mut br) = (ar0.clone(), br0.clone());
            let (la, lb) = hs.last().map_or((0, 0), |(pa, pb)| (pa.end, pb.end));
            while ar.start > la && br.start > lb && !(is_cluster_boundary(o, ob[ar.start]) && is_cluster_boundary(n, nb[br.start])) {
                ar.start -= 1;
                br.start -= 1;
            }
            let (ra, rb) = raw.get(k + 1).map_or((oc.len(), nc.len()), |(a, b)| (a.start, b.start));
            while ar.end < ra && br.end < rb && !(is_cluster_boundary(o, ob[ar.end]) && is_cluster_boundary(n, nb[br.end])) {
                ar.end += 1;
                br.end += 1;
            }
            let boundary_at_start = is_cluster_boundary(o, ob[ar.start]) && is_cluster_boundary(n, nb[br.start]);
            match hs.last_mut() {
                Some((pa, pb)) if ar.start <= pa.end || br.start <= pb.end || !boundary_at_start => {
                    pa.end = ar.end;
                    pb.end = br.end;
                }
                _ => hs.push((ar, br)),
            }
        }
        for (ar, br) in hs {
            self.out.push((base + ob[ar.start]..base + ob[ar.end], n[nb[br.start]..nb[br.end]].to_string()));
        }
    }

    /// `old` at `base` becomes `new` (multi-line): line diff, then the changed blocks.
    fn lines(&mut self, base: usize, old: &str, new: &str) {
        let (ol, nl) = (lines_of(old), lines_of(new));
        self.budget.tick(ol.len() + nl.len());
        let offsets = |ls: &[Line<'_>]| {
            let mut v = Vec::with_capacity(ls.len() + 1);
            let mut at = 0;
            v.push(0);
            for l in ls {
                at += l.s.len();
                v.push(at);
            }
            v
        };
        let (oo, no) = (offsets(&ol), offsets(&nl));
        let hs = match myers(&ol, &nl, MAX_LINE_D, self.budget) {
            Some(eq) => hunks(&eq, ol.len(), nl.len()),
            // Too different for the bounded line diff (or out of time): a reindent keeps
            // its line count, so pair the lines in order; anything else is one (trimmed)
            // replacement.
            None if ol.len() == nl.len() => vec![(0..ol.len(), 0..nl.len())],
            None => {
                self.trimmed(base, old, new);
                return;
            }
        };
        // Share of the region's lines that changed: past LINES_COARSE, changed lines are
        // replaced whole rather than char-diffed.
        let changed: usize = hs
            .iter()
            .map(|(a, b)| if a.len() == b.len() { a.clone().filter(|&i| ol[i] != nl[b.start + i - a.start]).count() } else { a.len().max(b.len()) })
            .sum();
        let coarse = changed * 1000 > ol.len().max(nl.len()) * LINES_COARSE;
        for (ar, br) in hs {
            if ar.len() == br.len() {
                self.paired(base, old, new, (&ol, &nl), (&oo, &no), ar, br.start, coarse);
            } else if self.budget.tick(0) {
                self.trimmed(base + oo[ar.start], &old[oo[ar.start]..oo[ar.end]], &new[no[br.start]..no[br.end]]);
            } else {
                self.chars(base + oo[ar.start], &old[oo[ar.start]..oo[ar.end]], &new[no[br.start]..no[br.end]]);
            }
        }
    }

    /// Lines `ar` of `old` paired one to one with the lines from `b0` of `new`.
    #[allow(clippy::too_many_arguments)]
    fn paired(
        &mut self,
        base: usize,
        old: &str,
        new: &str,
        (ol, nl): (&[Line<'_>], &[Line<'_>]),
        (oo, no): (&[usize], &[usize]),
        ar: std::ops::Range<usize>,
        b0: usize,
        coarse: bool,
    ) {
        let mut changed = Vec::new();
        let (mut diff_bytes, mut all_bytes) = (0usize, 0usize);
        for i in ar.clone() {
            let (a, b) = (ol[i].s, nl[b0 + i - ar.start].s);
            if ol[i] != nl[b0 + i - ar.start] {
                let (p, s) = trim_common(a, b);
                diff_bytes += a.len() + b.len() - 2 * (p + s);
                all_bytes += a.len() + b.len();
                changed.push(i);
            }
        }
        self.budget.tick(ar.len());
        let (Some(&first), Some(&last)) = (changed.first(), changed.last()) else { return };
        if changed.len() >= 2 && diff_bytes * 1000 > all_bytes * BYTES_WHOLE {
            // Nearly everything in the changed lines differs: one replacement.
            let (j0, j1) = (b0 + first - ar.start, b0 + last - ar.start);
            self.trimmed(base + oo[first], &old[oo[first]..oo[last + 1]], &new[no[j0]..no[j1 + 1]]);
            return;
        }
        for i in changed {
            let b = nl[b0 + i - ar.start].s;
            if coarse || self.budget.tick(0) {
                self.trimmed(base + oo[i], ol[i].s, b);
            } else {
                self.chars(base + oo[i], ol[i].s, b);
            }
        }
    }
}

/// Merge chains of at least `SHORT_CHAIN` consecutive pieces (of one edit, over `old` at
/// `base`) each separated by at most `SHORT_GAP` equal chars on one line: a line the char
/// diff shredded into many tiny pieces becomes one; a few separate small edits (spacing
/// around operators) stay exact.
fn merge_short_gaps(old: &str, base: usize, pieces: &mut Vec<Piece>) {
    if pieces.len() < SHORT_CHAIN {
        return;
    }
    let short = |a: &Piece, b: &Piece| {
        let gap = &old[a.0.end - base..b.0.start - base];
        gap.chars().nth(SHORT_GAP).is_none() && !gap.contains('\n')
    };
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    let mut i = 0;
    while i < pieces.len() {
        let mut j = i;
        while j + 1 < pieces.len() && short(&pieces[j], &pieces[j + 1]) {
            j += 1;
        }
        if j + 1 - i >= SHORT_CHAIN {
            let mut t = String::new();
            for k in i..=j {
                if k > i {
                    t.push_str(&old[pieces[k - 1].0.end - base..pieces[k].0.start - base]);
                }
                t.push_str(&pieces[k].1);
            }
            out.push((pieces[i].0.start..pieces[j].0.end, t));
        } else {
            out.extend(pieces[i..=j].iter().cloned());
        }
        i = j + 1;
    }
    *pieces = out;
}

/// Ops a piece costs in the log: a deletion and / or an insertion.
fn weight(p: &Piece) -> usize {
    usize::from(!p.0.is_empty()) + usize::from(!p.1.is_empty())
}

/// Merge pieces (of one edit) across the shortest equal runs until they cost at most
/// `cap` ops (a pure insertion or deletion is one op, a replacement two).
fn coarsen(old: &str, base: usize, pieces: &mut Vec<Piece>, cap: usize) {
    let cap = cap.max(1);
    let mut total: usize = pieces.iter().map(weight).sum();
    if total <= cap || pieces.len() < 2 {
        return;
    }
    let n = pieces.len();
    let mut order: Vec<usize> = (0..n - 1).collect();
    order.sort_by_key(|&i| (pieces[i + 1].0.start - pieces[i].0.end, i));
    // Groups of consecutive pieces: `left[i]` leads to the group's first piece (union-find),
    // which holds whether the group deletes / inserts anything.
    let mut left: Vec<usize> = (0..n).collect();
    let mut del: Vec<bool> = pieces.iter().map(|p| !p.0.is_empty()).collect();
    let mut ins: Vec<bool> = pieces.iter().map(|p| !p.1.is_empty()).collect();
    fn find(left: &mut [usize], mut i: usize) -> usize {
        while left[i] != i {
            left[i] = left[left[i]];
            i = left[i];
        }
        i
    }
    let mut join = vec![false; n];
    for &i in &order {
        if total <= cap {
            break;
        }
        let (l, r) = (find(&mut left, i), i + 1);
        let gap = pieces[i + 1].0.start > pieces[i].0.end;
        let before = usize::from(del[l]) + usize::from(ins[l]) + usize::from(del[r]) + usize::from(ins[r]);
        del[l] = del[l] || del[r] || gap;
        ins[l] = ins[l] || ins[r] || gap;
        left[r] = l;
        join[i] = true;
        total = total + usize::from(del[l]) + usize::from(ins[l]) - before;
    }
    let mut out: Vec<Piece> = Vec::new();
    let mut joining = false;
    for (i, (r, t)) in pieces.drain(..).enumerate() {
        if joining && let Some((pr, pt)) = out.last_mut() {
            pt.push_str(&old[pr.end - base..r.start - base]);
            pt.push_str(&t);
            pr.end = r.end;
        } else {
            out.push((r, t));
        }
        joining = join[i];
    }
    *pieces = out;
}

/// The minimal form of non-overlapping replacements (original coordinates, as
/// `Buffer::try_edit` takes them) against `rope`: applying the result gives byte-identical
/// text, but unchanged text is never deleted and re-inserted where the edit is genuinely
/// small (so it keeps its attribution, later groups stay revertable, the op log and undo
/// history grow by what changed), and a mostly rewritten region costs a bounded number of
/// coarse pieces (see the cost model above).
///
/// Rule: inserted text is newline-normalised first (as the buffer does); each replacement
/// is trimmed to what differs (common prefix / suffix); a single-line remainder is
/// char-diffed; a multi-line one is line-diffed (Myers, at most [`MAX_LINE_D`] changed
/// lines), then lines paired within equal-sized changed blocks are char-diffed (at most
/// [`MAX_CHAR_D`] chars changed, lines up to [`MAX_CHAR_TOKENS`] chars) or replaced whole
/// when most lines / bytes changed. Beyond the line bound, equal line counts are paired in
/// order (a reindent); otherwise, past the 50 ms budget or above [`MAX_MINIMIZE_BYTES`],
/// the (trimmed) replacement is kept as given. At most [`MAX_PIECES`] ops (plus two per
/// edit given).
pub fn minimize(rope: &Rope, edits: &[(std::ops::Range<usize>, String)]) -> Vec<(std::ops::Range<usize>, String)> {
    let mut sorted: Vec<&(std::ops::Range<usize>, String)> = edits.iter().collect();
    // The buffer applies edits sorted (stably) by range: keep that order for the pieces.
    sorted.sort_by_key(|(r, _)| (r.start, r.end));
    let mut budget = Budget::new(BUDGET);
    // Per edit: its pieces, and its old text (for merging).
    let mut per_edit: Vec<(usize, String, Vec<Piece>)> = Vec::with_capacity(sorted.len());
    for (r, text) in sorted {
        let text = ferrum_text::chars::normalize_newlines(text);
        if r.is_empty() || r.len() > MAX_MINIMIZE_BYTES || text.len() > MAX_MINIMIZE_BYTES {
            per_edit.push((r.start, String::new(), vec![(r.clone(), text.into_owned())]));
            continue;
        }
        let old: String = rope.byte_slice(r.clone()).into();
        if old == text {
            continue;
        }
        let mut pieces = Vec::new();
        let (mut p, mut s) = trim_common(&old, &text);
        let mut m = Minimizer { out: &mut pieces, budget: &mut budget };
        let multi_line = old[p..old.len() - s].contains('\n') || text[p..text.len() - s].contains('\n');
        if multi_line {
            // Trim whole lines only, so both sides start and end on line boundaries and a
            // reindent pairs line with line.
            p = old[..p].rfind('\n').map_or(0, |i| i + 1);
            s = old[old.len() - s..].find('\n').map_or(0, |i| s - (i + 1));
        }
        let (o, n) = (&old[p..old.len() - s], &text[p..text.len() - s]);
        let base = r.start + p;
        if o.is_empty() || n.is_empty() {
            m.out.push((base..base + o.len(), n.to_string()));
        } else if multi_line {
            m.lines(base, o, n);
        } else {
            m.chars(base, o, n);
        }
        merge_short_gaps(&old, r.start, &mut pieces);
        let cap = ((old.len() + text.len()) * PIECES_PER_KB / 1024).max(MIN_PIECES);
        coarsen(&old, r.start, &mut pieces, cap);
        per_edit.push((r.start, old, pieces));
    }
    // The call's cap, shared in proportion (pieces never merge across the caller's edits:
    // offsets between them must map exactly as through the edits given).
    let total: usize = per_edit.iter().flat_map(|e| e.2.iter()).map(weight).sum();
    if total > MAX_PIECES + 2 * per_edit.len() {
        for (base, old, pieces) in &mut per_edit {
            let w: usize = pieces.iter().map(weight).sum();
            coarsen(old, *base, pieces, (w * MAX_PIECES / total).max(2));
        }
    }
    per_edit.into_iter().flat_map(|e| e.2).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_text::{Buffer, SelectionSet, commands};

    fn via_buffer(text: &str, edits: &[(std::ops::Range<usize>, String)]) -> String {
        let mut b = Buffer::from_str(text);
        b.try_edit(edits).expect("valid edits");
        b.text()
    }

    /// Minimised edits give byte-identical text and touch only what changed.
    fn check_min(text: &str, edits: &[(std::ops::Range<usize>, String)]) -> Vec<(std::ops::Range<usize>, String)> {
        let min = minimize(&Rope::from_str(text), edits);
        assert_eq!(via_buffer(text, &min), via_buffer(text, edits), "text {text:?} edits {edits:?} -> {min:?}");
        min
    }

    #[test]
    fn minimize_whole_document_replacement_to_the_changed_lines() {
        let text: String = (0..5000).map(|i| format!("    let value_{i} = compute({i});\n")).collect();
        let new = text.replace("let value_1000 = compute(1000);", "let value_1000 = compute( 1000 );").replace("value_4000 =", "value_4000  =");
        let min = check_min(&text, &[(0..text.len(), new.clone())]);
        assert_eq!(min.iter().map(|(r, t)| (r.len(), t.as_str())).collect::<Vec<_>>(), vec![(0, " "), (0, " "), (0, " ")], "{min:?}");
        // CRLF from the server: normalised like the buffer does.
        let crlf = new.replace('\n', "\r\n");
        let min = check_min(&text, &[(0..text.len(), crlf)]);
        assert_eq!(min.len(), 3);
        // Identical text: nothing at all.
        assert!(minimize(&Rope::from_str(&text), &[(0..text.len(), text.clone())]).is_empty());
    }

    #[test]
    fn minimize_keeps_human_chars_inside_a_reformatted_line() {
        let min = check_min("let a=1+2;\n", &[(0..11, "let a = 1 + 2;\n".into())]);
        assert!(min.iter().all(|(r, t)| r.is_empty() && t == " "), "{min:?}");
    }

    #[test]
    fn minimize_reindent_of_every_line_is_bounded_and_exact() {
        let text: String = (0..5000).map(|i| format!("item({i}, \"x\");\n")).collect();
        let new: String = text.lines().map(|l| format!("  {l}\n")).collect();
        let t0 = std::time::Instant::now();
        let min = check_min(&text, &[(0..text.len(), new)]);
        assert!(t0.elapsed() < std::time::Duration::from_secs(2), "{:?}", t0.elapsed());
        assert_eq!(min.len(), 5000);
        assert!(min.iter().all(|(r, t)| r.is_empty() && t == "  "));
        // Different line counts and everything changed: one replacement, still exact.
        let joined: String = text.lines().map(|l| format!("{l} ")).collect();
        check_min(&text, &[(0..text.len(), joined)]);
    }

    #[test]
    fn minimize_random_edits_match_the_original() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let alphabet = ["a", "b", "\n", " ", "é", "世", "\r\n", "ab\n"];
        for _ in 0..3000 {
            let text: String = (0..rnd(40)).map(|_| alphabet[rnd(alphabet.len())]).collect::<String>().replace('\r', "");
            let b = Buffer::from_str(&text);
            let mut cuts: Vec<usize> = (0..rnd(6)).map(|_| b.clip_offset(rnd(text.len() + 1))).collect();
            cuts.sort();
            let mut edits = Vec::new();
            for w in cuts.chunks(2) {
                let r = if w.len() == 2 { w[0]..w[1] } else { w[0]..w[0] };
                let mut t: String = b.slice(r.clone()).into_owned();
                for _ in 0..rnd(4) {
                    let at = { let c: Vec<usize> = t.char_indices().map(|(i, _)| i).chain([t.len()]).collect(); c[rnd(c.len())] };
                    t.insert_str(at, alphabet[rnd(alphabet.len())]);
                }
                if rnd(3) == 0 {
                    t = t.chars().rev().collect();
                }
                edits.push((r, t));
            }
            // Insertions at one offset stay in the given order.
            if rnd(4) == 0 && !edits.is_empty() {
                let r = edits[0].0.start..edits[0].0.start;
                edits.insert(0, (r, "Q".into()));
            }
            check_min(&text, &edits);
        }
    }

    #[test]
    fn myers_finds_a_shortest_script() {
        let d = |a: &str, b: &str| {
            let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
            let eq = myers(&a, &b, 100, &mut Budget::new(std::time::Duration::from_secs(1))).unwrap();
            a.len() + b.len() - 2 * eq.iter().map(|e| e.2).sum::<usize>()
        };
        assert_eq!(d("abcabba", "cbabac"), 5);
        assert_eq!(d("", "abc"), 3);
        assert_eq!(d("abc", ""), 3);
        assert_eq!(d("abc", "abc"), 0);
        assert!(myers(&['a'; 50], &['b'; 50], 10, &mut Budget::new(std::time::Duration::from_secs(1))).is_none());
    }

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
