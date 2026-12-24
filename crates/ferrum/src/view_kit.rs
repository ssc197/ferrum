//! Small shared widgets for the Search and Source Control views: vector glyphs that the
//! central icon set lacks, option toggles, hover icon buttons, a multi-line text area and a
//! couple of paint helpers. Kept separate from `icons.rs` so feature branches do not collide.

use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::ui::{TextInputResponse, TextInputStyle};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, RectStyle, Scene, TextStyle};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Plus,
    Minus,
    Discard,
    OpenFile,
    /// Codicon `copy`: two sheets, the back one offset up and to the left (only its
    /// uncovered edges are drawn). Chat's copy buttons.
    Copy,
    Check,
    ClearAll,
    /// A triangle that points right: run.
    Run,
}

/// Draw `g` centered in `r` (stroke color `c`).
pub fn draw_glyph(scene: &mut Scene, g: Glyph, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 14.0).clamp(1.0, 2.0);
    match g {
        Glyph::Plus => {
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
        }
        Glyph::Minus => scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c),
        Glyph::Run => {
            for (a, b) in [((-0.24, -0.36), (0.36, 0.0)), ((0.36, 0.0), (-0.24, 0.36)), ((-0.24, 0.36), (-0.24, -0.36))] {
                scene.line(p(a.0, a.1), p(b.0, b.1), lw * 1.2, c);
            }
        }
        Glyph::Discard => crate::icons::ink::discard(scene, r, c),
        Glyph::OpenFile => {
            scene.border(Rect::new(cx - 0.26 * s, cy - 0.36 * s, 0.52 * s, 0.72 * s), lw, 1.0, c);
            scene.line(p(-0.12, -0.12), p(0.12, -0.12), lw, c);
            scene.line(p(-0.12, 0.04), p(0.12, 0.04), lw, c);
            scene.line(p(-0.12, 0.2), p(0.04, 0.2), lw, c);
        }
        Glyph::Copy => crate::icons::ink::copy(scene, r, c),
        Glyph::Check => {
            scene.line(p(-0.34, 0.02), p(-0.1, 0.26), lw * 1.2, c);
            scene.line(p(-0.1, 0.26), p(0.36, -0.28), lw * 1.2, c);
        }
        Glyph::ClearAll => crate::icons::ink::clear_all(scene, r, c),
    }
}

/// A square hover button with an icon drawn by `draw`.
pub fn icon_button(
    scene: &mut Scene,
    th: &UiTheme,
    rect: Rect,
    hover: bool,
    draw: impl FnOnce(&mut Scene, Rect, Color),
) {
    if hover {
        // r.md (6 at a 22 px button), scaled with the button
        scene.fill_rounded(rect, (rect.h * 0.27).round().max(2.0), th.list_hover_bg.lerp(th.fg, 0.12));
    }
    draw(scene, rect.inset(rect.w * 0.2), th.icon_fg);
}

/// Standard text-input style (identical to the Explorer's inline input).
pub fn input_style(th: &UiTheme, m: &Metrics) -> TextInputStyle {
    TextInputStyle {
        font: FontId::UI,
        font_size: m.ui,
        text: th.input_fg,
        placeholder: th.input_placeholder,
        background: th.input_bg,
        border: th.input_border,
        focus_border: th.focus_border,
        selection: th.text_selection,
        caret: th.input_fg,
        radius: m.px(6.0),
        padding: m.px(6.0),
    }
}

/// An option toggle (`Aa`, `ab`, `.*`): a small square with a label.
#[allow(clippy::too_many_arguments)]
pub fn paint_toggle(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, label: &str, active: bool, hover: bool) {
    if active {
        scene.fill_rounded(r, m.px(4.0), th.input_option_active_bg);
        scene.border(r, 1.0, m.px(4.0), th.input_option_active_border);
    } else if hover {
        scene.fill_rounded(r, m.px(4.0), th.list_hover_bg);
    }
    let col = if active { th.input_fg } else { th.icon_fg };
    let st = TextStyle::color(col);
    let mut st2 = st;
    if label == "ab" {
        st2.underline = true;
    }
    let l = cx.text().shape_line(label, FontId::MONO, m.ui_small + 1.0, &[(0..label.len(), st2)]);
    scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
}

/// A filled primary button (Commit).
#[allow(clippy::too_many_arguments)]
pub fn paint_button(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, label: &str, hover: bool, enabled: bool) {
    let bg = if hover && enabled { th.button_hover_bg } else { th.button_bg };
    scene.fill_rounded(r, m.px(8.0), if enabled { bg } else { bg.fade(0.5) });
    let l = cx.text().shape(label, FontId::UI, m.ui, if enabled { th.button_fg } else { th.button_fg.fade(0.6) });
    scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
}

/// A secondary button (`button.secondaryBackground`): the style for buttons in the side bar, where
/// no accent fill is allowed. The label is `ui.small`.
#[allow(clippy::too_many_arguments)]
pub fn paint_secondary_button(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, label: &str, hover: bool) {
    let bg = if hover { th.button_secondary_hover_bg } else { th.button_secondary_bg };
    scene.fill_rounded(r, m.px(8.0), bg);
    let l = cx.text().shape(label, FontId::UI, m.ui_small, th.button_secondary_fg);
    scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
}

/// Count badge (pill) right-aligned ending at `right`; returns its width.
pub fn paint_badge(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, right: f32, cy: f32, n: usize) -> f32 {
    let s = n.to_string();
    let l = cx.text().shape(&s, FontId::UI, m.ui_small, th.badge_fg);
    let w = l.width() + m.px(10.0);
    let h = m.px(16.0);
    let r = Rect::new(right - w, cy - h * 0.5, w, h);
    scene.fill_rounded(r, h * 0.5, th.badge_bg);
    scene.draw_text_line(&l, Point::new(r.x + m.px(5.0), r.y), r.h);
    w
}

/// Activity-bar badge: a 7 px dot in `activityBarBadge.background`
/// at the button's top right, 2 px in from the top and right, clear of the icon. No number: the count is in
/// the tooltip and in the view.
pub fn paint_activity_badge(scene: &mut Scene, th: &UiTheme, m: &Metrics, button: Rect) {
    let d = m.px(7.0);
    let r = Rect::new(button.right() - m.px(2.0) - d, button.y + m.px(2.0), d, d);
    scene.fill_rounded(r, d * 0.5, th.get("activityBarBadge.background", th.accent_mark));
}

