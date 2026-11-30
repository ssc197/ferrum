//! Minimap (`editor.minimap.*`), CPU friendly.
//!
//! - Each visual row is reduced once to colour runs of its first `maxColumn` columns
//!   ([`MiniRow`], from the token colours), cached per (line, row start) and dropped by
//!   edits of that line (rows below move with the edit) or when the highlighting /
//!   wrapping / theme changes.
//! - The minimap is painted as bands of images 64 physical pixels tall, each keyed by a
//!   hash of what it shows: a band whose rows, highlights and offset did not change is
//!   reused, so the renderer's tile damage repaints only the bands that changed (typing
//!   repaints one band; the slider is a separate quad).
//! - `proportional` (VS Code's default) shows the rows around the viewport at
//!   `2 × scale` px per row (bounded work per frame, whatever the file size); `fill` /
//!   `fit` show the whole document and, when it has more rows than pixel rows, SAMPLE one
//!   row per slot — the slider stays exact (it is computed from the display map's rows).
//! - A frame budget: should drawing it repeatedly cost more than [`FRAME_BUDGET`], the
//!   minimap pauses for that document and says so in its area (never silently).

use super::EditorView;
use super::paint::PaintInput;
use crate::docs::Document;
use crate::workbench::{EditorSettings, Metrics, MinimapSize};
use ferrum_gfx::{Color, Cx, FontId, Image, Point, Rect, Scene};
use ferrum_text::chars::advance_col;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// VS Code's `MINIMAP_GUTTER_WIDTH` (decorations lane at the minimap's left).
const GUTTER_W: f32 = 8.0;
/// Band height in physical pixels (the software renderer's damage tile).
const BAND: u32 = 64;
/// Drawing the minimap may take this long per frame...
pub const FRAME_BUDGET: Duration = Duration::from_millis(6);
/// ... and pauses after this many frames in a row over it.
const OVER_BUDGET_FRAMES: u32 = 3;
const MAX_CACHED_ROWS: usize = 3000;

/// Colour runs of one visual row: (first column, columns, colour).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MiniRow {
    pub indent: u16,
    pub runs: Vec<(u16, u16, [u8; 4])>,
    /// Hash of the above (band keys).
    pub hash: u64,
}

/// What the minimap of a view shows this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiniLayout {
    /// Height of one minimap row (logical px).
    pub row_h: f32,
    /// First visual row shown (proportional) at `y0` (logical px, relative to the top).
    pub first: u64,
    pub y0: f32,
    /// Rows drawn.
    pub rows: u32,
    /// Whole document, one sampled row per slot (`fill` / `fit` of a long document).
    pub sampled: bool,
    pub total: u64,
    /// Slider (relative to the top) and its height.
    pub slider_top: f32,
    pub slider_h: f32,
    /// Minimap px per editor px of scrolling, when the slider is dragged.
    pub drag_ratio: f32,
}

impl MiniLayout {
    /// Visual row drawn in slot `i`.
    pub fn row_at(&self, i: u32) -> u64 {
        if self.sampled { sample(self.total, self.rows, i) } else { self.first + i as u64 }
    }

    /// Visual row at minimap y (relative to the top).
    pub fn vrow_at_y(&self, y: f32) -> u64 {
        if self.sampled {
            let i = ((y / self.row_h).floor().max(0.0) as u32).min(self.rows.saturating_sub(1));
            return self.row_at(i);
        }
        let i = ((y - self.y0) / self.row_h).floor().max(0.0) as u64;
        (self.first + i).min(self.total.saturating_sub(1))
    }
}

/// Slot `i` of `slots` over `total` rows: the row it samples (evenly spread, first and
/// last row included).
pub fn sample(total: u64, slots: u32, i: u32) -> u64 {
    if slots <= 1 || total <= 1 {
        return 0;
    }
    ((i as u128 * (total - 1) as u128) / (slots - 1) as u128) as u64
}

