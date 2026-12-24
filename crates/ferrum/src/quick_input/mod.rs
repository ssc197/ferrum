//! Quick input: one reusable widget on a top layer for the command palette, quick open,
//! go to line, theme / language pickers, generic picks, text prompts and the secret step
//! ([`QuickMode::Secret`]: a [`SecretInput`] takes the text input's place).

mod providers;

pub use providers::{
    accept, cancel, open_commands, open_files, open_goto_line, open_languages, open_pick, open_prompt,
    open_secret_prompt, open_themes, refresh, selection_moved, show, split_line_suffix,
};

use crate::icons::{self, Icon};
use crate::secret_input::SecretInput;
use ferrum_vault::secret::SecretValue;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::{TextInput, TextInputStyle};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, TextStyle};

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
    /// Drawn as a button (the row that acts on what is shown, not one more entry of the list).
    pub button: bool,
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
pub type SecretCallback = Box<dyn FnOnce(&mut Workbench, &mut Cx, SecretValue)>;
/// Validates a secret before the secret step accepts it (`Err` holds the reason shown).
pub type SecretCheck = fn(&str) -> Result<(), String>;

pub enum QuickMode {
    Commands,
    Files,
    GotoLine,
    Themes { original: String },
    Languages,
    Pick { items: Vec<QuickItem>, on_pick: Option<PickCallback> },
    Prompt { on_accept: Option<PromptCallback> },
    /// A secret (a passphrase, a key): typed into [`QuickInput::secret`], never into the text
    /// input. Enter runs `check` on it (an error replaces the message and keeps the prompt);
    /// then the prompt closes and `on_accept` gets the value. Closing any other way wipes it.
    Secret { check: Option<SecretCheck>, on_accept: Option<SecretCallback> },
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
            QuickMode::Secret { .. } => "secret",
            QuickMode::Path(_) => "path",
        }
    }
}

