//! Editor painting: only visible rows are laid out. Order: backgrounds (one quad
//! batch), text (one glyph batch), then carets and overlays.
//!
//! Rows are visual rows of the view's display map (folds hide lines, word wrap splits
//! them): `view.lines` holds one [`LineLayout`] per visible row, sorted by (line, row).

use super::ext::{
    EditorExtension, GutterDecoration, GutterLane, GutterMark, InlineDecoration, InlineStyle,
    LineDecoration, OverviewMark,
};
use super::fold::FoldRange;
use super::layout::{LONG_LINE, LayoutParams, LineLayout, Seg, layout_line};
use super::wrap::WrapParams;
use super::EditorView;
use crate::docs::{Document, LoadState};
use crate::theme::UiTheme;
use crate::workbench::{EditorSettings, LineNumbers, Metrics, WordWrap};
use ferrum_gfx::ui::ScrollbarStyle;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};

/// Bytes of estimated wrapping made exact per frame at most (progressive completion)...
pub const WRAP_WORK_PER_FRAME: usize = 2 << 20;
/// ... and the time it may take of a frame.
pub const WRAP_TIME_PER_FRAME: std::time::Duration = std::time::Duration::from_millis(3);
/// Bytes of a huge line wrapped per frame to reach the rows the viewport shows.
pub const LONG_LINE_PER_FRAME: usize = 1 << 20;

pub struct PaintInput<'a> {
    pub theme: &'a UiTheme,
    pub m: &'a Metrics,
    /// The editor has keyboard focus (carets are drawn, selection is active-colored).
    pub focused: bool,
    /// Blink phase.
    pub caret_on: bool,
    pub exts: &'a [Box<dyn EditorExtension>],
    pub settings: &'a EditorSettings,
    /// The document's fold ranges (sorted by start) when folding is on and they are known.
    pub fold_ranges: Option<&'a [FoldRange]>,
    /// Other participants' carets, selections and name flags.
    pub remote: &'a [crate::collab::presence::RemoteCaret],
    /// The local caret's colour when it is not `editorCursor.foreground` (a guest's).
    pub local_caret: Option<Color>,
}

fn digits(n: usize) -> usize {
    let mut d = 1;
    let mut x = n;
    while x >= 10 {
        x /= 10;
        d += 1;
    }
    d
}

fn scrollbar_style(th: &UiTheme) -> ScrollbarStyle {
    ScrollbarStyle {
        track: Color::TRANSPARENT,
        thumb: th.slider,
        thumb_hover: th.slider_hover,
        thumb_active: th.slider_active,
        min_thumb: 20.0,
        round: true,
    }
}

pub fn editor_scrollbar_style(th: &UiTheme) -> ScrollbarStyle {
    scrollbar_style(th)
}

/// The word wrap mode in effect for `doc` (Alt+Z override over `editor.wordWrap`; never in
/// virtual documents such as the diff view).
pub fn wrap_mode(settings: &EditorSettings, doc: &Document) -> WordWrap {
    if doc.is_virtual() {
        return WordWrap::Off;
    }
    match doc.wrap_override {
        Some(true) if settings.word_wrap == WordWrap::Off => WordWrap::On,
        Some(true) => settings.word_wrap,
        Some(false) => WordWrap::Off,
        None => settings.word_wrap,
    }
}

/// Wrap parameters for a text area `text_w` px wide.
pub fn wrap_params(settings: &EditorSettings, doc: &Document, text_w: f32, adv: f32) -> Option<WrapParams> {
    let mode = wrap_mode(settings, doc);
    if mode == WordWrap::Off || text_w <= 0.0 || adv <= 0.0 {
        return None;
    }
    let cols = ((text_w / adv).floor() as u32).max(1);
    let width = match mode {
        WordWrap::Off => return None,
        WordWrap::On => cols,
        WordWrap::Column => settings.word_wrap_column,
        WordWrap::Bounded => cols.min(settings.word_wrap_column),
    };
    Some(WrapParams { width: width.max(1), tab: doc.buffer.tab_width.max(1), indent: settings.wrapping_indent })
}

/// The (line, row in line, fraction) at the top of the viewport.
fn anchor(view: &EditorView, lines: u32, lh: f32) -> (u32, u32, f64) {
    let top = view.scroll.value() as f64 / lh.max(1.0) as f64;
    let (l, s) = view.dm.line_at_row(top.floor().max(0.0) as u64, lines);
    (l, s, top - top.floor())
}

fn anchor_px(view: &EditorView, a: (u32, u32, f64), lh: f32) -> f32 {
    let rows = view.dm.line_rows(a.0).max(1);
    let v = view.dm.row_of_line(a.0) + a.1.min(rows - 1) as u64;
    ((v as f64 + a.2) * lh as f64) as f32
}

