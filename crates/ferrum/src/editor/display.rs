//! Display map of one editor view: logical (buffer) lines -> visual rows. Folds hide
//! lines, word wrap splits a line into several rows. Visual only: the rope is untouched.
//!
//! - **Identity** (no wrap, no fold): every query is the identity, edits cost nothing.
//! - **Folds only**: hidden line ranges with a prefix count; O(log folds) queries.
//! - **Wrap**: lines are grouped into chunks (~256 lines, at most ~1 MiB). A chunk is
//!   *exact* (per-line row counts known; `None` = every line is one row) or *estimated*
//!   (rows guessed from its byte size). Prefix sums over the chunks answer line <-> row.
//!   The chunks the viewport needs are made exact before painting; the rest are made
//!   exact progressively (`work`, a byte budget per frame) — small documents all at once
//!   when the map is built. An edit splices the chunks it touches and re-wraps only the
//!   lines it changed; lines longer than [`LONG_WRAP`] keep their row starts and are
//!   re-wrapped from the edited row until the new row starts meet the old ones again.

use super::wrap::{self, RowStart, WrapParams};
use ferrum_text::{Buffer, TextEdit};
use std::collections::BTreeMap;
use std::ops::Range;

pub const CHUNK_LINES: u32 = 256;
const CHUNK_SPLIT: u32 = 2 * CHUNK_LINES;
/// A chunk is split before it is made exact when it holds more than this many bytes.
pub const CHUNK_MAX_BYTES: usize = 1 << 20;
/// Lines longer than this are wrapped progressively and incrementally.
pub const LONG_WRAP: usize = 32 * 1024;
/// Documents up to this size are wrapped completely when the map is (re)built.
pub const EAGER_BYTES: usize = 4 << 20;
/// More edits than this in one change rebuild the map instead of splicing it.
const MAX_SPLICED_EDITS: usize = 64;
/// Bytes a long line is re-wrapped for right after an edit (it usually meets its old row
/// starts again within a row or two); what is left is done progressively.
const LONG_EDIT_BUDGET: usize = 64 * 1024;
const UNKNOWN: u32 = u32::MAX;

#[derive(Clone, Debug)]
struct Chunk {
    lines: u32,
    /// Visual rows of its visible lines (exact or estimated).
    rows: u64,
    exact: bool,
    /// Rows per line (hidden lines included), exact chunks only; `None` = all one.
    counts: Option<Vec<u32>>,
}

/// Row starts of a line longer than [`LONG_WRAP`], computed progressively.
#[derive(Clone, Debug)]
pub struct LongLine {
    /// Starts of the rows after the first, as far as computed.
    pub breaks: Vec<RowStart>,
    /// Where wrapping continues (`None`: complete).
    pub resume: Option<RowStart>,
    pub len: usize,
    pub indent: u32,
    /// Row starts from before an edit, shifted to the new byte positions, that the
    /// re-wrap may meet again (then they are taken over without wrapping that text).
    tail: Vec<RowStart>,
    /// Where wrapping continues once the tail is met (`None`: the tail ends the line).
    tail_resume: Option<RowStart>,
    /// The edit ended here (new coordinates): only row starts past it can meet the tail.
    edit_end: usize,
}

impl LongLine {
    fn rows(&self, avail: u32) -> u32 {
        let done = self.breaks.len() as u64 + 1;
        let est = match self.resume {
            None => 0,
            Some(r) => (self.len.saturating_sub(r.byte as usize) as u64) / avail.max(1) as u64,
        };
        (done + est).min(u32::MAX as u64 - 1) as u32
    }
}

/// Row starts of one line (`starts[0]` is the line start).
#[derive(Clone, Debug, PartialEq)]
pub struct LineRows {
    pub starts: Vec<RowStart>,
    /// Display columns continuation rows are indented by.
    pub indent: u32,
    /// All rows known (a long line still being wrapped: `false`).
    pub complete: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DisplayMap {
    wrap: Option<WrapParams>,
    /// Buffer version the map describes (`None`: not built).
    version: Option<u64>,
    lines: u32,
    chunks: Vec<Chunk>,
    first_line: Vec<u32>,
    first_row: Vec<u64>,
    total: u64,
    /// Hidden (folded) line ranges, inclusive, sorted and disjoint.
    hidden: Vec<(u32, u32)>,
    /// Hidden lines before range i (len = hidden.len() + 1).
    hidden_before: Vec<u32>,
    long: BTreeMap<u32, LongLine>,
    cursor: usize,
    /// Bytes wrapped by the last edit / work call (measurements, tests).
    pub last_cost: usize,
    scratch: Vec<RowStart>,
    /// Row starts of recently painted lines (editor and minimap ask every frame); dropped
    /// for edited lines, moved with the lines below an edit, cleared on a rebuild.
    rows_cache: std::cell::RefCell<std::collections::HashMap<u32, LineRows>>,
}

const ROWS_CACHE_MAX: usize = 2048;

fn line_bytes(buf: &Buffer, first: u32, lines: u32) -> usize {
    let n = buf.len_lines() as u32;
    let s = if first >= n { buf.len_bytes() } else { buf.line_start(first) };
    let e = if first + lines >= n { buf.len_bytes() } else { buf.line_start(first + lines) };
    e.saturating_sub(s)
}

impl DisplayMap {
    pub fn is_identity(&self) -> bool {
        self.wrap.is_none() && self.hidden.is_empty()
    }