/// The first half of a floating panel: its square, opaque,
/// pixel-aligned fill. It is the tiles' occluder, so nothing under it is rasterised. Paint
/// the content (clipped to `rect`) next, then `panel_finish`.
pub fn panel(scene: &mut Scene, rect: Rect, fill: Color) {
    if rect.w > 0.0 && rect.h > 0.0 {
        scene.fill_rect(rect, fill);
    }
}

/// The second half of a floating panel: four corner masks and the 1 px outline. Each
/// corner is a `radius` square clipped around a frame-coloured ring that covers whatever
/// lies outside the arc, plus the rounded outline; the straight edges are plain
/// `fill_rect`s. No rounded fill touches the panel's interior tiles.
pub fn panel_finish(scene: &mut Scene, rect: Rect, radius: f32, frame: Color, border: Color) {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    let r = radius.min(rect.w * 0.5).min(rect.h * 0.5).max(0.0);
    if r >= 1.0 {
        let ring = (r * 0.5).ceil();
        let corners = [
            Rect::new(rect.x, rect.y, r, r),
            Rect::new(rect.right() - r, rect.y, r, r),
            Rect::new(rect.x, rect.bottom() - r, r, r),
            Rect::new(rect.right() - r, rect.bottom() - r, r, r),
        ];
        for c in corners {
            scene.push_clip(c);
            scene.rect(rect.inset(-ring), RectStyle { fill: Color::TRANSPARENT, border_color: frame, border_width: ring, radius: r + ring });
            if border.a > 0.0 {
                scene.border(rect, 1.0, r, border);
            }
            scene.pop_clip();
        }
    }
    if border.a > 0.0 {
        let (iw, ih) = ((rect.w - 2.0 * r).max(0.0), (rect.h - 2.0 * r).max(0.0));
        scene.fill_rect(Rect::new(rect.x + r, rect.y, iw, 1.0), border);
        scene.fill_rect(Rect::new(rect.x + r, rect.bottom() - 1.0, iw, 1.0), border);
        scene.fill_rect(Rect::new(rect.x, rect.y + r, 1.0, ih), border);
        scene.fill_rect(Rect::new(rect.right() - 1.0, rect.y + r, 1.0, ih), border);
    }
}

/// Elevation 1 or 2: the shadow's downward offset, blur and colour
/// (`widget.shadow` at the level's alpha: 45 % / 55 %, light themes 18 % / 24 %).
pub fn elevation(th: &UiTheme, m: &Metrics, level: u8) -> (f32, f32, Color) {
    elevation_at(th, m.zoom, level)
}

/// [`elevation`] at a zoom factor (for painters without `Metrics`).
pub fn elevation_at(th: &UiTheme, zoom: f32, level: u8) -> (f32, f32, Color) {
    let two = level >= 2;
    let a = match (th.dark, two) {
        (true, false) => 0.45,
        (true, true) => 0.55,
        (false, false) => 0.18,
        (false, true) => 0.24,
    };
    let (dy, blur) = if two { (18.0f32, 48.0f32) } else { (8.0, 24.0) };
    ((dy * zoom).round(), (blur * zoom).round(), th.shadow.with_alpha(a))
}

/// The one way popups get a shadow: a radius-0 shadow inset 4 px,
/// clipped to the ring around `popup.inset(radius)` ([`Scene::ring_shadow`]). Call it on
/// the popup's layer before painting the popup's own rect.
pub fn popup_shadow(scene: &mut Scene, th: &UiTheme, m: &Metrics, popup: Rect, radius: f32, level: u8) {
    popup_shadow_at(scene, th, m.zoom, popup, radius, level);
}

/// [`popup_shadow`] at a zoom factor (for painters without `Metrics`).
pub fn popup_shadow_at(scene: &mut Scene, th: &UiTheme, zoom: f32, popup: Rect, radius: f32, level: u8) {
    let (dy, blur, c) = elevation_at(th, zoom, level);
    scene.ring_shadow(popup, radius, dy, (4.0 * zoom).round(), blur, c);
}

/// A popup's box: its shadow, the rounded fill with a 1 px
/// border, then an opaque square fill over the interior (inside the corners) so the
/// interior's tiles start there and nothing under the popup is drawn in them.
#[allow(clippy::too_many_arguments)]
pub fn popup_box(scene: &mut Scene, th: &UiTheme, m: &Metrics, rect: Rect, radius: f32, fill: Color, border: Color, level: u8) {
    popup_box_at(scene, th, m.zoom, rect, radius, fill, border, level);
}

/// [`popup_box`] at a zoom factor (for painters without `Metrics`).
#[allow(clippy::too_many_arguments)]
pub fn popup_box_at(scene: &mut Scene, th: &UiTheme, zoom: f32, rect: Rect, radius: f32, fill: Color, border: Color, level: u8) {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    popup_shadow_at(scene, th, zoom, rect, radius, level);
    scene.rect(rect, RectStyle { fill, border_color: border, border_width: 1.0, radius });
    if fill.a >= 1.0 {
        let inner = rect.inset(radius.max(1.0));
        if inner.w > 0.0 && inner.h > 0.0 {
            scene.fill_rect(inner, fill);
        }
    }
}

/// Word-wrap `detail` to `width` (measured by `measure`). Paragraphs (`\n`) each wrap on
/// their own (path lists are one path per line); a token wider than the column (a long
/// path without spaces) is broken into pieces that fit, so no text is ever clipped.
pub fn wrap_detail(detail: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for para in detail.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if measure(&cand) <= width {
                line = cand;
            } else if measure(word) <= width {
                lines.push(std::mem::take(&mut line));
                line = word.to_string();
            } else {
                // A token wider than the column: fill the rest of the current line, then
                // continue on new lines, character by character.
                let mut cur = if line.is_empty() { String::new() } else { format!("{line} ") };
                let mut tok = 0usize;
                for ch in word.chars() {
                    cur.push(ch);
                    tok += 1;
                    if measure(&cur) > width {
                        cur.pop();
                        if tok == 1 {
                            // Not even one character fits after the text already there.
                            if !cur.trim().is_empty() {
                                lines.push(cur.trim_end().to_string());
                            }
                            cur = ch.to_string();
                        } else {
                            lines.push(std::mem::take(&mut cur));
                            cur.push(ch);
                        }
                        tok = 1;
                    }
                }
                line = cur;
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
    }
    lines
}

/// `text` shaped to fit `max_w`: cut with a trailing `…` when it does not.
pub fn ellipsize(cx: &mut Cx, text: &str, font: FontId, fs: f32, max_w: f32, fg: Color) -> std::sync::Arc<ferrum_gfx::ShapedLine> {
    ferrum_gfx::ui::ellipsize(cx, text, font, fs, max_w, fg)
}

