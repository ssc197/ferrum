//! One terminal session with everything needed to paint it and feed it input, wherever it is
//! shown: the integrated terminal panel paints one [`Surface`] per tab, and a chat whose body
//! is a terminal (terminal agents) paints one too.
//!
//! The code here moved out of the panel (`mod.rs`, `input.rs`) without a change of behaviour:
//! the grid, the cursor and the scrollbar, the resize debounce, keys, the pointer (selection,
//! mouse reporting, links, the wheel), copy and paste, and the answers of a remote terminal.
//! The rules it keeps:
//!
//! * Pasted and sent text goes through `HostTerminal::paste`: bracketed when the program
//!   asked for it, with ESC removed inside the brackets so the text cannot end them early.
//! * A link opens only through [`super::input::open_uri`] (`http` / `https`, checked by
//!   `validate_url`); anything else is refused with a notice. The emulator itself drops OSC 8
//!   targets other than `http`, `https` and `mailto`.
//! * A program's clipboard write (OSC 52) is refused; the host says so once per window with
//!   [`clipboard_blocked`], never with what the program sent.
//! * The host tells the session whether it is looked at ([`Surface::set_visibility`]): output
//!   of a surface that is not shown wakes nothing.
//! * A resize is debounced while the size keeps changing ([`Surface::fit`]); the host owns the
//!   timer.

use super::grid::{self, GridStyle, RowCache, col, edge};
use super::input::{link_text, open_uri};
use super::{Ask, CursorStyleSetting, TermSettings, powerline, read_settings};
use crate::host::term::{Answer, HostTermEvent, HostTerminal};
use crate::menu::MenuEntry;
use crate::notify::Level;
use crate::statusbar::StatusItem;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar};
use ferrum_gfx::{Color, Cx, Event, FontId, FontSpec, Key, Modifiers, MouseButton, Point, Rect, Scene};
use ferrum_term::{CursorShape, MouseEvent, MouseKind, Palette, RenderBuf, SearchMatch, SelectionKind, TermKey, TermMods, Visibility};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub(crate) const RESIZE_DEBOUNCE: Duration = Duration::from_millis(70);

/// One terminal session with everything needed to paint it and feed it input, wherever it is shown.
pub struct Surface {
    pub term: HostTerminal,
    pub buf: RenderBuf,
    pub(crate) rows: Vec<RowCache>,
    /// Asynchronous queries in flight (remote terminals): request id -> purpose.
    pub(crate) asks: HashMap<u64, Ask>,
    /// The last selected text a remote terminal reported (dump-state).
    pub(crate) last_selection: Option<String>,
    /// Grid size last sent to the pty (the host sets the size it started the session with).
    pub(crate) dims: (u16, u16),
    pub(crate) pending: Option<((u16, u16), Instant)>,
    pub(crate) last_resize: Instant,
    pub(crate) wakes_seen: u64,
    pub(crate) selecting: bool,
    /// Button whose press was reported to the application (so its release is too).
    pub(crate) reported: Option<ferrum_term::MouseButton>,
    pub(crate) wheel_accum: f32,
    pub(crate) find_match: Option<SearchMatch>,
    /// The find match is painted (the host's find bar is open).
    pub(crate) show_find: bool,
    /// The program ended (the host keeps how): no input reaches it and no cursor is drawn.
    pub(crate) exited: bool,
    /// A chat's surface: every paste and every sent text, bracketed or not, loses ESC,
    /// the C1 controls and the bidirectional and invisible characters ([`strip_paste`]) before
    /// it is sent, so a hostile clipboard cannot send what an agent's interface reads as keys.
    /// The panel's surface leaves this off and keeps its paste as it was.
    pub strict_paste: bool,
    /// A Ctrl+hover link target is in the status bar (`terminal.link`).
    pub(crate) link_shown: bool,
    /// The web address under the pointer: (row, first and last column, its cells on screen, and
    /// whether the program reads the mouse, so opening needs Shift too).
    link_hover: Option<(Vec<Part>, Rect, bool)>,
    /// The links on the screen as of this generation of `buf`: web addresses, a program's own.
    links: (u64, Vec<Vec<Part>>, Vec<Part>),
    /// The Ctrl+C held down copied: its repeats do not stop the program.
    copied_key: bool,
    pub(crate) scrollbar: Scrollbar,
    /// Powerline separator images.
    seps: powerline::Cache,
}

/// How surfaces are drawn: the font, the grid style, the cursor and selection colours and the
/// terminal settings.
#[derive(Clone)]
pub struct SurfaceStyle {
    pub(crate) font: FontId,
    pub(crate) grid: GridStyle,
    pub(crate) cursor_color: Color,
    pub(crate) cursor_fg: Color,
    pub(crate) selection_color: Color,
    pub(crate) match_color: Color,
    pub(crate) settings: TermSettings,
}

/// Where a surface was painted: its rect, the cell grid, the scrollbar track and the cell size.
#[derive(Clone, Copy, Debug, Default)]
pub struct SurfaceGeo {
    pub rect: Rect,
    pub grid: Rect,
    pub track: Rect,
    pub cw: f32,
    pub ch: f32,
}

/// A [`SurfaceStyle`] kept up to date: the settings are read again at most every 300 ms, the
/// theme when its name changes; `grid.epoch` moves whenever a cached row must be rebuilt.
pub(crate) struct StyleCache {
    pub style: SurfaceStyle,
    settings_at: Option<Instant>,
    theme_name: String,
}

impl StyleCache {
    pub fn new() -> StyleCache {
        StyleCache {
            style: SurfaceStyle {
                font: FontId::MONO,
                grid: GridStyle { font: FontId::MONO, size: 14.0, cw: 8.0, ch: 17.0, pal: Palette::default(), epoch: 1 },
                cursor_color: Color::WHITE,
                cursor_fg: Color::BLACK,
                selection_color: Color::TRANSPARENT,
                match_color: Color::TRANSPARENT,
                settings: TermSettings {
                    font_size: 14.0,
                    family: String::new(),
                    scrollback: 1000,
                    cursor_style: CursorStyleSetting::Block,
                    blink: false,
                    copy_on_select: false,
                    ctrl_copy_paste: false,
                },
            },
            settings_at: None,
            theme_name: String::new(),
        }
    }

