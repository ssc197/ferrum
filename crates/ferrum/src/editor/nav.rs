//! Visual navigation of a view through its display map (folds, word wrap): where an
//! offset is displayed, the offset at a visual row / column, Up / Down / Home / End by
//! visual row like VS Code. With an identity map (no wrap, no fold) callers use the
//! buffer's logical commands instead (`ferrum_text::commands`), unchanged.

use super::EditorView;
use super::display::LineRows;
use super::wrap::RowStart;
use crate::docs::Document;
use crate::workbench::Metrics;
use ferrum_gfx::Point;
use ferrum_text::chars::advance_col;
use ferrum_text::{Buffer, Selection, SelectionSet, TextEdit};

/// Where an offset is displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VPos {
    pub line: u32,
    /// Visual row within the line.
    pub sub: u32,
    /// Visual row in the view.
    pub vrow: u64,
    /// Start of the visual row.
    pub start: RowStart,
    /// Byte column where the row ends.
    pub end: usize,
    /// Continuation indent (display columns) of the row (0 on a line's first row).
    pub indent: u32,
    /// The line's last row.
    pub last: bool,
}

impl EditorView {
    /// True when the view displays the buffer one line per row (no fold, no wrap).
    pub fn identity_map(&self) -> bool {
        self.dm.is_identity()
    }

    fn rows_of(&self, buf: &Buffer, line: u32) -> LineRows {
        self.dm.line_rows_of(buf, line)
    }

    /// Where `off` is displayed. `end_affinity`: an offset at a row start shows at the end
    /// of the row above (VS Code's End on a wrapped line).
    pub fn vpos_aff(&self, buf: &Buffer, off: usize, end_affinity: bool) -> VPos {
        let off = buf.clip_offset(off);
        let line = self.dm.visible_line(buf.row_of(off));
        let ls = buf.line_start(line);
        let len = buf.line_len(line);
        let col = off.saturating_sub(ls).min(len);
        let base = self.dm.row_of_line(line);
        if self.dm.wrap().is_none() {
            return VPos { line, sub: 0, vrow: base, start: RowStart::default(), end: len, indent: 0, last: true };
        }
        let rows = self.rows_of(buf, line);
        let n = rows.starts.len();
        let mut sub = rows.starts.partition_point(|s| (s.byte as usize) <= col).saturating_sub(1);
        if end_affinity && sub > 0 && rows.starts[sub].byte as usize == col {
            sub -= 1;
        }
        let start = rows.starts[sub];
        let end = rows.starts.get(sub + 1).map_or(len, |s| s.byte as usize);
        let last = sub + 1 >= n && rows.complete;
        VPos { line, sub: sub as u32, vrow: base + sub as u64, start, end, indent: if sub > 0 { rows.indent } else { 0 }, last }
    }

    pub fn vpos(&self, buf: &Buffer, off: usize) -> VPos {
        self.vpos_aff(buf, off, self.end_affinity == Some(off))
    }

    /// Visual column of `off` in its row `vp` (the continuation indent included).
    pub fn visual_col(&self, buf: &Buffer, vp: &VPos, off: usize) -> u32 {
        if self.dm.wrap().is_none() {
            return buf.display_col_of(off);
        }
        let ls = buf.line_start(vp.line);
        let a = ls + vp.start.byte as usize;
        let b = off.clamp(a, ls + vp.end);
        let tab = buf.tab_width.max(1);
        let mut col = vp.start.col;
        for ch in buf.slice(a..b).chars() {
            col = advance_col(col, ch, tab);
        }
        vp.indent + (col - vp.start.col)
    }