    pub fn wrap(&self) -> Option<WrapParams> {
        self.wrap
    }

    pub fn hidden(&self) -> &[(u32, u32)] {
        &self.hidden
    }

    /// The buffer version the map was last brought to.
    pub fn version(&self) -> Option<u64> {
        self.version
    }

    /// Set the wrap parameters (None: no wrap). Returns true when they changed (the map
    /// was rebuilt).
    pub fn configure(&mut self, buf: &Buffer, wrap: Option<WrapParams>) -> bool {
        if wrap == self.wrap && self.version == Some(buf.version()) {
            return false;
        }
        let changed = wrap != self.wrap;
        self.wrap = wrap;
        self.rebuild(buf);
        changed
    }

    /// The document changed in a way the map did not see: rebuild.
    pub fn sync(&mut self, buf: &Buffer) {
        if self.version != Some(buf.version()) {
            self.rebuild(buf);
        }
    }

    /// Replace the hidden ranges (inclusive line ranges; merged here).
    pub fn set_hidden(&mut self, buf: &Buffer, hidden: Vec<(u32, u32)>) {
        let h = normalize(hidden, buf.len_lines() as u32);
        if h == self.hidden && self.version == Some(buf.version()) {
            return;
        }
        self.hidden = h;
        self.hidden_prefix();
        if self.wrap.is_some() {
            if self.version != Some(buf.version()) {
                self.rebuild(buf);
                return;
            }
            for i in 0..self.chunks.len() {
                self.chunk_rows(buf, i);
            }
            self.prefix();
        }
        self.version = Some(buf.version());
    }

    fn hidden_prefix(&mut self) {
        self.hidden_before.clear();
        let mut acc = 0;
        self.hidden_before.push(0);
        for &(a, b) in &self.hidden {
            acc += b - a + 1;
            self.hidden_before.push(acc);
        }
    }

    fn rebuild(&mut self, buf: &Buffer) {
        self.version = Some(buf.version());
        self.lines = buf.len_lines() as u32;
        self.hidden = normalize(std::mem::take(&mut self.hidden), self.lines);
        self.hidden_prefix();
        self.chunks.clear();
        self.long.clear();
        self.rows_cache.get_mut().clear();
        self.cursor = 0;
        self.last_cost = 0;
        if self.wrap.is_none() {
            self.first_line.clear();
            self.first_row.clear();
            self.total = 0;
            return;
        }
        let mut r = 0u32;
        while r < self.lines {
            let n = CHUNK_LINES.min(self.lines - r);
            self.push_chunks(buf, r, n);
            r += n;
        }
        self.first_line.clear();
        let mut acc = 0;
        for c in &self.chunks {
            self.first_line.push(acc);
            acc += c.lines;
        }
        for i in 0..self.chunks.len() {
            self.chunk_rows(buf, i);
        }
        self.prefix();
        if buf.len_bytes() <= EAGER_BYTES {
            while self.work(buf, usize::MAX) {}
        }
    }

    /// Push estimated chunks covering `n` lines from `first`, split by bytes.
    fn push_chunks(&mut self, buf: &Buffer, first: u32, n: u32) {
        if n > 1 && line_bytes(buf, first, n) > CHUNK_MAX_BYTES {
            let h = n / 2;
            self.push_chunks(buf, first, h);
            self.push_chunks(buf, first + h, n - h);
            return;
        }
        self.chunks.push(Chunk { lines: n, rows: n as u64, exact: false, counts: None });
    }

    fn prefix(&mut self) {
        self.first_line.clear();
        self.first_row.clear();
        let (mut l, mut r) = (0u32, 0u64);
        for c in &self.chunks {
            self.first_line.push(l);
            self.first_row.push(r);
            l += c.lines;
            r += c.rows;
        }
        self.total = r;
    }

    fn avail(&self) -> u32 {
        self.wrap.map_or(1, |w| w.width.max(1))
    }

    /// Hidden ranges intersecting `first..first + n` (clipped).
    fn hidden_in(&self, first: u32, n: u32) -> impl Iterator<Item = (u32, u32)> + '_ {
        let last = first + n.max(1) - 1;
        let i = self.hidden.partition_point(|h| h.1 < first);
        self.hidden[i..].iter().take_while(move |h| h.0 <= last).map(move |&(a, b)| (a.max(first), b.min(last)))
    }