    /// Bring the style up to date. Returns true when the theme changed: the host gives every
    /// session the new palette (`HostTerminal::set_palette`).
    pub fn update(&mut self, wb: &Workbench, cx: &mut Cx) -> bool {
        let now = Instant::now();
        let mut changed = false;
        let mut theme_changed = false;
        if self.settings_at.is_none_or(|t| now.duration_since(t) > Duration::from_millis(300)) {
            let s = read_settings(wb);
            if s != self.style.settings || self.settings_at.is_none() {
                if s.family != self.style.settings.family || self.settings_at.is_none() {
                    self.style.font = if s.family.is_empty() {
                        FontId::MONO
                    } else {
                        cx.text().font(&FontSpec::new(s.family.clone()))
                    };
                }
                self.style.settings = s;
                changed = true;
            }
            self.settings_at = Some(now);
        }
        if self.theme_name != wb.theme.name {
            self.theme_name = wb.theme.name.clone();
            let t = crate::theme::load_theme(&wb.theme.name);
            let mut ansi = [[0u8; 4]; 16];
            for (i, a) in ansi.iter_mut().enumerate() {
                *a = t.ansi(i);
            }
            let fg = t.color("terminal.foreground").unwrap_or([204, 204, 204, 255]);
            let bg = t.color("terminal.background").unwrap_or([24, 24, 24, 255]);
            self.style.grid.pal = Palette { ansi, fg, bg };
            self.style.cursor_color = col(t.color("terminalCursor.foreground").unwrap_or(fg));
            self.style.cursor_fg = col(t.color("terminalCursor.background").unwrap_or(bg));
            self.style.selection_color = t.color("terminal.selectionBackground").map(col).unwrap_or(wb.theme.selection);
            self.style.match_color = t.color("terminal.findMatchHighlightBackground").map(col).unwrap_or(wb.theme.find_match_highlight);
            theme_changed = true;
            changed = true;
        }
        // Half pixels are kept (the default is 13.5), like the editor font.
        let size = crate::workbench::editor_font_px(self.style.settings.font_size, wb.m.zoom);
        let mm = cx.text().monospace_metrics(self.style.font, size);
        let ch = mm.line_height.max((size * 1.15).round());
        let (font, cw) = (self.style.font, mm.advance);
        if font != self.style.grid.font || size != self.style.grid.size || cw != self.style.grid.cw || ch != self.style.grid.ch {
            self.style.grid.font = font;
            self.style.grid.size = size;
            self.style.grid.cw = cw;
            self.style.grid.ch = ch;
            changed = true;
        }
        if changed {
            self.style.grid.epoch += 1;
        }
        theme_changed
    }
}

/// The terminal style of this window now (a surface host that keeps no [`StyleCache`]).
pub fn style_of(wb: &Workbench, cx: &mut Cx) -> SurfaceStyle {
    let mut c = StyleCache::new();
    c.update(wb, cx);
    c.style
}

/// A program asked to set the clipboard (OSC 52), which is refused: say so once per window
/// (`notified`), never with what it sent.
pub(crate) fn clipboard_blocked(wb: &mut Workbench, notified: &mut bool) {
    if !*notified {
        *notified = true;
        wb.notify(
            Level::Info,
            "A program in the terminal tried to set the clipboard (OSC 52). This is disabled for safety.",
        );
    }
}

/// `text` as a chat's paste sends it: everything that is a control character
/// except tab, line feed and carriage return is removed (ESC, so a pasted sequence cannot
/// start; the C0 controls and DEL, which are keys; the C1 controls U+0080 to U+009F, which a
/// terminal may read as the same sequences), and so is every character `policy::reveal` calls
/// hidden (bidirectional controls, zero-width and filler characters, separators, variation
/// selectors, tags). Removed, not shown: a paste is no place for an escape written out.
pub fn strip_paste(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            if matches!(c, '\t' | '\n' | '\r') {
                return true;
            }
            let mut buf = [0u8; 4];
            let one: &str = c.encode_utf8(&mut buf);
            ferrum_agent::policy::reveal(one) == one
        })
        .collect()
}

/// Encode a key press for the shell. Returns false when the key has no encoding.
fn send_key(term: &HostTerminal, key: Key, mods: Modifiers, text: Option<&str>) -> bool {
    if mods.meta {
        return false;
    }
    if let Some(t) = text
        && !t.is_empty()
        && !mods.ctrl
        && !mods.alt
    {
        term.scroll_to_bottom();
        term.write(t.as_bytes());
        return true;
    }
    let tm = TermMods { shift: mods.shift, ctrl: mods.ctrl, alt: mods.alt };
    let tk = match key {
        Key::Char(c) => {
            let c = if mods.shift && mods.alt && c.is_ascii_lowercase() { c.to_ascii_uppercase() } else { c };
            TermKey::Char(c)
        }
        Key::Space => TermKey::Char(' '),
        Key::Enter => TermKey::Enter,
        Key::Tab => TermKey::Tab,
        Key::Backspace => TermKey::Backspace,
        Key::Escape => TermKey::Escape,
        Key::Up => TermKey::Up,
        Key::Down => TermKey::Down,
        Key::Left => TermKey::Left,
        Key::Right => TermKey::Right,
        Key::Home => TermKey::Home,
        Key::End => TermKey::End,
        Key::PageUp => TermKey::PageUp,
        Key::PageDown => TermKey::PageDown,
        Key::Insert => TermKey::Insert,
        Key::Delete => TermKey::Delete,
        Key::F(n) => TermKey::F(n),
        _ => return false,
    };
    term.key_input(tk, tm)
}