/// The minimap's geometry for an editor showing `view_h` px of `total` visual rows of
/// `lh` px, scrolled to `scroll` (of at most `max_scroll`), in a minimap `h` px tall.
#[allow(clippy::too_many_arguments)]
pub fn layout(total: u64, lh: f32, view_h: f32, scroll: f32, max_scroll: f32, h: f32, scale: u32, size: MinimapSize) -> MiniLayout {
    let mlh = 2.0 * scale.max(1) as f32;
    let total = total.max(1);
    // Content of the minimap (the editor scrolls past its end by a viewport less a line).
    let extra = ((view_h - lh).max(0.0) / lh.max(1.0)) as f64;
    let slots = (h / mlh).floor().max(1.0) as u32;
    let fits = total <= slots as u64;
    if !fits && size != MinimapSize::Proportional {
        // The whole document, sampled: one row per slot.
        let rows = slots;
        let px_per_row = h as f64 / total as f64;
        // At least 4 px tall, kept inside (a whole document in the minimap).
        let slider_h = ((view_h as f64 / lh as f64) * px_per_row).max(4.0);
        let slider_top = (scroll as f64 / lh as f64 * px_per_row).min(h as f64 - slider_h).max(0.0);
        return MiniLayout {
            row_h: mlh,
            first: 0,
            y0: 0.0,
            rows,
            sampled: true,
            total,
            slider_top: slider_top as f32,
            slider_h: slider_h as f32,
            drag_ratio: (px_per_row / lh as f64) as f32,
        };
    }
    let row_h = if fits && size == MinimapSize::Fill { (h / total as f32).min(lh).max(mlh) } else { mlh };
    let k_row = row_h / lh.max(1.0);
    let content_rows = (total as f64 + extra) * row_h as f64;
    // Minimap scroll: proportional to the editor's.
    let off = if content_rows <= h as f64 || max_scroll <= 0.0 {
        0.0
    } else {
        (scroll as f64 / max_scroll as f64).clamp(0.0, 1.0) * (content_rows - h as f64)
    };
    let first = (off / row_h as f64).floor() as u64;
    let y0 = -((off - first as f64 * row_h as f64) as f32);
    let rows = (((h - y0) / row_h).ceil().max(0.0) as u64).min(total.saturating_sub(first)) as u32;
    let slider_top = (scroll as f64 * k_row as f64 - off) as f32;
    let slider_h = view_h * k_row;
    let drag_ratio = if content_rows <= h as f64 || max_scroll <= 0.0 {
        k_row
    } else {
        (k_row as f64 - (content_rows - h as f64) / max_scroll as f64) as f32
    };
    MiniLayout { row_h, first, y0, rows, sampled: false, total, slider_top, slider_h, drag_ratio }
}

/// The editor scroll that puts the slider's top at `slider_top` (relative to the
/// minimap's top), given the layout of the frame the drag started in.
pub fn scroll_for_slider(l: &MiniLayout, start_scroll: f32, start_slider: f32, slider_top: f32, lh: f32) -> f32 {
    if l.sampled {
        let px_per_row = l.drag_ratio * lh;
        return (slider_top / px_per_row.max(1e-6)) * lh;
    }
    if l.drag_ratio.abs() < 1e-6 {
        return start_scroll;
    }
    start_scroll + (slider_top - start_slider) / l.drag_ratio
}

impl EditorView {
    fn minimap_layout_now(&self, doc: &Document, m: &Metrics, settings: &EditorSettings) -> MiniLayout {
        let r = self.geo.minimap;
        let lh = self.line_h(m);
        layout(self.total_rows(doc), lh, self.geo.text.h, self.scroll.value(), self.max_scroll_y(doc, m), r.h, settings.minimap.scale, settings.minimap.size)
    }

    /// A press in the minimap: on the slider it starts dragging it; elsewhere the slider
    /// jumps to center on the press (VS Code), then drags. Returns true when it was there.
    pub fn minimap_down(&mut self, doc: &Document, pos: Point, m: &Metrics, settings: &EditorSettings) -> bool {
        let r = self.geo.minimap;
        if r.w <= 0.0 || !r.contains(pos) {
            return false;
        }
        let lh = self.line_h(m);
        let max = self.max_scroll_y(doc, m);
        let l = self.minimap_layout_now(doc, m, settings);
        let rel = pos.y - r.y;
        if !(rel >= l.slider_top && rel <= l.slider_top + l.slider_h) {
            let s = scroll_for_slider(&l, self.scroll.value(), l.slider_top, rel - l.slider_h * 0.5, lh).clamp(0.0, max);
            self.scroll.jump(s);
        }
        let l = self.minimap_layout_now(doc, m, settings);
        self.minimap.drag = Some((self.scroll.value(), pos.y, l));
        self.drag = Some(super::Drag::Minimap);
        true
    }

