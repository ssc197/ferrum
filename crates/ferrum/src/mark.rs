//! The agent marks: the small shape beside every chat
//! row, the chat header, the picker's cards and the toasts of terminal chats, drawn by
//! Ferrum from scene primitives. The shape tells the kind and is a function of the kind
//! alone: Claude Code is a filled square with `C`; Codex is drawn after Codex's own logo, a
//! blue-violet scalloped cloud with a white `>_`
//! a custom ACP agent is a circle outline with the first
//! letter or digit of its name, a terminal agent the outline of a terminal window with a bar
//! across its top and the prompt chevron, then `_` or its `icon` (never `C` or `X`, the
//! built-in agents' letters). Colour is a second cue only.

use ferrum_agent::history::{CLAUDE, CODEX};
use ferrum_agent::policy::reveal;
use ferrum_agent::terminal_agent::{ID_PREFIX, is_terminal_id};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};
use serde_json::{Value, json};

use crate::icons::{self, Icon};
use crate::theme::{UiTheme, contrast};
use crate::workbench::Metrics;

/// The mark's size in logical px (before `m.px`); the one place the size lives.
pub const SIZE: f32 = 14.0;

/// What an agent is, as far as its mark goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    ClaudeCode,
    Codex,
    Acp,
    Terminal,
}

/// The drawn shape: a function of [`MarkKind`] only ([`shape_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    FilledSquare,
    /// Codex's own: a blue-violet cloud with a white `>_`, after Codex's logo.
    Cloud,
    Circle,
    TerminalWindow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub kind: MarkKind,
    pub shape: Shape,
    /// The letter in the shape; for a terminal agent the character after the chevron (`_`
    /// or its icon). Codex's stays `X` though its cloud draws `>_`: the letter reserved for
    /// Codex (no terminal icon may be `X` or `x`), and its dump-state `glyph`.
    pub glyph: char,
    /// The agent's name, revealed (`policy::reveal`) and never empty.
    pub name: String,
}

/// The shape of a kind. Nothing else (a name, an icon, a glyph) chooses the shape.
pub fn shape_of(kind: MarkKind) -> Shape {
    match kind {
        MarkKind::ClaudeCode => Shape::FilledSquare,
        MarkKind::Codex => Shape::Cloud,
        MarkKind::Acp => Shape::Circle,
        MarkKind::Terminal => Shape::TerminalWindow,
    }
}

/// The mark of the agent with id `agent`. `stored_name`: the name kept in the chat index;
/// `configured`: the name and icon in the settings, when the agent still exists. The two
/// built-in agents are known by their ids only, whatever a name says.
pub fn mark_for(agent: &str, stored_name: Option<&str>, configured: Option<(&str, Option<char>)>) -> Mark {
    let kind = if agent == CLAUDE {
        MarkKind::ClaudeCode
    } else if agent == CODEX {
        MarkKind::Codex
    } else if is_terminal_id(agent) {
        MarkKind::Terminal
    } else {
        MarkKind::Acp
    };
    // the configured name, else the stored one, else the id, else the kind's word (a name
    // of white space only counts as none)
    let named = |id: &str, fallback: &str| -> String {
        [configured.map(|c| c.0), stored_name, Some(id)].into_iter().flatten().find(|n| !n.trim().is_empty()).map_or_else(|| fallback.to_string(), reveal)
    };
    let (glyph, name) = match kind {
        MarkKind::ClaudeCode => ('C', "Claude Code".to_string()),
        MarkKind::Codex => ('X', "Codex".to_string()),
        MarkKind::Terminal => {
            // an icon is one ASCII letter or digit and never a built-in agent's letter, even
            // if one reached this far (the settings refuse it)
            let glyph = match configured.and_then(|c| c.1) {
                Some(c) if c.is_ascii_alphanumeric() && !matches!(c, 'C' | 'c' | 'X' | 'x') => c,
                _ => '_',
            };
            (glyph, named(&agent[ID_PREFIX.len()..], "Terminal agent"))
        }
        MarkKind::Acp => {
            let name = named(agent, "Agent");
            // from the name as written, so a hidden character's revealed form adds no letter
            let raw = [configured.map(|c| c.0), stored_name, Some(agent)].into_iter().flatten().find(|n| !n.trim().is_empty()).unwrap_or("");
            (raw.chars().find(|c| c.is_ascii_alphanumeric()).map_or('A', |c| c.to_ascii_uppercase()), name)
        }
    };
    Mark { kind, shape: shape_of(kind), glyph, name }
}

/// The name as Ferrum prints it: a terminal agent's always says "(terminal)".
pub fn label(mark: &Mark) -> String {
    match mark.kind {
        MarkKind::Terminal => format!("{} (terminal)", mark.name),
        _ => mark.name.clone(),
    }
}

/// The dump-state form: `{"kind", "shape", "glyph", "name", "rect"}`.
pub fn json(mark: &Mark, rect: Option<Rect>) -> Value {
    let kind = match mark.kind {
        MarkKind::ClaudeCode => "claudeCode",
        MarkKind::Codex => "codex",
        MarkKind::Acp => "acp",
        MarkKind::Terminal => "terminal",
    };
    let shape = match mark.shape {
        Shape::FilledSquare => "filledSquare",
        Shape::Cloud => "cloud",
        Shape::Circle => "circle",
        Shape::TerminalWindow => "terminalWindow",
    };
    json!({"kind": kind, "shape": shape, "glyph": mark.glyph.to_string(), "name": mark.name, "rect": rect.map(crate::script::rect_json)})
}

/// The agent colour of a chat (the chat header's agent square).
pub(crate) fn agent_colour(th: &UiTheme, agent: &str) -> Color {
    match agent {
        ferrum_agent::history::CLAUDE => th.participants[3],
        ferrum_agent::history::CODEX => th.participants[2],
        _ => th.participants[7],
    }
}

/// The Codex mark's prompt (`>_`), white as in Codex's logo.
pub(crate) const CODEX_INK: Color = Color::rgb(0xFFFFFF);

/// The Codex cloud's colours on a dark side bar, top then bottom: a lighter violet over a
/// blue (each at least 3:1 on the dark themes' side bar and rows, and under the white `>_`).
const CODEX_ON_DARK: [Color; 2] = [Color::rgb(0x8B7CF6), Color::rgb(0x7E86F8)];
/// The same on a light side bar: deeper, so the cloud stands off the light rows.
const CODEX_ON_LIGHT: [Color; 2] = [Color::rgb(0x6656EE), Color::rgb(0x3F56EE)];

/// The Codex cloud's colours, top then bottom: the mark's own (Codex's logo), not a theme's
/// participant colour, in the pair that stands off the side bar better.
pub(crate) fn codex_fills(th: &UiTheme) -> [Color; 2] {
    let bg = th.sidebar_bg;
    if contrast(CODEX_ON_LIGHT[1], bg).min(contrast(CODEX_ON_LIGHT[0], bg)) > contrast(CODEX_ON_DARK[1], bg).min(contrast(CODEX_ON_DARK[0], bg)) { CODEX_ON_LIGHT } else { CODEX_ON_DARK }
}

