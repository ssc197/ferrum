//! Keyboard, text, mouse and wheel handling for the terminal view.

use crate::host::term::Answer;
use super::{Tab, TerminalView, UiHit};
use crate::menu::MenuEntry;
use crate::statusbar::StatusItem;
use crate::workbench::Workbench;
use ferrum_gfx::{Cx, Event, Key, Modifiers, MouseButton, Point, Rect};
use ferrum_term::{MouseEvent, MouseKind, SearchDirection, SelectionKind, TermKey, TermMods};

/// Opens `uri` with `xdg-open` on a worker thread. Only `http` / `https` links are allowed
/// (`mailto:` is refused: query parameters such as `attach=` make mail clients attach
/// local files).
/// The status text of a hovered link (an OSC 8 link names its real target).
pub fn link_text(info: &ferrum_term::LinkInfo) -> String {
    if info.is_osc8 && info.visible_text != info.uri {
        format!("Ctrl+Click to open: {}  (shown as \"{}\")", info.uri, info.visible_text)
    } else {
        format!("Ctrl+Click to open: {}", info.uri)
    }
}

pub fn open_uri(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    let ok = ["http://", "https://"].iter().any(|s| lower.starts_with(s))
        && !uri.chars().any(|c| c.is_control() || c.is_whitespace());
    if !ok {
        return false;
    }
    let uri = uri.to_string();
    std::thread::spawn(move || {
        match std::process::Command::new("xdg-open")
            .arg(&uri)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut c) => {
                let _ = c.wait();
            }
            Err(e) => log::warn!("xdg-open failed: {e}"),
        }
    });
    true
}