    /// The slider is dragged to pointer y.
    pub fn minimap_drag(&mut self, doc: &Document, pos: Point, m: &Metrics) {
        let Some((s0, y0, l)) = self.minimap.drag else { return };
        let lh = self.line_h(m);
        let max = self.max_scroll_y(doc, m);
        let s = scroll_for_slider(&l, s0, l.slider_top, l.slider_top + (pos.y - y0), lh).clamp(0.0, max);
        self.scroll.jump(s);
    }
}

/// Per-view minimap state.
#[derive(Default)]
pub struct Minimap {
    /// The pointer is over the minimap (`showSlider: mouseover`).
    pub hover: bool,
    /// Dragging the slider: (scroll, pointer y, layout) when it started.
    pub drag: Option<(f32, f32, MiniLayout)>,
    pub layout: Option<MiniLayout>,
    rows: HashMap<(u32, u32), Arc<MiniRow>, std::hash::BuildHasherDefault<Fx>>,
    cfg: u64,
    row_cfg: u64,
    /// Band images by content band index: (content key, image).
    bands: HashMap<u64, (u64, Arc<Image>)>,
    over_budget: u32,
    /// Paused for this document (why), shown in the minimap's area.
    pub paused: Option<String>,
    paused_doc: Option<(crate::docs::DocId, usize)>,
    /// Time the last frame took (µs) and the bands it redrew (measurements, tests).
    pub last_us: u64,
    pub last_bands: u32,
    /// Test hook: frame budget override.
    pub budget: Option<Duration>,
}

impl Minimap {
    /// Edits: the rows of the edited lines go, the rows below move with the edit.
    pub fn edited(&mut self, edits: &[ferrum_text::TextEdit]) {
        if self.rows.is_empty() {
            return;
        }
        for e in edits {
            let (s, oe, ne) = (e.start_point.row, e.old_end_point.row, e.new_end_point.row);
            let d = ne as i64 - oe as i64;
            if d == 0 {
                // Typing: only the edited lines' rows go.
                self.rows.retain(|k, _| k.0 < s || k.0 > oe);
                continue;
            }
            let old = std::mem::take(&mut self.rows);
            for ((line, seg), r) in old {
                if line < s {
                    self.rows.insert((line, seg), r);
                } else if line > oe {
                    self.rows.insert(((line as i64 + d) as u32, seg), r);
                }
            }
        }
    }
}

/// Width the minimap takes from an editor whose text area could be `avail` px wide (VS
/// Code's formula: about `avail / (char width + 1)` columns, at most `maxColumn`, plus
/// its decorations gutter). Zero when off, for virtual documents (diff view).
pub fn width(settings: &EditorSettings, doc: &Document, avail: f32, adv: f32, m: &Metrics) -> f32 {
    let s = &settings.minimap;
    if !s.enabled || doc.is_virtual() || avail < m.px(120.0) {
        return 0.0;
    }
    let cw = s.scale.max(1) as f32;
    let cols = (s.max_column as f32 * cw).min((((avail - 2.0) * cw) / (adv + cw)).floor().max(0.0));
    // Quieter: at most 72 px including a 10 px margin each side.
    (cols + GUTTER_W + 2.0 * m.px(MARGIN)).round().min(m.px(MAX_W))
}

/// The inner margin each side of the minimap's bands, and its maximum width.
const MARGIN: f32 = 10.0;
const MAX_W: f32 = 72.0;
/// Band opacity, and while the pointer is over the minimap.
const OPACITY: f32 = 0.55;
const OPACITY_HOVER: f32 = 0.85;

/// A small, fast hasher for the band keys (FxHash's mixing).
#[derive(Default)]
struct Fx(u64);

impl Hasher for Fx {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut b = [0u8; 8];
            b[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(b));
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn write_i64(&mut self, v: i64) {
        self.write_u64(v as u64);
    }
}

fn hash<T: Hash>(t: &T) -> u64 {
    let mut h = Fx::default();
    t.hash(&mut h);
    h.finish()
}

fn rgba(c: Color) -> [u8; 4] {
    c.to_u8()
}