/// `fg`, or `th.text_strong` when `fg` would not reach 3:1 on `bg` (a theme without the
/// participant colours: the mark stays visible).
fn legible(th: &UiTheme, fg: Color, bg: Color) -> Color {
    if contrast(fg, bg) >= 3.0 || contrast(th.text_strong, bg) <= contrast(fg, bg) { fg } else { th.text_strong }
}

/// Paint `mark` in `r` (a square of `m.px(SIZE)` or larger), on the side bar's background.
/// The colour is Claude Code's for its square, Codex's own (`codex_fills`) for its cloud,
/// and the custom agents' colour for every other kind, so no other agent takes a built-in
/// agent's colour either.
pub fn paint(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, mark: &Mark, agent: &str) {
    if mark.shape == Shape::Cloud {
        // Codex's own colours whatever the theme: the cloud in two steps, the lighter on
        // top, then the prompt over both
        let [top, bottom] = codex_fills(th);
        let s = r.w.min(r.h);
        cloud(scene, r, bottom);
        scene.push_clip(Rect::new(r.x, r.y, r.w, (r.y + s * 0.5).round() - r.y));
        cloud(scene, r, top);
        scene.pop_clip();
        prompt(scene, r, CODEX_INK);
        return;
    }
    let bg = th.sidebar_bg;
    let col = match mark.kind {
        MarkKind::ClaudeCode | MarkKind::Codex => agent_colour(th, agent),
        MarkKind::Acp | MarkKind::Terminal => th.participants[7],
    };
    let col = legible(th, col, bg);
    // the letter on a filled square is cut out of it in the background's colour
    let ink = if mark.shape == Shape::FilledSquare { legible(th, bg, col) } else { col };
    let lw = m.px(1.0).max(1.0);
    frame(scene, r, mark, col, ink, lw);
    if let Some((g, room, size)) = letter(r, mark, lw) {
        let text = mark.glyph.encode_utf8(&mut [0; 4]).to_string();
        let mut size = size;
        let mut l = cx.text().shape(&text, FontId::UI_SEMIBOLD, size, ink);
        // a wide letter (`W`, `M`) is set smaller until it fits inside the frame, so it never
        // touches the outline; the clip below is only a guard
        while l.width() > room.w && size > 1.0 {
            size = (size - 1.0).max(1.0);
            l = cx.text().shape(&text, FontId::UI_SEMIBOLD, size, ink);
        }
        // centred on the cap height (about 0.72 of the size), not the line box
        let y = (g.y + g.h * 0.5 + size * 0.36).round();
        let x = (g.x + (g.w - l.width()) * 0.5).round().clamp(room.x, (room.right() - l.width()).max(room.x));
        scene.push_clip(room);
        scene.draw_text_color(&l, Point::new(x, y), ink);
        scene.pop_clip();
    }
}

/// Where the letter is centred in `r`, the room it must stay inside (within the frame's
/// outline) and its font size; `None` for a terminal mark's `_` (a stroke, painted by
/// [`frame`]).
fn letter(r: Rect, mark: &Mark, lw: f32) -> Option<(Rect, Rect, f32)> {
    let s = r.w.min(r.h);
    match mark.shape {
        Shape::FilledSquare => Some((r, r.inset(lw), (s * 0.72).round())),
        Shape::Circle => {
            // the square inside the circle's stroke
            let side = ((s - lw * 2.0) * std::f32::consts::FRAC_1_SQRT_2).floor();
            let room = Rect::new(r.x + ((r.w - side) * 0.5).round(), r.y + ((r.h - side) * 0.5).round(), side, side);
            Some((r, room, (s * 0.62).round()))
        }
        Shape::TerminalWindow if mark.glyph != '_' => {
            let body = window_body(r, lw);
            let (_, right) = halves(body);
            Some((right, right, (body.h * 0.9).round().max(1.0)))
        }
        Shape::TerminalWindow => None,
        Shape::Cloud => None,
    }
}

/// The window's inside below its bar.
fn window_body(r: Rect, lw: f32) -> Rect {
    let bar = bar_h(r);
    Rect::new(r.x + lw, r.y + bar, r.w - lw * 2.0, (r.h - bar - lw).max(0.0))
}

fn bar_h(r: Rect) -> f32 {
    (r.w.min(r.h) * 0.22).round().max(2.0)
}

/// The chevron's half and the letter's half of a window's body.
fn halves(body: Rect) -> (Rect, Rect) {
    let w = (body.w * 0.46).round();
    (Rect::new(body.x, body.y, w, body.h), Rect::new(body.x + w, body.y, body.w - w, body.h))
}

/// Everything of the mark but a letter: the shape, a terminal window's bar and chevron, and
/// its `_`. `col`: the shape's colour; `ink`: the glyph's; `lw`: the stroke width.
fn frame(scene: &mut Scene, r: Rect, mark: &Mark, col: Color, ink: Color, lw: f32) {
    let s = r.w.min(r.h);
    match mark.shape {
        Shape::FilledSquare => scene.fill_rounded(r, (s * 0.28).round(), col),
        Shape::Circle => scene.border(r, lw, s * 0.5, col),
        Shape::Cloud => {
            cloud(scene, r, col);
            prompt(scene, r, ink);
        }
        Shape::TerminalWindow => {
            let rad = (s * 0.14).round();
            scene.border(r, lw, rad, col);
            scene.fill_rounded(Rect::new(r.x, r.y, r.w, bar_h(r)), rad.min(bar_h(r) * 0.5), col);
            let (left, right) = halves(window_body(r, lw));
            let side = left.w.min(left.h);
            icons::draw(scene, Icon::Prompt, Rect::new(left.x + (left.w - side) * 0.5, left.y + (left.h - side) * 0.5, side, side), ink);
            if mark.glyph == '_' {
                let y = (right.y + right.h * 0.78).round();
                let x0 = right.x + (right.w * 0.12).round();
                let x1 = right.right() - (right.w * 0.24).round();
                scene.line(Point::new(x0, y), Point::new(x1.max(x0 + lw), y), lw, ink);
            }
        }
    }
}

/// The Codex cloud's silhouette in the square `r`: a round body and eight round lobes on a
/// ring around it, so the outline is scalloped (no straight edge, no corner), after the
/// cloud of Codex's logo. Units are fourteenths of the side, so 14 px is the design grid.
fn cloud(scene: &mut Scene, r: Rect, col: Color) {
    let u = r.w.min(r.h) / 14.0;
    let c = r.center();
    let body = 4.9 * u;
    scene.fill_rounded(Rect::new(c.x - body, c.y - body, body * 2.0, body * 2.0), body, col);
    let (ring, lobe) = (4.8 * u, 2.2 * u);
    for i in 0..8 {
        let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
        let (x, y) = (c.x + cos * ring, c.y + sin * ring);
        scene.fill_rounded(Rect::new(x - lobe, y - lobe, lobe * 2.0, lobe * 2.0), lobe, col);
    }
}