/// Paint `view` of `doc` into `rect`.
pub fn paint_editor(
    view: &mut EditorView,
    doc: &mut Document,
    scene: &mut Scene,
    cx: &mut Cx,
    rect: Rect,
    inp: &PaintInput<'_>,
) {
    let th = inp.theme;
    let m = inp.m;
    crate::docs::syntax::painted(doc.id);
    scene.fill_rect(rect, th.editor_bg);
    // Find matches are recomputed lazily after edits (the widget's count and the highlights
    // below never describe an older text).
    if view.find.visible && doc.load == LoadState::Ready {
        let caret = view.sels.primary().start();
        if view.find.refresh(doc, caret) {
            view.find.sync_current(&view.sels);
        }
    }
    if doc.load != LoadState::Ready {
        let msg = match &doc.load {
            LoadState::Loading => "Loading…".to_string(),
            LoadState::Failed(e) => e.clone(),
            LoadState::Ready => String::new(),
        };
        let l = cx.text().shape(&msg, FontId::UI, m.ui, th.desc_fg);
        let x = rect.x + ((rect.w - l.width()) * 0.5).max(m.px(12.0));
        scene.push_clip(rect);
        scene.draw_text_line(&l, Point::new(x, rect.y + rect.h * 0.35), m.px(22.0));
        scene.pop_clip();
        view.geo.rect = rect;
        view.geo.text = Rect::ZERO;
        return;
    }
    let lh = m.editor_line_h;
    let adv = m.editor_adv;
    let n_lines = doc.buffer.len_lines();
    let lines_n = n_lines as u32;
    let lane = m.px(18.0);
    let numbers_w = match inp.settings.line_numbers {
        LineNumbers::Off => 0.0,
        _ => digits(n_lines).max(3) as f32 * adv + m.px(4.0),
    };
    let change_lane = m.px(6.0);
    let fold_w = m.px(16.0);
    // The line-number column is at least 56 px; wider files grow it.
    let gutter_w = (lane + numbers_w + change_lane + fold_w).round().max(m.px(56.0));
    // The scroll bar: 10 px wide, 2 px from the panel's right edge.
    let vbar_w = m.px(10.0);
    let vbar_margin = m.px(2.0);
    // 4 px above the first line.
    let top_pad = m.px(4.0);
    let mode = wrap_mode(inp.settings, doc);
    let viewport_wrap = matches!(mode, WordWrap::On | WordWrap::Bounded);
    let mm_w = super::minimap::width(inp.settings, doc, rect.w - gutter_w - vbar_w - vbar_margin, adv, m);
    let need_h = !viewport_wrap && view.max_width_seen > (rect.w - gutter_w - vbar_w - vbar_margin - mm_w);
    let hbar_h = if need_h { m.px(12.0) } else { 0.0 };
    let mm_left = inp.settings.minimap.left;
    let text = Rect::new(
        rect.x + gutter_w + if mm_left { mm_w } else { 0.0 },
        rect.y + top_pad,
        (rect.w - gutter_w - vbar_w - vbar_margin - mm_w).max(0.0),
        (rect.h - hbar_h - top_pad).max(0.0),
    );
    view.geo.rect = rect;
    view.geo.text = text;
    view.geo.gutter_w = gutter_w;
    view.geo.vbar = Rect::new(rect.right() - vbar_margin - vbar_w, rect.y, vbar_w, rect.h - hbar_h);
    view.geo.hbar = Rect::new(text.x, rect.bottom() - hbar_h, text.w, hbar_h);
    view.geo.line_h = lh;
    view.geo.adv = adv;
    view.geo.fold_lane = Rect::new(rect.x + gutter_w - fold_w, text.y, fold_w, text.h);
    view.geo.minimap = if mm_w > 0.0 {
        Rect::new(if mm_left { rect.x + gutter_w } else { text.right() }, rect.y, mm_w, rect.h - hbar_h)
    } else {
        Rect::ZERO
    };

    // ---- display map (folds, word wrap)
    let wrap = wrap_params(inp.settings, doc, text.w, adv);
    let before = anchor(view, lines_n, lh);
    if view.dm.configure(&doc.buffer, wrap) {
        view.max_width_seen = 0.0;
        if viewport_wrap {
            view.scroll_x = 0.0;
        }
        if !view.folds.is_empty() {
            view.dm.set_hidden(&doc.buffer, view.folds.hidden());
        }
        let y = anchor_px(view, before, lh);
        view.scroll.jump(y);
    }
    view.dm.sync(&doc.buffer);
    if !view.folds.is_empty() || !view.dm.hidden().is_empty() {
        view.dm.set_hidden(&doc.buffer, view.folds.hidden());
    }
    view.wrap_note = None;
    if let Some(center) = view.reveal_pending {
        view.reveal(doc, m, center);
        if view.reveal_pending.is_some() {
            // A caret far into a huge line being wrapped: more next frame.
            cx.request_redraw();
            view.wrap_note = Some("Wrapping a long line…".to_string());
        }
    }
    if view.dm.wrap().is_some() {
        // The rows the viewport shows are made exact now; the rest progressively. Rows above
        // the viewport that change keep the top line where it is.
        let a = anchor(view, lines_n, lh);
        let was = view.dm.row_of_line(a.0);
        let page = (text.h / lh).ceil() as u64 + 2;
        view.dm.ensure_rows_from(&doc.buffer, a.0, page + a.1 as u64);
        if view.dm.pending() {
            let deadline = std::time::Instant::now() + WRAP_TIME_PER_FRAME;
            view.dm.work_until(&doc.buffer, WRAP_WORK_PER_FRAME, Some(deadline));
            cx.request_redraw();
            if let Some(p) = view.dm.progress(&doc.buffer) {
                view.wrap_note = Some(format!("Wrapping lines… {}%", (p * 100.0).floor() as u32));
            }
        }
        if view.dm.row_of_line(a.0) != was {
            let y = anchor_px(view, a, lh);
            view.scroll.jump(y);
        }
    }
    view.clamp_scroll(doc, m);
    let scroll_y = view.scroll.value() as f64;
    let scroll_x = view.scroll_x;

    // ---- the visible rows: (line, row in line, visual row)
    let total = view.total_rows(doc);
    let first_v = (scroll_y / lh as f64).floor().max(0.0) as u64;
    let nvis = (text.h / lh).ceil() as u64 + 1;
    let mut vis: Vec<(u32, u32, u64)> = Vec::with_capacity(nvis as usize);
    if first_v < total && lines_n > 0 {
        let (mut line, mut sub) = view.dm.line_at_row(first_v, lines_n);
        let mut v = first_v;
        while v < (first_v + nvis).min(total) {
            vis.push((line, sub, v));
            v += 1;
            let rows = view.dm.line_rows(line).max(1);
            if sub + 1 < rows {
                sub += 1;
            } else {
                line = view.dm.next_visible(line + 1);
                sub = 0;
                if line >= lines_n {
                    break;
                }
            }
        }
    }
    let rows32 = match (vis.first(), vis.last()) {
        (Some(a), Some(b)) => a.0..b.0 + 1,
        _ => 0..0,
    };
    // A line longer than `HL_LONG_LINE` is highlighted only around what is shown
    // its visible rows' bytes (wrap on), or the columns in view (wrap off).
    let mut shown: Vec<(u32, std::ops::Range<usize>)> = Vec::new();
    for &(line, sub, _) in &vis {
        let len = doc.buffer.line_len(line);
        if len <= crate::docs::HL_LONG_LINE {
            continue;
        }
        let r = match view.dm.row_bytes(&doc.buffer, line, sub) {
            Some(r) if view.dm.wrap().is_some() => r,
            _ => {
                let first = ((scroll_x / adv).max(0.0) as usize).saturating_sub(64);
                let cols = (text.w / adv) as usize + 256;
                first.min(len)..(first + cols * 4).min(len)
            }
        };
        match shown.iter_mut().find(|(l, _)| *l == line) {
            Some((_, w)) => *w = w.start.min(r.start)..w.end.max(r.end),
            None => shown.push((line, r)),
        }
    }
    doc.ensure_highlights_in(rows32.clone(), &shown);
    // The minimap's rows get token colours too (proportional: the rows around the viewport;
    // a sampled whole-document minimap uses the plain foreground).
    if mm_w > 0.0 {
        let mm = view.geo.minimap;
        let lay = super::minimap::layout(view.total_rows(doc), lh, text.h, view.scroll.value(), view.max_scroll_y(doc, m), mm.h, inp.settings.minimap.scale, inp.settings.minimap.size);
        if !lay.sampled && lay.rows > 0 {
            let a = view.dm.line_at_row(lay.first, lines_n).0;
            let b = view.dm.line_at_row(lay.first + lay.rows as u64, lines_n).0;
            doc.ensure_highlights_in(a..b + 1, &shown);
        }
    }
    // A huge line still being wrapped: the rows the viewport shows come first.
    if view.dm.wrap().is_some()
        && let Some(&(line, _, _)) = vis.iter().find(|&&(l, s, _)| s > 0 && view.dm.line_rows_of(&doc.buffer, l).starts.len() as u32 <= s)
    {
        let need = vis.iter().filter(|v| v.0 == line).map(|v| v.1 + 1).max().unwrap_or(1);
        if view.dm.need_long_rows(&doc.buffer, line, need, LONG_LINE_PER_FRAME) {
            cx.request_redraw();
            view.wrap_note = Some("Wrapping a long line…".to_string());
        }
    }
    let doc: &Document = doc;
    let buf = &doc.buffer;

    // ---- layout visible rows
    let params = LayoutParams {
        font: FontId::MONO,
        size: m.editor_font,
        adv,
        tab_width: buf.tab_width,
        theme: th,
        view_x: scroll_x..scroll_x + text.w,
    };
    view.lines.clear();
    let wrapping = view.dm.wrap().is_some();
    let mut i = 0;
    while i < vis.len() {
        let line = vis[i].0;
        let rows = wrapping.then(|| view.dm.line_rows_of(buf, line));
        let mut line_indent: Option<Option<u32>> = None;
        while i < vis.len() && vis[i].0 == line {
            let (_, sub, vrow) = vis[i];
            i += 1;
            let mut l = match &rows {
                None => layout_line(cx.text(), buf, line, doc.line_spans(line), &params, None),
                Some(r) => {
                    let s = sub as usize;
                    if s >= r.starts.len() {
                        continue;
                    }
                    let st = r.starts[s];
                    let end = r.starts.get(s + 1).map_or(buf.line_len(line), |x| x.byte as usize);
                    let seg = Seg { range: st.byte as usize..end, start_col: st.col, indent_px: if s > 0 { r.indent as f32 * adv } else { 0.0 } };
                    let mut l = layout_line(cx.text(), buf, line, doc.line_spans(line), &params, Some(&seg));
                    l.last = s + 1 >= r.starts.len() && r.complete;
                    l
                }
            };
            l.sub = sub;
            l.vrow = vrow;
            if wrapping {
                // Indent guides continue on wrapped rows: the line's indentation.
                let ind = *line_indent.get_or_insert_with(|| {
                    if l.sub == 0 {
                        l.indent_cols
                    } else {
                        let fnw = buf.first_non_whitespace_col(line);
                        (fnw < buf.line_len(line)).then(|| buf.display_col_of(buf.line_start(line) + fnw))
                    }
                });
                l.indent_cols = ind;
            }
            let w = if l.wrapped { l.win_x + l.shaped.width() } else { l.end_x() };
            if w > view.max_width_seen {
                view.max_width_seen = w;
            }
            view.lines.push(l);
        }
    }
    let y_of = |v: u64| text.y + (v as f64 * lh as f64 - scroll_y) as f32;
    let x0 = text.x - scroll_x;
    let lines = &view.lines;
    let segs_of = |row: u32| -> &[LineLayout] {
        let a = lines.partition_point(|l| l.row < row);
        let b = lines.partition_point(|l| l.row <= row);
        &lines[a..b]
    };
    let end_aff = view.end_affinity;
    // The row showing byte column `col` of `row` (`aff`: a row start shows at the end of
    // the row above).
    let seg_at = |row: u32, col: usize, aff: bool| -> Option<&LineLayout> {
        let s = segs_of(row);
        let mut k = s.partition_point(|l| l.win.start <= col).saturating_sub(1);
        if aff && k > 0 && s.get(k).is_some_and(|l| l.win.start == col && l.sub > 0) && s[k - 1].sub + 1 == s[k].sub {
            k -= 1;
        }
        let l = s.get(k)?;
        // Outside the rows laid out (a row of this line scrolled away).
        if l.wrapped && (col < l.win.start || (col > l.seg_end)) {
            return None;
        }
        Some(l)
    };

    // Extension decorations for the visible window.
    let vis_bytes = if rows32.is_empty() {
        0..0
    } else {
        buf.line_start(rows32.start)..buf.line_end(rows32.end - 1)
    };
    let mut gutter_decos: Vec<GutterDecoration> = Vec::new();
    let mut inline_decos: Vec<InlineDecoration> = Vec::new();
    let mut line_decos: Vec<LineDecoration> = Vec::new();
    for e in inp.exts {
        e.gutter(doc, rows32.clone(), &mut gutter_decos);
        e.inline(doc, vis_bytes.clone(), &mut inline_decos);
        e.lines(doc, rows32.clone(), &mut line_decos);
    }

    // ---- backgrounds (clipped to the text area)
    scene.push_clip(text);
    let primary = view.sels.primary();
    let caret_rows: Vec<u32> = view
        .sels
        .iter()
        .filter(|s| s.is_empty())
        .map(|s| buf.row_of(s.head))
        .collect();
    if primary.is_empty() || view.sels.len() > 1 {
        let mut last = u32::MAX;
        for &r in &caret_rows {
            if r != last && rows32.contains(&r) {
                for l in segs_of(r) {
                    let rr = Rect::new(rect.x, y_of(l.vrow), rect.w, lh);
                    scene.fill_rect(rr, th.line_highlight);
                    if th.line_highlight_border.a > 0.0 && th.line_highlight.a < 0.02 {
                        scene.stroke_rect(rr, 1.0, th.line_highlight_border);
                    }
                }
                last = r;
            }
        }
    }
    // Whole-line decorations (an agent editing them): the tint over the text area's width
    // and a 2 px bar at its left edge, on every visual row of the line.
    for d in line_decos.iter().filter(|d| rows32.contains(&d.row)) {
        for l in segs_of(d.row) {
            let y = y_of(l.vrow);
            scene.fill_rect(Rect::new(text.x, y, text.w, lh), d.background);
            scene.fill_rect(Rect::new(text.x, y, m.px(2.0), lh), d.bar);
        }
    }
    // Folded lines: VS Code's `editor.foldingHighlight` background on the header line.
    if inp.settings.folding_highlight && !view.folds.is_empty() {
        for l in lines.iter() {
            if view.folds.is_collapsed(l.row) {
                scene.fill_rect(Rect::new(text.x, y_of(l.vrow), text.w, lh), th.fold_bg);
            }
        }
    }
    // Rulers.
    for &col in &inp.settings.rulers {
        let x = (x0 + col as f32 * adv).round();
        scene.fill_rect(Rect::new(x, text.y, 1.0, text.h), th.ruler);
    }
    // Indent guides.
    if inp.settings.indent_guides {
        let unit = buf.indent.width(buf.tab_width).max(1);
        let levels: Vec<u32> = (0..lines.len())
            .map(|i| match lines[i].indent_cols {
                Some(c) => c / unit,
                None => {
                    let prev = lines[..i].iter().rev().find_map(|l| l.indent_cols).unwrap_or(0);
                    let next = lines[i + 1..].iter().find_map(|l| l.indent_cols).unwrap_or(0);
                    prev.min(next) / unit
                }
            })
            .collect();
        let caret_row = buf.row_of(primary.head);
        let ci = lines.iter().position(|l| l.row == caret_row);
        let active = ci.and_then(|i| {
            let lvl = levels[i];
            (lvl > 0).then_some((lvl, i))
        });
        let (act_lvl, act_lo, act_hi) = match active {
            Some((lvl, i)) => {
                let mut lo = i;
                while lo > 0 && levels[lo - 1] >= lvl {
                    lo -= 1;
                }
                let mut hi = i;
                while hi + 1 < levels.len() && levels[hi + 1] >= lvl {
                    hi += 1;
                }
                (lvl, lo, hi)
            }
            None => (0, 1, 0),
        };
        for (i, l) in lines.iter().enumerate() {
            let y = y_of(l.vrow);
            for k in 0..levels[i] {
                let x = (x0 + (k * unit) as f32 * adv).round();
                let is_active = k + 1 == act_lvl && i >= act_lo && i <= act_hi;
                let c = if is_active { th.indent_guide_active } else { th.indent_guide };
                scene.fill_rect(Rect::new(x, y, 1.0, lh), c);
            }
        }
    }
    let rr = |range: std::ops::Range<usize>, eol: bool, f: &mut dyn FnMut(Rect)| {
        range_rects(buf, &segs_of, range, x0, &y_of, lh, adv, rows32.clone(), eol, f)
    };
    // Find matches.
    if view.find.visible && !view.find.matches.is_empty() && !rows32.is_empty() {
        let lo = view.find.matches.partition_point(|r| r.end < vis_bytes.start);
        for (i, mr) in view.find.matches[lo..].iter().enumerate() {
            if mr.start > vis_bytes.end {
                break;
            }
            let cur = view.find.current == Some(lo + i);
            let c = if cur { th.find_match } else { th.find_match_highlight };
            rr(mr.clone(), false, &mut |r| scene.fill_rect(r, c));
        }
    }
    // Inline background decorations.
    for d in &inline_decos {
        match d.style {
            InlineStyle::Background(c) => rr(d.range.clone(), false, &mut |r| scene.fill_rect(r, c)),
            InlineStyle::Border(c) => rr(d.range.clone(), false, &mut |r| scene.stroke_rect(r, 1.0, c)),
            _ => {}
        }
    }
    // Other participants' selections: their colour at 22 % over the editor, under the
    // local selection.
    for rc in inp.remote {
        let c = rc.color.with_alpha(0.22).over(th.editor_bg);
        for &(a, h) in &rc.sels {
            if a != h {
                let (s, e) = (a.min(h).min(buf.len_bytes()), a.max(h).min(buf.len_bytes()));
                rr(s..e, true, &mut |r| scene.fill_rect(r, c));
            }
        }
    }
    // Selections.
    let sel_color = if inp.focused { th.selection } else { th.inactive_selection };
    for s in view.sels.iter().filter(|s| !s.is_empty()) {
        rr(s.range(), true, &mut |r| scene.fill_rounded(r, 3.0, sel_color));
    }
    // Bracket match.
    if inp.settings.match_brackets && primary.is_empty() {
        let head = primary.head;
        let cached = match view.bracket_cache {
            Some((v, h, res)) if v == buf.version() && h == head => res,
            _ => {
                let res = if buf.len_bytes() <= crate::docs::LARGE_FILE_BYTES {
                    buf.matching_bracket(head)
                } else {
                    None
                };
                view.bracket_cache = Some((buf.version(), head, res));
                res
            }
        };
        if let Some((a, b)) = cached {
            for off in [a, b] {
                let r = buf.row_of(off);
                let c = off - buf.line_start(r);
                if let Some(l) = seg_at(r, c, false) {
                    let xa = l.x_of(c);
                    let xb = l.x_of(c + 1);
                    let br = Rect::new(x0 + xa, y_of(l.vrow), (xb - xa).max(adv * 0.5), lh);
                    scene.fill_rect(br, th.bracket_bg);
                    scene.stroke_rect(br, 1.0, th.bracket_border);
                }
            }
        }
    }
    scene.pop_clip();

    // ---- gutter
    let gutter = Rect::new(rect.x, rect.y, gutter_w, text.h + top_pad);
    scene.fill_rect(gutter, th.gutter_bg);
    scene.push_clip(gutter);
    let caret_row = buf.row_of(primary.head);
    if inp.settings.line_numbers != LineNumbers::Off {
        let num_right = rect.x + gutter_w - fold_w - change_lane;
        // Line numbers only on a line's first visual row (VS Code).
        for l in lines.iter().filter(|l| l.sub == 0) {
            let r = l.row;
            let active = caret_rows.contains(&r) || r == caret_row;
            let n = match inp.settings.line_numbers {
                LineNumbers::Relative if r != caret_row => (r as i64 - caret_row as i64).unsigned_abs(),
                _ => r as u64 + 1,
            };
            let s = n.to_string();
            let c = if active { th.line_number_active } else { th.line_number };
            let t = cx.text().shape(&s, FontId::MONO, m.editor_font, c);
            scene.draw_text_line(&t, Point::new(num_right - t.width(), y_of(l.vrow)), lh);
        }
    }
    for d in &gutter_decos {
        if !rows32.contains(&d.row) {
            continue;
        }
        for l in segs_of(d.row) {
            // A bar spans every row of a wrapped line; the other marks sit on its first row.
            if l.sub > 0 && !matches!(d.mark, GutterMark::Bar(_)) {
                continue;
            }
            let y = y_of(l.vrow);
            let lane_rect = match d.lane {
                GutterLane::Glyph => Rect::new(rect.x + 2.0, y, lane - 2.0, lh),
                GutterLane::Change => Rect::new(rect.x + gutter_w - fold_w - change_lane + m.px(4.0), y, m.px(3.0), lh),
            };
            match d.mark {
                GutterMark::Bar(c) => scene.fill_rect(lane_rect, c),
                GutterMark::DeletedMarker(c) => scene.fill_rect(
                    Rect::new(lane_rect.x, y - 2.0, lane_rect.w + 3.0, 4.0),
                    c,
                ),
                GutterMark::Dot(c) => {
                    let s = (lh * 0.45).min(lane_rect.w);
                    scene.fill_rounded(
                        Rect::new(lane_rect.x + (lane_rect.w - s) * 0.5, y + (lh - s) * 0.5, s, s),
                        s * 0.5,
                        c,
                    );
                }
                GutterMark::Icon(icon, c) => {
                    let s = (lh * 0.8).min(lane_rect.w);
                    crate::icons::draw(
                        scene,
                        icon,
                        Rect::new(lane_rect.x + (lane_rect.w - s) * 0.5, y + (lh - s) * 0.5, s, s),
                        c,
                    );
                }
            }
        }
    }
    // Folding chevrons (`editor.showFoldingControls`): collapsed ones always, the others
    // while the pointer is over the gutter (`mouseover`) or always.
    if inp.settings.folding && inp.settings.folding_controls != crate::workbench::FoldingControls::Never {
        let ranges = inp.fold_ranges.unwrap_or(&[]);
        let show_all = inp.settings.folding_controls == crate::workbench::FoldingControls::Always || view.gutter_hover;
        let fl = view.geo.fold_lane;
        for l in lines.iter().filter(|l| l.sub == 0) {
            let collapsed = view.folds.is_collapsed(l.row);
            let i = ranges.partition_point(|r| r.start < l.row);
            let has_range = ranges.get(i).is_some_and(|r| r.start == l.row);
            if !collapsed && !(has_range && show_all) {
                continue;
            }
            let s = (lh * 0.8).min(fl.w);
            let icon = if collapsed { crate::icons::Icon::ChevronRight } else { crate::icons::Icon::ChevronDown };
            crate::icons::draw(scene, icon, Rect::new(fl.x + (fl.w - s) * 0.5, y_of(l.vrow) + (lh - s) * 0.5, s, s), th.fold_control);
        }
    }
    scene.pop_clip();

    // ---- text
    scene.push_clip(text);
    for l in lines.iter() {
        scene.draw_text_line(&l.shaped, Point::new(x0 + l.win_x, y_of(l.vrow)), lh);
    }
    // Folded-line placeholder `⋯` after the header line's text (click: unfold).
    view.fold_markers.clear();
    if !view.folds.is_empty() {
        for l in lines.iter().filter(|l| l.last && view.folds.is_collapsed(l.row)) {
            let x = x0 + if l.wrapped { l.win_x + l.shaped.width() } else { l.end_x() } + adv * 0.4;
            let y = y_of(l.vrow);
            let w = adv * 1.6;
            let dot = (adv * 0.16).max(1.5).round();
            for k in 0..3 {
                let dx = x + w * (0.2 + 0.3 * k as f32);
                scene.fill_rect(Rect::new(dx.round(), (y + lh * 0.55).round(), dot, dot), th.fold_placeholder);
            }
            view.fold_markers.push((Rect::new(x, y, w, lh), l.row));
        }
    }
    // Line tags: 14 px after the end of the line's last visual row, or right-aligned in the
    // text area when the line is too long for the tag.
    view.line_tags.clear();
    for d in &line_decos {
        let Some(tag) = &d.tag else { continue };
        let Some(l) = lines.iter().rfind(|l| l.row == d.row) else { continue };
        let fs = m.px(11.0);
        let t = cx.text().shape(&tag.text, crate::workbench::UI_MEDIUM, fs, tag.fg);
        let (pw, ph) = (t.width() + m.px(12.0), m.px(16.0).min(lh));
        let end = x0 + if l.wrapped { l.win_x + l.shaped.width() } else { l.end_x() };
        let mut x = end + m.px(14.0);
        if x + pw > text.right() - m.px(4.0) {
            x = (text.right() - m.px(4.0) - pw).max(text.x);
        }
        let y = y_of(l.vrow) + ((lh - ph) * 0.5).round();
        let r = Rect::new(x.round(), y, pw, ph);
        scene.fill_rounded(r, m.px(4.0), tag.bg);
        scene.draw_text_line(&t, Point::new(r.x + m.px(6.0), r.y), r.h);
        view.line_tags.push((r, d.row, tag.text.clone()));
    }
    let lines = &view.lines;
    // Whitespace inside selections (editor.renderWhitespace = selection).
    if inp.settings.render_whitespace_selection {
        let dot = (adv * 0.16).max(1.5);
        for s in view.sels.iter().filter(|s| !s.is_empty()) {
            for l in lines.iter() {
                if l.len > LONG_LINE && !l.wrapped {
                    continue;
                }
                let ls = l.line_start;
                let a = s.start().max(ls + l.win.start);
                let b = s.end().min(ls + if l.wrapped { l.seg_end } else { l.len });
                if a >= b {
                    continue;
                }
                let txt = buf.slice(a..b);
                let y = y_of(l.vrow) + lh * 0.5;
                for (i, ch) in txt.char_indices() {
                    let col = a - ls + i;
                    if ch == ' ' {
                        let x = x0 + (l.x_of(col) + l.x_of(col + 1)) * 0.5;
                        scene.fill_rect(Rect::new(x - dot * 0.5, y - dot * 0.5, dot, dot), th.whitespace);
                    } else if ch == '\t' {
                        let xa = x0 + l.x_of(col) + 2.0;
                        let xb = x0 + l.x_of(col + 1) - 2.0;
                        scene.line(Point::new(xa, y), Point::new(xb, y), 1.0, th.whitespace);
                    }
                }
            }
        }
    }
    let segs_of = |row: u32| -> &[LineLayout] {
        let a = lines.partition_point(|l| l.row < row);
        let b = lines.partition_point(|l| l.row <= row);
        &lines[a..b]
    };
    let rr = |range: std::ops::Range<usize>, f: &mut dyn FnMut(Rect)| {
        range_rects(buf, &segs_of, range, x0, &y_of, lh, adv, rows32.clone(), false, f)
    };
    // Underline / squiggle decorations.
    for d in &inline_decos {
        let (c, wavy) = match d.style {
            InlineStyle::Squiggle(c) => (c, true),
            InlineStyle::Underline(c) => (c, false),
            _ => continue,
        };
        rr(d.range.clone(), &mut |r| {
            let y = r.bottom() - 2.5;
            if wavy {
                let step = 3.0;
                let mut x = r.x;
                let mut up = true;
                while x < r.right() {
                    let nx = (x + step).min(r.right());
                    let (y1, y2) = if up { (y + 1.5, y - 1.0) } else { (y - 1.0, y + 1.5) };
                    scene.line(Point::new(x, y1), Point::new(nx, y2), 1.0, c);
                    x = nx;
                    up = !up;
                }
            } else {
                scene.fill_rect(Rect::new(r.x, y, r.w, 1.0), c);
            }
        });
    }
    // Faded / strikethrough decorations (over the glyphs).
    for d in &inline_decos {
        match d.style {
            InlineStyle::Faded(c) => rr(d.range.clone(), &mut |r| scene.fill_rect(Rect::new(r.x, r.y, r.w, r.h - 4.0), c)),
            InlineStyle::Strikethrough(c) => rr(d.range.clone(), &mut |r| scene.fill_rect(Rect::new(r.x, (r.y + r.h * 0.5).round(), r.w, 1.0), c)),
            _ => {}
        }
    }
    // Carets.
    if inp.focused {
        let block = inp.settings.block_cursor;
        for s in view.sels.iter() {
            let r = buf.row_of(s.head);
            let col = s.head - buf.line_start(r);
            let aff = s.head == primary.head && end_aff == Some(s.head);
            let Some(l) = seg_at(r, col, aff) else { continue };
            let x = x0 + l.x_of(col);
            let y = y_of(l.vrow);
            if s.head == primary.head {
                cx.set_ime_cursor_area(Rect::new(x, y, 2.0, lh));
            }
            if inp.caret_on {
                // A 2 px line, 18 px high, centred on the line.
                let (w, h) = if block { (adv, lh) } else { (2.0, m.px(18.0).min(lh)) };
                scene.fill_rect(Rect::new(x.round(), (y + (lh - h) * 0.5).round(), w, h), inp.local_caret.unwrap_or(th.cursor));
            }
        }
    }
    // Other participants' carets: 2 px, 20 px high, never blinking; the name flag above
    // (below on the first visible line) while shown.
    let first_vrow = lines.first().map(|l| l.vrow);
    for rc in inp.remote {
        for (k, &(_, head)) in rc.sels.iter().enumerate() {
            let head = head.min(buf.len_bytes());
            let r = buf.row_of(head);
            if !rows32.contains(&r) {
                continue;
            }
            let col = head - buf.line_start(r);
            let Some(l) = seg_at(r, col, false) else { continue };
            let x = (x0 + l.x_of(col)).round();
            let y = y_of(l.vrow);
            let h = m.px(20.0).min(lh);
            let top = (y + (lh - h) * 0.5).round();
            scene.fill_rect(Rect::new(x, top, 2.0, h), rc.color);
            if k == 0
                && let Some(name) = &rc.flag
            {
                let fs = m.px(10.0);
                let fg = crate::collab::ui::on_color(rc.color);
                let t = cx.text().shape(name, crate::workbench::UI_SEMIBOLD, fs, fg);
                let fh = m.px(15.0);
                let fw = t.width() + m.px(10.0);
                let below = Some(l.vrow) == first_vrow;
                let fy = if below { top + h } else { top - fh + m.px(2.0) };
                // At the right edge of the text area the flag moves left to stay whole.
                let fx = x.min((text.right() - fw).round()).max(text.x);
                let fr = Rect::new(fx, fy, fw, fh);
                let rad = m.px(4.0);
                scene.fill_rounded(fr, rad, rc.color);
                // Square where it meets the caret (radius 4 4 4 0; hanging below: 0 4 4 4).
                if fx == x {
                    let sq = if below { Rect::new(x, fy, rad, rad) } else { Rect::new(x, fy + fh - rad, rad, rad) };
                    scene.fill_rect(sq, rc.color);
                }
                scene.draw_text_line(&t, Point::new(fx + m.px(5.0), fy), fh);
            }
        }
    }
    scene.pop_clip();

    // Shadow under the tab strip when scrolled (themes with a `scrollbar.shadow`; Forge
    // has none: no shadow in the base layer).
    if scroll_y > 0.5 && th.scrollbar_shadow.a > 0.0 {
        scene.push_clip(rect);
        scene.shadow(
            Rect::new(rect.x - 10.0, rect.y - 6.0, rect.w + 20.0, 6.0),
            6.0,
            th.scrollbar_shadow,
        );
        scene.pop_clip();
    }
    if scroll_x > 0.5 && th.scrollbar_shadow.a > 0.0 {
        scene.push_clip(text);
        scene.shadow(
            Rect::new(text.x - 6.0, text.y - 10.0, 6.0, text.h + 20.0),
            6.0,
            th.scrollbar_shadow,
        );
        scene.pop_clip();
    }
    // Wrapping not complete yet: say so (it completes over the next frames).
    if let Some(note) = &view.wrap_note {
        let t = cx.text().shape(note, FontId::UI, m.ui_small, th.widget_fg);
        let pad = m.px(6.0);
        let r = Rect::new(text.right() - t.width() - pad * 3.0, text.bottom() - m.px(26.0), t.width() + pad * 2.0, m.px(20.0));
        scene.fill_rounded(r, m.px(6.0), th.widget_bg);
        scene.border(r, 1.0, m.px(6.0), th.widget_border);
        scene.draw_text_line(&t, Point::new(r.x + pad, r.y), r.h);
    }

    // ---- minimap
    if mm_w > 0.0 {
        super::minimap::paint(view, doc, scene, inp, cx);
    }

    // ---- scrollbars + overview ruler
    let style = scrollbar_style(th);
    let vm = view.vmetrics(doc, m);
    let vbar = view.geo.vbar;
    if th.overview_border.a > 0.0 {
        scene.fill_rect(Rect::new(vbar.x, vbar.y, 1.0, vbar.h), th.overview_border.with_alpha(th.overview_border.a * 0.5));
    }
    let mut marks: Vec<OverviewMark> = Vec::new();
    for e in inp.exts {
        e.overview(doc, &mut marks);
    }
    let total = view.total_rows(doc).max(1) as f64;
    let ident = view.dm.is_identity();
    let frac = |row: u32| -> f32 {
        let v = if ident { row as u64 } else { view.dm.row_of_line(row) };
        (v as f64 / total) as f32
    };
    let mut last_y = -10.0f32;
    let mark_h = 2.0f32.max(m.px(2.0));
    if view.find.visible {
        for mr in &view.find.matches {
            let row = buf.row_of(mr.start);
            let y = (vbar.y + frac(row) * vbar.h).floor();
            if y - last_y >= 1.0 {
                scene.fill_rect(Rect::new(vbar.x + vbar.w * 0.55, y, vbar.w * 0.4, mark_h), th.find_match.with_alpha(0.9));
                last_y = y;
            }
        }
    }
    for mk in &marks {
        let y = (vbar.y + frac(mk.row) * vbar.h).floor();
        scene.fill_rect(Rect::new(vbar.x + 2.0, y, vbar.w * 0.35, mark_h), mk.color);
    }
    for s in view.sels.iter() {
        let row = buf.row_of(s.head);
        let y = (vbar.y + frac(row) * vbar.h).floor();
        // the text colour, not the caret's: the accent colour stays off the scroll bar
        scene.fill_rect(Rect::new(vbar.x + 1.0, y, vbar.w - 1.0, 2.0), th.fg.with_alpha(0.55));
    }
    // Other participants' carets: 3 px high, 6 px wide, in their colour.
    for rc in inp.remote {
        for &(_, head) in &rc.sels {
            let row = buf.row_of(head.min(buf.len_bytes()));
            let y = (vbar.y + frac(row) * vbar.h).floor();
            scene.fill_rect(Rect::new(vbar.right() - m.px(6.0), y, m.px(6.0), m.px(3.0)), rc.color);
        }
    }
    view.vbar.paint(scene, vbar, vm, &style);
    if hbar_h > 0.0 {
        let hm = view.hmetrics();
        view.hbar.paint(scene, view.geo.hbar, hm, &style);
    }
}

