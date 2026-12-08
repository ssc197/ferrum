//! The agent marks: the small shape beside every chat
//! row, the chat header, the picker's cards and the toasts of terminal chats, drawn by
//! Ferrum from scene primitives. The shape tells the kind and is a function of the kind
//! drawings: Claude Code a brass rounded tile with the letter `C` cut out (plain text in a
//! plain shape), Codex a green hexagon with a generic `>_` prompt cut out of it. Neither is
//! a vendor's logo or an altered version of one; no vendor artwork, image or font is in the
//! tree. A custom ACP agent is a circle outline with the first letter or
//! digit of its name, a terminal agent the outline of a terminal window with a bar across
//! its top and the prompt chevron, then `_` or its `icon` (never `C` or `X`). Colour is a
//! second cue only.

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
    /// Claude Code's: a filled rounded tile with the letter `C` cut out of it.
    FilledSquare,
    /// Codex's: a flat-topped hexagon pointing left and right, solid, `>_` cut out of it.
    Hexagon,
    Circle,
    TerminalWindow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub kind: MarkKind,
    pub shape: Shape,
    /// The letter in the shape; for a terminal agent the character after the chevron (`_`
    /// or its icon). Claude Code's `C` is drawn on its tile; Codex's `X` is not drawn (its
    /// hexagon shows `>_`) but stays its dump-state `glyph` and the letter reserved for it.
    /// No terminal icon may be `C`, `c`, `X` or `x`.
    pub glyph: char,
    /// The agent's name, revealed (`policy::reveal`) and never empty.
    pub name: String,
}