/// Encode a key press for the shell. Returns false when the key has no encoding.
pub(crate) fn send_key(tab: &Tab, key: Key, mods: Modifiers, text: Option<&str>) -> bool {
    if mods.meta {
        return false;
    }
    if let Some(t) = text
        && !t.is_empty()
        && !mods.ctrl
        && !mods.alt
    {
        tab.term.scroll_to_bottom();
        tab.term.write(t.as_bytes());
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
    tab.term.key_input(tk, tm)
}

fn term_button(b: MouseButton) -> Option<ferrum_term::MouseButton> {
    match b {
        MouseButton::Left => Some(ferrum_term::MouseButton::Left),
        MouseButton::Middle => Some(ferrum_term::MouseButton::Middle),
        MouseButton::Right => Some(ferrum_term::MouseButton::Right),
        _ => None,
    }
}

fn tmods(m: Modifiers) -> TermMods {
    TermMods { shift: m.shift, ctrl: m.ctrl, alt: m.alt }
}

impl TerminalView {
    /// Viewport cell under `pos` (clamped) and whether the pointer is in its right half.
    fn cell_at(&self, pos: Point) -> (usize, usize, bool) {
        let Some(tab) = self.tabs.get(self.active) else { return (0, 0, false) };
        let (cols, rows) = (tab.buf.cols.max(1), tab.buf.rows.max(1));
        let fx = ((pos.x - self.geo.origin.x) / self.geo.cw).max(0.0);
        let fy = ((pos.y - self.geo.origin.y) / self.geo.ch).max(0.0);
        let col = (fx.floor() as usize).min(cols - 1);
        let row = (fy.floor() as usize).min(rows - 1);
        (row, col, fx.fract() >= 0.5)
    }

    fn sb_metrics(&self) -> ferrum_gfx::ui::ScrollMetrics {
        let ch = self.geo.ch;
        match self.tabs.get(self.active) {
            Some(t) => {
                let total = t.term.total_lines();
                let rows = t.buf.rows;
                let off = total.saturating_sub(rows).saturating_sub(t.term.scroll_offset());
                ferrum_gfx::ui::ScrollMetrics {
                    viewport: rows as f32 * ch,
                    content: (total as f32 * ch).max(rows as f32 * ch),
                    offset: off as f32 * ch,
                }
            }
            None => Default::default(),
        }
    }

    fn apply_sb_offset(&mut self, off: f32) {
        let ch = self.geo.ch;
        let Some(tab) = self.tabs.get(self.active) else { return };
        let (total, rows) = (tab.term.total_lines(), tab.buf.rows);
        let from_top = (off / ch).round() as usize;
        let target = total.saturating_sub(rows).saturating_sub(from_top) as i32;
        tab.term.scroll(target - tab.term.scroll_offset() as i32);
    }

    pub(crate) fn copy_selection(&mut self, cx: &mut Cx) -> bool {
        let Some(tab) = self.tabs.get(self.active) else { return false };
        // A remote terminal answers later (the clipboard is set then); its mirror says
        // whether there is a selection to copy.
        let remote_sel = tab.term.is_remote() && tab.term.has_selection();
        match self.ask_selection(super::Ask::Copy) {
            Some(t) if !t.is_empty() => {
                cx.clipboard_set(t);
                true
            }
            _ => remote_sel,
        }
    }

    pub(crate) fn paste_clipboard(&mut self, cx: &mut Cx) {
        if let Some(text) = cx.clipboard_get()
            && !text.is_empty()
            && let Some(tab) = self.tabs.get(self.active)
            && tab.exited.is_none()
        {
            tab.term.paste(&text);
            self.touch();
        }
    }

    // ------------------------------------------------------------------ find

    pub(crate) fn open_find(&mut self) {
        self.find.open = true;
        self.find.input.set_focused(true);
        self.find.input.select_all();
    }

    pub(crate) fn close_find(&mut self) {
        self.find.open = false;
        self.find.input.set_focused(false);
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.term.search_clear();
            t.find_match = None;
        }
    }

    pub(crate) fn run_search(&mut self, dir: SearchDirection) {
        let q = self.find.input.text().to_string();
        if let Some(t) = self.tabs.get_mut(self.active) {
            if q.is_empty() {
                t.term.search_clear();
                t.find_match = None;
            } else {
                match t.term.search(&q, dir) {
                    Answer::Now(m) => t.find_match = m,
                    Answer::Later(id) => {
                        t.asks.insert(id, super::Ask::Find);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ events

    pub(super) fn handle_event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        match ev {
            Event::KeyDown { key, mods, text, .. } => {
                if key.is_modifier() {
                    return true;
                }
                if self.find.open && self.find.input.is_focused() {
                    match key {
                        Key::Escape => self.close_find(),
                        Key::Enter => self.run_search(if mods.shift { SearchDirection::Backward } else { SearchDirection::Forward }),
                        _ => {
                            let r = self.find.input.event(ev, cx);
                            if r.changed {
                                self.run_search(SearchDirection::Forward);
                            }
                        }
                    }
                    return true;
                }
                if self.find.open && *key == Key::Escape {
                    self.close_find();
                    return true;
                }
                if self.tabs.is_empty() && !self.user_started && *key == Key::Enter {
                    self.user_opened();
                    return true;
                }
                let Some(tab) = self.tabs.get(self.active) else { return false };
                if tab.exited.is_some() {
                    self.close_tab(self.active, wb, cx);
                    return true;
                }
                tab.term.selection_clear();
                let sent = send_key(tab, *key, *mods, text.as_deref());
                self.touch();
                sent
            }
            Event::TextInput(t) => {
                if self.find.open && self.find.input.is_focused() {
                    let r = self.find.input.event(ev, cx);
                    if r.changed {
                        self.run_search(SearchDirection::Forward);
                    }
                    return true;
                }
                if let Some(tab) = self.tabs.get(self.active)
                    && tab.exited.is_none()
                {
                    tab.term.scroll_to_bottom();
                    tab.term.write(t.as_bytes());
                    self.touch();
                }
                true
            }
            Event::ImePreedit { .. } => true,
            Event::MouseDown { button, pos, click_count, mods } => self.mouse_down(wb, cx, rect, *button, *pos, *click_count, *mods, ev),
            Event::MouseMove { pos, mods } => self.mouse_move(wb, *pos, *mods, ev, cx),
            Event::MouseUp { button, pos, mods } => self.mouse_up(cx, *button, *pos, *mods, ev),
            Event::Scroll { delta, pos, mods, .. } => self.wheel(rect, delta.y, *pos, *mods),
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn mouse_down(&mut self, wb: &mut Workbench, cx: &mut Cx, rect: Rect, button: MouseButton, pos: Point, clicks: u32, mods: Modifiers, ev: &Event) -> bool {
        if !rect.contains(pos) {
            return false;
        }
        self.touch();
        if self.tabs.is_empty() && !self.user_started && button == MouseButton::Left {
            self.user_opened();
            return true;
        }
        if self.find.open {
            let r = self.find.input.event(ev, cx);
            if r.handled || self.geo.find.contains(pos) {
                return true;
            }
        }
        if button == MouseButton::Left
            && let Some((_, hit)) = self.geo.hits.iter().find(|(r, _)| r.contains(pos)).copied()
        {
            match hit {
                UiHit::Tab(i) => self.switch_to(i, cx),
                UiHit::Kill(i) => self.close_tab(i, wb, cx),
                UiHit::KillActive => self.close_tab(self.active, wb, cx),
                UiHit::New => self.request_new(),
            }
            return true;
        }
        if self.tabs.is_empty() {
            return true;
        }
        if button == MouseButton::Left && self.geo.track.contains(pos) {
            let (m, style) = (self.sb_metrics(), crate::editor::paint_style(&wb.theme));
            let track = self.geo.track;
            if let Some(off) = self.scrollbar.mouse_down(pos, track, m, &style) {
                self.apply_sb_offset(off);
                return true;
            }
        }
        let (row, col, right) = self.cell_at(pos);
        let Some(tab) = self.tabs.get_mut(self.active) else { return true };
        if tab.exited.is_some() {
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
                        wb.notify(crate::notify::Level::Warning, "Only http and https links can be opened from the terminal.");
                    }
                    return true;
                }
                Answer::Now(None) => {}
                // Remote: the link (if any) is opened when the answer arrives.
                Answer::Later(id) => {
                    tab.asks.insert(id, super::Ask::OpenLink);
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
            MouseButton::Middle => self.paste_clipboard(cx),
            MouseButton::Right => {
                let entries = vec![
                    MenuEntry::item("Copy", "workbench.action.terminal.copySelection"),
                    MenuEntry::item("Paste", "workbench.action.terminal.paste"),
                    MenuEntry::Separator,
                    MenuEntry::item("Select All", "workbench.action.terminal.selectAll"),
                    MenuEntry::item("Clear", "workbench.action.terminal.clear"),
                    MenuEntry::Separator,
                    MenuEntry::item("New Terminal", "workbench.action.terminal.new"),
                    MenuEntry::item("Kill Terminal", "workbench.action.terminal.kill"),
                ];
                wb.open_context_menu(pos, entries);
            }
            _ => return false,
        }
        true
    }

    fn mouse_move(&mut self, wb: &mut Workbench, pos: Point, mods: Modifiers, ev: &Event, cx: &mut Cx) -> bool {
        if self.find.open && self.find.input.event(ev, cx).handled {
            return true;
        }
        let (m, style) = (self.sb_metrics(), crate::editor::paint_style(&wb.theme));
        let track = self.geo.track;
        if let Some(off) = self.scrollbar.mouse_move(pos, track, m, &style) {
            self.apply_sb_offset(off);
            return true;
        }
        let (row, col, right) = self.cell_at(pos);
        let grid = self.geo.grid;
        let ch = self.geo.ch;
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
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
        if reporting && tab.exited.is_none() {
            tab.term.mouse_event(MouseEvent { kind: MouseKind::Move(tab.reported), row, col, mods: tmods(mods) });
            return true;
        }
        // Ctrl+hover: show the real link target in the status bar.
        let mut shown = false;
        if mods.ctrl && grid.contains(pos) && tab.exited.is_none() {
            match tab.term.link_info_at(row, col) {
                Answer::Now(Some(info)) => {
                    wb.status.set(StatusItem::new("terminal.link", link_text(&info)).left(-1000));
                    shown = true;
                }
                Answer::Now(None) => {}
                // Remote: the status item follows the answer.
                Answer::Later(id) => {
                    tab.asks.insert(id, super::Ask::HoverLink);
                    shown = true;
                }
            }
        }
        if !shown && self.link_shown {
            wb.status.remove("terminal.link");
        }
        self.link_shown = shown;
        shown
    }

    fn mouse_up(&mut self, cx: &mut Cx, button: MouseButton, pos: Point, mods: Modifiers, ev: &Event) -> bool {
        let sb = self.scrollbar.mouse_up();
        if self.find.open {
            self.find.input.event(ev, cx);
        }
        let (row, col, _) = self.cell_at(pos);
        let copy_on_select = self.settings.copy_on_select;
        let mut copy = false;
        if let Some(tab) = self.tabs.get_mut(self.active) {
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
        }
        if copy {
            self.copy_selection(cx);
        }
        sb
    }

    fn wheel(&mut self, rect: Rect, dy: f32, pos: Point, mods: Modifiers) -> bool {
        if !rect.contains(pos) || dy == 0.0 {
            return false;
        }
        let (row, col, _) = self.cell_at(pos);
        let ch = self.geo.ch;
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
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
}