/// Call `f` with one rect per visible visual row covered by `range` (`eol`: a range going
/// on past a line's end covers the newline too, like a selection).
#[allow(clippy::too_many_arguments)]
fn range_rects<'l>(
    buf: &ferrum_text::Buffer,
    segs_of: &dyn Fn(u32) -> &'l [LineLayout],
    range: std::ops::Range<usize>,
    x0: f32,
    y_of: &dyn Fn(u64) -> f32,
    lh: f32,
    adv: f32,
    vis: std::ops::Range<u32>,
    eol: bool,
    f: &mut dyn FnMut(Rect),
) {
    let (sr, er) = (buf.row_of(range.start), buf.row_of(range.end));
    let from = sr.max(vis.start);
    let to = er.min(vis.end.saturating_sub(1));
    if vis.is_empty() || from > to {
        return;
    }
    for r in from..=to {
        for l in segs_of(r) {
            let ls = l.line_start;
            let a = if r == sr { range.start - ls } else { 0 };
            let b = if r == er { (range.end - ls).min(l.len) } else { l.len };
            let (cs, ce) = if l.wrapped { (l.win.start, l.seg_end) } else { (0, l.len) };
            let ia = a.max(cs);
            let ib = b.min(ce);
            if ia > ib || (ia == ib && a != b && !l.last && ia == ce) || (ia == ib && a != b && ia == cs && l.sub > 0 && a < cs) {
                continue;
            }
            if a == b && !(a >= cs && (a < ce || l.last)) {
                continue;
            }
            let xa = l.x_of(ia);
            let mut xb = l.x_of(ib);
            if eol && r < er && l.last {
                xb = l.end_x() + adv * 0.6;
            }
            if xb - xa < 1.0 {
                if eol {
                    continue;
                }
                xb = xa + adv * 0.4;
            }
            f(Rect::new(x0 + xa, y_of(l.vrow), xb - xa, lh));
        }
    }
}
