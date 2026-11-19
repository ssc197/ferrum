//! The text editor view: one per tab. Owns selections and scroll state; the text lives
//! in the shared [`crate::docs::Document`].

pub mod ext;
pub mod find;
pub mod layout;
mod paint;

pub use paint::{PaintInput, editor_scrollbar_style as paint_style, paint_editor};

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
        }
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
        doc.buffer.len_lines() as f32 * lh + (self.geo.text.h - lh).max(0.0)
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
        let top = row as f32 * lh;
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
        let off = self.offset_at(doc, pos, m);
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
                let lh = self.line_h(m);
                let y = pos.y - self.geo.text.y + self.scroll.value();
                let row2 = ((y / lh).floor().max(0.0) as u32).min(buf.max_row());
                let x2 = pos.x - self.geo.text.x + self.scroll_x;
                let adv = self.geo.adv.max(1.0);
                let c1 = (x / adv).round().max(0.0) as u32;
                let c2 = (x2 / adv).round().max(0.0) as u32;
                let (r0, r1) = (row.min(row2), row.max(row2));
                let mut v = Vec::new();
                for r in r0..=r1 {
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