    fn hidden_count(&self, first: u32, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        self.hidden_in(first, n).map(|(a, b)| b - a + 1).sum()
    }

    /// Recompute `rows` of chunk `i` (its counts / estimate and the hidden ranges).
    fn chunk_rows(&mut self, buf: &Buffer, i: usize) {
        let first = self.first_line[i];
        let c = &self.chunks[i];
        let n = c.lines;
        let rows = if c.exact {
            let mut sum: u64 = match &c.counts {
                Some(v) => v.iter().map(|&x| x as u64).sum(),
                None => n as u64,
            };
            for (a, b) in self.hidden_in(first, n) {
                match &c.counts {
                    Some(v) => sum -= v[(a - first) as usize..=(b - first) as usize].iter().map(|&x| x as u64).sum::<u64>(),
                    None => sum -= (b - a + 1) as u64,
                }
            }
            sum
        } else {
            let hidden = self.hidden_count(first, n);
            let vis = (n - hidden) as u64;
            if vis == 0 {
                0
            } else {
                let bytes = line_bytes(buf, first, n) as u64 * vis / n as u64;
                vis.max(bytes / self.avail() as u64)
            }
        };
        self.chunks[i].rows = rows;
    }

    fn chunk_of(&self, line: u32) -> usize {
        self.first_line.partition_point(|&f| f <= line).saturating_sub(1).min(self.chunks.len().saturating_sub(1))
    }

    /// Rows of `line` with the current wrap (hidden ignored). Creates / updates the long
    /// line entry of a line longer than [`LONG_WRAP`].
    fn wrap_count(&mut self, buf: &Buffer, line: u32) -> u32 {
        let Some(p) = self.wrap else { return 1 };
        let len = buf.line_len(line);
        if len <= p.width as usize {
            // Fast path: a short line has at most `len` columns unless it holds a tab.
            let s = buf.line_start(line);
            if !buf.chunks_in_range(s..s + len).any(|c| c.as_bytes().contains(&b'\t')) {
                return 1;
            }
        }
        if len > LONG_WRAP {
            let avail = self.avail();
            let ll = self.long.entry(line).or_insert_with(|| {
                let s = buf.line_start(line);
                let head = buf.slice(s..buf.clip_offset(s + 4096.min(len)));
                let indent = p.cont_indent(wrap::lead_cols(&head, p.tab));
                LongLine { breaks: Vec::new(), resume: Some(RowStart::default()), len, indent, tail: Vec::new(), tail_resume: None, edit_end: 0 }
            });
            return ll.rows(avail.saturating_sub(ll.indent).max(1));
        }
        self.last_cost += len;
        let text = buf.line(line);
        wrap::line_breaks(&text, &p).0.len() as u32 + 1
    }

    /// Make chunk `i` exact (split first when it is too big). Returns the bytes scanned.
    fn make_exact(&mut self, buf: &Buffer, i: usize) -> usize {
        if self.chunks[i].exact {
            return 0;
        }
        let first = self.first_line[i];
        let n = self.chunks[i].lines;
        let bytes = line_bytes(buf, first, n);
        if n > 1 && bytes > CHUNK_MAX_BYTES {
            let h = n / 2;
            self.chunks[i].lines = h;
            self.chunks.insert(i + 1, Chunk { lines: n - h, rows: 0, exact: false, counts: None });
            self.first_line.insert(i + 1, first + h);
            self.first_row.insert(i + 1, 0);
            return self.make_exact(buf, i);
        }
        let mut counts = Vec::with_capacity(n as usize);
        let mut ones = true;
        if bytes > CHUNK_MAX_BYTES {
            // One huge line: wrapped progressively (never copied whole).
            let c = self.wrap_count(buf, first);
            ones &= c == 1;
            counts.push(c);
        } else if let Some(p) = self.wrap {
            // One pass over the chunk's text (no per-line rope lookups).
            let s = buf.line_start(first);
            let text = buf.slice(s..s + bytes);
            let mut scratch = std::mem::take(&mut self.scratch);
            for (k, line) in text.split('\n').take(n as usize).enumerate() {
                let c = if line.len() > LONG_WRAP {
                    self.wrap_count(buf, first + k as u32)
                } else if line.len() <= p.width as usize && !line.as_bytes().contains(&b'\t') {
                    1
                } else {
                    scratch.clear();
                    let indent = p.cont_indent(wrap::lead_cols(line, p.tab));
                    wrap::wrap(line, RowStart::default(), true, &p, indent, usize::MAX, &mut scratch);
                    scratch.len() as u32 + 1
                };
                ones &= c == 1;
                counts.push(c);
            }
            self.scratch = scratch;
            counts.resize(n as usize, 1);
        }
        let c = &mut self.chunks[i];
        c.exact = true;
        c.counts = (!ones).then_some(counts);
        self.chunk_rows(buf, i);
        bytes
    }

