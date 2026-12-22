//! The terminal view's own events (find bar, tab list, placeholder), handing keys, the
//! pointer and the wheel to the active tab's [`Surface`](super::surface::Surface); link
//! opening.

use crate::host::term::Answer;
use super::surface::SurfaceGeo;
use super::{TerminalView, UiHit};
use crate::workbench::Workbench;
use ferrum_gfx::{Cx, Event, Key, MouseButton, Point, Rect};
use ferrum_term::SearchDirection;

/// Opens `uri` with the platform's opener on a worker thread. Only `http` / `https` links are allowed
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
    // the platform's opener (xdg-open, open, ShellExecuteW), on this machine also in a remote
    // window; checked first so the answer is synchronous, launched on a worker
    // (ShellExecute can take a while)
    if ferrum_platform::open::validate_url(uri).is_err() {
        return false;
    }
    let uri = uri.to_string();
    std::thread::spawn(move || {
        if let Err(e) = ferrum_platform::open::open_url(&uri) {
            // never the address: it is the program's text
            log::warn!("opening a link failed: {}", e.kind());
        }
    });
    true
}

/// Like [`open_uri`], for a link of the chat: `mailto:` addresses too.
pub fn open_link(uri: &str) -> bool {
    if ferrum_platform::open::validate_link(uri).is_err() {
        return false;
    }
    let uri = uri.to_string();
    std::thread::spawn(move || {
        if let Err(e) = ferrum_platform::open::open_link(&uri) {
            // never the address: it is the program's text
            log::warn!("opening a link failed: {}", e.kind());
        }
    });
    true
}

impl TerminalView {
    /// The geometry the active surface was last painted with, for an event in `rect`.
    fn surface_geo(&self, rect: Rect) -> SurfaceGeo {
        SurfaceGeo { rect, grid: self.geo.grid, track: self.geo.track, cw: self.geo.cw, ch: self.geo.ch }
    }

    pub(crate) fn copy_selection(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.surface.copy(wb, cx)
    }

    pub(crate) fn paste_clipboard(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        if let Some(tab) = self.tabs.get_mut(self.active)
            && tab.surface.paste(wb, cx)
        {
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
            t.surface.term.search_clear();
            t.surface.find_match = None;
        }
    }

    pub(crate) fn run_search(&mut self, dir: SearchDirection) {
        let q = self.find.input.text().to_string();
        if let Some(t) = self.tabs.get_mut(self.active) {
            if q.is_empty() {
                t.surface.term.search_clear();
                t.surface.find_match = None;
            } else {
                match t.surface.term.search(&q, dir) {
                    Answer::Now(m) => t.surface.find_match = m,
                    Answer::Later(id) => {
                        t.surface.asks.insert(id, super::Ask::Find);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ events

    pub(super) fn handle_event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        match ev {
            Event::KeyDown { key, mods, .. } => {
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
                let Some(tab) = self.tabs.get_mut(self.active) else { return false };
                if tab.exited.is_some() {
                    self.close_tab(self.active, wb, cx);
                    return true;
                }
                let sent = tab.surface.key(wb, ev, cx, &self.styles.style);
                self.touch();
                sent
            }
            Event::TextInput(_) => {
                if self.find.open && self.find.input.is_focused() {
                    let r = self.find.input.event(ev, cx);
                    if r.changed {
                        self.run_search(SearchDirection::Forward);
                    }
                    return true;
                }
                if let Some(tab) = self.tabs.get_mut(self.active)
                    && tab.exited.is_none()
                {
                    tab.surface.key(wb, ev, cx, &self.styles.style);
                    self.touch();
                }
                true
            }
            Event::ImePreedit { .. } => true,
            Event::MouseDown { button, pos, .. } => self.mouse_down(wb, cx, rect, *button, *pos, ev),
            Event::MouseMove { .. } => self.mouse_move(wb, ev, cx, rect),
            Event::MouseUp { .. } => self.mouse_up(wb, ev, cx, rect),
            Event::Scroll { .. } => self.wheel(wb, ev, cx, rect),
            _ => false,
        }
    }

    fn mouse_down(&mut self, wb: &mut Workbench, cx: &mut Cx, rect: Rect, button: MouseButton, pos: Point, ev: &Event) -> bool {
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
            && let Some((at, hit)) = self.geo.hits.iter().find(|(r, _)| r.contains(pos)).copied()
        {
            match hit {
                UiHit::Tab(i) => self.switch_to(i, cx),
                UiHit::Kill(i) => self.close_tab(i, wb, cx),
                UiHit::KillActive => self.close_tab(self.active, wb, cx),
                UiHit::New => self.request_new(),
                UiHit::NewMenu => super::open_new_menu(wb, at),
            }
            return true;
        }
        if self.tabs.is_empty() {
            return true;
        }
        let geo = self.surface_geo(rect);
        let Some(tab) = self.tabs.get_mut(self.active) else { return true };
        tab.surface.pointer(wb, ev, cx, &geo, &self.styles.style)
    }

    fn mouse_move(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        if self.find.open && self.find.input.event(ev, cx).handled {
            return true;
        }
        let geo = self.surface_geo(rect);
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        // the status bar's link item is the view's (it outlives a closed tab)
        tab.surface.link_shown = self.link_shown;
        let r = tab.surface.pointer(wb, ev, cx, &geo, &self.styles.style);
        self.link_shown = tab.surface.link_shown;
        r
    }

    fn mouse_up(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        if self.find.open {
            self.find.input.event(ev, cx);
        }
        let geo = self.surface_geo(rect);
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.surface.pointer(wb, ev, cx, &geo, &self.styles.style)
    }

    fn wheel(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        let geo = self.surface_geo(rect);
        let Some(tab) = self.tabs.get_mut(self.active) else { return false };
        tab.surface.pointer(wb, ev, cx, &geo, &self.styles.style)
    }
}
