//! Quick input: one reusable widget on a top layer for the command palette, quick open,
//! go to line, theme / language pickers, generic picks and text prompts.

mod providers;

pub use providers::{
    accept, cancel, open_commands, open_files, open_goto_line, open_languages, open_pick, open_prompt,
    open_themes, refresh, selection_moved, split_line_suffix,
};

use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::{TextInput, TextInputStyle};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, RectStyle, Scene, TextStyle};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuickItem {
    pub label: String,
    pub description: String,
    pub detail: String,
    pub keybinding: Option<String>,
    /// Byte indices into `label` to highlight.
    pub highlights: Vec<usize>,
    /// Byte indices into `description` to highlight.
    pub desc_highlights: Vec<usize>,
    /// Payload (command id, path, theme name...).
    pub id: String,
    /// Group label shown at the right of the first item of a group (e.g. "recently used").
    pub group: Option<String>,
    pub icon: Option<Icon>,
}

pub type PickCallback = Box<dyn FnOnce(&mut Workbench, &mut Cx, &QuickItem)>;

/// Optional callbacks (used by the LSP symbol pickers): live preview when the selection
/// moves, cancel (restore), and text changes (dynamic items, e.g. workspace symbols).
pub type QuickItemHook = std::rc::Rc<dyn Fn(&mut Workbench, &QuickItem)>;
pub type QuickHook = std::rc::Rc<dyn Fn(&mut Workbench)>;
pub type QuickTextHook = std::rc::Rc<dyn Fn(&mut Workbench, &str)>;
#[derive(Clone, Default)]
pub struct QuickHooks {
    pub on_move: Option<QuickItemHook>,
    pub on_cancel: Option<QuickHook>,
    pub on_change: Option<QuickTextHook>,
}
pub type PromptCallback = Box<dyn FnOnce(&mut Workbench, &mut Cx, String)>;

pub enum QuickMode {
    Commands,
    Files,
    GotoLine,
    Themes { original: String },
    Languages,
    Pick { items: Vec<QuickItem>, on_pick: Option<PickCallback> },
    Prompt { on_accept: Option<PromptCallback> },
    /// The built-in file dialog (`dialogs::simple`).
    Path(Box<crate::dialogs::simple::PathDialog>),
}

impl QuickMode {
    pub fn name(&self) -> &'static str {
        match self {
            QuickMode::Commands => "commands",
            QuickMode::Files => "files",
            QuickMode::GotoLine => "gotoLine",
            QuickMode::Themes { .. } => "themes",
            QuickMode::Languages => "languages",
            QuickMode::Pick { .. } => "pick",
            QuickMode::Prompt { .. } => "prompt",
            QuickMode::Path(_) => "path",
        }
    }
}

pub struct QuickInput {
    pub mode: QuickMode,
    pub input: TextInput,
    pub items: Vec<QuickItem>,
    pub selected: usize,
    pub scroll: usize,
    pub title: String,
    /// Informational line shown instead of / above items (go to line, prompts).
    pub message: String,
    pub rect: Rect,
    rows: Vec<(Rect, usize)>,
    /// Last text the items were computed for.
    pub(crate) computed_for: Option<String>,
    pub(crate) finder_version: u64,
    pub hover: Option<usize>,
    pub hooks: QuickHooks,
}

pub const MAX_ROWS: usize = 12;

pub enum QuickOutcome {
    None,
    Changed,
    Accept,
    Cancel,
    SelectionMoved,
    /// Tab / Right at the end of a path dialog's text: complete the highlighted entry.
    Complete,
}

impl QuickInput {
    pub fn new(mode: QuickMode, placeholder: &str, text: &str) -> QuickInput {
        let mut input = TextInput::new().with_placeholder(placeholder);
        input.set_text(text);
        input.set_focused(true);
        QuickInput {
            mode,
            input,
            items: Vec::new(),
            selected: 0,
            scroll: 0,
            title: String::new(),
            message: String::new(),
            rect: Rect::ZERO,
            rows: Vec::new(),
            computed_for: None,
            finder_version: u64::MAX,
            hover: None,
            hooks: QuickHooks::default(),
        }
    }