    /// Make the chunks holding `lines` exact (the viewport needs them).
    pub fn ensure_lines(&mut self, buf: &Buffer, lines: Range<u32>) {
        if self.wrap.is_none() || self.chunks.is_empty() {
            return;
        }
        self.sync(buf);
        let mut i = self.chunk_of(lines.start);
        let mut changed = false;
        while i < self.chunks.len() && self.first_line[i] < lines.end.max(lines.start + 1) {
            if !self.chunks[i].exact {
                self.make_exact(buf, i);
                changed = true;
            }
            i += 1;
        }
        if changed {
            self.prefix();
        }
    }

    /// Make the chunks covering visual rows `rows` exact. Rows move while estimates become
    /// exact, so this walks from the line at `rows.start` until enough exact rows follow.
    pub fn ensure_rows_from(&mut self, buf: &Buffer, line: u32, rows: u64) {
        if self.wrap.is_none() || self.chunks.is_empty() {
            return;
        }
        self.sync(buf);
        let mut i = self.chunk_of(line);
        let mut have = 0u64;
        let mut changed = false;
        while i < self.chunks.len() && have < rows + 1 {
            if !self.chunks[i].exact {
                self.make_exact(buf, i);
                changed = true;
            }
            have += self.chunks[i].rows;
            i += 1;
        }
        if changed {
            self.prefix();
        }
    }

    /// Progressive completion: make up to `budget` bytes of estimated chunks exact and
    /// continue long lines. Returns true while work remains.
    pub fn work(&mut self, buf: &Buffer, budget: usize) -> bool {
        self.work_until(buf, budget, None)
    }

    /// [`DisplayMap::work`], stopping at `deadline` too (a frame's time budget).
    pub fn work_until(&mut self, buf: &Buffer, budget: usize, deadline: Option<std::time::Instant>) -> bool {
        if self.wrap.is_none() {
            return false;
        }
        self.sync(buf);
        let mut spent = 0usize;
        let n = self.chunks.len();
        let mut changed = false;
        let mut k = 0;
        let late = || deadline.is_some_and(|d| std::time::Instant::now() >= d);
        while k < n && spent < budget && !(k % 8 == 7 && late()) {
            let i = (self.cursor + k) % self.chunks.len();
            if !self.chunks[i].exact {
                spent += self.make_exact(buf, i).max(1);
                changed = true;
            }
            k += 1;
        }
        if !self.chunks.is_empty() {
            self.cursor = (self.cursor + k) % self.chunks.len();
        }
        let longs: Vec<u32> = self.long.iter().filter(|(_, l)| l.resume.is_some()).map(|(k, _)| *k).collect();
        for line in longs {
            if spent >= budget || late() {
                break;
            }
            let step = (budget - spent).min(if deadline.is_some() { 512 << 10 } else { 4 << 20 });
            spent += self.advance_long(buf, line, step, None);
            changed = true;
        }
        if changed {
            self.prefix();
        }
        self.last_cost = spent;
        self.pending()
    }

    /// Something is still estimated.
    pub fn pending(&self) -> bool {
        self.wrap.is_some() && (self.chunks.iter().any(|c| !c.exact) || self.long.values().any(|l| l.resume.is_some()))
    }

    /// Fraction of the document wrapped exactly (None: nothing pending).
    pub fn progress(&self, buf: &Buffer) -> Option<f32> {
        if !self.pending() {
            return None;
        }
        let total = buf.len_bytes().max(1) as f64;
        let mut todo = 0usize;
        for (i, c) in self.chunks.iter().enumerate() {
            if !c.exact {
                todo += line_bytes(buf, self.first_line[i], c.lines);
            }
        }
        for l in self.long.values() {
            if let Some(r) = l.resume {
                todo += l.len.saturating_sub(r.byte as usize);
            }
        }
        Some((1.0 - todo as f64 / total).clamp(0.0, 1.0) as f32)
    }