fn term_button(b: MouseButton) -> Option<ferrum_term::MouseButton> {
    match b {
        MouseButton::Left => Some(ferrum_term::MouseButton::Left),
        MouseButton::Middle => Some(ferrum_term::MouseButton::Middle),
        MouseButton::Right => Some(ferrum_term::MouseButton::Right),
        _ => None,
    }
}

/// One row's part of a link: the row, its first and last column.
type Part = (usize, usize, usize);

/// The web addresses on the screen, each with its part on every row it wraps over, by the rules a
/// Ctrl+click finds one with (`Terminal::link_info_at`): only what that click would open.
fn urls(buf: &RenderBuf) -> Vec<Vec<Part>> {
    use ferrum_term::CellFlags;
    let mut out = Vec::new();
    let mut word: Vec<(usize, usize, char)> = Vec::new();
    let mut end = |word: &mut Vec<(usize, usize, char)>| {
        let lead = word.iter().take_while(|w| "([<'\"".contains(w.2)).count();
        let tail = word.iter().rev().take_while(|w| ".,;:!?)]}>'\"".contains(w.2)).count();
        if lead + tail < word.len() {
            let w = &word[lead..word.len() - tail];
            // (most words are no address: look for its start before the text is built)
            if matches!(w[0].2, 'h' | 'H') && w.iter().any(|c| c.2 == ':') && ferrum_platform::open::validate_url(&w.iter().map(|c| c.2).collect::<String>()).is_ok() {
                let mut parts: Vec<Part> = Vec::new();
                for &(r, c, _) in w {
                    match parts.last_mut() {
                        Some(p) if p.0 == r => p.2 = c,
                        _ => parts.push((r, c, c)),
                    }
                }
                out.push(parts);
            }
        }
        word.clear();
    };
    for r in 0..buf.rows {
        for (c, cell) in buf.row(r).iter().enumerate() {
            if cell.flags.contains(CellFlags::WIDE_SPACER) {
                continue;
            }
            // (a cell of a program's own link opens that link's address, not the text shown)
            if cell.flags.contains(CellFlags::LINK) || cell.ch.is_whitespace() || cell.ch == '\0' {
                end(&mut word);
            } else {
                word.push((r, c, cell.ch));
            }
        }
        if !buf.row(r).last().is_some_and(|c| c.flags.contains(CellFlags::WRAPLINE)) {
            end(&mut word);
        }
    }
    end(&mut word);
    out
}

/// The cells of the links a program made itself (their address is not on the screen).
fn own_links(buf: &RenderBuf) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    for r in 0..buf.rows {
        for (c, cell) in buf.row(r).iter().enumerate().filter(|(_, c)| c.flags.contains(ferrum_term::CellFlags::LINK)) {
            // (a program that underlines its link has its own line)
            if cell.flags.intersects(ferrum_term::CellFlags::ANY_UNDERLINE) {
                continue;
            }
            match out.last_mut() {
                Some(p) if p.0 == r && p.2 + 1 == c => p.2 = c,
                _ => out.push((r, c, c)),
            }
        }
    }
    out
}

/// The web address at a cell of the screen.
fn url_at(urls: &[Vec<Part>], row: usize, col: usize) -> Option<&Vec<Part>> {
    urls.iter().find(|u| u.iter().any(|&(r, a, b)| r == row && (a..=b).contains(&col)))
}

fn tmods(m: Modifiers) -> TermMods {
    TermMods { shift: m.shift, ctrl: m.ctrl, alt: m.alt }
}

impl Surface {
    /// A surface for `term`; the host sets [`Surface::dims`] to the size it started it with.
    pub fn new(term: HostTerminal) -> Surface {
        Surface {
            term,
            buf: RenderBuf::new(),
            rows: Vec::new(),
            asks: HashMap::new(),
            last_selection: None,
            dims: (0, 0),
            pending: None,
            last_resize: Instant::now(),
            wakes_seen: 0,
            selecting: false,
            reported: None,
            wheel_accum: 0.0,
            find_match: None,
            show_find: false,
            exited: false,
            strict_paste: false,
            link_shown: false,
            link_hover: None,
            links: Default::default(),
            copied_key: false,
            scrollbar: Scrollbar::vertical(),
            seps: powerline::Cache::default(),
        }
    }

    /// What the session reported since the last call (titles, bells, exits, answers, ...).
    pub fn poll(&mut self) -> Vec<HostTermEvent> {
        self.term.poll()
    }

    /// Snapshot into `buf` (once per frame / script poll); keeps the row caches honest.
    pub fn snapshot(&mut self) {
        self.term.snapshot(&mut self.buf);
        if self.buf.all_dirty {
            self.rows.clear();
        }
    }

    // ------------------------------------------------------------------ painting

