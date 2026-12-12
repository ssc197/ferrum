//! The text editor view: one per tab. Owns selections and scroll state; the text lives
//! in the shared [`crate::docs::Document`].

pub mod display;
pub mod ext;
pub mod find;
pub mod fold;
pub mod layout;
pub mod minimap;
pub mod nav;
pub mod wrap;
mod paint;

pub use paint::{PaintInput, editor_scrollbar_style as paint_style, paint_editor, wrap_mode as paint_wrap_mode};

use crate::docs::Document;
use crate::workbench::Metrics;
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, SmoothScroll};
use ferrum_gfx::{Modifiers, Point, Rect};
use ferrum_text::{Selection, SelectionSet};
use find::FindWidget;
use layout::LineLayout;
use std::time::Instant;

pub type ViewId = u64;

/// Cached bracket match: (buffer version, caret offset, pair).
pub type BracketCache = (u64, usize, Option<(usize, usize)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragUnit {
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Drag {
    /// Text selection; `origin` is the selection the drag started with (word/line).
    Select {
        unit: DragUnit,
        origin_start: usize,
        origin_end: usize,
        /// Alt+click drag adds a new selection instead of replacing.
        adding: bool,
    },
    /// Column (box) selection from (row, x).
    Column { row: u32, x: f32 },
    VBar,
    HBar,
    /// The minimap's slider (`view.minimap.drag` holds where it started).
    Minimap,
}

/// Geometry of the last paint (for hit testing and reveal).
#[derive(Clone, Debug, Default)]
pub struct ViewGeometry {
    /// Whole editor area (gutter + text + scrollbars).
    pub rect: Rect,
    /// Text area (right of the gutter, left of the scrollbar).
    pub text: Rect,
    pub gutter_w: f32,
    pub vbar: Rect,
    pub hbar: Rect,
    pub line_h: f32,
    pub adv: f32,
    /// The folding chevrons' lane (right part of the gutter).
    pub fold_lane: Rect,
    /// The minimap (empty when off).
    pub minimap: Rect,
}

pub struct EditorView {
    pub id: ViewId,
    pub doc: crate::docs::DocId,
    pub sels: SelectionSet,
    pub scroll: SmoothScroll,
    pub scroll_x: f32,
    pub geo: ViewGeometry,
    /// Line layouts of the last paint (visible rows).
    pub lines: Vec<LineLayout>,
    pub max_width_seen: f32,
    pub drag: Option<Drag>,
    pub vbar: Scrollbar,
    pub hbar: Scrollbar,
    pub find: FindWidget,
    /// Reveal the primary caret at the next paint (`true` = center it).
    pub reveal_pending: Option<bool>,
    /// Go to (line, col) once the document finishes loading.
    pub goto_on_load: Option<(u32, u32)>,
    /// Scroll top to restore once loaded (session restore).
    pub scroll_on_load: Option<f32>,
    /// (buffer version, caret, matching bracket pair).
    pub bracket_cache: Option<BracketCache>,
    /// Last mouse position during a drag (for autoscroll).
    pub drag_pos: Option<Point>,
    /// Selection history for cursorUndo.
    pub sel_history: Vec<SelectionSet>,
    /// Logical lines -> visual rows (folds, word wrap).
    pub dm: display::DisplayMap,
    /// Collapsed folds of this view.
    pub folds: fold::Folds,
    /// The primary caret at this offset is shown at the end of the wrapped row above
    /// (End on a wrapped line, a click past a row's end), not at the start of the next.
    pub end_affinity: Option<usize>,
    /// The pointer is over the gutter (`editor.showFoldingControls: mouseover`).
    pub gutter_hover: bool,
    /// Folded-line placeholders (`⋯`) of the last paint: rect and fold header line.
    pub fold_markers: Vec<(Rect, u32)>,
    /// Line tags of the last paint ("Claude is editing"): rect, line (0-based), text.
    pub line_tags: Vec<(Rect, u32, String)>,
    /// A visible note while wrapping is incomplete ("Wrapping lines… 40%").
    pub wrap_note: Option<String>,
    pub minimap: minimap::Minimap,
}

impl EditorView {
    pub fn new(id: ViewId, doc: crate::docs::DocId) -> EditorView {
        EditorView {
            id,
            doc,
            sels: SelectionSet::cursor(0),
            scroll: SmoothScroll::new(0.0),
            scroll_x: 0.0,
            geo: ViewGeometry::default(),
            lines: Vec::new(),
            max_width_seen: 0.0,
            drag: None,
            vbar: Scrollbar::vertical(),
            hbar: Scrollbar::horizontal(),
            find: FindWidget::new(),
            reveal_pending: None,
            goto_on_load: None,
            scroll_on_load: None,
            bracket_cache: None,
            drag_pos: None,
            sel_history: Vec::new(),
            dm: display::DisplayMap::default(),
            folds: fold::Folds::default(),
            end_affinity: None,
            gutter_hover: false,
            fold_markers: Vec::new(),
            line_tags: Vec::new(),
            wrap_note: None,
            minimap: minimap::Minimap::default(),
        }
    }

    /// Visual rows of the document.
    pub fn total_rows(&self, doc: &Document) -> u64 {
        self.dm.total_rows(doc.buffer.len_lines() as u32)
    }

    pub fn line_h(&self, m: &Metrics) -> f32 {
        if self.geo.line_h > 0.0 {
            self.geo.line_h
        } else {
            m.editor_line_h
        }
    }

    /// Rows that fit in the viewport.
    pub fn page_rows(&self, m: &Metrics) -> u32 {
        let h = if self.geo.text.h > 0.0 {
            self.geo.text.h
        } else {
            600.0
        };
        ((h / self.line_h(m)).floor() as u32).max(1)
    }

    pub fn content_height(&self, doc: &Document, m: &Metrics) -> f32 {
        let lh = self.line_h(m);
        // Scroll past end: the last line can scroll to the top.
        (self.total_rows(doc) as f64 * lh as f64) as f32 + (self.geo.text.h - lh).max(0.0)
    }

    pub fn vmetrics(&self, doc: &Document, m: &Metrics) -> ScrollMetrics {
        ScrollMetrics {
            viewport: self.geo.text.h,
            content: self.content_height(doc, m),
            offset: self.scroll.value(),
        }
    }

    pub fn hmetrics(&self) -> ScrollMetrics {
        let vw = self.geo.text.w;
        ScrollMetrics {
            viewport: vw,
            content: (self.max_width_seen + self.geo.adv * 4.0).max(vw),
            offset: self.scroll_x,
        }
    }

    pub fn max_scroll_y(&self, doc: &Document, m: &Metrics) -> f32 {
        (self.content_height(doc, m) - self.geo.text.h).max(0.0)
    }

    pub fn clamp_scroll(&mut self, doc: &Document, m: &Metrics) {
        let max = self.max_scroll_y(doc, m);
        if self.scroll.value() > max || self.scroll.target() > max {
            self.scroll.jump(self.scroll.value().min(max));
        }
        let hmax = (self.hmetrics().content - self.geo.text.w).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, hmax.max(self.scroll_x.min(hmax)));
    }

    /// Scroll so the primary caret is visible (`center`: put it mid-screen).
    pub fn reveal(&mut self, doc: &Document, m: &Metrics, center: bool) {
        if self.geo.text.h <= 0.0 {
            self.reveal_pending = Some(center);
            return;
        }
        let lh = self.line_h(m);
        let head = self.sels.primary().head;
        let row = doc.buffer.row_of(head);
        if !self.dm.is_identity() && self.dm.version() != Some(doc.buffer.version()) {
            // The buffer changed and the map has not seen the edit yet (an edit reveals its
            // caret before the views are told): reveal at the next paint.
            self.reveal_pending = Some(center || self.reveal_pending == Some(true));
            return;
        }
        // A caret revealed inside a fold opens it (search, go to line / definition, ...).
        self.reveal_folds(&doc.buffer);
        let mut deferred = false;
        if !self.dm.is_identity() {
            self.dm.ensure_lines(&doc.buffer, row..row + 1);
            // A caret far into a huge line that is still being wrapped: wrap towards it a
            // bounded amount per frame, revealing again until it is reached.
            let col = head - doc.buffer.line_start(row);
            deferred = self.dm.need_long_col(&doc.buffer, row, col, paint::LONG_LINE_PER_FRAME);
        }
        let vp = self.vpos(&doc.buffer, head);
        let top = (vp.vrow as f64 * lh as f64) as f32;
        let view_h = self.geo.text.h;
        let cur = self.scroll.target();
        let max = self.max_scroll_y(doc, m);
        let target = if center {
            (top - view_h * 0.5 + lh * 0.5).clamp(0.0, max)
        } else if top < cur {
            top
        } else if top + lh > cur + view_h {
            top + lh - view_h
        } else {
            cur
        };
        if (target - cur).abs() > 0.5 {
            if (target - cur).abs() > view_h * 2.0 || center {
                self.scroll.jump(target);
            } else {
                self.scroll.jump(target.clamp(0.0, max));
            }
        }
        // Horizontal: estimate the caret x (monospace for unlaid-out lines).
        if self.dm.wrap().is_some() {
            let x = self.point_of(doc, head, m).x - self.geo.text.x + self.scroll_x;
            let vw = self.geo.text.w;
            let margin = self.geo.adv * 4.0;
            if x < self.scroll_x {
                self.scroll_x = (x - margin).max(0.0);
            } else if x > self.scroll_x + vw - margin {
                self.scroll_x = x - vw + margin;
            }
            self.reveal_pending = deferred.then_some(center);
            return;
        }
        let col = head - doc.buffer.line_start(row);
        let x = self
            .lines
            .iter()
            .find(|l| l.row == row)
            // The cached layout is from the previous frame: only use it if the line is unchanged
            // (a stale layout puts `col` at the wrong place or inside a multi-byte char; x_for_index
            // no longer panics on that, but the estimate below is the right answer then).
            .filter(|l| l.line_start == doc.buffer.line_start(row) && l.len == doc.buffer.line_len(row))
            .map(|l| l.x_of(col))
            .unwrap_or_else(|| doc.buffer.display_col_of(head) as f32 * self.geo.adv);
        let vw = self.geo.text.w;
        let margin = self.geo.adv * 4.0;
        if x < self.scroll_x + margin {
            self.scroll_x = (x - margin).max(0.0);
        } else if x > self.scroll_x + vw - margin {
            self.scroll_x = x - vw + margin;
        }
        if x + margin > self.max_width_seen {
            self.max_width_seen = x + margin;
        }
        self.reveal_pending = None;
    }

    /// Byte offset under a window point (clamped into the document).
    pub fn offset_at(&self, doc: &Document, pos: Point, m: &Metrics) -> usize {
        self.offset_at_aff(doc, pos, m).0
    }

    /// Byte offset under a window point, and whether it is the end of a wrapped row (the
    /// caret is shown there, not at the start of the next row).
    pub fn offset_at_aff(&self, doc: &Document, pos: Point, m: &Metrics) -> (usize, bool) {
        if !self.dm.is_identity() {
            let buf = &doc.buffer;
            if pos.y - self.geo.text.y + self.scroll.value() < 0.0 {
                return (0, false);
            }
            let vrow = self.vrow_at_y(pos.y, m);
            if vrow >= self.total_rows(doc) {
                return (buf.len_bytes(), false);
            }
            let x = pos.x - self.geo.text.x + self.scroll_x;
            let (line, sub) = self.dm.line_at_row(vrow, buf.len_lines() as u32);
            if let Some(l) = self.lines.iter().find(|l| l.row == line && l.sub == sub && l.line_start == buf.line_start(line) && l.len == buf.line_len(line)) {
                let col = l.col_at_x(x);
                return (l.line_start + col, !l.last && col >= l.seg_end);
            }
            let col = ((x / self.geo.adv.max(1.0)).round().max(0.0)) as u32;
            return self.offset_at_visual(buf, vrow, col);
        }
        (self.offset_at_identity(doc, pos, m), false)
    }

    fn offset_at_identity(&self, doc: &Document, pos: Point, m: &Metrics) -> usize {
        let lh = self.line_h(m);
        let y = pos.y - self.geo.text.y + self.scroll.value();
        let max_row = doc.buffer.max_row();
        if y < 0.0 {
            return 0;
        }
        let row = ((y / lh).floor() as u32).min(max_row);
        if (y / lh).floor() as u32 > max_row {
            return doc.buffer.len_bytes();
        }
        let x = pos.x - self.geo.text.x + self.scroll_x;
        let ls = doc.buffer.line_start(row);
        match self.lines.iter().find(|l| l.row == row) {
            Some(l) => ls + l.col_at_x(x),
            None => {
                let col = (x / self.geo.adv.max(1.0)).round().max(0.0) as u32;
                doc.buffer.offset_at_display_col(row, col)
            }
        }
    }

    /// Mouse press in the text or gutter area.
    pub fn mouse_down(
        &mut self,
        doc: &Document,
        pos: Point,
        clicks: u32,
        mods: Modifiers,
        m: &Metrics,
        in_gutter: bool,
    ) {
        let (off, aff) = self.offset_at_aff(doc, pos, m);
        self.end_affinity = (aff && clicks <= 1 && !mods.shift && !mods.alt).then_some(off);
        let buf = &doc.buffer;
        self.sel_history.push(self.sels.clone());
        if self.sel_history.len() > 50 {
            self.sel_history.remove(0);
        }
        if in_gutter {
            let row = buf.row_of(off);
            let s = buf.line_start(row);
            let e = if row < buf.max_row() {
                buf.line_start(row + 1)
            } else {
                buf.len_bytes()
            };
            if mods.shift {
                let p = self.sels.primary();
                let anchor = p.anchor.min(s);
                self.sels.set_single(Selection::new(anchor, e));
            } else {
                self.sels.set_single(Selection::new(s, e));
            }
            self.drag = Some(Drag::Select {
                unit: DragUnit::Line,
                origin_start: s,
                origin_end: e,
                adding: false,
            });
            return;
        }
        if (mods.alt && mods.shift) || (mods.alt && clicks == 0) {
            let row = buf.row_of(off);
            let x = pos.x - self.geo.text.x + self.scroll_x;
            self.drag = Some(Drag::Column { row, x });
            self.sels.set_single(Selection::cursor(off));
            return;
        }
        match clicks {
            2 => {
                let r = buf.word_range_at(off).unwrap_or(off..off);
                let sel = Selection::new(r.start, r.end);
                if mods.alt {
                    self.sels.push(sel);
                } else {
                    self.sels.set_single(sel);
                }
                self.drag = Some(Drag::Select {
                    unit: DragUnit::Word,
                    origin_start: r.start,
                    origin_end: r.end,
                    adding: mods.alt,
                });
            }
            n if n >= 3 => {
                let row = buf.row_of(off);
                let s = buf.line_start(row);
                let e = if row < buf.max_row() {
                    buf.line_start(row + 1)
                } else {
                    buf.len_bytes()
                };
                self.sels.set_single(Selection::new(s, e));
                self.drag = Some(Drag::Select {
                    unit: DragUnit::Line,
                    origin_start: s,
                    origin_end: e,
                    adding: false,
                });
            }
            _ => {
                if mods.shift {
                    let p = self.sels.primary();
                    self.sels
                        .set_primary_selection(Selection::new(p.anchor, off));
                    self.drag = Some(Drag::Select {
                        unit: DragUnit::Char,
                        origin_start: p.anchor,
                        origin_end: p.anchor,
                        adding: false,
                    });
                } else if mods.alt {
                    self.sels.push(Selection::cursor(off));
                    self.drag = Some(Drag::Select {
                        unit: DragUnit::Char,
                        origin_start: off,
                        origin_end: off,
                        adding: true,
                    });
                } else {
                    self.sels.set_single(Selection::cursor(off));
                    self.drag = Some(Drag::Select {
                        unit: DragUnit::Char,
                        origin_start: off,
                        origin_end: off,
                        adding: false,
                    });
                }
            }
        }
    }

    /// Mouse moved while dragging a selection.
    pub fn drag_to(&mut self, doc: &Document, pos: Point, m: &Metrics) {
        let buf = &doc.buffer;
        match self.drag {
            Some(Drag::Select {
                unit,
                origin_start,
                origin_end,
                ..
            }) => {
                let off = self.offset_at(doc, pos, m);
                let sel = match unit {
                    DragUnit::Char => Selection::new(origin_start, off),
                    DragUnit::Word => {
                        let r = buf.word_range_at(off).unwrap_or(off..off);
                        if off < origin_start {
                            Selection::new(origin_end, r.start.min(off))
                        } else {
                            Selection::new(origin_start, r.end.max(off))
                        }
                    }
                    DragUnit::Line => {
                        let row = buf.row_of(off);
                        let s = buf.line_start(row);
                        let e = if row < buf.max_row() {
                            buf.line_start(row + 1)
                        } else {
                            buf.len_bytes()
                        };
                        if s < origin_start {
                            Selection::new(origin_end, s)
                        } else {
                            Selection::new(origin_start, e)
                        }
                    }
                };
                self.sels.set_primary_selection(sel);
            }
            Some(Drag::Column { row, x }) => {
                let row2 = self.line_at_y(doc, pos.y, m).min(buf.max_row());
                let x2 = pos.x - self.geo.text.x + self.scroll_x;
                let adv = self.geo.adv.max(1.0);
                let c1 = (x / adv).round().max(0.0) as u32;
                let c2 = (x2 / adv).round().max(0.0) as u32;
                let (r0, r1) = (row.min(row2), row.max(row2));
                let mut v = Vec::new();
                for r in (r0..=r1).filter(|&r| !self.dm.is_hidden(r)) {
                    let a = buf.offset_at_display_col(r, c1);
                    let h = buf.offset_at_display_col(r, c2);
                    v.push(Selection::new(a, h));
                }
                let primary = if row2 >= row { v.len() - 1 } else { 0 };
                self.sels = SelectionSet::from_vec(v, primary);
            }
            _ => {}
        }
    }

    /// Selection text summary for the status bar: total selected chars.
    pub fn selected_chars(&self, doc: &Document) -> usize {
        self.sels
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| {
                let r = s.range();
                if r.len() > 1 << 20 {
                    r.len()
                } else {
                    doc.buffer.slice(r).chars().count()
                }
            })
            .sum()
    }

    /// Smooth wheel scroll by `dy` px.
    pub fn wheel(&mut self, doc: &Document, m: &Metrics, dy: f32, dx: f32, precise: bool) {
        let max = self.max_scroll_y(doc, m);
        if dy != 0.0 {
            if precise {
                let v = (self.scroll.value() + dy).clamp(0.0, max);
                self.scroll.jump(v);
            } else {
                self.scroll.scroll_by(dy, max, Instant::now());
            }
        }
        if dx != 0.0 {
            let hm = self.hmetrics();
            self.scroll_x = (self.scroll_x + dx).clamp(0.0, hm.max_offset());
        }
    }
}