/// The keyboard focus ring: 2 px `focusBorder`, 2 px outside the
/// control, radius = the control's + 2.
pub fn focus_ring(scene: &mut Scene, th: &UiTheme, m: &Metrics, control: Rect, radius: f32) {
    let o = m.px(2.0);
    scene.border(control.inset(-o * 2.0), o, radius + o * 2.0, th.focus_border);
}

/// A switch: 40 × 22, radius 11. On: an ivory track with the dark
/// knob at the right; off: a dark track with an outline and the knob at the left. The knob's
/// place is the state cue (colour is not the only one). `r` is the 40 × 22 track.
pub fn paint_switch(scene: &mut Scene, th: &UiTheme, m: &Metrics, r: Rect, on: bool) {
    paint_switch_enabled(scene, th, m, r, on, true);
}

/// [`paint_switch`]; `enabled` false paints it dimmed (it does nothing when clicked).
pub fn paint_switch_enabled(scene: &mut Scene, th: &UiTheme, m: &Metrics, r: Rect, on: bool, enabled: bool) {
    let f = if enabled { 1.0 } else { 0.45 };
    let rad = r.h * 0.5;
    let knob = m.px(16.0);
    let inset = ((r.h - knob) * 0.5).round();
    if on {
        scene.fill_rounded(r, rad, th.switch_on_bg.fade(f));
        let k = Rect::new(r.right() - inset - knob, r.y + inset, knob, knob);
        scene.fill_rounded(k, knob * 0.5, th.switch_on_knob.fade(f));
    } else {
        scene.rect(r, RectStyle { fill: th.switch_off_bg.fade(f), border_color: th.switch_off_border.fade(f), border_width: 1.0, radius: rad });
        let k = Rect::new(r.x + inset, r.y + inset, knob, knob);
        scene.fill_rounded(k, knob * 0.5, th.switch_off_knob.fade(f));
    }
}

/// The width of a segmented control of `labels` (segments padding 0 14, container padding 3).
pub fn segmented_width(cx: &mut Cx, m: &Metrics, labels: &[&str]) -> f32 {
    let pad = m.px(3.0);
    pad * 2.0 + labels.iter().map(|l| cx.text().shape(l, FontId::UI, m.ui, Color::BLACK).width().ceil() + m.px(28.0)).sum::<f32>()
}

/// A segmented control (the Settings scope, Density): container radius 8 in
/// `ferrum.surface.raised`, padding 3; segments `r.h - 6` high, radius 6; the selected one
/// filled with the selection colour in ivory, the others `descriptionForeground`
/// (`enabled[i]` false: dimmed). Returns each segment's rect.
#[allow(clippy::too_many_arguments)]
pub fn paint_segmented(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, labels: &[&str], selected: usize, enabled: &[bool]) -> Vec<Rect> {
    scene.fill_rounded(r, m.px(8.0), th.surface_raised);
    let pad = m.px(3.0);
    let mut x = r.x + pad;
    let mut out = Vec::with_capacity(labels.len());
    for (i, l) in labels.iter().enumerate() {
        let on = enabled.get(i).copied().unwrap_or(true);
        let fg = if i == selected {
            th.text_strong
        } else if on {
            th.desc_fg
        } else {
            th.desc_fg.fade(0.45)
        };
        let t = cx.text().shape(l, FontId::UI, m.ui, fg);
        let w = t.width().ceil() + m.px(28.0);
        let s = Rect::new(x, r.y + pad, w, r.h - pad * 2.0);
        if i == selected {
            scene.fill_rounded(s, m.px(6.0), th.list_active_bg);
        }
        scene.draw_text_line(&t, Point::new(s.x + m.px(14.0), s.y), s.h);
        out.push(s);
        x += w;
    }
    out
}

/// Colours of a theme card's preview (built once per theme, not per frame).
#[derive(Clone, Debug)]
pub struct ThemePreview {
    pub name: String,
    pub editor_bg: Color,
    pub sidebar_bg: Color,
    pub keyword: Color,
    pub comment: Color,
    pub string: Color,
}

impl ThemePreview {
    pub fn of(name: &str, t: &ferrum_syntax::Theme) -> ThemePreview {
        let c = |k: &str, d: u32| t.color(k).map(Color::from_u8).unwrap_or(Color::rgb(d));
        let tok = |scope: &str| Color::from_u8(t.style_for_scopes(&[scope.to_string()]).fg);
        ThemePreview {
            name: name.to_string(),
            editor_bg: c("editor.background", 0x1e1e1e),
            sidebar_bg: c("sideBar.background", 0x252526),
            keyword: tok("keyword"),
            comment: tok("comment"),
            string: tok("string"),
        }
    }
}

/// A theme card: a 72 px preview (radius 10, the theme's editor
/// background; inside, padding 10, an 18 px strip of its side bar and three 4 px bars at
/// 60 %, 80 %, 45 % in its keyword, comment and string colours) and the name 8 px below.
/// The current theme has a 2 px ivory ring and an ivory name. `r` is the whole card.
pub fn paint_theme_card(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, p: &ThemePreview, current: bool) {
    let ph = m.px(72.0);
    let pr = Rect::new(r.x, r.y, r.w, ph);
    let rad = m.px(10.0);
    scene.fill_rounded(pr, rad, p.editor_bg);
    let pad = m.px(10.0);
    let strip = Rect::new(pr.x + pad, pr.y + pad, m.px(18.0), pr.h - pad * 2.0);
    scene.fill_rounded(strip, m.px(3.0), p.sidebar_bg);
    let bx = strip.right() + m.px(8.0);
    let bw = (pr.right() - pad - bx).max(0.0);
    let bh = m.px(4.0);
    for (i, (frac, col)) in [(0.6, p.keyword), (0.8, p.comment), (0.45, p.string)].into_iter().enumerate() {
        let y = pr.y + pad + m.px(6.0) + i as f32 * m.px(12.0);
        scene.fill_rounded(Rect::new(bx, y, (bw * frac).round(), bh), bh * 0.5, col);
    }
    if current {
        scene.border(pr.inset(-m.px(2.0)), m.px(2.0), rad + m.px(2.0), th.fg);
    } else {
        scene.border(pr, 1.0, rad, th.input_border);
    }
    let fg = if current { th.fg } else { th.desc_fg };
    let name = ellipsize(cx, &p.name, FontId::UI, m.px(12.0), r.w, fg);
    scene.draw_text_line(&name, Point::new(r.x, pr.bottom() + m.px(8.0)), m.px(16.0));
}

