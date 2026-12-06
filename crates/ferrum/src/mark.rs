//! The agent marks: the small shape beside every chat
//! row, the chat header, the picker's cards and the toasts of terminal chats, drawn by
//! Ferrum from scene primitives. The shape tells the kind and is a function of the kind
//! alone: only the two built-in agents are filled squares (`C`, `X`), a custom ACP agent is a
//! circle outline with the first letter or digit of its name, a terminal agent the outline
//! of a terminal window with a bar across its top and the prompt chevron, then `_` or its
//! `icon` (never `C` or `X`). Colour is a second cue only. No vendor artwork.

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
    Circle,
    TerminalWindow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub kind: MarkKind,
    pub shape: Shape,
    /// The letter in the shape; for a terminal agent the character after the chevron (`_`
    /// or its icon).
    pub glyph: char,
    /// The agent's name, revealed (`policy::reveal`) and never empty.
    pub name: String,
}

/// The shape of a kind. Nothing else (a name, an icon, a glyph) chooses the shape.
pub fn shape_of(kind: MarkKind) -> Shape {
    match kind {
        MarkKind::ClaudeCode | MarkKind::Codex => Shape::FilledSquare,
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

/// `fg`, or `th.text_strong` when `fg` would not reach 3:1 on `bg` (a theme without the
/// participant colours: the mark stays visible).
fn legible(th: &UiTheme, fg: Color, bg: Color) -> Color {
    if contrast(fg, bg) >= 3.0 || contrast(th.text_strong, bg) <= contrast(fg, bg) { fg } else { th.text_strong }
}

/// Paint `mark` in `r` (a square of `m.px(SIZE)` or larger), on the side bar's background.
/// The colour is the built-in agent's for a built-in mark and the custom agents' colour for
/// every other kind, so no other agent takes a built-in agent's colour either.
pub fn paint(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, r: Rect, mark: &Mark, agent: &str) {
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
        assert_eq!((x.kind, x.shape, x.glyph, x.name.as_str()), (MarkKind::Codex, Shape::FilledSquare, 'X', "Codex"));
        // nothing else is a filled square, whatever its id, name or icon
        let others = ["claude", "Claude-Code", "claude-code ", "codex-acp", "openai-codex", "gemini", "", "term:claude-code", "term:codex", "term:x"];
        for id in others {
            for name in [None, Some("Claude Code"), Some("Codex")] {
                for icon in icons() {
                    let k = mark_for(id, name, name.map(|n| (n, icon)));
                    assert_ne!(k.shape, Shape::FilledSquare, "{id:?} {name:?} {icon:?}");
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