    pub fn text(&self) -> &str {
        self.input.text()
    }

    pub fn selected_item(&self) -> Option<&QuickItem> {
        self.items.get(self.selected)
    }

    pub fn set_items(&mut self, items: Vec<QuickItem>, keep_selection: bool) {
        let prev = self.selected_item().map(|i| i.id.clone());
        self.items = items;
        self.selected = 0;
        if keep_selection
            && let Some(p) = prev
            && let Some(i) = self.items.iter().position(|it| it.id == p)
        {
            self.selected = i;
        }
        self.scroll = self.scroll.min(self.items.len().saturating_sub(1));
        self.ensure_visible();
    }

    fn ensure_visible(&mut self) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + MAX_ROWS {
            self.scroll = self.selected + 1 - MAX_ROWS;
        }
    }

    pub fn move_selection(&mut self, delta: i32) {
        let n = self.items.len() as i32;
        if n == 0 {
            return;
        }
        let mut s = self.selected as i32 + delta;
        if delta.abs() == 1 {
            s = (s + n) % n;
        } else {
            s = s.clamp(0, n - 1);
        }
        self.selected = s as usize;
        self.ensure_visible();
    }

    pub fn event(&mut self, ev: &Event, cx: &mut Cx) -> QuickOutcome {
        match ev {
            Event::KeyDown { key, mods, .. } => match key {
                Key::Up => {
                    self.move_selection(-1);
                    return QuickOutcome::SelectionMoved;
                }
                Key::Down => {
                    self.move_selection(1);
                    return QuickOutcome::SelectionMoved;
                }
                Key::PageUp => {
                    self.move_selection(-(MAX_ROWS as i32));
                    return QuickOutcome::SelectionMoved;
                }
                Key::PageDown => {
                    self.move_selection(MAX_ROWS as i32);
                    return QuickOutcome::SelectionMoved;
                }
                Key::Char('n') if mods.ctrl && !mods.shift => {
                    self.move_selection(1);
                    return QuickOutcome::SelectionMoved;
                }
                Key::Char('p') if mods.ctrl && !mods.shift => {
                    self.move_selection(-1);
                    return QuickOutcome::SelectionMoved;
                }
                Key::Tab if !mods.ctrl && !mods.alt && !mods.shift && matches!(self.mode, QuickMode::Path(_)) => return QuickOutcome::Complete,
                Key::Right
                    if !mods.ctrl && !mods.alt && !mods.shift && matches!(self.mode, QuickMode::Path(_)) && self.input.cursor() == self.input.text().len() && self.input.selection().is_empty() =>
                {
                    return QuickOutcome::Complete;
                }
                Key::Enter => return QuickOutcome::Accept,
                Key::Escape => return QuickOutcome::Cancel,
                _ => {}
            },
            Event::MouseMove { pos, .. } => {
                let h = self.rows.iter().find(|(r, _)| r.contains(*pos)).map(|(_, i)| *i);
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                return QuickOutcome::None;
            }
            Event::MouseDown {
                button: MouseButton::Left,
                pos,
                ..
            } => {
                if let Some((_, i)) = self.rows.iter().find(|(r, _)| r.contains(*pos)) {
                    self.selected = *i;
                    if let QuickMode::Path(d) = &mut self.mode {
                        d.moved = true; // a click chooses that row
                    }
                    return QuickOutcome::Accept;
                }
                if !self.rect.contains(*pos) {
                    return QuickOutcome::Cancel;
                }
            }
            Event::Scroll { delta, .. } => {
                let n = self.items.len();
                if delta.y > 0.0 {
                    self.scroll = (self.scroll + 3).min(n.saturating_sub(MAX_ROWS));
                } else {
                    self.scroll = self.scroll.saturating_sub(3);
                }
                return QuickOutcome::None;
            }
            _ => {}
        }
        let before = self.input.text().to_string();
        let r = self.input.event(ev, cx);
        if r.cancelled {
            return QuickOutcome::Cancel;
        }
        if r.submitted {
            return QuickOutcome::Accept;
        }
        if self.input.text() != before {
            return QuickOutcome::Changed;
        }
        QuickOutcome::None
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, top: f32, th: &UiTheme, m: &Metrics) {
        self.rows.clear();
        let w = m.px(600.0).min(area.w - m.px(20.0));
        let row_h = m.px(22.0);
        let pad = m.px(6.0);
        let input_h = m.px(26.0);
        let n_rows = self.items.len().saturating_sub(self.scroll).min(MAX_ROWS);
        let msg_h = if self.message.is_empty() { 0.0 } else { m.px(26.0) };
        let title_h = if self.title.is_empty() { 0.0 } else { m.px(26.0) };
        let list_h = n_rows as f32 * row_h;
        let h = title_h + pad + input_h + pad + msg_h + list_h + if n_rows > 0 { pad } else { 0.0 };
        let r = Rect::new(area.x + (area.w - w) * 0.5, top, w, h);
        self.rect = r;
        scene.push_layer();
        scene.shadow_rounded(r.translate(Point::new(0.0, 3.0)), 6.0, m.px(12.0), th.shadow);
        scene.rect(
            r,
            RectStyle {
                fill: th.quick_bg,
                border_color: th.widget_border,
                border_width: 1.0,
                radius: 6.0,
            },
        );
        let mut y = r.y;
        if title_h > 0.0 {
            let l = cx.text().shape(&self.title, FontId::UI, m.ui, th.quick_fg);
            scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, y), title_h);
            y += title_h;
        }
        y += pad;
        self.input.style = TextInputStyle {
            font: FontId::UI,
            font_size: m.ui,
            text: th.input_fg,
            placeholder: th.input_placeholder,
            background: th.input_bg,
            border: th.input_border,
            focus_border: th.focus_border,
            selection: th.selection,
            caret: th.input_fg,
            radius: 2.0,
            padding: m.px(6.0),
        };
        self.input.paint(scene, cx, Rect::new(r.x + pad, y, r.w - pad * 2.0, input_h));
        y += input_h + pad;
        if msg_h > 0.0 {
            let l = cx.text().shape(&self.message, FontId::UI, m.ui, th.desc_fg);
            scene.push_clip(Rect::new(r.x + pad, y, r.w - pad * 2.0, msg_h));
            scene.draw_text_line(&l, Point::new(r.x + m.px(11.0), y), msg_h);
            scene.pop_clip();
            y += msg_h;
        }
        let list_top = y;
        scene.push_clip(Rect::new(r.x, list_top, r.w, list_h));
        for (k, idx) in (self.scroll..self.scroll + n_rows).enumerate() {
            let item = &self.items[idx];
            let rr = Rect::new(r.x + pad, list_top + k as f32 * row_h, r.w - pad * 2.0, row_h);
            let sel = idx == self.selected;
            if sel {
                scene.fill_rounded(rr, 3.0, th.quick_focus_bg);
            } else if self.hover == Some(idx) {
                scene.fill_rounded(rr, 3.0, th.list_hover_bg);
            }
            let fg = if sel { th.quick_focus_fg } else { th.quick_fg };
            let mut x = rr.x + m.px(8.0);
            if let Some(ic) = item.icon {
                let s = m.px(14.0);
                icons::draw(scene, ic, Rect::new(x, rr.y + (row_h - s) * 0.5, s, s), th.icon_fg);
                x += s + m.px(6.0);
            } else if matches!(self.mode, QuickMode::Files) {
                // A file row: its file-type mark, centred in a 14 px box.
                let (s, s6) = (m.px(14.0), m.px(6.0));
                let g = crate::filemark::group(&item.label, None);
                scene.fill_rounded(Rect::new((x + (s - s6) * 0.5).round(), (rr.y + (row_h - s6) * 0.5).round(), s6, s6), m.px(2.0), th.file_marks[g.index()]);
                x += s + m.px(8.0);
            }
            let label = shape_highlighted(cx, &item.label, &item.highlights, m.ui, fg, th.list_highlight_fg, true);
            scene.draw_text_line(&label, Point::new(x, rr.y), row_h);
            x += label.width() + m.px(8.0);
            // Right side: keybinding caps or group label.
            let mut right = rr.right() - m.px(6.0);
            if let Some(kb) = &item.keybinding {
                for part in kb.split(' ').rev() {
                    for (pi, key) in part.split('+').rev().enumerate() {
                        let kl = cx.text().shape(key, FontId::UI, m.ui_small, th.keybinding_fg);
                        let cw = kl.width() + m.px(8.0);
                        let cap = Rect::new(right - cw, rr.y + m.px(3.0), cw, row_h - m.px(6.0));
                        scene.rect(
                            cap,
                            RectStyle {
                                fill: th.keybinding_bg,
                                border_color: th.keybinding_border,
                                border_width: 1.0,
                                radius: 3.0,
                            },
                        );
                        scene.draw_text_line(&kl, Point::new(cap.x + m.px(4.0), cap.y), cap.h);
                        right = cap.x - m.px(2.0);
                        let _ = pi;
                    }
                    right -= m.px(4.0);
                }
            }
            if let Some(g) = &item.group
                && item.keybinding.is_none()
            {
                let gl = cx.text().shape(g, FontId::UI, m.ui_small + 1.0, th.desc_fg);
                right -= gl.width();
                scene.draw_text_line(&gl, Point::new(right, rr.y), row_h);
                right -= m.px(8.0);
            }
            if !item.description.is_empty() && x < right {
                let dl = shape_highlighted(
                    cx,
                    &item.description,
                    &item.desc_highlights,
                    m.ui_small + 1.0,
                    if sel { fg.fade(0.85) } else { th.desc_fg },
                    th.list_highlight_fg,
                    false,
                );
                scene.push_clip(Rect::new(x, rr.y, (right - x).max(0.0), row_h));
                scene.draw_text_line(&dl, Point::new(x, rr.y), row_h);
                scene.pop_clip();
            }
            if let Some(g) = &item.group
                && k > 0
            {
                let _ = g;
                scene.fill_rect(Rect::new(rr.x, rr.y, rr.w, 1.0), th.widget_border);
            }
            self.rows.push((rr, idx));
        }
        scene.pop_clip();
        scene.pop_layer();
    }
}

/// Shape `text` with `hl` byte positions bolded in `hl_color`.
fn shape_highlighted(
    cx: &mut Cx,
    text: &str,
    hl: &[usize],
    size: f32,
    fg: Color,
    hl_color: Color,
    bold: bool,
) -> std::sync::Arc<ferrum_gfx::ShapedLine> {
    if hl.is_empty() {
        return cx.text().shape(text, FontId::UI, size, fg);
    }
    let mut runs: Vec<(std::ops::Range<usize>, TextStyle)> = Vec::new();
    let mut pos = 0;
    let mut sorted: Vec<usize> = hl.iter().copied().filter(|&i| i < text.len()).collect();
    sorted.sort_unstable();
    sorted.dedup();
    for i in sorted {
        if !text.is_char_boundary(i) || i < pos {
            continue;
        }
        let end = i + text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        if i > pos {
            runs.push((pos..i, TextStyle::color(fg)));
        }
        let mut st = TextStyle::color(hl_color);
        st.bold = bold;
        runs.push((i..end, st));
        pos = end;
    }
    if pos < text.len() {
        runs.push((pos..text.len(), TextStyle::color(fg)));
    }
    cx.text().shape_line(text, FontId::UI, size, &runs)
}