/// The visual rows of `text` in a box `width` wide, as byte ranges. A row ends at a newline
/// (which belongs to no row: the next row starts after it) or, where a line is wider than the
/// box, after the last space that fits (spaces may run past the edge and stay at the end of
/// their row) or, with no space on the row, before the first char that does not fit (a long
/// word or path breaks inside). A row holds at least one char, so a soft-wrapped row ends where
/// the next one starts. `xs(line)` gives the x of every byte offset `0..=len` of a line
/// (`ShapedLine::byte_xs`); it is not called for an infinite width, which gives the lines.
pub fn wrap_rows(text: &str, width: f32, mut xs: impl FnMut(&str) -> Vec<f32>) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let mut base = 0;
    for line in text.split('\n') {
        if !width.is_finite() || line.is_empty() {
            rows.push(base..base + line.len());
        } else {
            let x = xs(line);
            let mut start = 0;
            while start < line.len() {
                let mut end = line.len();
                let mut after_space = None;
                for (o, ch) in line[start..].char_indices() {
                    let o = start + o;
                    if ch == ' ' || ch == '\t' {
                        after_space = Some(o + ch.len_utf8());
                        continue;
                    }
                    if o > start && x[o + ch.len_utf8()] - x[start] > width {
                        end = after_space.unwrap_or(o);
                        break;
                    }
                }
                rows.push(base + start..base + end);
                start = end;
            }
        }
        base += line.len() + 1;
    }
    rows
}

/// The row of `rows` (from `wrap_rows`) that shows the caret before byte `i`: at a soft break
/// the caret is at the start of the next row.
pub fn row_at(rows: &[Range<usize>], i: usize) -> usize {
    rows.partition_point(|r| r.start <= i).saturating_sub(1)
}

/// Multi-line text area that grows with its content (commit message box). With `wrap` on, a
/// line wider than the box soft-wraps (`wrap_rows`); the text itself is not changed.
#[derive(Clone, Debug)]
pub struct TextArea {
    text: String,
    cursor: usize,
    anchor: usize,
    focused: bool,
    /// The left button is down inside the area: a move extends the selection.
    dragging: bool,
    /// Earlier states (text, anchor, caret), the newest last; one edit, one step (a
    /// replaced selection included).
    undo: Vec<(String, usize, usize)>,
    redo: Vec<(String, usize, usize)>,
    pub placeholder: String,
    pub style: TextInputStyle,
    rect: Rect,
    /// The caret as last painted (`Rect::ZERO` while it is not shown).
    caret: Rect,
    line_h: f32,
    pub max_lines: usize,
    /// The first row shown (a row is a line, or with `wrap` a visual row).
    scroll_lines: usize,
    /// Soft-wrap long lines at the box's width.
    pub wrap: bool,
    /// The width rows wrap at (the text's width inside the box at the last layout).
    wrap_w: f32,
    /// The rows of the text, and the text, wrap width, font and size they were laid out for
    /// (laid out again only when one of these changes).
    rows: Vec<Range<usize>>,
    rows_for: Option<(String, f32, FontId, f32)>,
}

impl Default for TextArea {
    fn default() -> Self {
        Self::new()
    }
}