    /// Continue wrapping long line `line` for about `budget` bytes, or until it has
    /// `until_rows` rows. Updates its chunk's count. Returns the bytes scanned.
    fn advance_long(&mut self, buf: &Buffer, line: u32, budget: usize, until_rows: Option<u32>) -> usize {
        let Some(p) = self.wrap else { return 0 };
        let Some(mut ll) = self.long.remove(&line) else { return 0 };
        let mut spent = 0usize;
        let ls = buf.line_start(line);
        while let Some(at) = ll.resume {
            if spent >= budget || until_rows.is_some_and(|u| ll.breaks.len() as u32 + 1 >= u) {
                break;
            }
            const STEP: usize = 16 * 1024;
            let a = at.byte as usize;
            let e = buf.clip_offset_forward(ls + (a + 4 * STEP).min(ll.len)) - ls;
            let text = buf.slice(ls + a..ls + e);
            let before = ll.breaks.len();
            let r = wrap::wrap(&text, at, at.byte == 0, &p, ll.indent, STEP, &mut ll.breaks);
            spent += e - a;
            ll.resume = match r {
                Some(next) => Some(next),
                // The slice ended: the line goes on unless the slice reached its end.
                None if e >= ll.len => None,
                None => {
                    // Continue at the last complete row start inside the slice.
                    let last = ll.breaks.last().copied().filter(|b| b.byte > at.byte);
                    match last {
                        Some(b) => {
                            ll.breaks.pop();
                            Some(b)
                        }
                        // A row longer than the slice (a huge run of hanging
                        // whitespace): end the row at the slice end.
                        None => {
                            let mut col = at.col;
                            let tab = p.tab.max(1);
                            for ch in text.chars() {
                                col += if ch == '\t' { tab - col % tab } else { ferrum_text::chars::char_width(ch) };
                            }
                            let b = RowStart { byte: e as u32, col };
                            ll.breaks.push(b);
                            Some(b)
                        }
                    }
                }
            };
            // Meeting the row starts from before the edit: take the rest over.
            if !ll.tail.is_empty() {
                let tab = p.tab.max(1) as i64;
                let mut hit = None;
                for (k, nb) in ll.breaks[before..].iter().enumerate() {
                    if (nb.byte as usize) <= ll.edit_end {
                        continue;
                    }
                    if let Ok(j) = ll.tail.binary_search_by_key(&nb.byte, |t| t.byte)
                        && (nb.col as i64 - ll.tail[j].col as i64) % tab == 0
                    {
                        hit = Some((before + k, j));
                        break;
                    }
                }
                if let Some((k, j)) = hit {
                    let dc = ll.breaks[k].col as i64 - ll.tail[j].col as i64;
                    ll.breaks.truncate(k + 1);
                    let rest: Vec<RowStart> = ll.tail[j + 1..].iter().map(|t| RowStart { byte: t.byte, col: (t.col as i64 + dc).max(0) as u32 }).collect();
                    ll.breaks.extend(rest);
                    // (The old wrap's frontier is in the old columns too: shifted like the
                    // rest: it was once taken as it was, and every row wrapped
                    // from it later was off by `dc` columns.)
                    ll.resume = ll.tail_resume.take().map(|t| RowStart { byte: t.byte, col: (t.col as i64 + dc).max(0) as u32 });
                    ll.tail.clear();
                }
            }
        }
        self.last_cost = spent;
        let avail = self.avail().saturating_sub(ll.indent).max(1);
        let rows = ll.rows(avail);
        self.long.insert(line, ll);
        if !self.chunks.is_empty() {
            let i = self.chunk_of(line);
            let first = self.first_line[i];
            if self.chunks[i].exact {
                let n = self.chunks[i].lines as usize;
                let c = self.chunks[i].counts.get_or_insert_with(|| vec![1; n]);
                if let Some(x) = c.get_mut((line - first) as usize) {
                    *x = rows;
                }
                self.chunk_rows(buf, i);
            }
        }
        spent
    }