pub struct QuickInput {
    pub mode: QuickMode,
    pub input: TextInput,
    /// The secret step's input ([`QuickMode::Secret`] only); painted and fed in place of
    /// `input`, which stays empty.
    pub secret: Option<SecretInput>,
    pub items: Vec<QuickItem>,
    pub selected: usize,
    /// The id of the row to select again whenever the filter is empty (the agent menu's Quick Pick:
    /// the agent used last, so deleting what was typed never leaves Terminal selected).
    pub preselect: Option<String>,
    pub scroll: usize,
    pub title: String,
    /// Informational line shown instead of / above items (go to line, prompts).
    pub message: String,
    pub rect: Rect,
    input_rect: Rect,
    rows: Vec<(Rect, usize)>,
    /// Last text the items were computed for.
    pub(crate) computed_for: Option<String>,
    pub(crate) finder_version: u64,
    pub hover: Option<usize>,
    pub hooks: QuickHooks,
    /// The feature that opened it, when switching that feature off has to close it
    /// (`vault::OWNER`).
    pub owner: Option<&'static str>,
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
            secret: None,
            items: Vec::new(),
            selected: 0,
            preselect: None,
            scroll: 0,
            title: String::new(),
            message: String::new(),
            rect: Rect::ZERO,
            input_rect: Rect::ZERO,
            rows: Vec::new(),
            computed_for: None,
            finder_version: u64::MAX,
            hover: None,
            hooks: QuickHooks::default(),
            owner: None,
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
                        // Choosing a folder: a click on a listed folder goes into it, so a
                        // folder further down can be reached by mouse; "Open this folder" (or
                        // Enter on the row) is what opens one.
                        if d.purpose.is_folder() && self.items.get(*i).is_some_and(|it| it.id.starts_with('d')) {
                            return QuickOutcome::Complete;
                        }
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
        if let Some(secret) = self.secret.as_mut() {
            // no items to refresh: a change only repaints
            let r = secret.event(ev, cx);
            return if r.cancelled {
                QuickOutcome::Cancel
            } else if r.submitted {
                QuickOutcome::Accept
            } else {
                QuickOutcome::None
            };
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

    /// The box: 600 wide (at most the window less 32), centred, its top
    /// at `top`; radius 14, `quickInput.background`, a 1 px popup border, elevation 2,
    /// padding 8. The optional title row (32), the 36 px input, the message row (28), then
    /// the list 4 px below the input: rows of `quick_row_h`, radius 6, padding 0 10.
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, top: f32, th: &UiTheme, m: &Metrics) {
        self.rows.clear();
        let w = m.px(600.0).min(area.w - m.px(32.0)).max(m.px(120.0));
        let row_h = m.quick_row_h;
        let pad = m.px(8.0);
        let input_h = m.px(36.0);
        let label_fs = m.px(12.0);
        let n_rows = self.items.len().saturating_sub(self.scroll).min(MAX_ROWS);
        let msg_h = if self.message.is_empty() { 0.0 } else { m.px(28.0) };
        let title_h = if self.title.is_empty() { 0.0 } else { m.px(32.0) };
        // A group separator: 6 px of space and a 1 px line above the group's first row.
        let sep_h = m.px(6.0) + 1.0;
        let seps = (self.scroll..self.scroll + n_rows).enumerate().filter(|(k, i)| *k > 0 && self.items[*i].group.is_some()).count();
        let list_h = n_rows as f32 * row_h + seps as f32 * sep_h;
        let list_gap = if n_rows > 0 { m.px(4.0) } else { 0.0 };
        let h = pad + title_h + input_h + msg_h + list_gap + list_h + pad;
        let r = Rect::new((area.x + (area.w - w) * 0.5).round(), top, w, h);
        self.rect = r;
        scene.push_layer();
        let border = th.popup_border;
        crate::view_kit::popup_box(scene, th, m, r, m.px(14.0), th.quick_bg, border, 2);
        let mut y = r.y + pad;
        if title_h > 0.0 {
            let l = crate::view_kit::ellipsize(cx, &self.title, crate::workbench::UI_SEMIBOLD, m.ui, r.w - pad * 4.0, th.text_strong);
            scene.draw_text_line(&l, Point::new((r.x + (r.w - l.width()) * 0.5).round(), y), title_h);
            y += title_h;
        }
        let style = TextInputStyle {
            font: FontId::UI,
            font_size: m.ui,
            text: th.input_fg,
            placeholder: th.input_placeholder,
            background: th.editor_bg,
            border,
            focus_border: th.focus_border,
            selection: th.text_selection,
            caret: th.input_fg,
            radius: m.px(8.0),
            padding: m.px(12.0),
        };
        self.input_rect = Rect::new(r.x + pad, y, r.w - pad * 2.0, input_h);
        if let Some(secret) = self.secret.as_mut() {
            secret.style = style;
            secret.paint(scene, cx, self.input_rect);
        } else {
            self.input.style = style;
            self.input.paint(scene, cx, self.input_rect);
        }
        y += input_h;
        if msg_h > 0.0 {
            let l = cx.text().shape(&self.message, FontId::UI, label_fs, th.desc_fg);
            scene.push_clip(Rect::new(r.x + pad, y, r.w - pad * 2.0, msg_h));
            scene.draw_text_line(&l, Point::new(r.x + pad + m.px(12.0), y), msg_h);
            scene.pop_clip();
            y += msg_h;
        }
        let list_top = y + list_gap;
        let list = Rect::new(r.x + pad, list_top, r.w - pad * 2.0, list_h);
        let scrollbar = self.items.len() > MAX_ROWS;
        scene.push_clip(list);
        let hl = th.list_highlight_fg;
        let mut ry = list_top;
        for (k, idx) in (self.scroll..self.scroll + n_rows).enumerate() {
            let item = &self.items[idx];
            if item.group.is_some() && k > 0 {
                ry += m.px(6.0);
                scene.fill_rect(Rect::new(list.x, ry, list.w, 1.0), th.get("pickerGroup.border", th.popup_border));
                ry += 1.0;
            }
            let rr = Rect::new(list.x, ry, list.w, row_h);
            ry += row_h;
            let sel = idx == self.selected;
            if sel {
                scene.fill_rounded(rr, m.px(6.0), th.quick_focus_bg);
            } else if self.hover == Some(idx) {
                scene.fill_rounded(rr, m.px(6.0), th.list_hover_bg);
            }
            let fg = if sel { th.quick_focus_fg } else { th.quick_fg };
            let mut x = rr.x + m.px(10.0);
            let s = m.px(14.0);
            if item.button {
                // a filled button with its icon and name; the description follows it
                let label = cx.text().shape(&item.label, crate::workbench::UI_MEDIUM, m.ui, th.button_fg);
                let (px, py) = (m.px(8.0), m.px(3.0));
                let w = px + if item.icon.is_some() { s + m.px(6.0) } else { 0.0 } + label.width() + px;
                let b = Rect::new((rr.x + m.px(6.0)).round(), (rr.y + py).round(), w.round(), (row_h - py * 2.0).round());
                scene.fill_rounded(b, m.px(5.0), th.button_bg);
                let mut bx = b.x + px;
                if let Some(ic) = item.icon {
                    icons::draw(scene, ic, Rect::new(bx, (rr.y + (row_h - s) * 0.5).round(), s, s), th.button_fg);
                    bx += s + m.px(6.0);
                }
                scene.draw_text_line(&label, Point::new(bx, rr.y), row_h);
                x = b.right() + m.px(10.0);
            } else if let Some(ic) = item.icon {
                icons::draw(scene, ic, Rect::new(x, (rr.y + (row_h - s) * 0.5).round(), s, s), th.icon_fg);
                x += s + m.px(8.0);
            } else if matches!(self.mode, QuickMode::Files) {
                // A file row: its file-type mark, centred in a 14 px box.
                let s6 = m.px(6.0);
                let g = crate::filemark::group(&item.label, None);
                scene.fill_rounded(Rect::new((x + (s - s6) * 0.5).round(), (rr.y + (row_h - s6) * 0.5).round(), s6, s6), m.px(2.0), th.file_marks[g.index()]);
                x += s + m.px(8.0);
            }
            if !item.button {
                let label = shape_highlighted(cx, &item.label, &item.highlights, m.ui, fg, hl);
                scene.draw_text_line(&label, Point::new(x, rr.y), row_h);
                x += label.width() + m.px(8.0);
            }
            // Right side: the keybinding (keys separated by spaces, no key caps) or the
            // group's name.
            let mut right = rr.right() - m.px(10.0) - if scrollbar { m.px(4.0) } else { 0.0 };
            if let Some(kb) = &item.keybinding {
                let text = kb.split(' ').map(|chord| chord.replace('+', " ")).collect::<Vec<_>>().join("  ");
                let kl = cx.text().shape(&text, FontId::UI, label_fs, th.text_subtle);
                right -= kl.width();
                scene.draw_text_line(&kl, Point::new(right.round(), rr.y), row_h);
                right -= m.px(12.0);
            } else if let Some(g) = &item.group {
                let gl = cx.text().shape(g, crate::workbench::UI_MEDIUM, m.ui_small, th.get("pickerGroup.foreground", th.desc_fg));
                right -= gl.width();
                scene.draw_text_line(&gl, Point::new(right.round(), rr.y), row_h);
                right -= m.px(12.0);
            }
            if !item.description.is_empty() && x < right {
                let dl = shape_highlighted(cx, &item.description, &item.desc_highlights, label_fs, th.text_subtle, hl);
                scene.push_clip(Rect::new(x, rr.y, (right - x).max(0.0), row_h));
                scene.draw_text_line(&dl, Point::new(x, rr.y), row_h);
                scene.pop_clip();
            }
            self.rows.push((rr, idx));
        }
        scene.pop_clip();
        // Scroll bar: 6 px, inside the right padding.
        if scrollbar && list_h > 0.0 {
            let n = self.items.len() as f32;
            let track = Rect::new(r.right() - pad + 1.0, list.y, m.px(6.0).min(pad - 1.0), list.h);
            let th_h = (track.h * MAX_ROWS as f32 / n).max(m.px(20.0)).min(track.h);
            let max_scroll = (self.items.len() - MAX_ROWS) as f32;
            let ty = track.y + (track.h - th_h) * (self.scroll as f32 / max_scroll).min(1.0);
            scene.fill_rounded(Rect::new(track.x, ty.round(), track.w, th_h.round()), track.w * 0.5, th.get("scrollbarSlider.background", th.desc_fg.fade(0.3)));
        }
        scene.pop_layer();
    }

    /// Painted rects for scripted tests: the box, the input and each visible row.
    pub fn dump_rects(&self) -> serde_json::Value {
        let j = |r: Rect| serde_json::json!([r.x, r.y, r.w, r.h]);
        serde_json::json!({
            "rect": j(self.rect),
            "input": j(self.input_rect),
            "rows": self.rows.iter().map(|(r, _)| j(*r)).collect::<Vec<_>>(),
        })
    }
}

/// Shape `text` with `hl` byte positions in `hl_color` (colour only, no bold).
pub(crate) fn shape_highlighted(cx: &mut Cx, text: &str, hl: &[usize], size: f32, fg: Color, hl_color: Color) -> std::sync::Arc<ferrum_gfx::ShapedLine> {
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
        runs.push((i..end, TextStyle::color(hl_color)));
        pos = end;
    }
    if pos < text.len() {
        runs.push((pos..text.len(), TextStyle::color(fg)));
    }
    cx.text().shape_line(text, FontId::UI, size, &runs)
}