impl TextArea {
    pub fn new() -> TextArea {
        TextArea {
            text: String::new(),
            cursor: 0,
            anchor: 0,
            focused: false,
            dragging: false,
            undo: Vec::new(),
            redo: Vec::new(),
            placeholder: String::new(),
            style: TextInputStyle::default(),
            rect: Rect::ZERO,
            caret: Rect::ZERO,
            line_h: 18.0,
            max_lines: 8,
            scroll_lines: 0,
            wrap: false,
            wrap_w: f32::INFINITY,
            rows: vec![Range { start: 0, end: 0 }],
            rows_for: None,
        }
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn set_text(&mut self, t: &str) {
        self.text = t.replace('\r', "");
        self.cursor = self.text.len();
        self.anchor = self.cursor;
        self.undo.clear();
        self.redo.clear();
    }
    pub fn is_focused(&self) -> bool {
        self.focused
    }
    pub fn set_focused(&mut self, f: bool) {
        self.focused = f;
        if !f {
            self.dragging = false;
        }
    }
    /// The left button is held down from a press inside the area.
    pub fn is_dragging(&self) -> bool {
        self.dragging
    }
    /// The selected byte range (ordered; empty = just the caret).
    pub fn selection(&self) -> Range<usize> {
        self.sel()
    }
    pub fn selected_text(&self) -> &str {
        &self.text[self.sel()]
    }
    /// Drop the selection, the caret stays where it is.
    pub fn collapse(&mut self) {
        self.anchor = self.cursor;
    }
    pub fn rect(&self) -> Rect {
        self.rect
    }
    /// The caret's rect of the last paint (zero while the area is not focused).
    pub fn caret_rect(&self) -> Rect {
        self.caret
    }
    /// Replace the bytes `r` with `s` (one undo step); the caret ends after `s`.
    pub fn replace_range(&mut self, r: Range<usize>, s: &str) {
        if r.end > self.text.len() || r.start > r.end || !self.text.is_char_boundary(r.start) || !self.text.is_char_boundary(r.end) {
            return;
        }
        self.snapshot();
        let s = s.replace('\r', "");
        self.text.replace_range(r.clone(), &s);
        self.cursor = r.start + s.len();
        self.anchor = self.cursor;
    }
    /// The line height of the last paint.
    pub fn line_h(&self) -> f32 {
        self.line_h
    }
    /// Byte offset of the caret.
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    pub fn line_count(&self) -> usize {
        self.text.split('\n').count()
    }
    /// Height for the current content at line height `lh` (with `wrap`: for the rows of the
    /// last `wrap_to`).
    pub fn height(&self, lh: f32, pad: f32) -> f32 {
        let n = if self.wrap { self.rows.len() } else { self.line_count() };
        n.clamp(1, self.max_lines) as f32 * lh + pad * 2.0
    }
    /// Lay the text out in rows `w` wide (the text's width inside the box; with `wrap`), before
    /// `height`. Nothing is laid out again while the text, the width and the font stay.
    pub fn wrap_to(&mut self, cx: &mut Cx, w: f32) {
        self.wrap_w = w.max(1.0);
        self.ensure_rows(cx);
    }
    /// The visual rows of the last layout (byte ranges of the text).
    pub fn rows(&self) -> &[Range<usize>] {
        &self.rows
    }
    /// The caret is on the first visual row.
    pub fn caret_on_first_row(&mut self, cx: &mut Cx) -> bool {
        self.ensure_rows(cx);
        row_at(&self.rows, self.cursor) == 0
    }
    /// The caret is on the last visual row.
    pub fn caret_on_last_row(&mut self, cx: &mut Cx) -> bool {
        self.ensure_rows(cx);
        row_at(&self.rows, self.cursor) + 1 >= self.rows.len()
    }
    fn ensure_rows(&mut self, cx: &mut Cx) {
        let w = if self.wrap { self.wrap_w } else { f32::INFINITY };
        let st = self.style;
        if let Some((t, kw, f, sz)) = &self.rows_for
            && *t == self.text
            && *kw == w
            && *f == st.font
            && *sz == st.font_size
        {
            return;
        }
        let ts = cx.text();
        self.rows = wrap_rows(&self.text, w, |l| ts.shape(l, st.font, st.font_size, st.text).byte_xs());
        self.rows_for = Some((self.text.clone(), w, st.font, st.font_size));
    }
    /// A soft-wrapped row: it ends where the next row starts (no newline between them).
    fn soft_end(&self, n: usize) -> bool {
        self.rows.get(n + 1).is_some_and(|r| r.start == self.rows[n].end)
    }
    /// The last caret position on row `n` (on a soft-wrapped row the one before its end, which
    /// shows at the start of the next row).
    fn row_last(&self, n: usize) -> usize {
        let r = &self.rows[n];
        if self.soft_end(n) { self.prev(r.end) } else { r.end }
    }
    /// The caret position on row `n` nearest to `x` (from the row's left edge).
    fn row_index(&self, cx: &mut Cx, n: usize, x: f32) -> usize {
        let r = self.rows[n].clone();
        let l = cx.text().shape(&self.text[r.clone()], self.style.font, self.style.font_size, self.style.text);
        (r.start + l.index_for_x(x.max(0.0))).min(self.row_last(n))
    }
    /// Up / Down by visual rows, keeping the caret's x.
    fn vertical_rows(&mut self, cx: &mut Cx, down: bool, select: bool) {
        self.ensure_rows(cx);
        let n = row_at(&self.rows, self.cursor);
        if !down && n == 0 {
            self.move_to(0, select);
            return;
        }
        if down && n + 1 >= self.rows.len() {
            self.move_to(self.text.len(), select);
            return;
        }
        let r = self.rows[n].clone();
        let x = cx.text().shape(&self.text[r.clone()], self.style.font, self.style.font_size, self.style.text).x_for_index(self.cursor - r.start);
        let i = self.row_index(cx, if down { n + 1 } else { n - 1 }, x);
        self.move_to(i, select);
    }

    fn sel(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }
    fn snapshot(&mut self) {
        self.undo.push((self.text.clone(), self.anchor, self.cursor));
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }
    fn insert(&mut self, s: &str) {
        let s = s.replace('\r', "");
        if s.is_empty() && self.sel().is_empty() {
            return;
        }
        self.snapshot();
        let r = self.sel();
        self.text.replace_range(r.clone(), &s);
        self.cursor = r.start + s.len();
        self.anchor = self.cursor;
    }
    fn undo(&mut self) {
        if let Some((t, a, c)) = self.undo.pop() {
            self.redo.push((std::mem::replace(&mut self.text, t), self.anchor, self.cursor));
            self.anchor = a;
            self.cursor = c;
        }
    }
    fn redo(&mut self) {
        if let Some((t, a, c)) = self.redo.pop() {
            self.undo.push((std::mem::replace(&mut self.text, t), self.anchor, self.cursor));
            self.anchor = a;
            self.cursor = c;
        }
    }
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.text.len();
    }
    fn prev(&self, i: usize) -> usize {
        self.text[..i].char_indices().next_back().map(|(o, _)| o).unwrap_or(0)
    }
    fn next(&self, i: usize) -> usize {
        self.text[i..].chars().next().map(|c| i + c.len_utf8()).unwrap_or(self.text.len())
    }
    fn line_start(&self, i: usize) -> usize {
        self.text[..i].rfind('\n').map(|p| p + 1).unwrap_or(0)
    }
    fn line_end(&self, i: usize) -> usize {
        self.text[i..].find('\n').map(|p| i + p).unwrap_or(self.text.len())
    }
    fn move_to(&mut self, i: usize, select: bool) {
        self.cursor = i;
        if !select {
            self.anchor = i;
        }
    }
    fn vertical(&mut self, down: bool, select: bool) {
        let ls = self.line_start(self.cursor);
        let col = self.text[ls..self.cursor].chars().count();
        let target = if down {
            let le = self.line_end(self.cursor);
            if le >= self.text.len() {
                self.move_to(self.text.len(), select);
                return;
            }
            le + 1
        } else {
            if ls == 0 {
                self.move_to(0, select);
                return;
            }
            self.line_start(ls - 1)
        };
        let te = self.line_end(target);
        let mut idx = target;
        for (n, (o, _)) in self.text[target..te].char_indices().enumerate() {
            if n >= col {
                break;
            }
            idx = target + o + self.text[target + o..].chars().next().map(char::len_utf8).unwrap_or(0);
        }
        if col == 0 {
            idx = target;
        }
        self.move_to(idx.min(te), select);
    }

    fn index_at(&mut self, cx: &mut Cx, pos: Point) -> usize {
        self.ensure_rows(cx);
        // (a pointer above the area reaches the rows scrolled out above it)
        let row = ((((pos.y - self.rect.y - 3.0) / self.line_h).floor() as isize) + self.scroll_lines as isize).max(0) as usize;
        if row >= self.rows.len() {
            return self.text.len();
        }
        self.row_index(cx, row, pos.x - self.rect.x - self.style.padding)
    }