/// The shape of a kind. Nothing else (a name, an icon, a glyph) chooses the shape.
pub fn shape_of(kind: MarkKind) -> Shape {
    match kind {
        MarkKind::ClaudeCode => Shape::FilledSquare,
        MarkKind::Codex => Shape::Hexagon,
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
            // if one reached this far (the settings refuse it): `C` is the letter on Claude
            // Code's tile, so a terminal agent showing `C` would borrow it; `X` is no longer
            // drawn (Codex shows `>_`) but stays reserved as Codex's dump-state glyph, which
            // keeps every built-in glyph unique.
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
        Shape::Hexagon => "hexagon",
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

/// The Codex hexagon's fill: green in every theme, the mark's own colour: the theme's own
/// green (`terminal.ansiGreen`), not `agent_colour` (participant 3 is blue in some themes),
/// or the strong text colour where that does not hold on every row state.
pub(crate) fn codex_fill(th: &UiTheme) -> Color {
    legible(th, th.term_green, &row_backgrounds(th))
}

/// The Claude Code tile's fill: the theme's Brass (`agent_colour`), or the strong text colour
/// where that does not hold on every row state.
pub(crate) fn claude_fill(th: &UiTheme) -> Color {
    legible(th, agent_colour(th, CLAUDE), &row_backgrounds(th))
}

/// What a mark sits on: the side bar, then a selected, an inactive selected and a hovered row
/// over it (opaque).
pub(crate) fn row_backgrounds(th: &UiTheme) -> [Color; 4] {
    [th.sidebar_bg, th.list_active_bg, th.list_inactive_bg, th.list_hover_bg].map(|c| crate::theme::over(c, th.sidebar_bg))
}

/// `fg` made opaque over `bgs[0]` (a translucent or transparent theme colour cannot hide the
/// mark), or the strong text colour when `fg` falls under 3:1 on any of `bgs` and the strong
/// colour does better there (a theme without the participant colours, or one whose colour
/// matches a row: the mark stays visible). The result is always opaque.
fn legible(th: &UiTheme, fg: Color, bgs: &[Color]) -> Color {
    let base = bgs[0];
    let fg = crate::theme::over(fg, base);
    let worst = |c: Color| bgs.iter().map(|b| contrast(c, *b)).fold(f32::MAX, f32::min);
    if worst(fg) >= 3.0 {
        return fg;
    }
    let strong = crate::theme::over(th.text_strong, base);
    if worst(strong) > worst(fg) { strong } else { fg }
}

/// Paint `mark` in `r` (a square of `m.px(SIZE)` or larger), on the side bar's background.
/// The colour is the theme's green for Codex's hexagon, Brass for Claude Code's tile, and the
/// custom agents' colour for every other kind, so no other agent takes a built-in agent's
/// colour either.
pub fn paint(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, mark: &Mark, _agent: &str) {
    let col = match mark.kind {
        MarkKind::ClaudeCode => claude_fill(th),
        MarkKind::Codex => codex_fill(th),
        MarkKind::Acp | MarkKind::Terminal => legible(th, th.participants[7], &row_backgrounds(th)),
    };
    // the letter on the tile is cut out of it in the side bar's colour; an outlined shape's
    // letter is in its colour
    let ink = if mark.shape == Shape::FilledSquare { legible(th, th.sidebar_bg, &[col]) } else { col };
    // the built-in shapes sit on whole pixels (`snap`); the letter is placed on that square
    let r = if matches!(mark.shape, Shape::FilledSquare | Shape::Hexagon) { snap(scene, r) } else { r };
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
/// [`frame`]) and for Codex's hexagon (no letter).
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
        Shape::TerminalWindow | Shape::Hexagon => None,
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
        Shape::FilledSquare => {
            let r = snap(scene, r);
            scene.fill_rounded(r, (r.w * 0.28).round(), col)
        }
        Shape::Hexagon => cells(scene, r, col, &hexagon_cells()),
        Shape::Circle => scene.border(r, lw, s * 0.5, col),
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

/// Codex's hexagon is drawn on a 14 x 14 grid of cells (14 px is the design size).
const GRID: i32 = 14;

/// The hexagon's rows: how far each row is inset from either side. Flat top and bottom rows
/// 8 cells wide, sides that step one cell every two rows, points two rows tall at the middle.
const HEX_INSETS: [i32; 14] = [3, 3, 2, 2, 1, 1, 0, 0, 1, 1, 2, 2, 3, 3];

/// The `>_` cut out of the hexagon: the chevron's left cell per row from row 3 (two cells a
/// row), then the bar `(x, y, w, h)`.
const CHEVRON: [i32; 7] = [4, 5, 6, 7, 6, 5, 4];
const CHEVRON_TOP: i32 = 3;
const PROMPT_BAR: (i32, i32, i32, i32) = (8, 9, 3, 2);

/// Whether cell `(x, y)` is part of the cut-out `>_`.
fn in_prompt(x: i32, y: i32) -> bool {
    let (bx, by, bw, bh) = PROMPT_BAR;
    let chevron = usize::try_from(y - CHEVRON_TOP).ok().and_then(|i| CHEVRON.get(i)).is_some_and(|&c| x == c || x == c + 1);
    chevron || (bx..bx + bw).contains(&x) && (by..by + bh).contains(&y)
}

/// The hexagon's filled cells as runs `(x, y, w, 1)`: each row between its insets, minus the
/// prompt, which is left unpainted so the row behind shows through.
fn hexagon_cells() -> Vec<(i32, i32, i32, i32)> {
    let mut runs = Vec::new();
    for (y, &inset) in (0..).zip(HEX_INSETS.iter()) {
        let mut x = inset;
        while x < GRID - inset {
            if in_prompt(x, y) {
                x += 1;
                continue;
            }
            let start = x;
            while x < GRID - inset && !in_prompt(x, y) {
                x += 1;
            }
            runs.push((start, y, x - start, 1));
        }
    }
    runs
}

/// Fill the cells `(x, y, w, h)` of the grid laid over the square `r`. Every edge falls on a
/// whole physical pixel at any scale, and the edges are rounded from the nearer side of the
/// grid so the drawing stays mirror-symmetric (at 14 px each cell is one pixel; at 18 px or
/// scale 1.5 some cells are a pixel wider than others).
fn cells(scene: &mut Scene, r: Rect, col: Color, list: &[(i32, i32, i32, i32)]) {
    let sc = scene.scale_factor();
    let sq = snap(scene, r);
    let (ox, oy, side) = ((sq.x * sc).round(), (sq.y * sc).round(), (sq.w * sc).round());
    let edge = |k: i32| -> f32 {
        let u = side / GRID as f32;
        if k * 2 <= GRID { (k as f32 * u).round() } else { side - ((GRID - k) as f32 * u).round() }
    };
    for &(x, y, w, h) in list {
        let (x0, x1, y0, y1) = (ox + edge(x), ox + edge(x + w), oy + edge(y), oy + edge(y + h));
        // under 14 physical px a cell can round to nothing: skip it rather than paint a
        // zero-size rect
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        scene.fill_rect(Rect::new(x0 / sc, y0 / sc, (x1 - x0) / sc, (y1 - y0) / sc), col);
    }
}

/// The largest square in `r`, centred on it, with every edge on a whole physical pixel.
fn snap(scene: &Scene, r: Rect) -> Rect {
    let sc = scene.scale_factor();
    let side = (r.w.min(r.h) * sc).round();
    let ox = (r.center().x * sc - side * 0.5).round();
    let oy = (r.center().y * sc - side * 0.5).round();
    Rect::new(ox / sc, oy / sc, side / sc, side / sc)
}

/// The debug-only mark sheet (`mark-sheet [theme]` in a script): every kind at `SIZE` and
/// 18 px, a terminal agent and a custom agent with no icon, `G` and `7`, on the side bar's
/// background, unselected and selected, each row with its label. `theme`: a built-in theme
/// name, `High Contrast` (VS Code's high-contrast colours, no Ferrum keys), or the window's.
#[cfg(debug_assertions)]
pub fn sheet(scene: &mut Scene, cx: &mut Cx, current: &UiTheme, m: &Metrics, size: ferrum_gfx::Size, theme: &str) {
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

/// VS Code's "Default High Contrast" colours the sheet needs (no `ferrum.*` keys, so the
/// participant colours fall back to the terminal's ANSI colours).
#[cfg(any(debug_assertions, test))]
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

    // at 10b794b1; the built-in marks are Claude Code's letter tile and Codex's hexagon
    // so the test pins those two shapes to the two ids
    #[test]
    fn builtin_agents_are_the_only_tile_and_hexagon() {
        let c = mark_for(CLAUDE, Some("Something else"), None);
        // The filled square with `C`, as at
        // 10b794b1
        assert_eq!((c.kind, c.shape, c.glyph, c.name.as_str()), (MarkKind::ClaudeCode, Shape::FilledSquare, 'C', "Claude Code"));
        let x = mark_for(CODEX, Some("Something else"), Some(("Other", Some('G'))));
        // Codex is a hexagon with `>_` cut out, no longer
        // the earlier, rejected Codex shape; kind, glyph and name stay
        assert_eq!((x.kind, x.shape, x.glyph, x.name.as_str()), (MarkKind::Codex, Shape::Hexagon, 'X', "Codex"));
        assert_ne!(x.shape, c.shape);
        // nothing else is a filled square or a hexagon, whatever its id, name or icon: it is a
        // circle or a terminal window
        let others = ["claude", "Claude-Code", "claude-code ", "codex-acp", "openai-codex", "gemini", "", "term:claude-code", "term:codex", "term:x", "term:C", "hexagon", "filledSquare"];
        for id in others {
            for name in [None, Some("Claude Code"), Some("Codex"), Some("Hexagon"), Some("C")] {
                for icon in icons() {
                    let k = mark_for(id, name, name.map(|n| (n, icon)));
                    assert_ne!(k.shape, Shape::FilledSquare, "{id:?} {name:?} {icon:?}");
                    assert_ne!(k.shape, Shape::Hexagon, "{id:?} {name:?} {icon:?}");
                    assert!(matches!(k.shape, Shape::Circle | Shape::TerminalWindow), "{id:?} {name:?} {icon:?}");
                    assert!(!matches!(k.kind, MarkKind::ClaudeCode | MarkKind::Codex), "{id:?} {name:?} {icon:?}");
                    assert!(!matches!(json(&k, None)["shape"].as_str(), Some("hexagon" | "filledSquare")), "{id:?} {name:?} {icon:?}");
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
        // a custom agent named like a built-in is still a circle, never a built-in's shape
        for name in ["Cx", "Claude Proxy", "Claude Code", "Codex", "X"] {
            let k = mark_for("my-agent", None, Some((name, None)));
            assert_eq!((k.kind, k.shape), (MarkKind::Acp, Shape::Circle), "{name}");
            // The built-in shapes are the filled
            // square (as at 10b794b1) and the hexagon
            assert_ne!(k.shape, Shape::FilledSquare, "{name}");
            assert_ne!(k.shape, Shape::Hexagon, "{name}");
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
                // The built-in shapes are the
                // filled square and the hexagon
                assert_ne!(k.shape, Shape::Hexagon, "{icon:?} {name}");
                assert_ne!(k.shape, Shape::FilledSquare, "{icon:?} {name}");
                assert_ne!(json(&k, None)["shape"], "hexagon", "{icon:?} {name}");
                assert_ne!(json(&k, None)["shape"], "filledSquare", "{icon:?} {name}");
                // `C` is the letter on Claude Code's tile; `X` stays reserved for Codex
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
        // "filledSquare" again, as at 10b794b1
        assert_eq!(j, serde_json::json!({"kind": "claudeCode", "shape": "filledSquare", "glyph": "C", "name": "Claude Code", "rect": [1.0, 2.0, 14.0, 14.0]}));
        assert_eq!(json(&mark_for(CODEX, None, None), None)["kind"], "codex");
        // Codex's shape is "hexagon"
        assert_eq!(json(&mark_for(CODEX, None, None), None)["shape"], "hexagon");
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
        // Restored from 10b794b1: a built-in
        // square at 3:1 or more keeps its colour, its letter cut out in the side bar's
        let c = mark_for(CLAUDE, None, None);
        let (shapes, text) = colours(&painted(&ok, rect(), &c, CLAUDE));
        assert_eq!((shapes, text), (vec![ok.participants[3]], vec![ok.sidebar_bg]));
        // under 3:1 the square turns strong, and the letter stays legible on it
        let dim = theme("#202020", "#F0F0F0", "#2A2A2A", "#A0A0C0");
        let (shapes, text) = colours(&painted(&dim, rect(), &c, CLAUDE));
        assert_eq!(shapes, vec![strong]);
        assert!(contrast(text[0], strong) >= 3.0, "{text:?}");
    }

    /// A dark theme with the given side bar, `ferrum.text.strong` `#F0F0F0`, and `extra`
    /// colour keys (`"key": "#rrggbb", ...`).
    fn theme_with(side: &str, extra: &str) -> UiTheme {
        let src = format!(
            r##"{{ "name": "T", "type": "dark", "colors": {{ "editor.background": "{side}", "sideBar.background": "{side}",
                "ferrum.text.strong": "#F0F0F0", {extra} }} }}"##
        );
        UiTheme::new(ferrum_syntax::Theme::from_json_str(&src).expect("theme"))
    }

    #[test]
    fn a_transparent_theme_colour_never_hides_a_builtin_mark() {
        // Alpha 0 green and participant 4 (their RGB has good contrast)
        let th = theme_with("#202020", r##""terminal.ansiGreen": "#7ED49100", "ferrum.collab.participant4": "#E5C07B00""##);
        for agent in [CODEX, CLAUDE] {
            let (shapes, _) = colours(&painted(&th, rect(), &mark_for(agent, None, None), agent));
            assert!(!shapes.is_empty(), "{agent}");
            for c in &shapes {
                assert_eq!(c.a, 1.0, "{agent}: {c:?} is opaque");
                assert!(contrast(*c, th.sidebar_bg) >= 3.0, "{agent}: {c:?} on the side bar: {}", contrast(*c, th.sidebar_bg));
            }
        }
    }

    #[test]
    fn the_codex_mark_falls_back_to_the_strong_text_colour() {
        // A green that is the side bar's own colour
        let strong = Color::rgb(0xF0F0F0);
        let th = theme_with("#202020", r##""terminal.ansiGreen": "#202020""##);
        let (shapes, text) = colours(&painted(&th, rect(), &mark_for(CODEX, None, None), CODEX));
        assert!(!shapes.is_empty() && shapes.iter().all(|c| *c == strong), "{shapes:?}");
        assert!(text.is_empty(), "{text:?}");
    }

    #[test]
    fn a_builtin_mark_colour_that_fails_on_a_row_state_falls_back() {
        // The theme's colour passes on the side bar but not on a selected row
        let strong = Color::rgb(0xF0F0F0);
        let sel = "#4A8A5A";
        let th = theme_with("#202020", &format!(r##""terminal.ansiGreen": "#7ED491", "ferrum.collab.participant4": "#7ED491", "list.activeSelectionBackground": "{sel}""##));
        let green = Color::rgb(0x7ED491);
        assert!(contrast(green, th.sidebar_bg) >= 3.0 && contrast(green, row_backgrounds(&th)[1]) < 3.0);
        assert!(row_backgrounds(&th).iter().all(|b| contrast(strong, *b) >= 3.0), "{:?}", row_backgrounds(&th));
        for agent in [CODEX, CLAUDE] {
            let (shapes, _) = colours(&painted(&th, rect(), &mark_for(agent, None, None), agent));
            assert!(!shapes.is_empty() && shapes.iter().all(|c| *c == strong), "{agent}: {shapes:?}");
        }
    }

    #[test]
    fn a_wide_letter_stays_inside_the_frame() {
        let th = UiTheme::new(ferrum_syntax::Theme::ferrum_forge());
        let r = rect();
        for g in ['W', 'M', '8'] {
            // The filled square's case is back,
            // as at 10b794b1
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
        // Claude Code's tile paints its `C`;
        // Codex's hexagon paints no letter
        let count = |k: &Mark| painted(&th, r, k, "x").iter().filter(|q| matches!(q, Painted::Text { .. })).count();
        assert_eq!(count(&mark_for(CLAUDE, None, None)), 1);
        assert_eq!(count(&mark_for(CODEX, None, None)), 0);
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

    /// The cells of the 14 x 14 grid of `r` that `p` covers at 1x (`[y][x]`).
    fn cells_of(p: &[Painted], r: Rect) -> [[bool; 14]; 14] {
        let mut g = [[false; 14]; 14];
        for (y, row) in g.iter_mut().enumerate() {
            for (x, c) in row.iter_mut().enumerate() {
                *c = filled(p, Point::new(r.x + x as f32 + 0.5, r.y + y as f32 + 0.5));
            }
        }
        g
    }

    /// A cell map for a failure message: `#` filled, `.` empty.
    fn map(g: &[[bool; 14]; 14]) -> String {
        g.iter().map(|row| row.iter().map(|&c| if c { '#' } else { '.' }).collect::<String>()).collect::<Vec<_>>().join("\n")
    }

    /// The first and last filled cell of each row (the outline), `None` for an empty row.
    fn extents(g: &[[bool; 14]; 14]) -> Vec<Option<(usize, usize)>> {
        g.iter().map(|row| Some((row.iter().position(|&c| c)?, row.iter().rposition(|&c| c)?))).collect()
    }

    // replaces the earlier Codex shape test
    #[test]
    fn the_codex_mark_is_a_hexagon_with_the_prompt() {
        let k = mark_for(CODEX, None, None);
        assert_eq!((k.kind, k.shape), (MarkKind::Codex, Shape::Hexagon));
        let p = frame_of(&k);
        let r = rect();
        // solid fill in one colour: no outline, no stroke, no letter, never the whole square
        assert!(!p.is_empty());
        assert!(p.iter().all(|q| matches!(q, Painted::Rect { style, .. } if style.border_width == 0.0 && style.fill == Color::rgb(0x336699))), "{p:?}");
        assert!(!p.iter().any(|q| matches!(q, Painted::Rect { rect, .. } if *rect == r)), "not the square: {p:?}");
        let g = cells_of(&p, r);
        let m = map(&g);
        let ext = extents(&g);
        assert!(ext.iter().all(Option::is_some), "every row painted:\n{m}");
        let ext: Vec<(usize, usize)> = ext.into_iter().flatten().collect();
        // left-right symmetric outline
        assert!(ext.iter().all(|&(a, b)| a == 13 - b), "symmetric:\n{m}");
        let width = |y: usize| ext[y].1 - ext[y].0 + 1;
        // the widest rows in the middle reach both edges (the two points); top and bottom
        // rows are narrower and flat (one unbroken run)
        assert_eq!((width(6), width(7)), (14, 14), "\n{m}");
        for y in [0, 13] {
            assert!(width(y) <= 9 && width(y) >= 6, "row {y}: {}\n{m}", width(y));
            assert!(g[y][ext[y].0..=ext[y].1].iter().all(|&c| c), "flat edge row {y}\n{m}");
        }
        // straight slanted sides: the outline widens by at most a cell per row to the
        // middle and narrows after, and the points are short (no straight vertical side)
        for y in 1..14 {
            let (a, b) = (ext[y - 1].0 as i32, ext[y].0 as i32);
            if y <= 6 {
                assert!(b <= a && a - b <= 1, "row {y}\n{m}");
            } else if y >= 8 {
                assert!(b >= a && b - a <= 1, "row {y}\n{m}");
            }
        }
        assert!((0..14).filter(|&y| g[y][0]).count() <= 2, "point, not a side:\n{m}");
        // the four corners empty: not a square, not a rounded tile
        for (x, y) in [(0, 0), (13, 0), (0, 13), (13, 13), (1, 1), (12, 1), (1, 12), (12, 12)] {
            assert!(!g[y][x], "corner ({x}, {y})\n{m}");
        }
        // not a circle either: the top edge is a long flat run, which a circle's is not
        assert!(width(0) >= 6, "\n{m}");
        // `>_` cut out: the holes inside the outline
        let holes: Vec<(usize, usize)> = (0..14).flat_map(|y| (ext[y].0..=ext[y].1).filter(move |&x| !g[y][x]).map(move |x| (x, y))).collect();
        assert!(!holes.is_empty(), "\n{m}");
        // every hole has paint on its left and its right in its row (inside, not a notch)
        assert!(holes.iter().all(|&(x, y)| x > ext[y].0 && x < ext[y].1), "\n{m}");
        // the chevron: each row's first run of holes, two cells whose position moves right to
        // a point and back
        let chevron: Vec<(usize, Vec<usize>)> = (0..14)
            .filter_map(|y| {
                let first = holes.iter().find(|h| h.1 == y)?.0;
                Some((y, (first..14).take_while(|&x| holes.contains(&(x, y))).collect::<Vec<_>>()))
            })
            .take_while(|(_, xs)| xs[0] < 8)
            .collect();
        assert!(chevron.len() >= 7, "chevron rows: {chevron:?}\n{m}");
        let lefts: Vec<usize> = chevron.iter().map(|(_, xs)| xs[0]).collect();
        let tip = lefts.iter().enumerate().max_by_key(|(_, x)| **x).map(|(i, _)| i).unwrap();
        assert!(tip > 0 && tip < lefts.len() - 1, "a point in the middle: {lefts:?}");
        assert!(lefts[..=tip].windows(2).all(|w| w[1] == w[0] + 1) && lefts[tip..].windows(2).all(|w| w[1] + 1 == w[0] || w[1] == w[0]), "{lefts:?}\n{m}");
        assert!(chevron.iter().all(|(_, xs)| xs.len() == 2 && xs[1] == xs[0] + 1), "two cells wide: {chevron:?}\n{m}");
        // the bar: at least 3 x 1 holes from under the point rightwards, below it
        let (tip_y, tip_x) = (chevron[tip].0, lefts[tip] + 1);
        let bar: Vec<&(usize, usize)> = holes.iter().filter(|h| h.0 >= tip_x && h.1 > tip_y && !chevron.iter().any(|(y, xs)| *y == h.1 && xs.contains(&h.0))).collect();
        let bar_row = bar.iter().map(|h| h.1).min().expect("a bar");
        assert!(bar.iter().filter(|h| h.1 == bar_row).count() >= 3, "bar: {bar:?}\n{m}");
        // nothing but the chevron and the bar is cut out
        assert_eq!(holes.len(), chevron.iter().map(|(_, xs)| xs.len()).sum::<usize>() + bar.len(), "\n{m}");
    }

    // replaces the earlier Codex shape's `the_codex_and_terminal_marks_differ_by_outline`
    // the same question for the hexagon
    #[test]
    fn the_codex_and_terminal_marks_differ_by_outline() {
        let x = frame_of(&mark_for(CODEX, None, None));
        let t = frame_of(&mark_for("term:codex", Some("Codex"), Some(("Codex", Some('X')))));
        let r = rect();
        // the terminal mark keeps its window: the square outline and the bar across its top
        assert!(t.iter().any(|q| matches!(q, Painted::Rect { rect, style, .. } if *rect == r && style.border_width > 0.0)), "{t:?}");
        let bar = |q: &Painted| matches!(q, Painted::Rect { rect, style, .. } if rect.y == r.y && rect.w >= r.w - 0.01 && rect.h < r.h * 0.5 && style.fill.a > 0.0);
        assert!(t.iter().any(bar), "{t:?}");
        // the Codex mark has neither: no outline, no bar, solid fill only
        assert!(!x.iter().any(bar), "no title bar: {x:?}");
        assert!(!x.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.border_width > 0.0)), "no window frame: {x:?}");
        assert!(x.iter().all(|q| matches!(q, Painted::Rect { style, .. } if style.fill.a > 0.0)), "solid: {x:?}");
        let g = cells_of(&x, r);
        // no straight full-height vertical side: no column is painted in more than half the rows
        // at the outline, and the top row covers well under the full width
        for col in [0, 13] {
            assert!((0..14).filter(|&y| g[y][col]).count() <= 2, "column {col}\n{}", map(&g));
        }
        assert!((0..14).filter(|&c| g[0][c]).count() < 10, "\n{}", map(&g));
        // and the terminal mark's corners are painted where the hexagon's are empty
        let corner = Point::new(r.x + 0.5, r.y + 0.5);
        assert!(t.iter().any(|q| matches!(q, Painted::Rect { rect, .. } if rect.contains(corner))) && !filled(&x, corner));
    }

    // Replaces the earlier shape's outline test: the
    // tile against a custom agent's circle and a terminal window
    #[test]
    fn the_tile_differs_from_a_custom_agent_and_a_terminal_mark_by_outline() {
        let c = frame_of(&mark_for(CLAUDE, None, None));
        let r = rect();
        let bar = |q: &Painted| matches!(q, Painted::Rect { rect, style, .. } if rect.y == r.y && rect.w >= r.w - 0.01 && rect.h < r.h * 0.5 && style.fill.a > 0.0);
        // the tile: one solid rounded square, no frame, no bar
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(matches!(&c[0], Painted::Rect { rect, style, .. } if *rect == r && style.fill.a > 0.0 && style.border_width == 0.0 && style.radius > 0.0), "{c:?}");
        assert!(!c.iter().any(bar), "{c:?}");
        // a custom agent named Claude Code: an outline, no fill
        let o = frame_of(&mark_for("acp", None, Some(("Claude Code", None))));
        assert!(o.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.border_width > 0.0)), "{o:?}");
        assert!(!o.iter().any(|q| matches!(q, Painted::Rect { style, .. } if style.fill.a > 0.0)), "{o:?}");
        // a terminal agent named Claude Code: the frame and the bar
        let t = frame_of(&mark_for("term:claude", Some("Claude Code"), Some(("Claude Code", Some('C')))));
        assert!(t.iter().any(|q| matches!(q, Painted::Rect { rect, style, .. } if *rect == r && style.border_width > 0.0)), "{t:?}");
        assert!(t.iter().any(bar), "{t:?}");
        // the centre: filled on the tile, empty inside the circle (bar the letter, not drawn
        // by `frame`) and inside the window's body
        let centre = r.center();
        assert!(filled(&c, centre) && !filled(&o, centre) && !filled(&t, centre));
    }

    /// Every theme the marks are checked in: the built-in ones (`BUILTIN_NAMES`: Ferrum Forge,
    /// Light, Oxide and Dark) and High Contrast.
    fn all_themes() -> Vec<UiTheme> {
        let mut themes: Vec<UiTheme> = ferrum_syntax::Theme::BUILTIN_NAMES.iter().map(|n| UiTheme::new(ferrum_syntax::Theme::builtin(n).expect("built in"))).collect();
        themes.push(UiTheme::new(ferrum_syntax::Theme::from_json_str(HIGH_CONTRAST).expect("high contrast")));
        themes
    }

    // replaces the earlier Codex colour test: one fill now (Ferrum's green
    // for Codex, no longer the earlier two-colour pair), and the prompt is the row showing
    // through, so each pair is the fill against a row
    #[test]
    fn the_codex_colours_hold_in_every_theme() {
        for th in &all_themes() {
            let k = mark_for(CODEX, None, None);
            let p = painted(th, rect(), &k, CODEX);
            let (shapes, text) = colours(&p);
            // the theme's own green (`terminal.ansiGreen`), unless that fails on the side bar;
            // no letter
            assert!(text.is_empty(), "{text:?}");
            let fill = codex_fill(th);
            if contrast(th.term_green, th.sidebar_bg) >= 3.0 {
                assert_eq!(fill, th.term_green, "{}", th.name);
            }
            assert!(!shapes.is_empty() && shapes.iter().all(|c| *c == fill), "{shapes:?}");
            // the prompt is cut out: nothing is painted in its cells, the row shows through
            let g = cells_of(&p, rect());
            assert!((0..14).any(|y| (1..13).any(|x| !g[y][x] && g[y][x - 1] && g[y][(x + 1)..].iter().any(|&c| c))), "\n{}", map(&g));
            for bg in row_backgrounds(th) {
                // the hexagon on the row, and the row (the `>_`) inside the hexagon
                assert!(contrast(fill, bg) >= 3.0, "{} {fill:?} on {bg:?}: {}", th.name, contrast(fill, bg));
                assert!(contrast(bg, fill) >= 3.0, "{} prompt {bg:?} in {fill:?}: {}", th.name, contrast(bg, fill));
            }
        }
    }

    /// The hue of `c` in degrees and its saturation (HSV).
    fn hue_sat(c: Color) -> (f32, f32) {
        let (max, min) = (c.r.max(c.g).max(c.b), c.r.min(c.g).min(c.b));
        let d = max - min;
        let h = if d == 0.0 {
            0.0
        } else if max == c.r {
            60.0 * ((c.g - c.b) / d).rem_euclid(6.0)
        } else if max == c.g {
            60.0 * ((c.b - c.r) / d + 2.0)
        } else {
            60.0 * ((c.r - c.g) / d + 4.0)
        };
        (h, if max == 0.0 { 0.0 } else { d / max })
    }

    #[test]
    fn the_codex_mark_is_green_in_every_theme() {
        for th in &all_themes() {
            let fill = codex_fill(th);
            let (h, s) = hue_sat(fill);
            assert!((75.0..=165.0).contains(&h) && s >= 0.25, "{}: {fill:?} hue {h} saturation {s}", th.name);
            // what is painted is that colour
            let (shapes, _) = colours(&painted(th, rect(), &mark_for(CODEX, None, None), CODEX));
            assert!(!shapes.is_empty() && shapes.iter().all(|c| *c == fill), "{}: {shapes:?}", th.name);
        }
    }

    // The tile's fill on every row state, and
    // its cut-out letter on the tile
    #[test]
    fn the_claude_code_colours_hold_in_every_theme() {
        for th in &all_themes() {
            let k = mark_for(CLAUDE, None, None);
            let (shapes, text) = colours(&painted(th, rect(), &k, CLAUDE));
            let fill = claude_fill(th);
            assert_eq!(shapes, vec![fill], "{}", th.name);
            // the theme's Claude Code colour (Brass), unless that fails on a row state
            if row_backgrounds(th).iter().all(|b| contrast(agent_colour(th, CLAUDE), *b) >= 3.0) {
                assert_eq!(fill, agent_colour(th, CLAUDE));
            }
            for bg in row_backgrounds(th) {
                assert!(contrast(fill, bg) >= 3.0, "{} {fill:?} on {bg:?}: {}", th.name, contrast(fill, bg));
            }
            // the letter, in the side bar's colour, on the tile
            assert_eq!(text.len(), 1, "{}", th.name);
            assert!(contrast(text[0], fill) >= 3.0, "{} letter {:?} on {fill:?}: {}", th.name, text[0], contrast(text[0], fill));
        }
    }

    #[test]
    fn the_builtin_marks_sit_on_whole_pixels() {
        // The tile and the hexagon, at 12 to 20
        // px (and the zoom sizes 15.4, 16.8), scales 1 to 3, from a rect off the pixel grid
        for k in [mark_for(CLAUDE, None, None), mark_for(CODEX, None, None)] {
            for side in [12.0, 13.0, SIZE, 15.0, 15.4, 16.0, 16.8, 17.0, 18.0, 19.0, 20.0] {
                for scale in [1.0f32, 1.25, 1.5, 1.75, 2.0, 3.0] {
                    let r = Rect::new(10.3, 20.6, side, side);
                    let mut scene = Scene::new(Size::new(200.0, 200.0), scale);
                    frame(&mut scene, r, &k, Color::rgb(0x336699), Color::rgb(0xffffff), 1.0);
                    let p = scene.inspect();
                    let whole = |v: f32| ((v * scale) - (v * scale).round()).abs() < 1e-3;
                    let mut px: Vec<(i32, i32, i32, i32)> = Vec::new();
                    for q in &p {
                        let Painted::Rect { rect, .. } = q else { panic!("{q:?}") };
                        assert!(whole(rect.x) && whole(rect.y) && whole(rect.right()) && whole(rect.bottom()), "{k:?} {side} {scale}: {rect:?}");
                        let f = |v: f32| (v * scale).round() as i32;
                        px.push((f(rect.x), f(rect.y), f(rect.right()), f(rect.bottom())));
                    }
                    // the drawing's box: its physical extent, centred on `r` within a pixel
                    let (x0, y0) = (px.iter().map(|q| q.0).min().unwrap(), px.iter().map(|q| q.1).min().unwrap());
                    let (x1, y1) = (px.iter().map(|q| q.2).max().unwrap(), px.iter().map(|q| q.3).max().unwrap());
                    let c = r.center();
                    assert!(((x0 + x1) as f32 * 0.5 - c.x * scale).abs() <= 0.5 + 1e-3, "{k:?} {side} {scale}: {x0}..{x1}");
                    assert!(((y0 + y1) as f32 * 0.5 - c.y * scale).abs() <= 0.5 + 1e-3, "{k:?} {side} {scale}: {y0}..{y1}");
                    // the box is the size asked for, in whole pixels
                    assert_eq!((x1 - x0, y1 - y0), ((side * scale).round() as i32, (side * scale).round() as i32), "{k:?} {side} {scale}");
                    // the outline mirrored left-right in each row (the hexagon's prompt is not
                    // symmetric, so its outline only; the tile is one rect)
                    let cov = |x: i32, y: i32| px.iter().any(|q| x >= q.0 && x < q.2 && y >= q.1 && y < q.3);
                    for y in y0..y1 {
                        let first = (x0..x1).find(|&x| cov(x, y));
                        let last = (x0..x1).rev().find(|&x| cov(x, y));
                        assert_eq!(first.map(|f| f - x0), last.map(|l| x1 - 1 - l), "{k:?} {side} {scale}: row {y}");
                    }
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