    /// Bring the map through `edits` (already applied to `buf`, sequential), with the
    /// view's new hidden ranges.
    /// `hidden_changed`: a fold was removed or added (not only shifted with the lines).
    pub fn edit(&mut self, buf: &Buffer, edits: &[TextEdit], hidden: Vec<(u32, u32)>, hidden_changed: bool) {
        self.last_cost = 0;
        if self.wrap.is_none() {
            self.hidden = normalize(hidden, buf.len_lines() as u32);
            self.hidden_prefix();
            self.version = Some(buf.version());
            self.lines = buf.len_lines() as u32;
            return;
        }
        if self.version.is_none() || self.chunks.is_empty() || edits.len() > MAX_SPLICED_EDITS {
            self.hidden = hidden;
            self.rebuild(buf);
            return;
        }
        let mut dirty: Vec<bool> = vec![false; self.chunks.len()];
        let mut long_edited: Vec<u32> = Vec::new();
        for e in edits {
            let s = e.start_point.row;
            let oe = e.old_end_point.row;
            let ne = e.new_end_point.row;
            let delta = ne as i64 - oe as i64;
            let cache = self.rows_cache.get_mut();
            if delta == 0 {
                cache.retain(|&l, _| l < s || l > oe);
            } else if !cache.is_empty() {
                let old = std::mem::take(cache);
                for (l, r) in old {
                    if l < s {
                        cache.insert(l, r);
                    } else if l > oe {
                        cache.insert((l as i64 + delta) as u32, r);
                    }
                }
            }
            // Long lines: shift those below, update or drop the edited ones.
            let tail = self.long.split_off(&s);
            for (k, mut v) in tail {
                if k > oe {
                    self.long.insert((k as i64 + delta) as u32, v);
                } else if s == oe && ne == s && k == s {
                    v.edit(e.start_point.col as usize, e.old_end_point.col as usize, e.new_end_point.col as usize, buf.line_len(s));
                    self.long.insert(s, v);
                    long_edited.push(s);
                }
            }
            for l in &mut long_edited {
                if *l > oe {
                    *l = (*l as i64 + delta) as u32;
                }
            }
            let ci = self.chunk_of(s);
            let cj = self.chunk_of(oe.min(self.lines.saturating_sub(1)));
            let first = self.first_line[ci];
            let exact = self.chunks[ci..=cj].iter().all(|c| c.exact);
            let total: u32 = self.chunks[ci..=cj].iter().map(|c| c.lines).sum();
            let mut counts = if exact {
                let mut v = Vec::with_capacity(total as usize);
                for c in &self.chunks[ci..=cj] {
                    match &c.counts {
                        Some(x) => v.extend_from_slice(x),
                        None => v.extend(std::iter::repeat_n(1, c.lines as usize)),
                    }
                }
                Some(v)
            } else {
                None
            };
            if let Some(v) = counts.as_mut() {
                let a = (s - first) as usize;
                let b = ((oe - first) as usize).min(v.len().saturating_sub(1));
                v.splice(a..=b, std::iter::repeat_n(UNKNOWN, (ne - s + 1) as usize));
            }
            let lines = (total as i64 + delta).max(1) as u32;
            let chunk = Chunk { lines, rows: 0, exact, counts };
            self.chunks.splice(ci..=cj, [chunk]);
            dirty.splice(ci..=cj, [true]);
            self.first_line.splice(ci..=cj, [first]);
            for f in &mut self.first_line[ci + 1..] {
                *f = (*f as i64 + delta) as u32;
            }
            self.lines = (self.lines as i64 + delta).max(1) as u32;
        }
        self.lines = buf.len_lines() as u32;
        self.version = Some(buf.version());
        self.hidden = normalize(hidden, self.lines);
        self.hidden_prefix();
        // Re-wrap what the edits changed, split chunks that grew.
        let mut i = 0;
        while i < self.chunks.len() {
            if !dirty[i] {
                i += 1;
                continue;
            }
            if self.chunks[i].lines > CHUNK_SPLIT {
                let n = self.chunks[i].lines;
                let h = n / 2;
                let first = self.first_line[i];
                let right_counts = self.chunks[i].counts.as_mut().map(|v| v.split_off(h as usize));
                let exact = self.chunks[i].exact;
                self.chunks[i].lines = h;
                self.chunks.insert(i + 1, Chunk { lines: n - h, rows: 0, exact, counts: right_counts });
                self.first_line.insert(i + 1, first + h);
                dirty.insert(i + 1, true);
                continue;
            }
            let first = self.first_line[i];
            if self.chunks[i].exact {
                let mut v = self.chunks[i].counts.take().unwrap_or_default();
                for (k, x) in v.iter_mut().enumerate() {
                    if *x == UNKNOWN {
                        *x = self.wrap_count(buf, first + k as u32);
                    }
                }
                self.chunks[i].counts = (!v.iter().all(|&x| x == 1)).then_some(v);
            }
            i += 1;
        }
        let cost = self.last_cost;
        for l in long_edited {
            self.first_row.resize(self.chunks.len(), 0);
            if self.long.contains_key(&l) {
                self.advance_long(buf, l, LONG_EDIT_BUDGET, None);
            }
        }
        self.last_cost += cost;
        self.first_row.resize(self.chunks.len(), 0);
        for (i, d) in dirty.iter().enumerate() {
            if *d || hidden_changed {
                self.chunk_rows(buf, i);
            }
        }
        self.prefix();
    }

    // ------------------------------------------------------------------ queries

    pub fn is_hidden(&self, line: u32) -> bool {
        let i = self.hidden.partition_point(|h| h.1 < line);
        self.hidden.get(i).is_some_and(|h| h.0 <= line)
    }

    /// The visible line a hidden line is folded into (its fold's header line).
    pub fn visible_line(&self, line: u32) -> u32 {
        let i = self.hidden.partition_point(|h| h.1 < line);
        match self.hidden.get(i) {
            Some(h) if h.0 <= line => h.0.saturating_sub(1),
            _ => line,
        }
    }

    /// `line`, or the first line after the fold hiding it.
    pub fn next_visible(&self, line: u32) -> u32 {
        let i = self.hidden.partition_point(|h| h.1 < line);
        match self.hidden.get(i) {
            Some(h) if h.0 <= line => h.1 + 1,
            _ => line,
        }
    }