    /// The offset at visual column `goal` of visual row `vrow`, and whether it is the end
    /// of a wrapped row (shown there, not at the start of the next row).
    pub fn offset_at_visual(&self, buf: &Buffer, vrow: u64, goal: u32) -> (usize, bool) {
        let lines = buf.len_lines() as u32;
        let (line, sub) = self.dm.line_at_row(vrow, lines);
        if self.dm.wrap().is_none() {
            return (buf.offset_at_display_col(line, goal), false);
        }
        let rows = self.rows_of(buf, line);
        let sub = (sub as usize).min(rows.starts.len() - 1);
        let ls = buf.line_start(line);
        let len = buf.line_len(line);
        let start = rows.starts[sub];
        let end = rows.starts.get(sub + 1).map_or(len, |s| s.byte as usize);
        let last = sub + 1 >= rows.starts.len();
        let indent = if sub > 0 { rows.indent } else { 0 };
        let target = goal.saturating_sub(indent);
        let tab = buf.tab_width.max(1);
        let text = buf.slice(ls + start.byte as usize..ls + end);
        let mut col = start.col;
        let mut w = 0u32;
        for (i, ch) in text.char_indices() {
            if w >= target {
                return (ls + start.byte as usize + i, false);
            }
            let next = advance_col(col, ch, tab);
            let cw = next - col;
            if w + cw > target {
                let pick = if target - w <= w + cw - target { i } else { i + ch.len_utf8() };
                let off = ls + start.byte as usize + pick;
                return (buf.clip_offset(off), !last && off == ls + end);
            }
            w += cw;
            col = next;
        }
        (ls + end, !last)
    }

    fn set_moved(&mut self, buf: &Buffer, out: Vec<Selection>, prim_aff: bool) {
        let p = self.sels.primary_index();
        self.sels.replace(out, p);
        let head = self.sels.primary().head;
        self.end_affinity = prim_aff.then_some(head);
        let _ = buf;
    }

    /// Up / Down by `delta` visual rows (page moves too).
    pub fn move_vertical(&mut self, buf: &Buffer, delta: i64, select: bool) {
        self.sels.clip(buf);
        let total = self.dm.total_rows(buf.len_lines() as u32);
        let prim = self.sels.primary_index();
        let mut prim_aff = false;
        let mut out = Vec::with_capacity(self.sels.len());
        for (i, s) in self.sels.iter().enumerate() {
            let vp = self.vpos_aff(buf, s.head, i == prim && self.end_affinity == Some(s.head));
            let goal = s.goal_col.unwrap_or_else(|| self.visual_col(buf, &vp, s.head));
            let t = vp.vrow as i64 + delta;
            let (head, aff) = if t < 0 {
                (0, false)
            } else if t as u64 >= total {
                (buf.len_bytes(), false)
            } else {
                self.offset_at_visual(buf, t as u64, goal)
            };
            if i == prim {
                prim_aff = aff;
            }
            let anchor = if select { s.anchor } else { head };
            out.push(Selection { anchor, head, goal_col: Some(goal) });
        }
        self.set_moved(buf, out, prim_aff);
    }

    /// Home: the start of the visual row first (a wrapped line's continuation row), then the
    /// line's first non-whitespace character / start like the logical command.
    pub fn move_home(&mut self, buf: &Buffer, select: bool) {
        self.sels.clip(buf);
        let prim = self.sels.primary_index();
        let mut out = Vec::with_capacity(self.sels.len());
        for (i, s) in self.sels.iter().enumerate() {
            let vp = self.vpos_aff(buf, s.head, i == prim && self.end_affinity == Some(s.head));
            let ls = buf.line_start(vp.line);
            let row_start = ls + vp.start.byte as usize;
            let head = if vp.sub > 0 && s.head != row_start {
                row_start
            } else {
                let first = buf.first_non_whitespace_col(vp.line);
                if s.head == ls + first { ls } else { ls + first }
            };
            let anchor = if select { s.anchor } else { head };
            out.push(Selection { anchor, head, goal_col: None });
        }
        self.set_moved(buf, out, false);
    }