/// The white `>_` of the Codex mark: the chevron left of centre, the bar right of its point
/// and lower; round ends (a dot of the stroke's width at each end), the chevron's point left
/// sharp so it reads as `>` and not `)` at 14 px.
fn prompt(scene: &mut Scene, r: Rect, ink: Color) {
    let u = r.w.min(r.h) / 14.0;
    let w = (1.4 * u).max(1.0);
    let at = |x: f32, y: f32| Point::new(r.x + x * u, r.y + y * u);
    let (a, b, c) = (at(3.8, 4.1), at(6.9, 7.0), at(3.8, 9.9));
    let (d, e) = (at(8.0, 9.9), at(10.5, 9.9));
    scene.line(a, b, w, ink);
    scene.line(b, c, w, ink);
    scene.line(d, e, w, ink);
    for p in [a, c, d, e] {
        scene.fill_rounded(Rect::new(p.x - w * 0.5, p.y - w * 0.5, w, w), w * 0.5, ink);
    }
}

/// The debug-only mark sheet (`mark-sheet [theme]` in a script): every kind at `SIZE` and
/// 18 px, a terminal agent and a custom agent with no icon, `G` and `7`, on the side bar's
/// background, unselected and selected, each row with its label. `theme`: a built-in theme
/// name, `High Contrast` (VS Code's high-contrast colours, no Ferrum keys), or the window's.
#[cfg(debug_assertions)]
pub fn sheet(scene: &mut Scene, cx: &mut Cx, current: &UiTheme, m: &Metrics, size: ferrum_gfx::Size, theme: &str) {
    let (theme, variants) = match theme.trim_end().strip_suffix("variants") {
        Some(t) if t.is_empty() || t.ends_with(' ') => (t.trim(), true),
        _ => (theme, false),
    };
    let hc;
    let built;
    let th = match theme {
        "" => current,
        t if t.eq_ignore_ascii_case("high contrast") => {
            hc = UiTheme::new(ferrum_syntax::Theme::from_json_str(HIGH_CONTRAST).expect("the sheet's theme parses"));
            &hc
        }
        t => {
            built = UiTheme::new(ferrum_syntax::Theme::builtin(t).unwrap_or_else(ferrum_syntax::Theme::ferrum));
            &built
        }
    };
    scene.fill_rect(Rect::new(0.0, 0.0, size.w, size.h), th.sidebar_bg);
    if variants {
        variants_sheet(scene, cx, th, m, size, theme);
        return;
    }
    // (id, configured name, icon); a built-in agent's name is its own whatever this says
    let rows: [(&str, &str, Option<char>); 10] = [
        (CLAUDE, "", None),
        ("cobalt", "Cobalt", None),
        (CODEX, "", None),
        ("xenon", "Xenon", None),
        ("zeta", "Zeta", None),
        ("gamma", "Gamma", None),
        ("seven", "7 Seas", None),
        ("term:gemini", "Gemini CLI", None),
        ("term:gemini-g", "Gemini CLI", Some('G')),
        ("term:seven", "Seven", Some('7')),
    ];
    let row_h = m.px(22.0);
    let col_w = (size.w * 0.5).floor();
    let cell = m.px(26.0);
    let head = cx.text().shape(&format!("{} \u{b7} 14 px, 18 px; then selected", if theme.is_empty() { "Current theme" } else { theme }), FontId::UI, m.ui_small, th.text_subtle);
    scene.draw_text_line(&head, Point::new(m.px(8.0), 0.0), row_h);
    for (i, &(agent, name, icon)) in rows.iter().enumerate() {
        let mark = mark_for(agent, None, Some((name, icon)));
        let x0 = (i / 5) as f32 * col_w + m.px(8.0);
        let y = row_h * (1 + i % 5) as f32 + m.px(4.0);
        for (j, (px, selected)) in [(SIZE, false), (18.0, false), (SIZE, true), (18.0, true)].into_iter().enumerate() {
            let x = x0 + cell * j as f32;
            if selected {
                scene.fill_rounded(Rect::new(x - m.px(3.0), y, cell, row_h), m.px(4.0), th.list_active_bg);
            }
            let sq = m.px(px);
            paint(scene, cx, th, m, Rect::new(x, y + ((row_h - sq) * 0.5).round(), sq, sq), &mark, agent);
        }
        let l = cx.text().shape(&label(&mark), FontId::UI, m.ui, th.sidebar_fg);
        scene.draw_text_line(&l, Point::new(x0 + cell * 4.0 + m.px(4.0), y), row_h);
    }
}

#[cfg(debug_assertions)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    CodexA,
    CodexB,
    CodexC,
    ClaudeA,
    ClaudeB,
    ClaudeC,
}

/// Blue-violet of the Codex variants per theme kind: lighter on a dark side bar, deeper on a
/// light one (3:1 on the side bar and on a selected row, and under the cut-out prompt).
#[cfg(debug_assertions)]
fn variant_codex(th: &UiTheme) -> Color {
    let (dark, light) = (Color::rgb(0x8F82F7), Color::rgb(0x5A48E0));
    let bg = th.sidebar_bg;
    if contrast(light, bg).min(contrast(light, th.list_active_bg)) > contrast(dark, bg).min(contrast(dark, th.list_active_bg)) { light } else { dark }
}

/// Claude Code's warm colour: Brass, as the real rows use, or `text_strong` when it does not
/// reach 3:1 (as `paint` does).
#[cfg(debug_assertions)]
fn variant_claude(th: &UiTheme) -> Color {
    legible(th, agent_colour(th, CLAUDE), th.sidebar_bg)
}

/// Fill the cells `(x, y, w, h)` of the 14 x 14 design grid of `r`, each edge rounded to a
/// whole pixel (so 14 px is exact and 18 px stays crisp).
#[cfg(debug_assertions)]
fn cells(scene: &mut Scene, r: Rect, col: Color, list: &[(i32, i32, i32, i32)]) {
    let u = r.w.min(r.h) / 14.0;
    for &(x, y, w, h) in list {
        let (x0, y0) = ((r.x + x as f32 * u).round(), (r.y + y as f32 * u).round());
        let (x1, y1) = ((r.x + (x + w) as f32 * u).round(), (r.y + (y + h) as f32 * u).round());
        scene.fill_rect(Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)), col);
    }
}

/// `>_` on the grid: a 2 px chevron (7 rows from `y`), then the 2 px prompt bar.
#[cfg(debug_assertions)]
fn prompt_cells(y: i32) -> Vec<(i32, i32, i32, i32)> {
    let mut v: Vec<_> = [3, 4, 5, 6, 5, 4, 3].iter().enumerate().map(|(i, &x)| (x, y + i as i32, 2, 1)).collect();
    v.push((8, y + 6, 3, 2));
    v
}