    /// Total visual rows for a buffer of `lines` lines.
    pub fn total_rows(&self, lines: u32) -> u64 {
        if self.is_identity() {
            return lines as u64;
        }
        if self.wrap.is_none() {
            return (lines - self.hidden_before.last().copied().unwrap_or(0).min(lines)) as u64;
        }
        self.total.max(1)
    }

    /// Visual rows of `line` (0 when hidden).
    pub fn line_rows(&self, line: u32) -> u32 {
        if self.is_hidden(line) {
            return 0;
        }
        if self.wrap.is_none() || self.chunks.is_empty() {
            return 1;
        }
        let i = self.chunk_of(line);
        let c = &self.chunks[i];
        if !c.exact {
            return 1;
        }
        match &c.counts {
            Some(v) => v.get((line - self.first_line[i]) as usize).copied().unwrap_or(1),
            None => 1,
        }
    }

    /// First visual row of `line` (a hidden line: its fold header's).
    pub fn row_of_line(&self, line: u32) -> u64 {
        if self.is_identity() {
            return line as u64;
        }
        let line = self.visible_line(line);
        if self.wrap.is_none() || self.chunks.is_empty() {
            let i = self.hidden.partition_point(|h| h.1 < line);
            return (line - self.hidden_before[i]) as u64;
        }
        let i = self.chunk_of(line);
        let c = &self.chunks[i];
        let first = self.first_line[i];
        let base = self.first_row[i];
        if !c.exact {
            return base + ((line - first) as u64 * c.rows) / c.lines.max(1) as u64;
        }
        let mut r = base;
        let k = line - first;
        match &c.counts {
            Some(v) => {
                r += v[..k as usize].iter().map(|&x| x as u64).sum::<u64>();
                for (a, b) in self.hidden_in(first, k) {
                    r -= v[(a - first) as usize..=(b - first) as usize].iter().map(|&x| x as u64).sum::<u64>();
                }
            }
            None => r += (k - self.hidden_count(first, k)) as u64,
        }
        r
    }

