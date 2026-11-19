//! Editor painting: only visible lines are laid out. Order: backgrounds (one quad
//! batch), text (one glyph batch), then carets and overlays.

use super::ext::{
    EditorExtension, GutterDecoration, GutterLane, GutterMark, InlineDecoration, InlineStyle,
    OverviewMark,
};
use super::layout::{LONG_LINE, LayoutParams, LineLayout, layout_line};
use super::EditorView;
use crate::docs::{Document, LoadState};
use crate::theme::UiTheme;
use crate::workbench::{EditorSettings, LineNumbers, Metrics};
use ferrum_gfx::ui::{ScrollbarStyle, visible_range};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};

pub struct PaintInput<'a> {
    pub theme: &'a UiTheme,
    pub m: &'a Metrics,
    /// The editor has keyboard focus (carets are drawn, selection is active-colored).
    pub focused: bool,
    /// Blink phase.
    pub caret_on: bool,
    pub exts: &'a [Box<dyn EditorExtension>],
    pub settings: &'a EditorSettings,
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
    }
}

pub fn editor_scrollbar_style(th: &UiTheme) -> ScrollbarStyle {
    scrollbar_style(th)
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
    let lane = m.px(18.0);
    let numbers_w = match inp.settings.line_numbers {
        LineNumbers::Off => 0.0,
        _ => digits(n_lines).max(3) as f32 * adv + m.px(4.0),
    };
    let change_lane = m.px(6.0);
    let gutter_w = (lane + numbers_w + change_lane + m.px(16.0)).round();
    let vbar_w = m.px(14.0);
    let need_h = view.max_width_seen > (rect.w - gutter_w - vbar_w) && !inp.settings.word_wrap;
    let hbar_h = if need_h { m.px(12.0) } else { 0.0 };
    let text = Rect::new(
        rect.x + gutter_w,
        rect.y,
        (rect.w - gutter_w - vbar_w).max(0.0),
        (rect.h - hbar_h).max(0.0),
    );
    view.geo.rect = rect;
    view.geo.text = text;
    view.geo.gutter_w = gutter_w;
    view.geo.vbar = Rect::new(rect.right() - vbar_w, rect.y, vbar_w, rect.h - hbar_h);
    view.geo.hbar = Rect::new(text.x, rect.bottom() - hbar_h, text.w, hbar_h);
    view.geo.line_h = lh;
    view.geo.adv = adv;
    if let Some(center) = view.reveal_pending {
        view.reveal(doc, m, center);
    }
    view.clamp_scroll(doc, m);
    let scroll_y = view.scroll.value();
    let scroll_x = view.scroll_x;
    let rows = visible_range(scroll_y, text.h, lh, n_lines, 0);
    let rows32 = rows.start as u32..rows.end as u32;
    doc.ensure_highlights(rows32.clone());
    let doc: &Document = doc;
    let buf = &doc.buffer;

    // ---- layout visible lines
    let params = LayoutParams {
        font: FontId::MONO,
        size: m.editor_font,
        adv,
        tab_width: buf.tab_width,
        theme: th,
        view_x: scroll_x..scroll_x + text.w,
    };
    view.lines.clear();
    for r in rows32.clone() {
        let l = layout_line(cx.text(), buf, r, doc.line_spans(r), &params);
        let w = l.end_x();
        if w > view.max_width_seen {
            view.max_width_seen = w;
        }
        view.lines.push(l);
    }
    let y_of = |row: u32| text.y + row as f32 * lh - scroll_y;
    let x0 = text.x - scroll_x;
    let lines = &view.lines;
    let layout_of = |row: u32| -> Option<&LineLayout> {
        if row < rows32.start || row >= rows32.end {
            return None;
        }
        lines.get((row - rows32.start) as usize)
    };

    // Extension decorations for the visible window.
    let vis_bytes = if rows.is_empty() {
        0..0
    } else {
        buf.line_start(rows32.start)..buf.line_end(rows32.end - 1)
    };
    let mut gutter_decos: Vec<GutterDecoration> = Vec::new();
    let mut inline_decos: Vec<InlineDecoration> = Vec::new();
    for e in inp.exts {
        e.gutter(doc, rows32.clone(), &mut gutter_decos);
        e.inline(doc, vis_bytes.clone(), &mut inline_decos);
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
                let rr = Rect::new(rect.x, y_of(r), rect.w, lh);
                scene.fill_rect(rr, th.line_highlight);
                if th.line_highlight_border.a > 0.0 && th.line_highlight.a < 0.02 {
                    scene.stroke_rect(rr, 1.0, th.line_highlight_border);
                }
                last = r;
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
        let active = layout_of(caret_row).and_then(|_| {
            let i = (caret_row - rows32.start) as usize;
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
            let y = y_of(l.row);
            for k in 0..levels[i] {
                let x = (x0 + (k * unit) as f32 * adv).round();
                let is_active = k + 1 == act_lvl && i >= act_lo && i <= act_hi;
                let c = if is_active { th.indent_guide_active } else { th.indent_guide };
                scene.fill_rect(Rect::new(x, y, 1.0, lh), c);
            }
        }
    }
    // Find matches.
    if view.find.visible && !view.find.matches.is_empty() && !rows.is_empty() {
        let lo = view.find.matches.partition_point(|r| r.end < vis_bytes.start);
        for (i, mr) in view.find.matches[lo..].iter().enumerate() {
            if mr.start > vis_bytes.end {
                break;
            }
            let cur = view.find.current == Some(lo + i);
            let c = if cur { th.find_match } else { th.find_match_highlight };
            range_rects(buf, &layout_of, mr.clone(), x0, &y_of, lh, adv, rows32.clone(), |r| {
                scene.fill_rect(r, c)
            });
        }
    }
    // Inline background decorations.
    for d in &inline_decos {
        match d.style {
            InlineStyle::Background(c) => {
                range_rects(buf, &layout_of, d.range.clone(), x0, &y_of, lh, adv, rows32.clone(), |r| {
                    scene.fill_rect(r, c)
                })
            }
            InlineStyle::Border(c) => {
                range_rects(buf, &layout_of, d.range.clone(), x0, &y_of, lh, adv, rows32.clone(), |r| {
                    scene.stroke_rect(r, 1.0, c)
                })
            }
            _ => {}
        }
    }
    // Selections.
    let sel_color = if inp.focused { th.selection } else { th.inactive_selection };
    for s in view.sels.iter().filter(|s| !s.is_empty()) {
        let (sr, er) = (buf.row_of(s.start()), buf.row_of(s.end()));
        let from = sr.max(rows32.start);
        let to = er.min(rows32.end.saturating_sub(1));
        if rows.is_empty() || from > to {
            continue;
        }
        for r in from..=to {
            let Some(l) = layout_of(r) else { continue };
            let ls = l.line_start;
            let x1 = if r == sr { l.x_of(s.start() - ls) } else { 0.0 };
            let x2 = if r == er {
                l.x_of(s.end() - ls)
            } else {
                l.end_x() + adv * 0.6
            };
            if x2 > x1 {
                scene.fill_rounded(Rect::new(x0 + x1, y_of(r), x2 - x1, lh), 3.0, sel_color);
            }
        }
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
                if let Some(l) = layout_of(r) {
                    let c = off - l.line_start;
                    let xa = l.x_of(c);
                    let xb = l.x_of(c + 1);
                    let br = Rect::new(x0 + xa, y_of(r), (xb - xa).max(adv * 0.5), lh);
                    scene.fill_rect(br, th.bracket_bg);
                    scene.stroke_rect(br, 1.0, th.bracket_border);
                }
            }
        }
    }
    scene.pop_clip();

    // ---- gutter
    let gutter = Rect::new(rect.x, rect.y, gutter_w, text.h);
    scene.fill_rect(gutter, th.gutter_bg);
    scene.push_clip(gutter);
    let caret_row = buf.row_of(primary.head);
    if inp.settings.line_numbers != LineNumbers::Off {
        let num_right = rect.x + lane + numbers_w;
        for r in rows32.clone() {
            let active = caret_rows.contains(&r) || r == caret_row;
            let n = match inp.settings.line_numbers {
                LineNumbers::Relative if r != caret_row => (r as i64 - caret_row as i64).unsigned_abs(),
                _ => r as u64 + 1,
            };
            let s = n.to_string();
            let c = if active { th.line_number_active } else { th.line_number };
            let l = cx.text().shape(&s, FontId::MONO, m.editor_font, c);
            scene.draw_text_line(&l, Point::new(num_right - l.width(), y_of(r)), lh);
        }
    }
    for d in &gutter_decos {
        if !rows32.contains(&d.row) {
            continue;
        }
        let y = y_of(d.row);
        let lane_rect = match d.lane {
            GutterLane::Glyph => Rect::new(rect.x + 2.0, y, lane - 2.0, lh),
            GutterLane::Change => Rect::new(rect.x + lane + numbers_w + m.px(4.0), y, m.px(3.0), lh),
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
    scene.pop_clip();

    // ---- text
    scene.push_clip(text);
    for l in lines.iter() {
        scene.draw_text_line(&l.shaped, Point::new(x0 + l.win_x, y_of(l.row)), lh);
    }
    // Whitespace inside selections (editor.renderWhitespace = selection).
    if inp.settings.render_whitespace_selection {
        let dot = (adv * 0.16).max(1.5);
        for s in view.sels.iter().filter(|s| !s.is_empty()) {
            for l in lines.iter() {
                if l.len > LONG_LINE {
                    continue;
                }
                let ls = l.line_start;
                let le = ls + l.len;
                let a = s.start().max(ls);
                let b = s.end().min(le);
                if a >= b {
                    continue;
                }
                let txt = buf.slice(a..b);
                let y = y_of(l.row) + lh * 0.5;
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
    // Underline / squiggle decorations.
    for d in &inline_decos {
        let (c, wavy) = match d.style {
            InlineStyle::Squiggle(c) => (c, true),
            InlineStyle::Underline(c) => (c, false),
            _ => continue,
        };
        range_rects(buf, &layout_of, d.range.clone(), x0, &y_of, lh, adv, rows32.clone(), |r| {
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
            InlineStyle::Faded(c) => range_rects(buf, &layout_of, d.range.clone(), x0, &y_of, lh, adv, rows32.clone(), |r| {
                scene.fill_rect(Rect::new(r.x, r.y, r.w, r.h - 4.0), c)
            }),
            InlineStyle::Strikethrough(c) => range_rects(buf, &layout_of, d.range.clone(), x0, &y_of, lh, adv, rows32.clone(), |r| {
                scene.fill_rect(Rect::new(r.x, (r.y + r.h * 0.5).round(), r.w, 1.0), c)
            }),
            _ => {}
        }
    }
    // Carets.
    if inp.focused {
        let block = inp.settings.block_cursor;
        for s in view.sels.iter() {
            let r = buf.row_of(s.head);
            let Some(l) = layout_of(r) else { continue };
            let x = x0 + l.x_of(s.head - l.line_start);
            if s.head == primary.head {
                cx.set_ime_cursor_area(Rect::new(x, y_of(r), 2.0, lh));
            }
            if inp.caret_on {
                let w = if block { adv } else { 2.0 };
                scene.fill_rect(Rect::new(x.round(), y_of(r), w, lh), th.cursor);
            }
        }
    }
    scene.pop_clip();

    // Shadow under the tab strip when scrolled.
    if scroll_y > 0.5 {
        scene.push_clip(rect);
        scene.shadow(
            Rect::new(rect.x - 10.0, rect.y - 6.0, rect.w + 20.0, 6.0),
            6.0,
            th.scrollbar_shadow,
        );
        scene.pop_clip();
    }
    if scroll_x > 0.5 {
        scene.push_clip(text);
        scene.shadow(
            Rect::new(text.x - 6.0, text.y - 10.0, 6.0, text.h + 20.0),
            6.0,
            th.scrollbar_shadow,
        );
        scene.pop_clip();
    }

    // ---- scrollbars + overview ruler
    let style = scrollbar_style(th);
    let vm = view.vmetrics(doc, m);
    let vbar = view.geo.vbar;
    scene.fill_rect(Rect::new(vbar.x, vbar.y, 1.0, vbar.h), th.overview_border.with_alpha(th.overview_border.a * 0.5));
    let mut marks: Vec<OverviewMark> = Vec::new();
    for e in inp.exts {
        e.overview(doc, &mut marks);
    }
    let total = n_lines.max(1) as f32;
    let mut last_y = -10.0f32;
    let mark_h = 2.0f32.max(m.px(2.0));
    if view.find.visible {
        for mr in &view.find.matches {
            let row = buf.row_of(mr.start);
            let y = (vbar.y + row as f32 / total * vbar.h).floor();
            if y - last_y >= 1.0 {
                scene.fill_rect(Rect::new(vbar.x + vbar.w * 0.55, y, vbar.w * 0.4, mark_h), th.find_match.with_alpha(0.9));
                last_y = y;
            }
        }
    }
    for mk in &marks {
        let y = (vbar.y + mk.row as f32 / total * vbar.h).floor();
        scene.fill_rect(Rect::new(vbar.x + 2.0, y, vbar.w * 0.35, mark_h), mk.color);
    }
    for s in view.sels.iter() {
        let row = buf.row_of(s.head);
        let y = (vbar.y + row as f32 / total * vbar.h).floor();
        scene.fill_rect(Rect::new(vbar.x + 1.0, y, vbar.w - 1.0, 2.0), th.cursor.with_alpha(0.6));
    }
    view.vbar.paint(scene, vbar, vm, &style);
    if hbar_h > 0.0 {
        let hm = view.hmetrics();
        view.hbar.paint(scene, view.geo.hbar, hm, &style);
    }
}

/// Call `f` with one rect per visible row covered by `range`.
#[allow(clippy::too_many_arguments)]
fn range_rects<'l>(
    buf: &ferrum_text::Buffer,
    layout_of: &dyn Fn(u32) -> Option<&'l LineLayout>,
    range: std::ops::Range<usize>,
    x0: f32,
    y_of: &dyn Fn(u32) -> f32,
    lh: f32,
    adv: f32,
    vis: std::ops::Range<u32>,
    mut f: impl FnMut(Rect),
) {
    let (sr, er) = (buf.row_of(range.start), buf.row_of(range.end));
    let from = sr.max(vis.start);
    let to = er.min(vis.end.saturating_sub(1));
    if vis.is_empty() || from > to {
        return;
    }
    for r in from..=to {
        let Some(l) = layout_of(r) else { continue };
        let ls = l.line_start;
        let a = if r == sr { range.start - ls } else { 0 };
        let b = if r == er { (range.end - ls).min(l.len) } else { l.len };
        let xa = l.x_of(a);
        let mut xb = l.x_of(b);
        if xb - xa < 1.0 {
            xb = xa + adv * 0.4;
        }
        f(Rect::new(x0 + xa, y_of(r), xb - xa, lh));
    }
}