/// One variant painted in `r` over a row background `under`.
#[cfg(debug_assertions)]
fn paint_variant(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, r: Rect, v: Variant, under: Color) {
    let s = r.w.min(r.h);
    let codex = variant_codex(th);
    let claude = variant_claude(th);
    let ink = |fill: Color| legible(th, under, fill);
    match v {
        // the house style, the letter swapped for the prompt: a filled rounded square
        Variant::CodexA => {
            scene.fill_rounded(r, (s * 0.28).round(), codex);
            cells(scene, r, ink(codex), &prompt_cells(3));
        }
        // a flat-topped hexagon pointing left and right, 14 x 12, the prompt cut out
        Variant::CodexB => {
            let insets = [3, 2, 2, 1, 1, 0, 0, 1, 1, 2, 2, 3];
            let rows: Vec<_> = insets.iter().enumerate().map(|(i, &n)| (n, 1 + i as i32, 14 - 2 * n, 1)).collect();
            cells(scene, r, codex, &rows);
            cells(scene, r, ink(codex), &prompt_cells(3));
        }
        // no fill, no bar: four corner brackets and a large prompt in the colour
        Variant::CodexC => {
            let b = [(0, 0, 4, 1), (0, 0, 1, 4), (10, 0, 4, 1), (13, 0, 1, 4), (0, 13, 4, 1), (0, 10, 1, 4), (10, 13, 4, 1), (13, 10, 1, 4)];
            cells(scene, r, codex, &b);
            let mut v: Vec<_> = [3, 4, 5, 6, 6, 5, 4, 3].iter().enumerate().map(|(i, &x)| (x, 3 + i as i32, 2, 1)).collect();
            v.push((9, 9, 3, 2));
            cells(scene, r, codex, &v);
        }
        // the filled rounded square, an eight-ray spark cut out of it
        Variant::ClaudeA => {
            scene.fill_rounded(r, (s * 0.28).round(), claude);
            cells(scene, r, ink(claude), &[(6, 2, 2, 4), (6, 8, 2, 4), (2, 6, 4, 2), (8, 6, 4, 2), (6, 6, 2, 2), (3, 3, 1, 1), (4, 4, 1, 1), (10, 3, 1, 1), (9, 4, 1, 1), (3, 10, 1, 1), (4, 9, 1, 1), (10, 10, 1, 1), (9, 9, 1, 1)]);
        }
        // the spark alone, filled, nothing behind it
        Variant::ClaudeB => {
            let c = [(6, 0, 2, 5), (6, 9, 2, 5), (0, 6, 5, 2), (9, 6, 5, 2), (5, 5, 4, 4), (2, 2, 2, 2), (10, 2, 2, 2), (2, 10, 2, 2), (10, 10, 2, 2), (4, 4, 1, 1), (9, 4, 1, 1), (4, 9, 1, 1), (9, 9, 1, 1)];
            cells(scene, r, claude, &c);
        }
        // today's square with its cut-out C (a little smaller) and one small spark at the corner
        Variant::ClaudeC => {
            let u = s / 14.0;
            let sq = Rect::new(r.x, (r.y + 3.0 * u).round(), (11.0 * u).round(), (11.0 * u).round());
            scene.fill_rounded(sq, (3.0 * u).round(), claude);
            let size = (sq.h * 0.72).round();
            let l = cx.text().shape("C", FontId::UI_SEMIBOLD, size, ink(claude));
            let (x, y) = ((sq.x + (sq.w - l.width()) * 0.5 - u * 0.5).round(), (sq.y + sq.h * 0.5 + size * 0.36).round());
            scene.draw_text_color(&l, Point::new(x, y), ink(claude));
            // the spark sits in a notch cut out of the square's corner, a pixel clear of it
            cells(scene, r, under, &[(9, 0, 5, 5)]);
            cells(scene, r, claude, &[(11, 0, 1, 5), (9, 2, 5, 1), (10, 1, 1, 1), (12, 1, 1, 1), (10, 3, 1, 1), (12, 3, 1, 1)]);
        }
    }
}