    /// The (line, row within the line) at visual row `row` (clamped to the last row).
    pub fn line_at_row(&self, row: u64, lines: u32) -> (u32, u32) {
        let last = lines.saturating_sub(1);
        if self.is_identity() {
            return ((row.min(last as u64)) as u32, 0);
        }
        if self.wrap.is_none() || self.chunks.is_empty() {
            // Ranges whose hidden block starts at or before `row` (in visible rows).
            let (mut lo, mut hi) = (0usize, self.hidden.len());
            while lo < hi {
                let mid = (lo + hi) / 2;
                if ((self.hidden[mid].0 - self.hidden_before[mid]) as u64) <= row {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            let line = (row + self.hidden_before[lo] as u64).min(last as u64) as u32;
            return (self.visible_line(line), 0);
        }
        let total = self.total;
        if row >= total {
            // The last visible line's last row.
            let l = self.visible_line(last);
            return (l, self.line_rows(l).saturating_sub(1));
        }
        let i = self.first_row.partition_point(|&r| r <= row).saturating_sub(1);
        let c = &self.chunks[i];
        let first = self.first_line[i];
        let mut rem = row - self.first_row[i];
        if !c.exact {
            let mut l = first + ((rem * c.lines as u64) / c.rows.max(1)) as u32;
            l = l.min(first + c.lines - 1);
            while self.is_hidden(l) && l < last {
                l += 1;
            }
            return (self.visible_line(l), 0);
        }
        for k in 0..c.lines {
            let line = first + k;
            if self.is_hidden(line) {
                continue;
            }
            let n = c.counts.as_ref().map_or(1, |v| v[k as usize]) as u64;
            if rem < n {
                return (line, rem as u32);
            }
            rem -= n;
        }
        let l = self.visible_line((first + c.lines).saturating_sub(1).min(last));
        (l, self.line_rows(l).saturating_sub(1))
    }

    /// Row starts of `line` (wrap off: one row).
    pub fn line_rows_of(&self, buf: &Buffer, line: u32) -> LineRows {
        let one = LineRows { starts: vec![RowStart::default()], indent: 0, complete: true };
        let Some(p) = self.wrap else { return one };
        if let Some(ll) = self.long.get(&line) {
            let mut starts = Vec::with_capacity(ll.breaks.len() + 1);
            starts.push(RowStart::default());
            starts.extend_from_slice(&ll.breaks);
            return LineRows { starts, indent: ll.indent, complete: ll.resume.is_none() };
        }
        let len = buf.line_len(line);
        if len > LONG_WRAP {
            // Not wrapped yet (the map did not see this line): the first rows only.
            let s = buf.line_start(line);
            let text = buf.slice(s..buf.clip_offset_forward(s + LONG_WRAP));
            let indent = p.cont_indent(wrap::lead_cols(&text, p.tab));
            let mut starts = vec![RowStart::default()];
            wrap::wrap(&text, RowStart::default(), true, &p, indent, LONG_WRAP / 2, &mut starts);
            return LineRows { starts, indent, complete: false };
        }
        if let Some(r) = self.rows_cache.borrow().get(&line) {
            return r.clone();
        }
        let text = buf.line(line);
        let (b, indent) = wrap::line_breaks(&text, &p);
        let mut starts = Vec::with_capacity(b.len() + 1);
        starts.push(RowStart::default());
        starts.extend(b);
        let r = LineRows { starts, indent, complete: true };
        let mut c = self.rows_cache.borrow_mut();
        if c.len() >= ROWS_CACHE_MAX {
            c.clear();
        }
        c.insert(line, r.clone());
        r
    }

    /// The byte range (within the line) of row `sub` of a line longer than [`LONG_WRAP`]
    /// while wrapping is on, as far as known (`None`: not such a line, or that row is not
    /// wrapped yet). Never copies the line's row starts.
    pub fn row_bytes(&self, buf: &Buffer, line: u32, sub: u32) -> Option<Range<usize>> {
        self.wrap?;
        let ll = self.long.get(&line)?;
        let s = if sub == 0 { 0 } else { ll.breaks.get(sub as usize - 1)?.byte as usize };
        let e = match ll.breaks.get(sub as usize) {
            Some(b) => b.byte as usize,
            None => ll.resume.map_or(buf.line_len(line), |r| (r.byte as usize).max(s)),
        };
        Some(s..e.max(s))
    }

    /// A long line still being wrapped needs `rows` rows now (the viewport shows them):
    /// wrap up to `budget` bytes more. Returns true when it is still short of them.
    pub fn need_long_rows(&mut self, buf: &Buffer, line: u32, rows: u32, budget: usize) -> bool {
        let Some(ll) = self.long.get(&line) else { return false };
        if ll.resume.is_none() || ll.breaks.len() as u32 + 1 >= rows {
            return false;
        }
        self.advance_long(buf, line, budget, Some(rows));
        self.prefix();
        self.long.get(&line).is_some_and(|l| l.resume.is_some() && (l.breaks.len() as u32 + 1) < rows)
    }
}

impl DisplayMap {
    /// A long line still being wrapped must reach byte column `col` (a caret to reveal):
    /// wrap up to `budget` bytes more. Returns true while it is still short of it.
    pub fn need_long_col(&mut self, buf: &Buffer, line: u32, col: usize, budget: usize) -> bool {
        let short = |m: &DisplayMap| m.long.get(&line).is_some_and(|l| l.resume.is_some_and(|r| (r.byte as usize) <= col));
        if !short(self) {
            return false;
        }
        let mut spent = 0;
        while spent < budget && short(self) {
            let s = self.advance_long(buf, line, 256 << 10, None);
            if s == 0 {
                break;
            }
            spent += s;
        }
        self.last_cost = spent;
        self.prefix();
        short(self)
    }
}

impl LongLine {
    /// The line was edited at byte columns `a..old_b` (now `a..new_b`; the line is now
    /// `len` bytes): keep the rows before the one holding `a` (that row's start may move:
    /// its first word can join the row above), re-wrap from the row before it, and keep
    /// the later row starts (shifted) to meet again.
    fn edit(&mut self, a: usize, old_b: usize, new_b: usize, len: usize) {
        let d = new_b as i64 - old_b as i64;
        let k = self.breaks.partition_point(|b| (b.byte as usize) <= a);
        let restart_row = k.saturating_sub(1);
        let restart = if restart_row == 0 { RowStart::default() } else { self.breaks[restart_row - 1] };
        let shift = |b: &RowStart| RowStart { byte: (b.byte as i64 + d) as u32, col: b.col };
        let tail: Vec<RowStart> = self.breaks.iter().filter(|b| b.byte as usize > old_b).map(shift).collect();
        let (tail, tail_resume) = match self.resume {
            None => (tail, None),
            Some(r) if r.byte as usize > old_b => (tail, Some(shift(&r))),
            // The old wrap had not reached past the edit: nothing to meet.
            Some(_) => (Vec::new(), None),
        };
        self.breaks.truncate(restart_row);
        self.tail = tail;
        self.tail_resume = tail_resume;
        self.resume = Some(restart);
        self.len = len;
        self.edit_end = new_b;
    }
}

/// Sort, clip and merge inclusive line ranges.
fn normalize(mut v: Vec<(u32, u32)>, lines: u32) -> Vec<(u32, u32)> {
    let last = lines.saturating_sub(1);
    v.retain(|r| r.0 <= r.1 && r.0 <= last);
    for r in &mut v {
        r.1 = r.1.min(last);
    }
    v.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(p) if r.0 <= p.1 + 1 => p.1 = p.1.max(r.1),
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
#[path = "display_tests.rs"]
mod tests;