    /// End: the end of the visual row first, then the end of the line.
    pub fn move_end(&mut self, buf: &Buffer, select: bool) {
        self.sels.clip(buf);
        let prim = self.sels.primary_index();
        let mut prim_aff = false;
        let mut out = Vec::with_capacity(self.sels.len());
        for (i, s) in self.sels.iter().enumerate() {
            let aff_now = i == prim && self.end_affinity == Some(s.head);
            let vp = self.vpos_aff(buf, s.head, aff_now);
            let ls = buf.line_start(vp.line);
            let row_end = ls + vp.end;
            let (head, aff) = if !vp.last && !(s.head == row_end && aff_now) {
                (row_end, true)
            } else {
                (buf.line_end(vp.line), false)
            };
            if i == prim {
                prim_aff = aff;
            }
            let anchor = if select { s.anchor } else { head };
            out.push(Selection { anchor, head, goal_col: Some(u32::MAX) });
        }
        self.set_moved(buf, out, prim_aff);
    }

    /// Top-left (window coordinates) of the caret cell at `off`, if its row is laid out or
    /// computable.
    pub fn point_of(&self, doc: &Document, off: usize, m: &Metrics) -> Point {
        let buf = &doc.buffer;
        let lh = self.line_h(m);
        let vp = self.vpos(buf, off);
        let y = self.geo.text.y + (vp.vrow as f64 * lh as f64 - self.scroll.value() as f64) as f32;
        let col = off.saturating_sub(buf.line_start(vp.line));
        let x = match self.lines.iter().find(|l| l.row == vp.line && l.sub == vp.sub) {
            Some(l) if l.line_start == buf.line_start(vp.line) && l.len == buf.line_len(vp.line) => l.x_of(col),
            _ => self.visual_col(buf, &vp, off) as f32 * self.geo.adv,
        };
        Point::new(self.geo.text.x - self.scroll_x + x, y)
    }

    /// The (visible) line displayed at window y.
    pub fn line_at_y(&self, doc: &Document, y: f32, m: &Metrics) -> u32 {
        let lh = self.line_h(m) as f64;
        let v = ((y - self.geo.text.y) as f64 + self.scroll.value() as f64) / lh;
        self.dm.line_at_row(v.max(0.0).floor() as u64, doc.buffer.len_lines() as u32).0
    }

    /// Visual row at window y (unclamped above the end).
    pub fn vrow_at_y(&self, y: f32, m: &Metrics) -> u64 {
        let lh = self.line_h(m) as f64;
        (((y - self.geo.text.y) as f64 + self.scroll.value() as f64) / lh).max(0.0).floor() as u64
    }

    /// The document changed: folds move (or open when an edit touches their hidden lines)
    /// and the display map follows incrementally.
    pub fn on_edits(&mut self, buf: &Buffer, edits: &[TextEdit]) {
        self.end_affinity = None;
        self.minimap.edited(edits);
        if self.folds.is_empty() && self.dm.wrap().is_none() {
            return;
        }
        let changed = self.folds.apply_edits(edits);
        let hidden = self.folds.hidden();
        self.dm.edit(buf, edits, hidden, changed);
    }

    /// The collapsed folds changed (a fold command, restore): update the display map.
    pub fn folds_changed(&mut self, buf: &Buffer) {
        self.dm.set_hidden(buf, self.folds.hidden());
    }

    /// Open every fold hiding a caret / selection end (search, go to, reveal).
    pub fn reveal_folds(&mut self, buf: &Buffer) -> bool {
        if self.folds.is_empty() {
            return false;
        }
        let mut changed = false;
        let ends: Vec<usize> = self.sels.iter().flat_map(|s| [s.head, s.anchor]).collect();
        for off in ends {
            changed |= self.folds.reveal(buf.row_of(buf.clip_offset(off)));
        }
        if changed {
            self.folds_changed(buf);
        }
        changed
    }

    /// Carets inside hidden lines move to their fold's header line (after folding).
    pub fn carets_out_of_folds(&mut self, buf: &Buffer) {
        if self.folds.is_empty() {
            return;
        }
        let v: Vec<Selection> = self
            .sels
            .iter()
            .map(|s| {
                let l = buf.row_of(s.head);
                if self.dm.is_hidden(l) {
                    let h = self.dm.visible_line(l);
                    Selection::cursor(buf.line_end(h))
                } else {
                    *s
                }
            })
            .collect();
        let p = self.sels.primary_index();
        self.sels = SelectionSet::from_vec(v, p);
    }
}