/// Build the colour runs of visual row (`line`, row starting at byte `start`, ending at
/// `end`) for at most `max_cols` columns.
#[allow(clippy::too_many_arguments)]
fn mini_row(doc: &Document, line: u32, start: usize, end: usize, start_col: u32, indent: u32, max_cols: u32, th: &crate::theme::UiTheme) -> MiniRow {
    let buf = &doc.buffer;
    let ls = buf.line_start(line);
    let tab = buf.tab_width.max(1);
    // At most max_cols columns of text (a column is at least one byte).
    let e = buf.clip_offset((ls + end).min(ls + start + (max_cols as usize) * 4));
    let text = buf.slice(ls + start..e);
    let spans = doc.line_spans(line);
    let fg = rgba(th.editor_fg);
    let mut runs: Vec<(u16, u16, [u8; 4])> = Vec::new();
    let mut col = start_col;
    let mut si = 0usize;
    let limit = max_cols.saturating_sub(indent);
    for (i, ch) in text.char_indices() {
        let vis = col - start_col;
        if vis >= limit {
            break;
        }
        let next = advance_col(col, ch, tab);
        if !ch.is_whitespace() {
            let b = (start + i) as u32;
            let mut c = fg;
            if let Some(sp) = spans {
                while si < sp.len() && sp[si].1 <= b {
                    si += 1;
                }
                if let Some(&(s0, e0, scope)) = sp.get(si)
                    && s0 <= b
                    && b < e0
                {
                    c = rgba(th.token(scope).color);
                }
            }
            let w = (next - col).max(1) as u16;
            match runs.last_mut() {
                Some(r) if r.2 == c && r.0 + r.1 == vis as u16 => r.1 += w,
                _ => runs.push((vis as u16, w, c)),
            }
        }
        col = next;
    }
    let indent = indent.min(u16::MAX as u32) as u16;
    let hash = hash(&(indent, &runs));
    MiniRow { indent, runs, hash }
}

/// Columns `a..b` (bytes of the row's text) as visual columns of the row.
fn cols_of(doc: &Document, line: u32, start: usize, end: usize, start_col: u32, a: usize, b: usize) -> (u32, u32) {
    let buf = &doc.buffer;
    let ls = buf.line_start(line);
    let tab = buf.tab_width.max(1);
    let (a, b) = (a.clamp(start, end), b.clamp(start, end));
    let mut col = start_col;
    let (mut ca, mut cb) = (None, None);
    let text = buf.slice(ls + start..buf.clip_offset((ls + end).min(ls + b + 4)));
    for (i, ch) in text.char_indices() {
        let off = start + i;
        if off == a {
            ca = Some(col);
        }
        if off == b {
            cb = Some(col);
            break;
        }
        col = advance_col(col, ch, tab);
    }
    let ca = ca.unwrap_or(col);
    let cb = cb.unwrap_or(col);
    (ca - start_col, cb.max(ca + 1) - start_col)
}

fn blend(px: &mut [u8], c: [u8; 4], alpha: f32) {
    let a = (c[3] as f32 / 255.0) * alpha;
    for k in 0..3 {
        px[k] = (px[k] as f32 * (1.0 - a) + c[k] as f32 * a).round() as u8;
    }
    px[3] = 255;
}