    /// Paint the grid, the cursor and the scrollbar into `rect` (the snapshot is taken here,
    /// once per painted frame).
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, style: &SurfaceStyle, focused: bool, blink_on: bool) -> SurfaceGeo {
        self.paint_with(&wb.m, &wb.theme, wb.window_focused, scene, cx, rect, style, focused, blink_on)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint_with(&mut self, m: &Metrics, theme: &UiTheme, window_focused: bool, scene: &mut Scene, cx: &mut Cx, rect: Rect, style: &SurfaceStyle, focused: bool, blink_on: bool) -> SurfaceGeo {
        let (cw, ch) = (style.grid.cw, style.grid.ch);
        let pad_l = m.px(10.0);
        let pad_t = m.px(4.0);
        let sb_w = m.px(10.0);
        let grid_rect = Rect::new(rect.x + pad_l, rect.y + pad_t, (rect.w - pad_l - sb_w).max(cw * 2.0), (rect.h - pad_t).max(ch));
        let ui_focused = focused && window_focused;
        let (selection_color, match_color, cursor_color, cursor_fg) = (style.selection_color, style.match_color, style.cursor_color, style.cursor_fg);
        let cursor_setting = style.settings.cursor_style;
        let find_open = self.show_find;
        let style = &style.grid;
        let tab = self;

        tab.snapshot();
        let rows_n = tab.buf.rows;
        if tab.rows.len() != rows_n {
            tab.rows.resize_with(rows_n, RowCache::default);
        }
        scene.push_clip(rect);
        let origin = grid_rect.origin();
        for r in 0..rows_n {
            let rc = &mut tab.rows[r];
            if !rc.valid || rc.lgen != tab.buf.line_gen[r] || rc.epoch != style.epoch {
                grid::build_row(rc, &tab.buf, r, style, cx.text());
            }
            let y = origin.y + r as f32 * ch;
            if y > rect.bottom() {
                break;
            }
            let sel = tab.buf.selection[r].map(|(a, b)| (a, b, selection_color));
            let fm = tab.find_match.and_then(|mt| {
                let line = mt.start.line + tab.buf.scroll_offset as i32;
                let end_line = mt.end.line + tab.buf.scroll_offset as i32;
                let ri = r as i32;
                if ri < line || ri > end_line {
                    return None;
                }
                let a = if ri == line { mt.start.col } else { 0 };
                let b = if ri == end_line { mt.end.col } else { tab.buf.cols.saturating_sub(1) };
                Some((a, b.min(tab.buf.cols.saturating_sub(1)), match_color))
            });
            grid::paint_row(scene, rc, origin.x, y, style, sel, if find_open { fm } else { None }, &mut tab.seps);
        }

        // Links: a thin line under each, a stronger one under the pointer's.
        if tab.links.0 != tab.buf.generation {
            tab.links = (tab.buf.generation, urls(&tab.buf), own_links(&tab.buf));
        }
        if tab.link_hover.as_ref().is_some_and(|(u, ..)| !tab.links.1.contains(u)) {
            tab.link_hover = None;
        }
        let t = m.px(1.0).max(1.0);
        let mut line = |&(r, a, b): &Part, t: f32, color: Color| {
            let (x0, x1) = (edge(a, cw), edge(b + 1, cw));
            scene.fill_rect(Rect::new(origin.x + x0, origin.y + (r + 1) as f32 * ch - t, x1 - x0, t), color);
        };
        for u in &tab.links.1 {
            let hovered = tab.link_hover.as_ref().is_some_and(|(h, ..)| h == u);
            for p in u {
                if hovered {
                    line(p, t * 2.0, theme.get("textLink.activeForeground", theme.link_fg));
                } else if !tab.buf.cell(p.0, p.1).flags.intersects(ferrum_term::CellFlags::ANY_UNDERLINE) {
                    line(p, t, theme.link_fg);
                }
            }
        }
        for p in &tab.links.2 {
            line(p, t, theme.link_fg);
        }

        // Cursor.
        let cur = tab.buf.cursor;
        if cur.visible && !tab.exited && (blink_on || !ui_focused) && cur.row < rows_n && cur.col < tab.buf.cols {
            let cell = tab.buf.cell(cur.row, cur.col);
            let wide = cell.flags.contains(ferrum_term::CellFlags::WIDE);
            let x0 = origin.x + edge(cur.col, cw);
            let x1 = origin.x + edge(cur.col + if wide { 2 } else { 1 }, cw);
            let y = origin.y + cur.row as f32 * ch;
            let cell_r = Rect::new(x0, y, x1 - x0, ch);
            let shape = if !ui_focused {
                CursorShape::HollowBlock
            } else if cur.shape == CursorShape::Block {
                match cursor_setting {
                    CursorStyleSetting::Block => CursorShape::Block,
                    CursorStyleSetting::Beam => CursorShape::Beam,
                    CursorStyleSetting::Underline => CursorShape::Underline,
                }
            } else {
                cur.shape
            };
            if focused {
                cx.set_ime_cursor_area(cell_r);
            }
            match shape {
                CursorShape::Block => {
                    scene.fill_rect(cell_r, cursor_color);
                    // The character on the cursor: a separator is covered by the block,
                    // a symbol uses the font its cell uses (none: nothing).
                    let font = if ferrum_gfx::is_pua(cell.ch) {
                        (!powerline::is_drawn(cell.ch)).then(|| cx.text().font_for_pua(cell.ch, style.font)).flatten()
                    } else {
                        Some(style.font)
                    };
                    if cell.ch != ' '
                        && let Some(font) = font
                    {
                        let mut s = String::new();
                        s.push(cell.ch);
                        if let Some(z) = &cell.zerowidth {
                            s.extend(z.iter());
                        }
                        let l = cx.text().shape(&s, font, style.size, cursor_fg);
                        scene.draw_text_line(&l, Point::new(x0, y), ch);
                    }
                }
                CursorShape::Beam => scene.fill_rect(Rect::new(x0, y, m.px(2.0).max(1.0), ch), cursor_color),
                CursorShape::Underline => {
                    let t = m.px(2.0).max(2.0);
                    scene.fill_rect(Rect::new(x0, y + ch - t, x1 - x0, t), cursor_color);
                }
                CursorShape::HollowBlock => scene.border(cell_r, 1.0, 0.0, cursor_color),
            }
        }
        scene.pop_clip();

        // Scrollbar over the scrollback.
        let total = tab.buf.total_lines as f32 * ch;
        let viewport = rows_n as f32 * ch;
        let off = (tab.buf.total_lines.saturating_sub(rows_n).saturating_sub(tab.buf.scroll_offset)) as f32 * ch;
        let metrics = ScrollMetrics { viewport, content: total.max(viewport), offset: off };
        let track = Rect::new(rect.right() - sb_w, rect.y, sb_w, (rows_n as f32 * ch + pad_t).min(rect.h));
        tab.scrollbar.paint(scene, track, metrics, &crate::editor::paint_style(theme));
        SurfaceGeo { rect, grid: grid_rect, track: Rect::new(rect.right() - sb_w, rect.y, sb_w, rect.h), cw, ch }
    }

    // ------------------------------------------------------------------ size

    /// Give the pty the grid of `geo`: at once when it has not been resized for 150 ms, else
    /// debounced (dragging a sash). Returns when a debounced size is due: the host wakes then
    /// (its own timer) and applies [`Surface::pending`].
    pub fn fit(&mut self, geo: &SurfaceGeo, now: Instant) -> Option<Instant> {
        let cols = ((geo.grid.w / geo.cw).floor() as u16).max(2);
        let rows = ((geo.grid.h / geo.ch).floor() as u16).max(1);
        let want = (cols, rows);
        if self.dims != want {
            if now.duration_since(self.last_resize) > Duration::from_millis(150) && self.pending.is_none() {
                self.apply_resize(want, geo.cw, geo.ch);
            } else {
                let due = now + RESIZE_DEBOUNCE;
                self.pending = Some((want, due));
                return Some(due);
            }
        } else {
            self.pending = None;
        }
        None
    }

    pub(crate) fn apply_resize(&mut self, dims: (u16, u16), cw: f32, ch: f32) {
        self.term.resize_px(dims.0, dims.1, cw as u16, ch as u16);
        self.dims = dims;
        self.pending = None;
        self.last_resize = Instant::now();
    }

    /// Whether the session's output is looked at (`Hidden`: it wakes nothing).
    pub fn set_visibility(&mut self, v: Visibility) {
        self.term.set_visibility(v);
    }

    // ------------------------------------------------------------------ keys

    /// A key press or typed text for the program. Returns whether it was sent.
    pub fn key(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, style: &SurfaceStyle) -> bool {
        if style.settings.ctrl_copy_paste
            && let Event::KeyDown { key: Key::Char(c), mods, repeat, .. } = ev
            && *mods == (Modifiers { ctrl: true, ..Modifiers::NONE })
        {
            match c {
                'c' if *repeat && self.copied_key => return true,
                'c' => {
                    self.copied_key = self.term.has_selection() && self.copy(wb, cx);
                    if self.copied_key {
                        // the next Ctrl+C is the program's again
                        self.term.selection_clear();
                        return true;
                    }
                }
                // (no text, an image for example: the key goes to the program)
                'v' if self.paste(wb, cx) => {
                    self.term.selection_clear();
                    return true;
                }
                _ => {}
            }
        }
        self.key_event(ev)
    }

    pub(crate) fn key_event(&mut self, ev: &Event) -> bool {
        match ev {
            Event::KeyDown { key, mods, text, .. } => {
                // the panel closes an exited tab on its first key before asking the surface
                if self.exited {
                    return false;
                }
                self.term.selection_clear();
                send_key(&self.term, *key, *mods, text.as_deref())
            }
            Event::TextInput(t) => {
                if self.exited {
                    return false;
                }
                self.term.scroll_to_bottom();
                self.term.write(t.as_bytes());
                true
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------------ text

    /// Send `text` as a paste: bracketed when the program asked, ESC removed inside the
    /// brackets (`HostTerminal::paste`).
    pub fn send_text(&mut self, text: &str) {
        // nothing reaches a program that exited
        if self.exited {
            return;
        }
        self.paste_text(text);
    }

    /// The paste path of [`Surface::send_text`] and [`Surface::paste`].
    fn paste_text(&mut self, text: &str) {
        if self.strict_paste {
            self.term.paste(&strip_paste(text));
        } else {
            self.term.paste(text);
        }
    }

    /// Ask for the selected text for `why` (answered now locally, by a later reply remotely).
    pub(crate) fn ask_selection(&mut self, why: Ask) -> Option<String> {
        match self.term.selection_text() {
            Answer::Now(t) => t,
            Answer::Later(id) => {
                self.asks.insert(id, why);
                None
            }
        }
    }

    /// Copy the selection to the clipboard (a remote terminal's when its answer arrives).
    /// Returns whether there was something to copy.
    pub fn copy(&mut self, _wb: &mut Workbench, cx: &mut Cx) -> bool {
        // A remote terminal answers later (the clipboard is set then); its mirror says
        // whether there is a selection to copy.
        let remote_sel = self.term.is_remote() && self.term.has_selection();
        match self.ask_selection(Ask::Copy) {
            Some(t) if !t.is_empty() => {
                cx.clipboard_set(t);
                true
            }
            _ => remote_sel,
        }
    }

    /// Paste the clipboard (see [`Surface::send_text`]). Returns whether anything was sent.
    pub fn paste(&mut self, _wb: &mut Workbench, cx: &mut Cx) -> bool {
        if let Some(text) = cx.clipboard_get()
            && !text.is_empty()
            && !self.exited
        {
            self.paste_text(&text);
            return true;
        }
        false
    }

    pub fn select_all(&mut self) {
        self.term.select_all();
    }

    /// Scroll the view `lines` into the history (negative: toward the end).
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll(lines);
    }

    pub fn scroll_to_top(&mut self) {
        self.term.scroll_to_top();
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_to_bottom();
    }

    /// A remote terminal answered query `id`: finish what it was asked for. Returns the text
    /// `runSelectedText` asked for (the host runs it).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn answer(&mut self, wb: &mut Workbench, cx: &mut Cx, id: u64, text: Option<String>, text2: Option<String>, flag: bool, span: Option<(i32, u32, i32, u32)>) -> Option<String> {
        let ask = self.asks.remove(&id)?;
        match ask {
            Ask::Copy => {
                self.last_selection = text.clone();
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    cx.clipboard_set(t);
                }
            }
            Ask::RunSelected => {
                if let Some(t) = text.filter(|t| !t.is_empty()) {
                    return Some(t);
                }
            }
            Ask::OpenLink => {
                if let Some(info) = crate::host::term::link_from_reply(text, text2, flag)
                    && !open_uri(&info.uri)
                {
                    wb.notify(Level::Warning, "Only http and https links can be opened from the terminal.");
                }
            }
            Ask::HoverLink => {
                let shown = crate::host::term::link_from_reply(text, text2, flag).map(|info| link_text(&info));
                match shown {
                    Some(t) => wb.status.set(StatusItem::new("terminal.link", t).left(-1000)),
                    None => wb.status.remove("terminal.link"),
                }
            }
            Ask::Find => self.find_match = crate::host::term::match_from_span(span),
        }
        None
    }

    // ------------------------------------------------------------------ pointer

    /// A pointer event for the grid or the scrollbar (`geo`: where the surface was painted).
    pub fn pointer(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, geo: &SurfaceGeo, style: &SurfaceStyle) -> bool {
        match ev {
            Event::MouseDown { button, pos, click_count, mods } => self.mouse_down(wb, cx, geo, *button, *pos, *click_count, *mods),
            Event::MouseMove { pos, mods } => {
                self.hover_link(cx, geo, *pos);
                self.mouse_move(wb, geo, *pos, *mods)
            }
            Event::MouseUp { button, pos, mods } => self.mouse_up(wb, cx, geo, style, *button, *pos, *mods),
            Event::Scroll { delta, pos, mods, .. } => self.wheel(geo, delta.y, *pos, *mods),
            _ => false,
        }
    }

    /// Viewport cell under `pos` (clamped) and whether the pointer is in its right half.
    fn cell_at(&self, geo: &SurfaceGeo, pos: Point) -> (usize, usize, bool) {
        let (cols, rows) = (self.buf.cols.max(1), self.buf.rows.max(1));
        let origin = geo.grid.origin();
        let fx = ((pos.x - origin.x) / geo.cw).max(0.0);
        let fy = ((pos.y - origin.y) / geo.ch).max(0.0);
        let col = (fx.floor() as usize).min(cols - 1);
        let row = (fy.floor() as usize).min(rows - 1);
        (row, col, fx.fract() >= 0.5)
    }

    fn sb_metrics(&self, geo: &SurfaceGeo) -> ScrollMetrics {
        let ch = geo.ch;
        let total = self.term.total_lines();
        let rows = self.buf.rows;
        let off = total.saturating_sub(rows).saturating_sub(self.term.scroll_offset());
        ScrollMetrics {
            viewport: rows as f32 * ch,
            content: (total as f32 * ch).max(rows as f32 * ch),
            offset: off as f32 * ch,
        }
    }

    fn apply_sb_offset(&mut self, geo: &SurfaceGeo, off: f32) {
        let ch = geo.ch;
        let (total, rows) = (self.term.total_lines(), self.buf.rows);
        let from_top = (off / ch).round() as usize;
        let target = total.saturating_sub(rows).saturating_sub(from_top) as i32;
        self.term.scroll(target - self.term.scroll_offset() as i32);
    }

    #[allow(clippy::too_many_arguments)]
    fn mouse_down(&mut self, wb: &mut Workbench, cx: &mut Cx, geo: &SurfaceGeo, button: MouseButton, pos: Point, clicks: u32, mods: Modifiers) -> bool {
        if button == MouseButton::Left && geo.track.contains(pos) {
            let (m, style) = (self.sb_metrics(geo), crate::editor::paint_style(&wb.theme));
            let track = geo.track;
            if let Some(off) = self.scrollbar.mouse_down(pos, track, m, &style) {
                self.apply_sb_offset(geo, off);
                return true;
            }
        }
        let (row, col, right) = self.cell_at(geo, pos);
        let tab = self;
        if tab.exited {
            return true;
        }
        let reporting = tab.buf.flags.mouse_mode && !mods.shift;
        if button == MouseButton::Left
            && mods.ctrl
            && !reporting
        {
            match tab.term.link_info_at(row, col) {
                Answer::Now(Some(info)) => {
                    if !open_uri(&info.uri) {
                        wb.notify(Level::Warning, "Only http and https links can be opened from the terminal.");
                    }
                    return true;
                }
                Answer::Now(None) => {}
                // Remote: the link (if any) is opened when the answer arrives.
                Answer::Later(id) => {
                    tab.asks.insert(id, Ask::OpenLink);
                    return true;
                }
            }
        }
        if reporting {
            if let Some(b) = term_button(button) {
                tab.term.mouse_event(MouseEvent { kind: MouseKind::Press(b), row, col, mods: tmods(mods) });
                tab.reported = Some(b);
            }
            return true;
        }
        match button {
            MouseButton::Left => {
                let kind = match clicks {
                    0 | 1 => SelectionKind::Simple,
                    2 => SelectionKind::Word,
                    _ => SelectionKind::Line,
                };
                if mods.shift && clicks <= 1 && tab.term.has_selection() {
                    tab.term.selection_update(row, col, right);
                } else {
                    tab.term.selection_start(kind, row, col, right);
                }
                tab.selecting = true;
            }
            MouseButton::Middle => {
                tab.paste(wb, cx);
            }
            MouseButton::Right => {
                let entries = vec![
                    MenuEntry::item("Copy", "workbench.action.terminal.copySelection"),
                    MenuEntry::item("Paste", "workbench.action.terminal.paste"),
                    MenuEntry::Separator,
                    MenuEntry::item("Select All", "workbench.action.terminal.selectAll"),
                    MenuEntry::item("Clear", "workbench.action.terminal.clear"),
                    MenuEntry::Separator,
                    MenuEntry::item("New Terminal", "workbench.action.terminal.new"),
                    MenuEntry::item("New Terminal with Vault", crate::vault::terminals::NEW_COMMAND),
                    MenuEntry::item("Kill Terminal", "workbench.action.terminal.kill"),
                ];
                wb.open_context_menu(pos, entries);
            }
            _ => return false,
        }
        true
    }

    /// The pointer is at `pos`: which web address of the screen is under it.
    fn hover_link(&mut self, cx: &mut Cx, geo: &SurfaceGeo, pos: Point) {
        let on = geo.grid.contains(pos) && !self.selecting && !self.exited;
        let (row, col, _) = self.cell_at(geo, pos);
        let to = on.then(|| url_at(&self.links.1, row, col)).flatten().and_then(|u| {
            let &(_, a, b) = u.iter().find(|p| p.0 == row)?;
            let (x0, x1) = (geo.grid.x + edge(a, geo.cw), geo.grid.x + edge(b + 1, geo.cw));
            Some((u.clone(), Rect::new(x0, geo.grid.y + row as f32 * geo.ch, x1 - x0, geo.ch), self.buf.flags.mouse_mode))
        });
        if to != self.link_hover {
            self.link_hover = to;
            cx.request_redraw();
        }
    }

    /// The pointer left the terminal.
    pub(crate) fn link_left(&mut self, cx: &mut Cx) {
        if self.link_hover.take().is_some() {
            cx.request_redraw();
        }
    }

    /// The tooltip of the web address at `pos`.
    pub(crate) fn link_tip(&self, pos: Point) -> Option<crate::tooltip::Target> {
        let &(_, at, reads_mouse) = self.link_hover.as_ref()?;
        let text = if reads_mouse { "Ctrl+Shift+click to open" } else { "Ctrl+click to open" };
        at.contains(pos).then(|| crate::tooltip::Target::new(at, text, crate::tooltip::Place::Below))
    }

    fn mouse_move(&mut self, wb: &mut Workbench, geo: &SurfaceGeo, pos: Point, mods: Modifiers) -> bool {
        let (m, style) = (self.sb_metrics(geo), crate::editor::paint_style(&wb.theme));
        let track = geo.track;
        if let Some(off) = self.scrollbar.mouse_move(pos, track, m, &style) {
            self.apply_sb_offset(geo, off);
            return true;
        }
        let (row, col, right) = self.cell_at(geo, pos);
        let grid = geo.grid;
        let ch = geo.ch;
        let tab = self;
        if tab.selecting {
            if pos.y < grid.y + ch * 0.5 {
                tab.term.scroll(1);
            } else if pos.y > grid.bottom() - ch * 0.5 {
                tab.term.scroll(-1);
            }
            tab.term.selection_update(row, col, right);
            return true;
        }
        let reporting = tab.buf.flags.mouse_mode && !mods.shift;
        if reporting && !tab.exited {
            tab.term.mouse_event(MouseEvent { kind: MouseKind::Move(tab.reported), row, col, mods: tmods(mods) });
            return true;
        }
        // Ctrl+hover: show the real link target in the status bar.
        let mut shown = false;
        if mods.ctrl && grid.contains(pos) && !tab.exited {
            match tab.term.link_info_at(row, col) {
                Answer::Now(Some(info)) => {
                    wb.status.set(StatusItem::new("terminal.link", link_text(&info)).left(-1000));
                    shown = true;
                }
                Answer::Now(None) => {}
                // Remote: the status item follows the answer.
                Answer::Later(id) => {
                    tab.asks.insert(id, Ask::HoverLink);
                    shown = true;
                }
            }
        }
        if !shown && tab.link_shown {
            wb.status.remove("terminal.link");
        }
        tab.link_shown = shown;
        shown
    }

    #[allow(clippy::too_many_arguments)]
    fn mouse_up(&mut self, wb: &mut Workbench, cx: &mut Cx, geo: &SurfaceGeo, style: &SurfaceStyle, button: MouseButton, pos: Point, mods: Modifiers) -> bool {
        let sb = self.scrollbar.mouse_up();
        let (row, col, _) = self.cell_at(geo, pos);
        let copy_on_select = style.settings.copy_on_select;
        let mut copy = false;
        let tab = &mut *self;
        if tab.selecting && button == MouseButton::Left {
            tab.selecting = false;
            tab.term.selection_end();
            copy = copy_on_select && tab.term.has_selection();
        }
        if let (Some(b), Some(tb)) = (tab.reported, term_button(button))
            && b == tb
        {
            tab.reported = None;
            tab.term.mouse_event(MouseEvent { kind: MouseKind::Release(b), row, col, mods: tmods(mods) });
        }
        if copy {
            self.copy(wb, cx);
        }
        sb
    }

    fn wheel(&mut self, geo: &SurfaceGeo, dy: f32, pos: Point, mods: Modifiers) -> bool {
        if !geo.rect.contains(pos) || dy == 0.0 {
            return false;
        }
        let (row, col, _) = self.cell_at(geo, pos);
        let ch = geo.ch;
        let tab = self;
        tab.wheel_accum += dy / ch;
        let n = tab.wheel_accum.trunc();
        tab.wheel_accum -= n;
        let n = n as i32;
        if n == 0 {
            return true;
        }
        let reporting = tab.buf.flags.mouse_mode && !mods.shift;
        for _ in 0..n.unsigned_abs() {
            // dy > 0 scrolls content toward its end (newer output).
            let up = n < 0;
            let kind = if up { MouseKind::ScrollUp } else { MouseKind::ScrollDown };
            let consumed = if mods.shift && !reporting { false } else { tab.term.mouse_event(MouseEvent { kind, row, col, mods: tmods(mods) }) };
            if !consumed {
                tab.term.scroll(if up { 1 } else { -1 });
            }
        }
        true
    }

    // ------------------------------------------------------------------ state

    /// The session's part of dump-state (the host adds its own keys).
    pub fn dump(&self) -> Value {
        json!({
            "remote": self.term.is_remote(),
            "pid": self.term.pid(),
            "wakes": self.term.wake_count(),
            "visibility": format!("{:?}", self.term.visibility()),
            "cols": self.buf.cols,
            "rows": self.buf.rows,
            "ptyCols": self.dims.0,
            "ptyRows": self.dims.1,
            "scrollOffset": self.buf.scroll_offset,
            "altScreen": self.buf.flags.alt_screen,
            // A remote terminal is never asked from here (a dump must not send requests).
            "selection": if self.term.is_remote() && !self.term.is_ended() { // an ended remote terminal answers from its kept screen
                self.last_selection.clone()
            } else {
                match self.term.selection_text() {
                    Answer::Now(s) => s,
                    Answer::Later(_) => None,
                }
            },
        })
    }

    /// Plain text of the viewport as last snapshotted, without its empty last lines.
    pub fn screen_text(&self) -> String {
        let mut lines: Vec<String> = (0..self.buf.rows).map(|r| self.buf.row_text(r)).collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use ferrum_gfx::{Size, TextConfig};

    #[test]
    fn a_surface_paints_and_takes_keys_without_the_panel() {
        let mut cx = Cx::offscreen(TextConfig::default(), Size::new(800.0, 600.0), 1.0);
        let m = Metrics::new(0.0, 14.0, &mut cx);
        let theme = UiTheme::new(crate::theme::load_theme("Ferrum"));
        let cfg = ferrum_term::TerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), "printf 'surface-ready\\n'; exec cat".into()],
            cols: 40,
            rows: 10,
            ..ferrum_term::TerminalConfig::default()
        };
        let term = HostTerminal::spawn_local(cfg, std::sync::Arc::new(|| {})).expect("spawn /bin/sh");
        let mut s = Surface::new(term);
        s.dims = (40, 10);
        let style = StyleCache::new().style;
        let mut scene = Scene::new(Size::new(800.0, 600.0), 1.0);
        // Waits by polling the emulator with a deadline (nothing here sleeps a fixed time).
        let wait_for = |s: &mut Surface, scene: &mut Scene, cx: &mut Cx, want: &str| -> SurfaceGeo {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                scene.clear(Size::new(800.0, 600.0), 1.0);
                let geo = s.paint_with(&m, &theme, true, scene, cx, Rect::new(0.0, 0.0, 400.0, 200.0), &style, true, true);
                if s.screen_text().contains(want) {
                    return geo;
                }
                assert!(Instant::now() < deadline, "{want:?} not on screen:\n{}", s.screen_text());
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let geo = wait_for(&mut s, &mut scene, &mut cx, "surface-ready");
        assert!(geo.grid.w > 0.0 && geo.grid.h > 0.0 && geo.cw > 0.0, "{geo:?}");
        // Typed text and a key reach the program (cat echoes the line).
        assert!(s.key_event(&Event::TextInput("typed-here".into())));
        let enter = Event::KeyDown { key: Key::Enter, mods: Modifiers::NONE, text: None, repeat: false };
        assert!(s.key_event(&enter));
        wait_for(&mut s, &mut scene, &mut cx, "typed-here\ntyped-here");
        // Sent text is a paste: the line goes as typed (the program did not ask for brackets).
        s.send_text("sent-text\n");
        wait_for(&mut s, &mut scene, &mut cx, "sent-text\nsent-text");
        // An exited surface takes no typed text and no key press.
        s.exited = true;
        assert!(!s.key_event(&Event::TextInput("late".into())));
        assert!(!s.key_event(&enter));
        let a = Event::KeyDown { key: Key::Char('a'), mods: Modifiers::NONE, text: Some("a".into()), repeat: false };
        assert!(!s.key_event(&a));
        let Surface { term, .. } = s;
        term.shutdown_blocking(Duration::from_millis(300));
    }

    /// A chat's paste keeps text, tab and line breaks and loses ESC, the other control
    /// characters, the C1 controls and the bidirectional and invisible characters.
    #[test]
    fn a_chats_paste_loses_escape_c1_and_invisible_characters() {
        assert_eq!(strip_paste("a\u{1b}[31mb\u{9b}c\u{202e}d\u{200b}e\u{85}f"), "a[31mbcdef");
        assert_eq!(strip_paste("x\ty\nz\r\n"), "x\ty\nz\r\n");
        assert_eq!(strip_paste("\u{3}\u{4}\u{7f}\u{80}\u{9f}\u{2066}\u{feff}\u{2028}ok \u{e9}\u{1f600}"), "ok \u{e9}\u{1f600}");
        assert_eq!(strip_paste(""), "");
    }
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn the_hint_shows_on_a_web_address_only() {
        let line = "at (https://h.example/login). file:///etc/hosts x";
        let mut buf = RenderBuf::new();
        resize(&mut buf, line);
        let end = line.find(").").unwrap() - 1;
        assert_eq!(url_at(&urls(&buf), 0, 10), Some(&vec![(0, 4, end)]));
        for c in [0, 2, 3, end + 1, line.find("etc").unwrap(), line.len() - 1, line.len() + 5] {
            assert_eq!(url_at(&urls(&buf), 0, c), None, "column {c}");
        }
        assert_eq!(url_at(&urls(&buf), 1, 0), None);
        assert!(own_links(&buf).is_empty());
        // a program's own link opens its address, not the one shown: no hint for the text
        for c in buf.cells.iter_mut() {
            c.flags |= ferrum_term::CellFlags::LINK;
        }
        assert_eq!(url_at(&urls(&buf), 0, 10), None);
        assert_eq!(own_links(&buf), [(0, 0, buf.cols - 1)]);
    }

    #[test]
    fn an_address_over_two_rows_is_one() {
        let line = "at https://h.example/a-long/path, x";
        let mut buf = RenderBuf::new();
        resize(&mut buf, &format!("{line} "));
        (buf.rows, buf.cols) = (2, 18);
        assert_eq!(urls(&buf).len(), 1, "the row ends by itself: the address ends with it");
        assert_eq!(urls(&buf)[0], [(0, 3, 17)]);
        buf.cells[17].flags |= ferrum_term::CellFlags::WRAPLINE;
        let u = urls(&buf);
        assert_eq!(u, [vec![(0, 3, 17), (1, 0, 13)]]);
        assert_eq!(url_at(&u, 1, 2), url_at(&u, 0, 5));
    }

    fn resize(buf: &mut RenderBuf, line: &str) {
        buf.rows = 1;
        buf.cols = line.len();
        buf.cells = line.chars().map(|ch| ferrum_term::Cell { ch, ..Default::default() }).collect();
    }
}