/// `mark-sheet <theme> variants`: the choice sheet. Left column Codex A, B, C then the
/// terminal mark and a custom agent for comparison; right column Claude Code A, B, C then
/// what the rows draw today (Claude Code's `C` square, HEAD's Codex cloud). Each row: 14 px,
/// 18 px, then both on a selected row.
#[cfg(debug_assertions)]
fn variants_sheet(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, size: ferrum_gfx::Size, theme: &str) {
    enum Row {
        V(Variant, &'static str),
        Real(&'static str, &'static str, Option<char>, &'static str),
    }
    use Row::{Real, V};
    let rows = [
        V(Variant::CodexA, "Codex A"),
        V(Variant::CodexB, "Codex B"),
        V(Variant::CodexC, "Codex C"),
        Real("term:gemini", "Gemini CLI", None, "terminal (today)"),
        Real("custom", "Zeta", None, "custom agent (today)"),
        V(Variant::ClaudeA, "Claude Code A"),
        V(Variant::ClaudeB, "Claude Code B"),
        V(Variant::ClaudeC, "Claude Code C"),
        Real(CLAUDE, "", None, "Claude Code (today)"),
        Real(CODEX, "", None, "Codex cloud (HEAD)"),
    ];
    let row_h = m.px(22.0);
    let col_w = (size.w * 0.5).floor();
    let cell = m.px(26.0);
    let head = cx.text().shape(&format!("{} \u{b7} variants \u{b7} 14 px, 18 px; then selected", if theme.is_empty() { "Current theme" } else { theme }), FontId::UI, m.ui_small, th.text_subtle);
    scene.draw_text_line(&head, Point::new(m.px(8.0), 0.0), row_h);
    for (i, row) in rows.iter().enumerate() {
        let x0 = (i / 5) as f32 * col_w + m.px(8.0);
        let y = row_h * (1 + i % 5) as f32 + m.px(4.0);
        let name = match row {
            V(_, n) | Real(_, _, _, n) => *n,
        };
        for (j, (px, selected)) in [(SIZE, false), (18.0, false), (SIZE, true), (18.0, true)].into_iter().enumerate() {
            let x = x0 + cell * j as f32;
            let under = if selected { th.list_active_bg } else { th.sidebar_bg };
            if selected {
                scene.fill_rounded(Rect::new(x - m.px(3.0), y, cell, row_h), m.px(4.0), under);
            }
            let sq = m.px(px);
            let r = Rect::new(x, y + ((row_h - sq) * 0.5).round(), sq, sq);
            match row {
                V(v, _) => paint_variant(scene, cx, th, r, *v, under),
                Real(id, n, icon, _) => paint(scene, cx, th, m, r, &mark_for(id, None, Some((n, *icon))), id),
            }
        }
        let l = cx.text().shape(name, FontId::UI, m.ui, th.sidebar_fg);
        scene.draw_text_line(&l, Point::new(x0 + cell * 4.0 + m.px(4.0), y), row_h);
    }
}

/// VS Code's "Default High Contrast" colours the sheet needs (no `ferrum.*` keys, so the
/// participant colours fall back to the terminal's ANSI colours).
#[cfg(debug_assertions)]
const HIGH_CONTRAST: &str = r##"{ "name": "High Contrast", "type": "hc", "colors": {
    "editor.background": "#000000", "editor.foreground": "#FFFFFF", "foreground": "#FFFFFF",
    "sideBar.background": "#000000", "sideBar.foreground": "#FFFFFF", "tab.activeForeground": "#FFFFFF",
    "descriptionForeground": "#FFFFFF", "list.activeSelectionBackground": "#000000",
    "terminal.ansiBlack": "#000000", "terminal.ansiRed": "#CD0000", "terminal.ansiGreen": "#00CD00",
    "terminal.ansiYellow": "#CDCD00", "terminal.ansiBlue": "#0000EE", "terminal.ansiMagenta": "#CD00CD",
    "terminal.ansiCyan": "#00CDCD", "terminal.ansiWhite": "#E5E5E5", "terminal.ansiBrightBlack": "#7F7F7F",
    "terminal.ansiBrightRed": "#FF0000", "terminal.ansiBrightGreen": "#00FF00", "terminal.ansiBrightYellow": "#FFFF00",
    "terminal.ansiBrightBlue": "#5C5CFF", "terminal.ansiBrightMagenta": "#FF00FF", "terminal.ansiBrightCyan": "#00FFFF",
    "terminal.ansiBrightWhite": "#FFFFFF" } }"##;

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_agent::history::{CLAUDE, CODEX};
    use ferrum_gfx::{Painted, Size};

    fn icons() -> Vec<Option<char>> {
        let mut v = vec![None];
        v.extend(('0'..='9').chain('A'..='Z').chain('a'..='z').map(Some));
        v
    }

    #[test]
    fn builtin_agents_are_the_only_filled_squares() {
        let c = mark_for(CLAUDE, Some("Something else"), None);
        assert_eq!((c.kind, c.shape, c.glyph, c.name.as_str()), (MarkKind::ClaudeCode, Shape::FilledSquare, 'C', "Claude Code"));
        let x = mark_for(CODEX, Some("Something else"), Some(("Other", Some('G'))));
        // Codex is drawn after its own logo (a cloud with `>_`) by the
        assert_eq!((x.kind, x.shape, x.glyph, x.name.as_str()), (MarkKind::Codex, Shape::Cloud, 'X', "Codex"));
        assert_ne!(x.shape, Shape::FilledSquare);
        // nothing else is a filled square or the Codex cloud, whatever its id, name or icon
        let others = ["claude", "Claude-Code", "claude-code ", "codex-acp", "openai-codex", "gemini", "", "term:claude-code", "term:codex", "term:x"];
        for id in others {
            for name in [None, Some("Claude Code"), Some("Codex")] {
                for icon in icons() {
                    let k = mark_for(id, name, name.map(|n| (n, icon)));
                    assert_ne!(k.shape, Shape::FilledSquare, "{id:?} {name:?} {icon:?}");
                    assert_ne!(k.shape, Shape::Cloud, "{id:?} {name:?} {icon:?}");
                    assert!(!matches!(k.kind, MarkKind::ClaudeCode | MarkKind::Codex), "{id:?} {name:?} {icon:?}");
                }
            }
        }
    }

    #[test]
    fn a_custom_agent_is_a_circle_with_its_first_letter() {
        let k = mark_for("zeta-agent", None, Some(("zeta", None)));
        assert_eq!((k.kind, k.shape, k.glyph, k.name.as_str()), (MarkKind::Acp, Shape::Circle, 'Z', "zeta"));
        // the first ASCII letter or digit, in upper case
        assert_eq!(mark_for("a", None, Some(("  -7 seas", None))).glyph, '7');
        assert_eq!(mark_for("a", None, Some(("\u{200B}éq", None))).glyph, 'Q');
        // none: `A`
        assert_eq!(mark_for("a", None, Some(("日本語", None))).glyph, 'A');
        assert_eq!(mark_for("a", None, Some(("--", None))).glyph, 'A');
        // its own name is used, from the settings first, else the index
        assert_eq!(mark_for("a", Some("Stored"), None).name, "Stored");
        assert_eq!(mark_for("a", Some("Stored"), Some(("Now", None))).name, "Now");
        // a custom agent named like a built-in is still a circle, never a filled square
        for name in ["Cx", "Claude Proxy", "Claude Code", "Codex", "X"] {
            let k = mark_for("my-agent", None, Some((name, None)));
            assert_eq!((k.kind, k.shape), (MarkKind::Acp, Shape::Circle), "{name}");
            assert_ne!(k.shape, Shape::FilledSquare, "{name}");
            assert_ne!(k.shape, Shape::Cloud, "{name}");
            assert_eq!(k.name, name);
        }
        // an icon reaching an ACP agent is not used: the glyph comes from the name
        assert_eq!(mark_for("my-agent", None, Some(("Zeta", Some('Q')))).glyph, 'Z');
        // the painted shape: a circle outline, no fill
        let k = mark_for("my-agent", None, Some(("Zeta", None)));
        let p = frame_of(&k);
        assert!(p.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.border_width > 0.0 && style.fill.a == 0.0 && style.radius >= 6.9)), "{p:?}");
        assert!(!p.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.fill.a > 0.0)), "no fill: {p:?}");
    }

    #[test]
    fn a_terminal_agent_is_always_the_terminal_window_with_the_chevron() {
        for icon in icons() {
            for (stored, configured) in [(None, Some(("Gemini CLI", icon))), (Some("Gemini CLI"), None), (Some("Claude Code"), Some(("Codex", icon)))] {
                let k = mark_for("term:gemini", stored, configured);
                assert_eq!((k.kind, k.shape), (MarkKind::Terminal, Shape::TerminalWindow), "{icon:?}");
                // the glyph is `_` or the icon
                let want = match configured.and_then(|c| c.1) {
                    Some(c) if !matches!(c, 'C' | 'c' | 'X' | 'x') => c,
                    _ => '_',
                };
                assert_eq!(k.glyph, want, "{icon:?} {stored:?}");
                // painted: the window outline, the bar across its top, the chevron
                let p = frame_of(&k);
                let r = rect();
                assert!(p.iter().any(|q| matches!(q, Painted::Rect { rect, style, .. } if *rect == r && style.border_width > 0.0 && style.fill.a == 0.0)), "outline: {p:?}");
                assert!(
                    p.iter().any(|q| matches!(q, Painted::Rect { rect, style, .. } if rect.y == r.y && rect.w >= r.w - 0.01 && rect.h > 0.0 && rect.h < r.h * 0.5 && style.fill.a > 0.0)),
                    "bar: {p:?}"
                );
                let lines: Vec<_> = p.iter().filter_map(|q| if let Painted::Line { p0, p1, .. } = q { Some((*p0, *p1)) } else { None }).collect();
                // `>`: a stroke down to the right, then down to the left, meeting at its point
                assert!(
                    lines.windows(2).any(|w| w[0].1 == w[1].0 && w[0].0.x < w[0].1.x && w[0].0.y < w[0].1.y && w[1].1.x < w[1].0.x && w[1].1.y > w[1].0.y),
                    "chevron: {lines:?}"
                );
            }
        }
        // odd icons that never pass the settings are `_` too
        for odd in ['>', ' ', 'é', '■', '\u{200B}'] {
            assert_eq!(mark_for("term:a", None, Some(("A", Some(odd)))).glyph, '_', "{odd:?}");
        }
    }

    #[test]
    fn a_terminal_mark_never_equals_a_builtin_mark() {
        let builtins = [mark_for(CLAUDE, None, None), mark_for(CODEX, None, None)];
        let bj: Vec<Value> = builtins.iter().map(|b| json(b, None)).collect();
        for icon in icons() {
            for name in ["Gemini CLI", "Claude Code", "Codex", "C", "X"] {
                let k = mark_for("term:gemini", Some(name), Some((name, icon)));
                let j = json(&k, None);
                for b in &bj {
                    // each part differs on its own, not only the whole
                    assert_ne!(j["kind"], b["kind"], "{icon:?} {name}");
                    assert_ne!(j["shape"], b["shape"], "{icon:?} {name}");
                    assert_ne!(j["glyph"], b["glyph"], "{icon:?} {name}");
                }
                assert_eq!(k.shape, Shape::TerminalWindow, "{icon:?} {name}");
                assert_ne!(k.shape, Shape::Cloud, "{icon:?} {name}");
                assert_ne!(json(&k, None)["shape"], "cloud", "{icon:?} {name}");
                assert!(!matches!(k.glyph, 'C' | 'c' | 'X' | 'x'), "{icon:?} {name}: {}", k.glyph);
                assert_ne!(k, builtins[0]);
                assert_ne!(k, builtins[1]);
            }
        }
    }

    #[test]
    fn a_removed_terminal_agent_keeps_its_stored_name() {
        let k = mark_for("term:gemini", Some("Gemini CLI"), None);
        assert_eq!((k.kind, k.shape, k.glyph, k.name.as_str()), (MarkKind::Terminal, Shape::TerminalWindow, '_', "Gemini CLI"));
        assert_eq!(label(&k), "Gemini CLI (terminal)");
        // no stored name either: its id
        let k = mark_for("term:gemini", None, None);
        assert_eq!((k.kind, k.name.as_str()), (MarkKind::Terminal, "gemini"));
        // a configured agent shows its configured name
        assert_eq!(mark_for("term:gemini", Some("Old"), Some(("New", None))).name, "New");
    }

    #[test]
    fn a_name_is_revealed_and_never_empty() {
        let k = mark_for("term:a", Some("Gem\u{202E}ini\nCLI"), None);
        assert_eq!(k.name, "Gem\\u{202e}ini\\u{000a}CLI");
        assert!(!k.name.contains('\n') && !k.name.contains('\u{202E}'));
        let k = mark_for("acp-1", Some("Ze\u{200B}ta"), None);
        assert_eq!(k.name, "Ze\\u{200b}ta");
        assert_eq!(k.glyph, 'Z');
        // empty or blank names fall back: to the stored name, the id, then the kind
        for blank in ["", "   ", "\t"] {
            assert!(!mark_for("term:a", Some(blank), None).name.trim().is_empty(), "{blank:?}");
            assert!(!mark_for("acp-1", Some(blank), Some((blank, None))).name.trim().is_empty(), "{blank:?}");
            assert_eq!(mark_for("acp-1", Some("Stored"), Some((blank, None))).name, "Stored");
            assert_eq!(mark_for("term:a", Some("Stored"), Some((blank, None))).name, "Stored");
        }
        assert_eq!(mark_for("term:", None, None).name, "Terminal agent");
        assert_eq!(mark_for("", None, None).name, "Agent");
        for k in [mark_for("term:", None, None), mark_for("", Some(""), Some(("", None))), mark_for(CLAUDE, Some(""), None), mark_for(CODEX, None, None)] {
            assert!(!k.name.is_empty() && !label(&k).is_empty());
            assert_eq!(json(&k, None)["name"], Value::from(k.name.clone()));
        }
    }

    #[test]
    fn a_terminal_label_always_says_terminal() {
        for (stored, configured) in [(None, Some(("Gemini CLI", None))), (Some("Claude Code"), None), (None, None), (Some(""), Some(("", Some('G'))))] {
            let k = mark_for("term:gemini", stored, configured);
            assert!(label(&k).ends_with(" (terminal)"), "{}", label(&k));
            assert_eq!(label(&k), format!("{} (terminal)", k.name));
        }
        assert_eq!(label(&mark_for("term:g", None, Some(("Gemini CLI", None)))), "Gemini CLI (terminal)");
        // the others say their name only
        assert_eq!(label(&mark_for(CLAUDE, None, None)), "Claude Code");
        assert_eq!(label(&mark_for(CODEX, None, None)), "Codex");
        assert_eq!(label(&mark_for("zeta", None, Some(("Zeta", None)))), "Zeta");
    }

    #[test]
    fn the_json_names_every_part() {
        let k = mark_for("term:g", None, Some(("Gemini CLI", Some('G'))));
        assert_eq!(json(&k, None), serde_json::json!({"kind": "terminal", "shape": "terminalWindow", "glyph": "G", "name": "Gemini CLI", "rect": null}));
        let j = json(&mark_for(CLAUDE, None, None), Some(Rect::new(1.0, 2.0, 14.0, 14.0)));
        assert_eq!(j, serde_json::json!({"kind": "claudeCode", "shape": "filledSquare", "glyph": "C", "name": "Claude Code", "rect": [1.0, 2.0, 14.0, 14.0]}));
        assert_eq!(json(&mark_for(CODEX, None, None), None)["kind"], "codex");
        assert_eq!(json(&mark_for(CODEX, None, None), None)["shape"], "cloud");
        assert_eq!(json(&mark_for(CODEX, None, None), None)["glyph"], "X");
        assert_eq!(json(&mark_for("z", None, Some(("Zeta", None))), None)["shape"], "circle");
    }

    #[test]
    fn agent_colour_is_unchanged() {
        let th = UiTheme::new(ferrum_syntax::Theme::ferrum_forge());
        assert_eq!(agent_colour(&th, CLAUDE), th.participants[3]);
        assert_eq!(agent_colour(&th, CODEX), th.participants[2]);
        assert_eq!(agent_colour(&th, "term:claude-code"), th.participants[7]);
        assert_eq!(agent_colour(&th, "zeta"), th.participants[7]);
        // the nav's name for it is the same function
        assert_eq!(crate::agent_mode::nav::agent_colour(&th, CLAUDE), agent_colour(&th, CLAUDE));
    }

    /// A dark theme with the given side bar, `ferrum.text.strong` and participant 4 and 8
    /// colours.
    fn theme(side: &str, strong: &str, p4: &str, p8: &str) -> UiTheme {
        let src = format!(
            r##"{{ "name": "T", "type": "dark", "colors": {{ "editor.background": "{side}", "sideBar.background": "{side}",
                "ferrum.text.strong": "{strong}", "ferrum.collab.participant4": "{p4}", "ferrum.collab.participant8": "{p8}" }} }}"##
        );
        UiTheme::new(ferrum_syntax::Theme::from_json_str(&src).expect("theme"))
    }

    /// Everything [`paint`] paints for `k` in `r`, at scale 1, zoom 1.
    fn painted(th: &UiTheme, r: Rect, k: &Mark, agent: &str) -> Vec<Painted> {
        let mut h = ferrum_gfx::Headless::new(ferrum_gfx::TextConfig::default()).expect("headless");
        let cx = h.cx();
        let m = Metrics::new(0.0, 14.0, cx);
        let mut scene = Scene::new(Size::new(200.0, 200.0), 1.0);
        paint(&mut scene, cx, th, &m, r, k, agent);
        scene.inspect()
    }

    /// Every colour painted, by what painted it: (shapes and strokes, letters).
    fn colours(p: &[Painted]) -> (Vec<Color>, Vec<Color>) {
        let mut shapes = Vec::new();
        let mut text = Vec::new();
        for q in p {
            match q {
                Painted::Rect { style, .. } => shapes.extend([style.fill, style.border_color].into_iter().filter(|c| c.a > 0.0)),
                Painted::Line { color, .. } => shapes.push(*color),
                Painted::Text { color, .. } => text.push(color.expect("a coloured letter")),
                Painted::Shadow { .. } => {}
            }
        }
        (shapes, text)
    }

    #[test]
    fn a_mark_under_3_to_1_on_the_side_bar_uses_the_strong_text_colour() {
        let strong = Color::rgb(0xF0F0F0);
        // participant 8 at about 1.2:1 on the side bar: outline, bar, chevron and letter turn strong
        let low = theme("#202020", "#F0F0F0", "#E0C060", "#303030");
        assert!(contrast(low.participants[7], low.sidebar_bg) < 3.0);
        for k in [mark_for("term:g", None, Some(("Gemini CLI", Some('G')))), mark_for("term:g", None, Some(("Gemini CLI", None))), mark_for("zeta", None, Some(("Zeta", None)))] {
            let (shapes, text) = colours(&painted(&low, rect(), &k, "term:g"));
            assert!(!shapes.is_empty() && shapes.iter().all(|c| *c == strong), "{k:?}: {shapes:?}");
            assert!(text.iter().all(|c| *c == strong), "{k:?}: {text:?}");
            assert_eq!(text.len(), usize::from(k.glyph != '_'), "{k:?}");
        }
        // the same at 3:1 or more keeps participant 8
        let ok = theme("#202020", "#F0F0F0", "#E0C060", "#A0A0C0");
        assert!(contrast(ok.participants[7], ok.sidebar_bg) >= 3.0);
        let k = mark_for("term:g", None, Some(("Gemini CLI", Some('G'))));
        let (shapes, text) = colours(&painted(&ok, rect(), &k, "term:g"));
        assert!(!shapes.is_empty() && shapes.iter().chain(&text).all(|c| *c == ok.participants[7]), "{shapes:?} {text:?}");
        // a built-in square at 3:1 or more keeps its colour, its letter cut out in the side bar's
        let c = mark_for(CLAUDE, None, None);
        let (shapes, text) = colours(&painted(&ok, rect(), &c, CLAUDE));
        assert_eq!((shapes, text), (vec![ok.participants[3]], vec![ok.sidebar_bg]));
        // under 3:1 the square turns strong, and the letter stays legible on it
        let dim = theme("#202020", "#F0F0F0", "#2A2A2A", "#A0A0C0");
        let (shapes, text) = colours(&painted(&dim, rect(), &c, CLAUDE));
        assert_eq!(shapes, vec![strong]);
        assert!(contrast(text[0], strong) >= 3.0, "{text:?}");
    }

    #[test]
    fn a_wide_letter_stays_inside_the_frame() {
        let th = UiTheme::new(ferrum_syntax::Theme::ferrum_forge());
        let r = rect();
        for g in ['W', 'M', '8'] {
            let marks = [
                mark_for("acp", None, Some((&g.to_string(), None))),
                mark_for("term:a", None, Some(("A", Some(g)))),
                Mark { kind: MarkKind::ClaudeCode, shape: Shape::FilledSquare, glyph: g, name: "x".into() },
            ];
            for k in marks {
                assert_eq!(k.glyph, g);
                let p = painted(&th, r, &k, "acp");
                let texts: Vec<_> = p.iter().filter_map(|q| if let Painted::Text { origin, width, clip, size, .. } = q { Some((*origin, *width, *clip, *size)) } else { None }).collect();
                assert_eq!(texts.len(), 1, "{k:?}");
                let (o, w, clip, size) = texts[0];
                // inside the outline's stroke (1 px at scale 1): the ink, and the clip guarding it
                let inner = r.inset(1.0);
                assert!(o.x >= inner.x && o.x + w <= inner.right(), "{g} {:?}: x {} + {w} outside {inner:?}", k.shape, o.x);
                assert!(o.y - size * 0.72 >= inner.y - 0.5 && o.y <= inner.bottom(), "{g} {:?}: baseline {} size {size}", k.shape, o.y);
                assert!(clip.x >= inner.x && clip.right() <= inner.right() && clip.y >= inner.y && clip.bottom() <= inner.bottom(), "{g} {:?}: clip {clip:?}", k.shape);
                if k.shape == Shape::Circle {
                    // a circle's letter stays in the square inside its ring
                    let side = (SIZE - 2.0) * std::f32::consts::FRAC_1_SQRT_2;
                    assert!(w <= side + 0.01, "{g}: {w} wider than {side}");
                }
            }
        }
    }

    /// Whether `p` is inside a filled rounded rect `rect` with corner radius `rad`.
    fn in_rounded(rect: Rect, rad: f32, p: Point) -> bool {
        if !rect.contains(p) {
            return false;
        }
        let rad = rad.min(rect.w * 0.5).min(rect.h * 0.5);
        let cx = p.x.clamp(rect.x + rad, (rect.right() - rad).max(rect.x + rad));
        let cy = p.y.clamp(rect.y + rad, (rect.bottom() - rad).max(rect.y + rad));
        (p.x - cx).powi(2) + (p.y - cy).powi(2) <= rad * rad
    }

    /// Whether any filled shape painted in `p` covers `pt`.
    fn filled(p: &[Painted], pt: Point) -> bool {
        p.iter().any(|q| matches!(q, Painted::Rect { rect, style, .. } if style.fill.a > 0.0 && in_rounded(*rect, style.radius, pt)))
    }

    #[test]
    fn the_codex_mark_is_a_cloud_with_the_prompt() {
        let k = mark_for(CODEX, None, None);
        assert_eq!((k.kind, k.shape), (MarkKind::Codex, Shape::Cloud));
        let p = frame_of(&k);
        let r = rect();
        // filled, no outline, and never the whole square: no fill is the square itself
        assert!(!p.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.border_width > 0.0)), "no outline: {p:?}");
        assert!(!p.iter().any(|q| matches!(q, Painted::Rect { rect, .. } if *rect == r)), "not the square: {p:?}");
        // a silhouette of several overlapping rounded lobes
        let lobes = p.iter().filter(|q| matches!(q, Painted::Rect { style, .. } if style.fill.a > 0.0 && style.radius > 0.0)).count();
        assert!(lobes >= 5, "lobes: {p:?}");
        // the centre and the middle of each side are inside, the four corners outside (not
        // a square), and the outline is scalloped: between two lobes on the diagonal the
        // edge comes in further than a circle's would (not a circle)
        let c = r.center();
        for pt in [c, Point::new(c.x, r.y + 1.0), Point::new(c.x, r.bottom() - 1.0), Point::new(r.x + 1.0, c.y), Point::new(r.right() - 1.0, c.y)] {
            assert!(filled(&p, pt), "{pt:?} inside: {p:?}");
        }
        for pt in [Point::new(r.x + 1.0, r.y + 1.0), Point::new(r.right() - 1.0, r.y + 1.0), Point::new(r.x + 1.0, r.bottom() - 1.0), Point::new(r.right() - 1.0, r.bottom() - 1.0)] {
            assert!(!filled(&p, pt), "{pt:?} outside: {p:?}");
        }
        // along each ray from the centre, how far the silhouette reaches
        let reach = |deg: f32| -> f32 {
            let (s, co) = deg.to_radians().sin_cos();
            let mut d = 0.0;
            while d < SIZE && filled(&p, Point::new(c.x + co * d, c.y + s * d)) {
                d += 0.05;
            }
            d
        };
        let reaches: Vec<f32> = (0..72).map(|i| reach(i as f32 * 5.0)).collect();
        let (lo, hi) = reaches.iter().fold((f32::MAX, 0.0f32), |(lo, hi), &d| (lo.min(d), hi.max(d)));
        assert!(hi - lo >= 0.5, "scallops: the reach varies by {} ({reaches:?})", hi - lo);
        // the reach rises and falls at least eight times around (the lobes)
        let peaks = (0..72).filter(|&i| reaches[i] > reaches[(i + 71) % 72] && reaches[i] >= reaches[(i + 1) % 72]).count();
        assert!(peaks >= 6, "lobes around the outline: {peaks} ({reaches:?})");
        // `>`: a stroke down to the right, then down to the left, meeting at its point, in the
        // left half; `_`: one level stroke right of it and lower; all in the ink
        let ink = Color::rgb(0xffffff);
        let lines: Vec<_> = p.iter().filter_map(|q| if let Painted::Line { p0, p1, color, .. } = q { Some((*p0, *p1, *color)) } else { None }).collect();
        assert!(lines.iter().all(|l| l.2 == ink), "{lines:?}");
        let chevron = lines.windows(2).find(|w| w[0].1 == w[1].0 && w[0].0.x < w[0].1.x && w[0].0.y < w[0].1.y && w[1].1.x < w[1].0.x && w[1].1.y > w[1].0.y);
        let chevron = chevron.unwrap_or_else(|| panic!("chevron: {lines:?}"));
        assert!(chevron[0].1.x <= c.x + 0.5, "the chevron's point left of centre: {lines:?}");
        let bar = lines.iter().find(|l| l.0.y == l.1.y && l.1.x > l.0.x).unwrap_or_else(|| panic!("bar: {lines:?}"));
        assert!(bar.0.x >= chevron[0].1.x - 0.5 && bar.0.y > chevron[0].1.y, "the bar right of the point and lower: {lines:?}");
        // every stroke inside the silhouette
        for l in &lines {
            assert!(filled(&p, l.0) && filled(&p, l.1), "stroke outside the cloud: {l:?}");
        }
    }

    #[test]
    fn the_codex_and_terminal_marks_differ_by_outline() {
        let x = frame_of(&mark_for(CODEX, None, None));
        let t = frame_of(&mark_for("term:codex", Some("Codex"), Some(("Codex", Some('X')))));
        let r = rect();
        // the terminal mark keeps its window: the square outline and the bar across its top
        assert!(t.iter().any(|q| matches!(q, Painted::Rect { rect, style, .. } if *rect == r && style.border_width > 0.0)), "{t:?}");
        let bar = |q: &Painted| matches!(q, Painted::Rect { rect, style, .. } if rect.y == r.y && rect.w >= r.w - 0.01 && rect.h < r.h * 0.5 && style.fill.a > 0.0);
        assert!(t.iter().any(bar), "{t:?}");
        // the Codex mark has neither: no outline, no bar, no straight top edge (along the
        // top row the silhouette covers far less than the full width)
        assert!(!x.iter().any(bar), "no title bar: {x:?}");
        assert!(!x.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.border_width > 0.0)), "no window frame: {x:?}");
        let top = (0..140).filter(|i| filled(&x, Point::new(r.x + (*i as f32 + 0.5) * 0.1, r.y + 0.5))).count() as f32 * 0.1;
        assert!(top < r.w * 0.5, "the top edge is {top} px of {}", r.w);
        // and the terminal mark's corners are painted where the cloud's are empty
        let corner = Point::new(r.x + 0.5, r.y + 0.5);
        assert!(t.iter().any(|q| matches!(q, Painted::Rect { rect, .. } if rect.contains(corner))) && !filled(&x, corner));
    }

    #[test]
    fn the_codex_colours_hold_in_every_theme() {
        let mut themes: Vec<UiTheme> = ferrum_syntax::Theme::BUILTIN_NAMES.iter().map(|n| UiTheme::new(ferrum_syntax::Theme::builtin(n).expect("built in"))).collect();
        themes.push(UiTheme::new(ferrum_syntax::Theme::from_json_str(HIGH_CONTRAST).expect("high contrast")));
        for th in &themes {
            let k = mark_for(CODEX, None, None);
            let p = painted(th, rect(), &k, CODEX);
            let (shapes, text) = colours(&p);
            // the mark's own colour, whatever the theme's participant colours; no letter
            assert!(text.is_empty(), "{text:?}");
            let fills = codex_fills(th);
            assert!(shapes.iter().all(|c| fills.contains(c) || *c == CODEX_INK), "{shapes:?}");
            assert!(shapes.contains(&CODEX_INK));
            for fill in fills {
                assert!(shapes.contains(&fill), "{fill:?} {shapes:?}");
                // the prompt on the cloud, and the cloud on the side bar and every row state
                assert!(contrast(CODEX_INK, fill) >= 3.0, "{fill:?}: {}", contrast(CODEX_INK, fill));
                for bg in [th.sidebar_bg, th.list_active_bg, th.list_inactive_bg, th.list_hover_bg] {
                    let bg = crate::theme::over(bg, th.sidebar_bg);
                    assert!(contrast(fill, bg) >= 3.0, "{fill:?} on {bg:?}: {}", contrast(fill, bg));
                }
            }
        }
    }

    fn rect() -> Rect {
        Rect::new(10.0, 20.0, SIZE, SIZE)
    }

    /// Everything [`paint`] draws for `k` except text, at `SIZE` and 1x.
    fn frame_of(k: &Mark) -> Vec<Painted> {
        let mut scene = Scene::new(Size::new(200.0, 200.0), 1.0);
        frame(&mut scene, rect(), k, Color::rgb(0x336699), Color::rgb(0xffffff), 1.0);
        scene.inspect()
    }
}