    /// Handle an event. `submitted` is set for ctrl+enter.
    pub fn event(&mut self, ev: &Event, cx: &mut Cx) -> TextInputResponse {
        let mut r = TextInputResponse::default();
        let before = self.text.len();
        let before_text_changed = |s: &TextArea| s.text.len() != before;
        match ev {
            Event::MouseDown { button: MouseButton::Left, pos, mods, click_count } => {
                if self.rect.contains(*pos) {
                    self.focused = true;
                    let i = self.index_at(cx, *pos);
                    self.dragging = false;
                    match click_count {
                        2 => {
                            let w = ferrum_gfx::ui::word_range_in(&self.text, i);
                            self.anchor = w.start;
                            self.cursor = w.end;
                        }
                        n if *n >= 3 => {
                            self.anchor = self.line_start(i);
                            self.cursor = self.line_end(i);
                        }
                        _ => {
                            self.move_to(i, mods.shift);
                            self.dragging = true;
                        }
                    }
                    r.handled = true;
                } else if self.focused {
                    self.focused = false;
                    self.dragging = false;
                    cx.request_redraw();
                }
            }
            Event::MouseMove { pos, .. } if self.dragging => {
                let i = self.index_at(cx, *pos);
                self.move_to(i, true);
                r.handled = true;
            }
            Event::MouseUp { button: MouseButton::Left, .. } if self.dragging => {
                self.dragging = false;
                r.handled = true;
            }
            Event::TextInput(s) if self.focused => {
                self.insert(s);
                r.handled = true;
                r.changed = true;
            }
            Event::KeyDown { key, mods, text, .. } if self.focused => {
                let cmd = mods.cmd();
                r.handled = true;
                match key {
                    Key::Enter if cmd => r.submitted = true,
                    Key::Enter => {
                        self.insert("\n");
                        r.changed = true;
                    }
                    Key::Escape => r.cancelled = true,
                    Key::Left => {
                        let i = if cmd {
                            ferrum_gfx::ui::prev_word_in(&self.text, self.cursor)
                        } else if !self.sel().is_empty() && !mods.shift {
                            self.sel().start
                        } else {
                            self.prev(self.cursor)
                        };
                        self.move_to(i, mods.shift);
                    }
                    Key::Right => {
                        let i = if cmd {
                            ferrum_gfx::ui::next_word_in(&self.text, self.cursor)
                        } else if !self.sel().is_empty() && !mods.shift {
                            self.sel().end
                        } else {
                            self.next(self.cursor)
                        };
                        self.move_to(i, mods.shift);
                    }
                    Key::Up => {
                        if !mods.shift && !self.sel().is_empty() {
                            self.move_to(self.sel().start, false);
                        }
                        if self.wrap {
                            self.vertical_rows(cx, false, mods.shift);
                        } else {
                            self.vertical(false, mods.shift);
                        }
                    }
                    Key::Down => {
                        if !mods.shift && !self.sel().is_empty() {
                            self.move_to(self.sel().end, false);
                        }
                        if self.wrap {
                            self.vertical_rows(cx, true, mods.shift);
                        } else {
                            self.vertical(true, mods.shift);
                        }
                    }
                    Key::Home if cmd => self.move_to(0, mods.shift),
                    Key::End if cmd => self.move_to(self.text.len(), mods.shift),
                    // with `wrap`: the visual row's start and end
                    Key::Home | Key::End if self.wrap => {
                        self.ensure_rows(cx);
                        let n = row_at(&self.rows, self.cursor);
                        let i = if *key == Key::Home { self.rows[n].start } else { self.row_last(n) };
                        self.move_to(i, mods.shift);
                    }
                    Key::Home => self.move_to(self.line_start(self.cursor), mods.shift),
                    Key::End => self.move_to(self.line_end(self.cursor), mods.shift),
                    Key::Backspace => {
                        if self.sel().is_empty() {
                            self.anchor = if cmd { ferrum_gfx::ui::prev_word_in(&self.text, self.cursor) } else { self.prev(self.cursor) };
                        }
                        self.insert("");
                        r.changed = true;
                    }
                    Key::Delete => {
                        if self.sel().is_empty() {
                            self.anchor = if cmd { ferrum_gfx::ui::next_word_in(&self.text, self.cursor) } else { self.next(self.cursor) };
                        }
                        self.insert("");
                        r.changed = true;
                    }
                    Key::Char('a') if cmd => self.select_all(),
                    Key::Char('z') if cmd && mods.shift => {
                        self.redo();
                        r.changed = true;
                    }
                    Key::Char('z') if cmd => {
                        self.undo();
                        r.changed = true;
                    }
                    Key::Char('y') if cmd => {
                        self.redo();
                        r.changed = true;
                    }
                    Key::Char('c') if cmd => {
                        if !self.sel().is_empty() {
                            cx.clipboard_set(self.text[self.sel()].to_string());
                        }
                    }
                    Key::Char('x') if cmd => {
                        if !self.sel().is_empty() {
                            cx.clipboard_set(self.text[self.sel()].to_string());
                            self.insert("");
                            r.changed = true;
                        }
                    }
                    Key::Char('v') if cmd => {
                        if let Some(t) = cx.clipboard_get() {
                            self.insert(&t);
                            r.changed = true;
                        }
                    }
                    _ => match text {
                        Some(t) if !mods.has_command_mods() => {
                            self.insert(t);
                            r.changed = true;
                        }
                        _ => r.handled = key.is_modifier(),
                    },
                }
            }
            _ => {}
        }
        r.changed = r.changed || before_text_changed(self);
        if r.handled || r.changed {
            cx.request_redraw();
        }
        r
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, lh: f32) {
        self.rect = rect;
        self.caret = Rect::ZERO;
        self.line_h = lh;
        let st = self.style;
        scene.rect(
            rect,
            RectStyle {
                fill: st.background,
                border_color: if self.focused { st.focus_border } else { st.border },
                border_width: 1.0,
                radius: st.radius,
            },
        );
        let inner = Rect::new(rect.x + st.padding, rect.y + 3.0, rect.w - st.padding * 2.0, rect.h - 6.0);
        scene.push_clip(inner);
        if self.wrap {
            self.wrap_w = inner.w.max(1.0);
        }
        self.ensure_rows(cx);
        // Keep the caret row visible.
        let caret_row = row_at(&self.rows, self.cursor);
        let vis = ((inner.h / lh).floor() as usize).max(1);
        if caret_row < self.scroll_lines {
            self.scroll_lines = caret_row;
        } else if caret_row >= self.scroll_lines + vis {
            self.scroll_lines = caret_row + 1 - vis;
        }
        if self.text.is_empty() {
            let l = cx.text().shape(&self.placeholder, st.font, st.font_size, st.placeholder);
            scene.draw_text_line(&l, Point::new(inner.x, inner.y), lh);
        }
        let sel = self.sel();
        for n in self.scroll_lines..self.rows.len().min(self.scroll_lines + vis) {
            let ls = self.rows[n].start;
            let soft = self.soft_end(n);
            let line = &self.text[self.rows[n].clone()];
            let y = inner.y + (n - self.scroll_lines) as f32 * lh;
            let l = cx.text().shape(line, st.font, st.font_size, st.text);
            // (a selection that starts at a soft break starts on the next row)
            if self.focused && !sel.is_empty() && sel.start <= ls + line.len() && sel.end >= ls && !(soft && sel.start == ls + line.len()) {
                let a = sel.start.max(ls) - ls;
                let b = sel.end.min(ls + line.len()) - ls;
                let (xa, xb) = (l.x_for_index(a), l.x_for_index(b));
                scene.fill_rect(Rect::new(inner.x + xa, y, (xb - xa).max(3.0), lh), st.selection);
            }
            // the spaces a soft-wrapped row ends with are not drawn (they may pass the edge)
            let trimmed = line.trim_end_matches([' ', '\t']);
            if soft && trimmed.len() < line.len() {
                let t = cx.text().shape(trimmed, st.font, st.font_size, st.text);
                scene.draw_text_line(&t, Point::new(inner.x, y), lh);
            } else {
                scene.draw_text_line(&l, Point::new(inner.x, y), lh);
            }
            if self.focused && caret_row == n {
                let ci = self.cursor - ls;
                let x = l.x_for_index(ci.min(line.len())).round();
                scene.fill_rect(Rect::new(inner.x + x, y + 1.0, 1.0, lh - 2.0), st.caret);
                self.caret = Rect::new(inner.x + x, y, 1.0, lh);
                cx.set_ime_cursor_area(Rect::new(inner.x + x, y, 1.0, lh));
            }
        }
        scene.pop_clip();
    }
}