/// Paint the minimap of `view` (its rect is `view.geo.minimap`).
pub fn paint(view: &mut EditorView, doc: &Document, scene: &mut Scene, inp: &PaintInput<'_>, cx: &mut Cx) {
    let t0 = Instant::now();
    let th = inp.theme;
    let m = inp.m;
    let s = &inp.settings.minimap;
    let r = view.geo.minimap;
    scene.fill_rect(r, th.minimap_bg);
    if r.w <= 0.0 || r.h <= 0.0 {
        return;
    }
    let buf = &doc.buffer;
    // Paused for this document (an earlier frame went over the budget repeatedly).
    let doc_key = (doc.id, buf.len_bytes() >> 20);
    if view.minimap.paused.is_some() && view.minimap.paused_doc == Some(doc_key) {
        let msg = view.minimap.paused.clone().unwrap_or_default();
        scene.push_clip(r);
        let mut y = r.y + m.px(8.0);
        for part in msg.split('\n') {
            let t = cx.text().shape(part, FontId::UI, m.ui_small, th.desc_fg);
            scene.draw_text_line(&t, Point::new(r.x + m.px(6.0), y), m.px(16.0));
            y += m.px(16.0);
        }
        scene.pop_clip();
        return;
    }
    view.minimap.paused = None;
    let lh = view.line_h(m);
    let total = view.total_rows(doc);
    let max_scroll = view.max_scroll_y(doc, m);
    let lay = layout(total, lh, view.geo.text.h, view.scroll.value(), max_scroll, r.h, s.scale, s.size);
    view.minimap.layout = Some(lay);
    let sf = scene.scale_factor().max(0.5);
    let cw_px = (s.scale.max(1) as f32 * sf).round().max(1.0) as usize;
    let gutter_px = (GUTTER_W * sf).round() as usize;
    // The bands sit inside a 10 px margin each side.
    let band_x = r.x + m.px(MARGIN);
    let w_px = ((r.w - 2.0 * m.px(MARGIN)) * sf).round().max(1.0) as usize;
    let h_px = (r.h * sf).round().max(1.0) as usize;
    let row_px = lay.row_h * sf;
    let max_cols = (((w_px.saturating_sub(gutter_px)) / cw_px) as u32).min(s.max_column);
    // Cache identity: wrapping, theme, columns, scale, character rendering (bands and
    // rows), and highlighting (rows only: a band whose rows come out the same after a
    // re-parse keeps its image).
    let cfg = hash(&(view.dm.wrap().map(|w| (w.width, w.indent as u8)), &th.name, max_cols, s.scale, s.render_characters, buf.tab_width));
    let row_cfg = hash(&(cfg, doc.hl_generation()));
    if cfg != view.minimap.cfg {
        view.minimap.bands.clear();
        view.minimap.cfg = cfg;
    }
    if row_cfg != view.minimap.row_cfg {
        view.minimap.rows.clear();
        view.minimap.row_cfg = row_cfg;
    }
    if view.minimap.rows.len() > MAX_CACHED_ROWS {
        view.minimap.rows.clear();
    }
    // Content space: minimap row `c` (proportional: visual row c; sampled: slot c) covers
    // physical px [c * row_px, (c + 1) * row_px); bands are fixed 64 px slices of that
    // space. Scrolling moves band images; only bands coming into view are drawn.
    let lines_n = buf.len_lines() as u32;
    let content_rows: u64 = if lay.sampled { lay.rows as u64 } else { total };
    let off_px = if lay.sampled { 0.0 } else { (lay.first as f64 * lay.row_h as f64 - lay.y0 as f64) * sf as f64 };
    let band_px = BAND as f64;
    let row_px64 = (row_px as f64).max(1e-3);
    let k0 = (off_px / band_px).floor().max(0.0) as u64;
    let k1 = ((off_px + h_px as f64 - 1.0) / band_px).floor().max(0.0) as u64;
    let c_first = ((k0 as f64 * band_px) / row_px64).floor() as u64;
    let c_last = ((((k1 + 1) as f64 * band_px) / row_px64).ceil() as u64).min(content_rows);
    // The rows: (content row, line, row start byte, row end byte, start col, indent).
    let mut slots: Vec<(u64, u32, usize, usize, u32, u32)> = Vec::with_capacity((c_last.saturating_sub(c_first)) as usize);
    let mut cur_line = u32::MAX;
    let mut cur_rows = None;
    let unwrapped = view.dm.wrap().is_none();
    for c in c_first..c_last {
        let v = if lay.sampled { sample(total, lay.rows, c as u32) } else { c };
        let (line, sub) = view.dm.line_at_row(v, lines_n);
        if unwrapped {
            // One row per line: no row starts to look up.
            slots.push((c, line, 0, buf.line_len(line), 0, 0));
            continue;
        }
        if line != cur_line {
            cur_line = line;
            cur_rows = Some(view.dm.line_rows_of(buf, line));
        }
        let rows = cur_rows.as_ref().expect("set above");
        if sub as usize >= rows.starts.len() {
            continue; // a huge line not wrapped that far yet
        }
        let k = sub as usize;
        let st = rows.starts[k];
        let end = rows.starts.get(k + 1).map_or(buf.line_len(line), |x| x.byte as usize);
        slots.push((c, line, st.byte as usize, end, st.col, if k > 0 { rows.indent } else { 0 }));
    }
    let mut row_data: Vec<Arc<MiniRow>> = Vec::with_capacity(slots.len());
    for &(_, line, a, b, col, ind) in &slots {
        let key = (line, a as u32);
        let mr = match view.minimap.rows.get(&key) {
            Some(x) => x.clone(),
            None => {
                let x = Arc::new(mini_row(doc, line, a, b, col, ind, max_cols, th));
                view.minimap.rows.insert(key, x.clone());
                x
            }
        };
        row_data.push(mr);
    }
    // Highlights (VS Code's minimap decorations): selections, find matches, diagnostics,
    // git changes in the gutter. Per row: (col, cols, colour) under the text, gutter colour.
    let mut under: Vec<Vec<(u32, u32, [u8; 4])>> = vec![Vec::new(); slots.len()];
    let mut gutter: Vec<Option<[u8; 4]>> = vec![None; slots.len()];
    if let (Some(first), Some(last)) = (slots.first(), slots.last()) {
        let (lo_line, hi_line) = (slots.iter().map(|s| s.1).min().unwrap_or(first.1), slots.iter().map(|s| s.1).max().unwrap_or(last.1));
        let bytes = buf.line_start(lo_line)..buf.line_end(hi_line);
        let mut hl: Vec<(std::ops::Range<usize>, [u8; 4])> = Vec::new();
        for sel in view.sels.iter().take(1000).filter(|s| !s.is_empty()) {
            let rg = sel.range();
            if rg.end >= bytes.start && rg.start <= bytes.end {
                hl.push((rg, rgba(th.minimap_selection)));
            }
        }
        if view.find.visible {
            let lo = view.find.matches.partition_point(|x| x.end < bytes.start);
            for mr in view.find.matches[lo..].iter().take_while(|x| x.start <= bytes.end).take(20_000) {
                hl.push((mr.clone(), rgba(th.minimap_find)));
            }
        }
        let mut inline = Vec::new();
        let mut gut = Vec::new();
        if !lay.sampled {
            for e in inp.exts {
                e.inline(doc, bytes.clone(), &mut inline);
                e.gutter(doc, lo_line..hi_line + 1, &mut gut);
            }
        }
        for d in inline {
            if let super::ext::InlineStyle::Squiggle(c) = d.style {
                hl.push((d.range, rgba(c.with_alpha(c.a.min(0.7)))));
            }
        }
        hl.sort_by_key(|h| h.0.start);
        let mut git: HashMap<u32, [u8; 4]> = HashMap::new();
        for g in gut {
            if g.lane == super::ext::GutterLane::Change {
                let c = match g.mark {
                    super::ext::GutterMark::Bar(c) | super::ext::GutterMark::DeletedMarker(c) => c,
                    _ => continue,
                };
                git.insert(g.row, rgba(c));
            }
        }
        for (i, &(_, line, a, b, col, ind)) in slots.iter().enumerate() {
            let ls = buf.line_start(line);
            let (ra, rb) = (ls + a, ls + b);
            if !hl.is_empty() {
                let lo = hl.partition_point(|h| h.0.start < ra.saturating_sub(1 << 20));
                for (rg, c) in hl[lo..].iter().take_while(|h| h.0.start <= rb) {
                    if rg.end < ra || (rg.start == rb && b < buf.line_len(line)) {
                        continue;
                    }
                    let (ca, cb) = cols_of(doc, line, a, b, col, rg.start.max(ra) - ls, rg.end.min(rb) - ls);
                    under[i].push((ca + ind, (cb - ca).max(1), *c));
                }
            }
            gutter[i] = git.get(&line).copied();
        }
    }
    let bg = rgba(th.minimap_bg);
    let mut redrawn = 0u32;
    scene.push_clip(r);
    for k in k0..=k1 {
        let py0 = k as f64 * band_px;
        let i0 = slots.partition_point(|s| ((s.0 + 1) as f64 * row_px64) <= py0);
        let i1 = slots.partition_point(|s| (s.0 as f64 * row_px64) < py0 + band_px);
        let mut key = Fx::default();
        (k, w_px, (row_px * 64.0) as i64, cfg).hash(&mut key);
        for i in i0..i1 {
            (slots[i].0, slots[i].1, slots[i].2, row_data[i].hash, &under[i], gutter[i]).hash(&mut key);
        }
        let key = key.finish();
        let img = match view.minimap.bands.get(&k) {
            Some((k2, img)) if *k2 == key => img.clone(),
            _ => {
                redrawn += 1;
                let bh = BAND as usize;
                let mut px = vec![0u8; w_px * bh * 4];
                for p in px.as_chunks_mut::<4>().0 {
                    *p = [bg[0], bg[1], bg[2], 255];
                }
                let mut fill = |x0: usize, x1: usize, y0f: f64, y1f: f64, c: [u8; 4], alpha: f32| {
                    let y0 = ((y0f - py0).round().max(0.0) as usize).min(bh);
                    let y1 = ((y1f - py0).round().max(0.0) as usize).min(bh);
                    let x1 = x1.min(w_px);
                    for y in y0..y1 {
                        for x in x0.min(x1)..x1 {
                            let i = (y * w_px + x) * 4;
                            blend(&mut px[i..i + 4], c, alpha);
                        }
                    }
                };
                for i in i0..i1 {
                    let ya = slots[i].0 as f64 * row_px64;
                    let yz = ya + row_px64;
                    for d in &under[i] {
                        let x0 = gutter_px + d.0 as usize * cw_px;
                        fill(x0, x0 + d.1 as usize * cw_px, ya, yz, d.2, 1.0);
                    }
                    if let Some(c) = gutter[i] {
                        fill(0, (2.0 * sf).round() as usize, ya, yz, c, 1.0);
                    }
                    let mr = &row_data[i];
                    let half = ya + (yz - ya) * 0.5;
                    for &(c0, n, c) in &mr.runs {
                        let x0 = gutter_px + (mr.indent as usize + c0 as usize) * cw_px;
                        let x1 = x0 + n as usize * cw_px;
                        if s.render_characters {
                            // Character cells: a brighter top half and a dimmer bottom half
                            // read as text at this size (VS Code draws scaled-down glyphs).
                            fill(x0, x1, ya, half, c, 0.85);
                            fill(x0, x1, half, yz, c, 0.45);
                        } else {
                            fill(x0, x1, ya, yz - sf.max(1.0) as f64, c, 0.6);
                        }
                    }
                }
                match Image::from_rgba_exact(w_px as u32, bh as u32, px) {
                    Some(img) => {
                        view.minimap.bands.insert(k, (key, img.clone()));
                        img
                    }
                    None => continue,
                }
            }
        };
        // On whole physical pixels (the renderer copies it 1:1).
        let y_phys = ((r.y * sf) as f64 + py0 - off_px).round();
        let opacity = if view.minimap.hover { OPACITY_HOVER } else { OPACITY };
        scene.image_with_opacity(Rect::new(band_x, (y_phys / sf as f64) as f32, w_px as f32 / sf, BAND as f32 / sf), &img, opacity);
    }
    scene.pop_clip();
    view.minimap.bands.retain(|k, _| (k0..=k1).contains(k));
    // The slider (`showSlider: mouseover` / `always`), a quad over the images.
    if s.slider_always || view.minimap.hover || view.minimap.drag.is_some() {
        let c = if view.minimap.drag.is_some() { th.minimap_slider_active } else if view.minimap.hover { th.minimap_slider_hover } else { th.minimap_slider };
        let top = (r.y + lay.slider_top).max(r.y);
        let bot = (r.y + lay.slider_top + lay.slider_h).min(r.bottom());
        if bot > top {
            scene.fill_rect(Rect::new(r.x, top, r.w, bot - top), c);
        }
    }
    let us = t0.elapsed().as_micros() as u64;
    view.minimap.last_us = us;
    view.minimap.last_bands = redrawn;
    let budget = view.minimap.budget.unwrap_or(FRAME_BUDGET);
    if Duration::from_micros(us) > budget {
        view.minimap.over_budget += 1;
        if view.minimap.over_budget >= OVER_BUDGET_FRAMES {
            view.minimap.paused = Some("Minimap paused\nfor this file size".into());
            view.minimap.paused_doc = Some(doc_key);
            view.minimap.bands.clear();
            view.minimap.rows.clear();
            cx.request_redraw();
        }
    } else {
        view.minimap.over_budget = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_spreads_evenly_and_keeps_the_ends() {
        let rows: Vec<u64> = (0..5).map(|i| sample(1001, 5, i)).collect();
        assert_eq!(rows, vec![0, 250, 500, 750, 1000]);
        assert_eq!(sample(3, 1, 0), 0);
        // More slots than rows: monotonic, within range.
        let v: Vec<u64> = (0..10).map(|i| sample(4, 10, i)).collect();
        assert!(v.windows(2).all(|w| w[0] <= w[1]) && *v.last().unwrap() == 3);
        // Huge documents: no overflow.
        assert_eq!(sample(u64::MAX / 2, 3, 2), u64::MAX / 2 - 1);
    }

    #[test]
    fn proportional_slider_is_exact() {
        // 10_000 rows of 20 px, a 600 px viewport, a 600 px minimap at 2 px per row.
        let (lh, vh, h) = (20.0, 600.0, 600.0);
        let total = 10_000u64;
        let content = total as f32 * lh + (vh - lh);
        let max = content - vh;
        for scroll in [0.0f32, 1234.0, max / 2.0, max] {
            let l = layout(total, lh, vh, scroll, max, h, 1, MinimapSize::Proportional);
            assert!(!l.sampled);
            assert_eq!(l.row_h, 2.0);
            // The slider covers exactly the rows the editor shows.
            let first_editor_row = scroll / lh;
            let slider_first = l.first as f32 + (l.slider_top - l.y0) / l.row_h;
            assert!((slider_first - first_editor_row).abs() < 0.01, "scroll {scroll}: {slider_first} vs {first_editor_row}");
            assert!((l.slider_h - vh / lh * 2.0).abs() < 0.01);
            assert!(l.slider_top >= -0.01 && l.slider_top + l.slider_h <= h + 0.01, "the slider stays inside: {l:?}");
            // Dragging the slider by its own height scrolls the editor by about a page.
            let s2 = scroll_for_slider(&l, scroll, l.slider_top, l.slider_top + 10.0, lh);
            assert!(s2 > scroll || scroll >= max);
        }
        // A short document: no minimap scrolling, slider at scroll × 2/20.
        let l = layout(50, lh, vh, 100.0, 50.0 * lh - lh, h, 1, MinimapSize::Proportional);
        assert_eq!(l.first, 0);
        assert!((l.slider_top - 10.0).abs() < 0.01);
    }

    #[test]
    fn fit_samples_huge_documents_with_an_exact_slider() {
        let (lh, vh, h) = (20.0, 600.0, 600.0);
        let total = 2_000_000u64;
        let max = total as f32 * lh;
        let l = layout(total, lh, vh, max / 2.0, max, h, 1, MinimapSize::Fit);
        assert!(l.sampled);
        assert_eq!(l.rows, 300);
        // The slider sits at the scrolled fraction of the minimap.
        assert!((l.slider_top / h - 0.5).abs() < 0.001, "{l:?}");
        // Sampled rows cover the whole document.
        assert_eq!(l.row_at(0), 0);
        assert_eq!(l.row_at(l.rows - 1), total - 1);
        // Dragging back to the top scrolls to the top.
        assert!(scroll_for_slider(&l, max / 2.0, l.slider_top, 0.0, lh).abs() < 1.0);
    }

    #[test]
    fn mini_rows_merge_runs_and_skip_spaces() {
        let mut store = crate::docs::DocStore::new(std::sync::Arc::new(|| {}));
        let id = store.new_untitled();
        let d = store.get_mut(id).unwrap();
        d.buffer = ferrum_text::Buffer::from_str("ab  cd\tef\n");
        d.buffer.tab_width = 4;
        d.load = crate::docs::LoadState::Ready;
        let th = crate::theme::UiTheme::new(crate::theme::load_theme("Dark Modern"));
        let r = mini_row(d, 0, 0, 9, 0, 0, 120, &th);
        let fg = th.editor_fg.to_u8();
        // "ab" at 0, "cd" at 4, tab to 8, "ef" at 8.
        assert_eq!(r.runs, vec![(0, 2, fg), (4, 2, fg), (8, 2, fg)]);
        let capped = mini_row(d, 0, 0, 9, 0, 0, 5, &th);
        assert_eq!(capped.runs, vec![(0, 2, fg), (4, 1, fg)]);
    }
}