#[cfg(test)]
mod copy_glyph_tests {
    use super::*;
    use ferrum_gfx::{Painted, Size};

    fn painted(g: Glyph, scale: f32) -> Vec<Painted> {
        let mut sc = Scene::new(Size::new(64.0, 64.0), scale);
        draw_glyph(&mut sc, g, Rect::new(8.0, 8.0, 16.0 * scale, 16.0 * scale), Color::WHITE);
        sc.inspect()
    }

    /// The chat's copy button is the copy picture (two sheets), not the page with text lines
    /// it used to share with Open File.
    #[test]
    fn the_copy_picture_is_two_overlapping_sheets_and_not_the_open_file_page() {
        for scale in [1.0, 2.0] {
            let copy = painted(Glyph::Copy, scale);
            let open = painted(Glyph::OpenFile, scale);
            assert_ne!(format!("{copy:?}"), format!("{open:?}"), "scale {scale}: Copy paints what Open File paints");
            let rects: Vec<Rect> = copy.iter().filter_map(|p| if let Painted::Rect { rect, .. } = p { Some(*rect) } else { None }).collect();
            let lines: Vec<(Point, Point)> = copy.iter().filter_map(|p| if let Painted::Line { p0, p1, .. } = p { Some((*p0, *p1)) } else { None }).collect();
            assert_eq!(rects.len(), 1, "the front sheet: {copy:?}");
            assert_eq!(lines.len(), 4, "the back sheet's four uncovered edges: {copy:?}");
            let front = rects[0];
            // the back sheet reaches up and to the left of the front one, and they overlap
            let min_x = lines.iter().flat_map(|l| [l.0.x, l.1.x]).fold(f32::MAX, f32::min);
            let min_y = lines.iter().flat_map(|l| [l.0.y, l.1.y]).fold(f32::MAX, f32::min);
            let max_x = lines.iter().flat_map(|l| [l.0.x, l.1.x]).fold(f32::MIN, f32::max);
            assert!(min_x < front.x && min_y < front.y, "back sheet up-left of the front: {front:?} {min_x} {min_y}");
            assert!(max_x > front.x && max_x < front.right(), "the sheets overlap: {front:?} {max_x}");
            // OpenFile has three text lines inside one page: no four edges around a front sheet
            assert_eq!(open.iter().filter(|p| matches!(p, Painted::Line { .. })).count(), 3);
        }
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;
    use ferrum_gfx::{Headless, Modifiers, Size, TextConfig};

    /// Every char 10 px wide.
    fn tens(l: &str) -> Vec<f32> {
        let mut v = vec![0.0; l.len() + 1];
        let mut x = 0.0;
        for (o, c) in l.char_indices() {
            for b in 0..c.len_utf8() {
                v[o + b] = x;
            }
            x += 10.0;
        }
        v[l.len()] = x;
        v
    }

    fn pieces<'a>(text: &'a str, rows: &[Range<usize>]) -> Vec<&'a str> {
        rows.iter().map(|r| &text[r.clone()]).collect()
    }

    #[test]
    fn a_long_line_breaks_after_the_last_space_that_fits() {
        let t = "hello brave world";
        let rows = wrap_rows(t, 80.0, tens);
        assert_eq!(rows, vec![0..6, 6..12, 12..17]);
        assert_eq!(pieces(t, &rows), ["hello ", "brave ", "world"]);
        // wide enough: one row
        assert_eq!(wrap_rows(t, 170.0, tens), vec![0..17]);
        // spaces past the edge stay on their row
        assert_eq!(pieces("ab    cd", &wrap_rows("ab    cd", 30.0, tens)), ["ab    ", "cd"]);
    }

    #[test]
    fn a_long_path_without_spaces_breaks_inside() {
        let t = "C:\\Work\\Documents\\Projects\\my-app\\index.html";
        let rows = wrap_rows(t, 100.0, tens);
        assert!(rows.len() >= 5, "{rows:?}");
        assert_eq!(pieces(t, &rows).concat(), t, "no char is lost or added");
        for r in &rows {
            assert!(r.len() <= 10, "a row fits the width: {:?}", &t[r.clone()]);
            assert!(!r.is_empty());
        }
        // a word, then a path: the word stays whole on the first row, the path breaks after
        let t = "see C:\\very\\long\\path\\here ok";
        let p = pieces(t, &wrap_rows(t, 60.0, tens));
        assert_eq!(p[0], "see ");
        assert_eq!(p.concat(), t);
        assert!(p.iter().all(|s| s.trim_end().len() <= 6), "{p:?}");
    }

    #[test]
    fn newlines_end_rows_and_belong_to_none() {
        assert_eq!(wrap_rows("ab\ncd", 1000.0, tens), vec![0..2, 3..5]);
        assert_eq!(wrap_rows("a\n\nb", 1000.0, tens), vec![0..1, 2..2, 3..4]);
        assert_eq!(wrap_rows("", 50.0, tens), vec![0..0]);
        assert_eq!(wrap_rows("abcdef\nxy", 30.0, tens), vec![0..3, 3..6, 7..9]);
        // an infinite width gives the lines without measuring anything
        assert_eq!(wrap_rows("one two\nthree", f32::INFINITY, |_| panic!("measured")), vec![0..7, 8..13]);
    }

    #[test]
    fn a_char_wider_than_the_box_gets_a_row_of_its_own() {
        let t = "abc";
        assert_eq!(wrap_rows(t, 5.0, tens), vec![0..1, 1..2, 2..3]);
        let t = "\u{e9}\u{4e16}x";
        assert_eq!(pieces(t, &wrap_rows(t, 15.0, tens)), ["\u{e9}", "\u{4e16}", "x"]);
    }

    #[test]
    fn the_caret_at_a_soft_break_is_on_the_next_row_and_at_a_line_end_on_its_own() {
        let rows = wrap_rows("hello brave world\nend", 80.0, tens);
        assert_eq!(rows, vec![0..6, 6..12, 12..17, 18..21]);
        assert_eq!(row_at(&rows, 0), 0);
        assert_eq!(row_at(&rows, 5), 0);
        assert_eq!(row_at(&rows, 6), 1, "the soft break: the next row's start");
        assert_eq!(row_at(&rows, 17), 2, "the end of the line before the newline");
        assert_eq!(row_at(&rows, 18), 3);
        assert_eq!(row_at(&rows, 21), 3);
    }

    fn key(k: Key) -> Event {
        Event::KeyDown { key: k, mods: Modifiers::default(), text: None, repeat: false }
    }

    /// A focused wrapping area `w` wide holding `t`, laid out and painted once.
    fn area(cx: &mut Cx, t: &str, w: f32) -> TextArea {
        let mut a = TextArea::new();
        a.wrap = true;
        a.max_lines = 50;
        a.style.padding = 0.0;
        a.set_text(t);
        a.set_focused(true);
        a.wrap_to(cx, w);
        let mut scene = Scene::new(Size::new(800.0, 800.0), 1.0);
        let h = a.height(18.0, 0.0);
        a.paint(&mut scene, cx, Rect::new(0.0, 0.0, w, h + 6.0), 18.0);
        a
    }

    fn caret_x(cx: &mut Cx, a: &TextArea) -> f32 {
        let n = row_at(a.rows(), a.cursor());
        let r = a.rows()[n].clone();
        cx.text().shape(&a.text()[r.clone()], a.style.font, a.style.font_size, a.style.text).x_for_index(a.cursor() - r.start)
    }

    #[test]
    fn the_area_wraps_grows_and_moves_by_visual_rows() {
        let mut h = Headless::new(TextConfig::default()).expect("headless");
        let cx = h.cx();
        let t = "I checked the website test folder again. It still has the old build, so the page shows the previous header and the broken link.";
        let mut a = area(cx, t, 160.0);
        let rows = a.rows().to_vec();
        assert!(rows.len() >= 4, "{rows:?}");
        assert_eq!(pieces(t, &rows).concat(), t, "the text is not changed");
        assert_eq!(a.text(), t);
        assert_eq!(a.height(18.0, 0.0), rows.len() as f32 * 18.0, "the box grows with the rows");
        // every row fits the width (its trailing spaces aside)
        for r in &rows {
            let s = t[r.clone()].trim_end();
            let w = cx.text().shape(s, a.style.font, a.style.font_size, a.style.text).width();
            assert!(w <= 160.5, "{s:?} is {w} wide");
        }
        // the caret at the end: on the last row; Up goes row by row, keeping its x
        assert!(a.caret_on_last_row(cx) && !a.caret_on_first_row(cx));
        let n = rows.len() - 1;
        a.event(&key(Key::Home), cx);
        assert_eq!(a.cursor(), rows[n].start, "Home: the visual row's start");
        a.event(&key(Key::Right), cx);
        a.event(&key(Key::Right), cx);
        let x = caret_x(cx, &a);
        a.event(&key(Key::Up), cx);
        assert_eq!(row_at(a.rows(), a.cursor()), n - 1, "Up: the row above, not the line's start");
        assert!((caret_x(cx, &a) - x).abs() < 8.0, "the same x: {} vs {x}", caret_x(cx, &a));
        a.event(&key(Key::End), cx);
        assert_eq!(a.cursor(), rows[n - 1].end - 1, "End: before the row's last space, still on the row");
        assert_eq!(row_at(a.rows(), a.cursor()), n - 1);
        a.event(&key(Key::Down), cx);
        assert_eq!(row_at(a.rows(), a.cursor()), n);
        for _ in 0..rows.len() {
            a.event(&key(Key::Up), cx);
        }
        assert_eq!(a.cursor(), 0);
        assert!(a.caret_on_first_row(cx));
    }

    #[test]
    fn a_click_places_the_caret_on_the_visual_row_under_it() {
        let mut h = Headless::new(TextConfig::default()).expect("headless");
        let cx = h.cx();
        let t = "C:\\Work\\Documents\\Projects\\my-app\\src\\components\\header.tsx";
        let mut a = area(cx, t, 120.0);
        let rows = a.rows().to_vec();
        assert!(rows.len() >= 3, "a path without spaces wraps: {rows:?}");
        assert_eq!(pieces(t, &rows).concat(), t);
        // a click at the left of the second row, then right of its text
        let lh = a.line_h();
        let y = a.rect().y + 3.0 + lh * 1.5;
        let down = |x: f32| Event::MouseDown { button: MouseButton::Left, pos: Point::new(x, y), mods: Modifiers::default(), click_count: 1 };
        a.event(&down(0.5), cx);
        a.event(&Event::MouseUp { button: MouseButton::Left, pos: Point::new(0.5, y), mods: Modifiers::default() }, cx);
        assert_eq!(a.cursor(), rows[1].start);
        a.event(&down(119.0), cx);
        assert_eq!(row_at(a.rows(), a.cursor()), 1, "the right end of a soft-wrapped row stays on it");
        assert!(a.cursor() > rows[1].start && a.cursor() < rows[1].end);
    }

    #[test]
    fn rows_are_laid_out_again_only_when_text_or_width_change() {
        let mut h = Headless::new(TextConfig::default()).expect("headless");
        let cx = h.cx();
        let mut a = area(cx, "one two three four five six seven eight nine ten", 80.0);
        let before = a.rows().to_vec();
        let key_before = a.rows_for.clone();
        a.wrap_to(cx, 80.0);
        assert_eq!(a.rows_for, key_before);
        assert_eq!(a.rows(), &before[..]);
        a.wrap_to(cx, 400.0);
        assert!(a.rows().len() < before.len(), "a wider box: fewer rows");
        a.set_text("short");
        a.wrap_to(cx, 400.0);
        assert_eq!(a.rows(), &[Range { start: 0, end: 5 }]);
        // without wrap: the lines
        let mut b = TextArea::new();
        b.set_text("a long line that would wrap\nsecond");
        b.wrap_to(cx, 20.0);
        assert_eq!(b.rows(), &[0..27, 28..34]);
        assert_eq!(b.height(18.0, 0.0), 36.0);
    }
}
