//! The Vault side bar view: a filter box, the template
//! form (when open) and the tree of connections with the vault's banner rows. It was the Vault
//! section of the Agent Customizations view; `view` paints the rows and handles their clicks and
//! keys, `form_view` the form, and this file hosts them: the layout, the scrolling, the focus and
//! the routing of events. In an Agent Mode window the same view is painted into a page of the
//! centre (`agent_mode::pages`).
//!
//! The view holds only what is on screen (selection, scroll, hover, the last frame's hit
//! rectangles); everything a command may change lives in [`super::VaultUi`], so a command run
//! while the view is out of its slot (it is taken out while it handles an event) is never lost.

use super::form_view::{self, FHit};
use super::quick;
use super::view::{self, CHit};
use crate::icons::Icon;
use crate::keymap::ContextKeys;
use crate::view_kit;
use crate::workbench::Workbench;
use crate::workbench::views::SidebarView;
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, TextInput, visible_range};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};
use std::any::Any;

pub const VIEW_ID: &str = "workbench.view.vault";

/// Shown in place of the rows until the first snapshot arrives.
const LOADING: &str = "Loading connections...";
/// Shown when the vault's first load failed (no reason: the reason is never put on screen).
const NOT_OPENED: &str = "The vault could not be opened.";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Filter,
    /// A hit of a row (an index into `VaultView::chits`).
    C(u16),
    /// A hit of the template form (an index into `VaultView::fhits`).
    F(u16),
}

pub struct VaultView {
    filter: TextInput,
    filter_focus: bool,
    selected: Option<String>,
    hover: Option<Hit>,
    hits: Vec<(Rect, Hit)>,
    list_rect: Rect,
    scroll: f32,
    scrollbar: Scrollbar,
    row_h: f32,
    rows_len: usize,
    focused: bool,
    chits: Vec<CHit>,
    fhits: Vec<FHit>,
    form_rect: Rect,
    /// The template form has the keyboard (its rows take keys: single-key bindings stay off).
    form_keys: bool,
    /// A key moved the selection: the next paint scrolls the selected row into view.
    reveal: bool,
}

impl VaultView {
    pub fn new() -> VaultView {
        VaultView {
            filter: TextInput::new().with_placeholder("Filter (e.g. env:prod)"),
            filter_focus: false,
            selected: None,
            hover: None,
            hits: Vec::new(),
            list_rect: Rect::ZERO,
            scroll: 0.0,
            scrollbar: Scrollbar::vertical(),
            row_h: 22.0,
            rows_len: 0,
            focused: false,
            chits: Vec::new(),
            fhits: Vec::new(),
            form_rect: Rect::ZERO,
            form_keys: false,
            reveal: false,
        }
    }

    /// The template form or the Add key form has the keyboard.
    fn form_focused(&self, wb: &Workbench) -> bool {
        form_view::has_focus(wb) || quick::has_focus(wb)
    }

    fn form_blur(&self, wb: &mut Workbench) {
        form_view::blur(wb);
        quick::blur(wb);
    }

    fn form_event(&self, wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
        if quick::is_open(wb) { quick::event(wb, ev, cx) } else { form_view::event(wb, ev, cx) }
    }

    fn set_filter_focus(&mut self, on: bool) {
        self.filter_focus = on;
        self.filter.set_focused(on);
    }

    /// What the view remembers goes when the feature stops (no stale selection when it comes back).
    pub fn reset(&mut self) {
        self.selected = None;
        self.hover = None;
        self.hits.clear();
        self.chits.clear();
        self.fhits.clear();
        self.scroll = 0.0;
        self.rows_len = 0;
        self.form_keys = false;
        self.filter.set_text("");
        self.set_filter_focus(false);
    }

    /// Selectable rows (templates, projects, environments) in order: indices into the tree rows.
    fn selectable(wb: &Workbench) -> Vec<usize> {
        (0..wb.agent.custom.vault.tree.cached().len()).filter(|i| view::selectable(wb, *i)).collect()
    }

    /// Does the hit count at `pos`? A row's hit only inside the list (not under the filter row or
    /// the form); the view's action buttons sit above the list.
    fn live(&self, h: &Hit, pos: Point) -> bool {
        match h {
            Hit::C(i) => self.list_rect.contains(pos) || matches!(self.chits.get(*i as usize), Some(view::CHit::HeaderAct(_) | view::CHit::NewTerminal | view::CHit::AgentModeRow | view::CHit::AgentModeSwitch)),
            _ => true,
        }
    }

    fn click(&mut self, wb: &mut Workbench, cx: &mut Cx, h: Hit, pos: Point, clicks: u32) {
        if let Hit::C(i) = h
            && let Some(h) = self.chits.get(i as usize).cloned()
        {
            view::click(wb, cx, &h, pos, clicks, &mut self.selected);
        }
    }
}

impl Default for VaultView {
    fn default() -> Self {
        Self::new()
    }
}

impl SidebarView for VaultView {
    fn id(&self) -> &'static str {
        VIEW_ID
    }
    fn title(&self) -> String {
        "Vault".into()
    }
    fn icon(&self) -> Icon {
        Icon::Lock
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        // the template form's icon buttons
        if let Some((r, i)) = self.hits.iter().rev().find_map(|(r, h)| match h {
            Hit::F(i) if r.contains(pos) => Some((*r, *i)),
            _ => None,
        }) {
            let text = if quick::is_open(wb) { quick::tooltip(wb, self.fhits.get(i as usize)?)? } else { form_view::tooltip(wb, self.fhits.get(i as usize)?)? };
            return Some(crate::tooltip::Target::new(r, text, crate::tooltip::Place::Below));
        }
        // a row's inline actions and switch
        let (r, i) = self.hits.iter().rev().find_map(|(r, h)| match h {
            Hit::C(i) if r.contains(pos) => Some((*r, *i)),
            _ => None,
        })?;
        let text = view::tooltip(wb, self.chits.get(i as usize)?)?;
        Some(crate::tooltip::Target::new(r, text, crate::tooltip::Place::Below))
    }
    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if !focused {
            self.set_filter_focus(false);
        }
    }
    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        if focused {
            keys.set("vaultFocus", true);
            if self.filter_focus || self.form_keys {
                keys.set("inputFocus", true);
            }
        }
    }
    fn dump_state(&self) -> Value {
        let lr = self.list_rect;
        json!({"selected": self.selected, "focus": self.filter_focus.then_some("Filter"), "rows": self.rows_len, "listRect": [lr.x, lr.y, lr.w, lr.h]})
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        if std::mem::take(&mut super::st(wb).focus_filter) {
            self.set_filter_focus(true);
        }
        // the filter text a command set
        if self.filter.text() != wb.agent.custom.vault.filter {
            let t = wb.agent.custom.vault.filter.clone();
            self.filter.set_text(t);
        }
        self.hits.clear();
        let m = wb.m;
        let th = wb.theme.clone();
        let row_h = m.px(22.0);
        self.row_h = row_h;
        let pad = m.px(8.0);
        self.filter.style = view_kit::input_style(&th, &m);
        let mut y = rect.y + m.px(6.0);
        // the view's actions (Add, Refresh, More) sit at the right of the filter row: the view's
        // title is its header, so there is no row of its own to carry them
        let acts_w = view::actions_width(&m);
        let row = Rect::new(rect.x + pad, y, (rect.w - pad * 2.0).max(0.0), m.px(24.0));
        let fr = Rect::new(row.x, row.y, (row.w - acts_w).max(0.0), row.h);
        self.filter.paint(scene, cx, fr);
        self.hits.push((fr, Hit::Filter));
        y = fr.bottom() + m.px(6.0);
        let chover = match self.hover {
            Some(Hit::C(i)) => self.chits.get(i as usize).cloned(),
            _ => None,
        };
        self.chits.clear();
        // ---- the way to a Vault terminal
        if let Some((r, h)) = view::paint_terminal_button(wb, scene, cx, Rect::new(row.x, y, row.w, m.px(26.0)), chover.as_ref()) {
            self.hits.push((r, Hit::C(self.chits.len() as u16)));
            self.chits.push(h);
            y = r.bottom() + m.px(6.0);
        }
        // ---- Vault in Agent Mode: the view's top row, above the form and the list (always in
        // view)
        let agent_sel = self.selected.as_deref() == Some(view::AGENT_MODE_KEY);
        let agent_focus = focused && !self.filter_focus && !self.form_keys;
        let (ah, ahits) = view::paint_agent_mode_row(wb, scene, cx, Rect::new(rect.x, y, rect.w - m.px(10.0), 0.0), chover.as_ref(), agent_sel, agent_focus);
        let rects = (ahits.first().map(|h| h.0), ahits.get(1).map(|h| h.0));
        for (r, h) in ahits {
            self.hits.push((r, Hit::C(self.chits.len() as u16)));
            self.chits.push(h);
        }
        if let (Some(r), Some(sw)) = rects {
            super::st(wb).agent_mode_painted = Some((r, sw, agent_sel));
        }
        y += ah + m.px(6.0);
        scene.fill_rect(Rect::new(rect.x, y - m.px(4.0), rect.w, m.px(1.0)), th.input_border);
        // ---- the template form (at most 60 % of the view; it scrolls by itself)
        let fhover = match self.hover {
            Some(Hit::F(i)) => self.fhits.get(i as usize).cloned(),
            _ => None,
        };
        self.fhits.clear();
        self.form_rect = Rect::ZERO;
        super::st(wb).form_view.width = rect.w;
        let avail = (rect.bottom() - y).min(rect.h * 0.6);
        // (the Add key form takes the template form's place: one of the two is open)
        let quick_open = quick::is_open(wb);
        // (the Add key form is what the user is doing now: it may take most of the view)
        let fh = if quick_open { quick::height(wb, (rect.bottom() - y).min(rect.h * 0.9)) } else { form_view::height(wb, avail) };
        if fh > 0.0 {
            if self.filter_focus && self.form_focused(wb) {
                self.form_blur(wb);
            }
            let area = Rect::new(rect.x, y, rect.w, fh);
            self.form_rect = area;
            let painted = if quick_open {
                if let Some(q) = super::st(wb).quick.as_mut() {
                    q.hover = fhover.clone();
                    q.width = rect.w;
                }
                quick::paint(wb, scene, cx, area, focused && !self.filter_focus)
            } else {
                super::st(wb).form_view.hover = fhover.clone();
                form_view::paint(wb, scene, cx, area, focused && !self.filter_focus)
            };
            for (r, h) in painted {
                self.hits.push((r, Hit::F(self.fhits.len() as u16)));
                self.fhits.push(h);
            }
            y = area.bottom() + m.px(6.0);
            scene.fill_rect(Rect::new(rect.x, y - m.px(4.0), rect.w, m.px(1.0)), th.input_border);
        }
        if let Some(h) = fhover {
            self.hover = self.fhits.iter().position(|x| *x == h).map(|i| Hit::F(i as u16));
        }
        self.form_keys = focused && self.form_focused(wb);
        // ---- the list
        let body = Rect::new(rect.x, y, rect.w, (rect.bottom() - y).max(0.0));
        self.list_rect = body;
        // the running tests: VS Code's thin progress bar under the view's title, and the one
        // spinner timer (only while something runs)
        crate::agent::customize::progress::kick(wb, cx);
        if super::testing::running(wb) {
            let spin = wb.agent.custom.progress.spin;
            let bw = (rect.w * 0.25).max(m.px(20.0));
            let x = rect.x + (rect.w + bw) * (spin as f32 / 12.0) - bw;
            let bar = Rect::new(x.max(rect.x), rect.y, (x + bw).min(rect.right()) - x.max(rect.x), m.px(2.0));
            scene.fill_rect(bar, th.progress);
        }
        if let Some(k) = view::take_select_request(wb) {
            self.selected = Some(k);
        }
        // a banner row's text room (`paint_row`: the row is 10 narrower than the list; its text
        // starts 28 in and stops 4 short), unzoomed
        let room = (body.w - m.px(10.0) - m.px(32.0)) / m.zoom.max(0.01);
        let n = view::prepare(wb, self.selected.as_deref(), room);
        self.rows_len = n;
        // `vault.open`: the keys on the list, its first row selected (kept until the first snapshot
        // has made the rows)
        if super::st(wb).reveal && (n > 0 || super::st(wb).loaded) {
            super::st(wb).reveal = false;
            self.set_filter_focus(false);
            self.scroll = 0.0;
            if !self.selected.as_deref().is_some_and(view::is_row_key) {
                self.selected = Self::selectable(wb).first().and_then(|i| view::key_of(wb, *i));
            }
        }
        let acts = Rect::new((row.right() - acts_w).max(row.x), row.y, acts_w.min(row.w), row.h);
        for (r, h) in view::paint_actions(wb, scene, cx, acts, chover.as_ref()) {
            self.hits.push((r, Hit::C(self.chits.len() as u16)));
            self.chits.push(h);
        }
        let mut cpainted = Vec::new();
        let content_h = n as f32 * row_h;
        self.scroll = self.scroll.clamp(0.0, (content_h - body.h).max(0.0));
        // a key moved the selection: scroll its row into view
        if std::mem::take(&mut self.reveal)
            && let Some(k) = self.selected.clone()
            && let Some(i) = (0..n).find(|i| view::key_of(wb, *i).as_deref() == Some(k.as_str()))
        {
            let top = i as f32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + body.h {
                self.scroll = (top + row_h - body.h).max(0.0);
            }
        }
        scene.push_clip(body);
        if n == 0 {
            let c = &wb.agent.custom.vault;
            let msg = if c.loaded && c.error.is_some() && c.snap.is_none() { NOT_OPENED } else if c.snap.is_none() { LOADING } else { "" };
            if !msg.is_empty() {
                let l = view_kit::ellipsize(cx, msg, FontId::UI, m.ui, (body.w - m.px(40.0)).max(0.0), th.desc_fg);
                scene.draw_text_line(&l, Point::new(body.x + m.px(20.0), body.y + m.px(4.0)), row_h);
            }
        }
        let sel_focus = focused && !self.filter_focus && !self.form_keys;
        for vi in visible_range(self.scroll, body.h, row_h, n, 1) {
            let yy = body.y + vi as f32 * row_h - self.scroll;
            let rr = Rect::new(body.x, yy, body.w - m.px(10.0), row_h);
            let sel = view::key_of(wb, vi).is_some_and(|k| self.selected.as_deref() == Some(k.as_str()));
            let hits = view::paint_row(wb, scene, cx, vi, rr, chover.as_ref(), sel, sel_focus);
            cpainted.push(view::painted(wb, vi, rr, &hits));
            for (r, h) in hits {
                self.hits.push((r, Hit::C(self.chits.len() as u16)));
                self.chits.push(h);
            }
        }
        scene.pop_clip();
        view::set_painted(wb, cpainted);
        if let Some(h) = chover {
            self.hover = self.chits.iter().position(|x| *x == h).map(|i| Hit::C(i as u16));
        }
        let track = Rect::new(body.right() - m.px(10.0), body.y, m.px(10.0), body.h);
        let sm = ScrollMetrics { viewport: body.h, content: content_h, offset: self.scroll };
        let style = crate::editor::paint_style(&th);
        self.scrollbar.paint(scene, track, sm, &style);
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        // the user acts in the view: a `vault.open` still waiting for the first snapshot must not
        // take the focus and the selection from them
        if matches!(ev, Event::KeyDown { .. } | Event::TextInput(_) | Event::MouseDown { .. } | Event::Scroll { .. }) {
            super::st(wb).reveal = false;
        }
        // the template form's rows and buttons
        if !self.filter_focus && self.form_focused(wb) && matches!(ev, Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. }) {
            let used = self.form_event(wb, ev, cx);
            self.form_keys = self.form_focused(wb);
            if used {
                return true;
            }
        }
        // the filter box
        if self.filter_focus {
            match ev {
                Event::KeyDown { key: Key::Escape, .. } => {
                    self.set_filter_focus(false);
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { key: Key::Tab, .. } => {
                    self.set_filter_focus(false);
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. } => {
                    let r = self.filter.event(ev, cx);
                    if r.changed {
                        super::st(wb).filter = self.filter.text().to_string();
                        cx.request_redraw();
                    }
                    return r.handled || r.changed;
                }
                _ => {}
            }
        }
        match ev {
            // `/` or Ctrl+F: the filter box
            Event::KeyDown { key, mods, .. } if (*key == Key::Char('/') && !mods.has_command_mods()) || (matches!(key, Key::Char('f') | Key::Char('F')) && mods.ctrl && !mods.alt) => {
                self.form_blur(wb);
                self.set_filter_focus(true);
                cx.request_redraw();
                true
            }
            // Tab from the list goes into the template form
            Event::KeyDown { key: Key::Tab, mods, .. } if wb.agent.custom.vault.form.is_some() || quick::is_open(wb) => {
                if quick::is_open(wb) {
                    quick::enter(wb, mods.shift);
                } else {
                    form_view::enter(wb, mods.shift);
                }
                cx.request_redraw();
                true
            }
            Event::KeyDown { key, mods, .. } => {
                // a text field or the template form has the keyboard: the keys it did not take
                // never act on the list's selection
                if self.filter_focus || self.form_focused(wb) {
                    return false;
                }
                // the Vault in Agent Mode row: Space is its switch; Down goes to the first row
                // of the list, Up stays
                if self.selected.as_deref() == Some(view::AGENT_MODE_KEY) {
                    if view::agent_mode_key(wb, cx, *key, *mods) {
                        cx.request_redraw();
                        return true;
                    }
                    if *key == Key::Up && !mods.has_command_mods() {
                        return true;
                    }
                }
                // a selected row: its own keys first (Right, Left, Enter, Space, F2, Delete,
                // Shift+F10, Ctrl+C)
                if self.selected.as_deref().is_some_and(view::is_row_key) && view::key(wb, cx, *key, *mods, &mut self.selected) {
                    self.reveal = true;
                    cx.request_redraw();
                    return true;
                }
                if mods.has_command_mods() || !matches!(key, Key::Down | Key::Up | Key::Home | Key::End) {
                    return false;
                }
                let sel = Self::selectable(wb);
                let Some(last) = sel.len().checked_sub(1) else { return false };
                let cur = self.selected.as_ref().and_then(|k| sel.iter().position(|r| view::key_of(wb, *r).as_ref() == Some(k)));
                // Up from the first row of the list: the Vault in Agent Mode row above it
                if *key == Key::Up && cur == Some(0) {
                    self.selected = Some(view::AGENT_MODE_KEY.into());
                    cx.request_redraw();
                    return true;
                }
                let i = match (key, cur) {
                    (Key::Down, Some(c)) => (c + 1).min(last),
                    (Key::Up, Some(c)) => c.saturating_sub(1),
                    (Key::Down | Key::Home, _) => 0,
                    _ => last,
                };
                self.selected = view::key_of(wb, sel[i]);
                if *key == Key::Home {
                    // the top of the list
                    self.scroll = 0.0;
                }
                self.reveal = true;
                cx.request_redraw();
                true
            }
            Event::MouseMove { pos, .. } => {
                let h = self.hits.iter().rev().find(|(r, _)| r.contains(*pos)).map(|(_, h)| *h);
                let h = h.filter(|h| self.live(h, *pos));
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseLeave => {
                self.hover = None;
                cx.request_redraw();
                false
            }
            Event::Scroll { delta, pos, .. } if self.form_rect.contains(*pos) => {
                if quick::is_open(wb) {
                    quick::scroll_by(wb, delta.y);
                } else {
                    form_view::scroll_by(wb, delta.y);
                }
                cx.request_redraw();
                true
            }
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                let max = (self.rows_len as f32 * self.row_h - self.list_rect.h).max(0.0);
                self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                cx.request_redraw();
                true
            }
            Event::MouseDown { button, pos, click_count, .. } => {
                let hit = self.hits.iter().rev().find(|(r, h)| r.contains(*pos) && self.live(h, *pos)).map(|(_, h)| *h);
                if *button == MouseButton::Right {
                    if let Some(Hit::C(i)) = hit
                        && let Some(h) = self.chits.get(i as usize).cloned()
                    {
                        view::right_click(wb, &h, *pos, &mut self.selected);
                        cx.request_redraw();
                    }
                    return hit.is_some();
                }
                if *button != MouseButton::Left {
                    return hit.is_some();
                }
                match hit {
                    Some(Hit::Filter) => {
                        self.form_blur(wb);
                        self.set_filter_focus(true);
                        let _ = self.filter.event(ev, cx);
                    }
                    Some(Hit::F(i)) => {
                        self.set_filter_focus(false);
                        // a click in the focused text control places its caret
                        if !self.form_event(wb, ev, cx)
                            && let Some(h) = self.fhits.get(i as usize).cloned()
                        {
                            if quick::is_open(wb) {
                                quick::click(wb, cx, &h);
                            } else {
                                form_view::click(wb, cx, &h);
                            }
                        }
                        self.form_keys = self.form_focused(wb);
                    }
                    Some(h) => {
                        self.form_blur(wb);
                        self.set_filter_focus(false);
                        self.click(wb, cx, h, *pos, *click_count);
                    }
                    None => {
                        self.form_blur(wb);
                        self.set_filter_focus(false);
                        return false;
                    }
                }
                cx.request_redraw();
                true
            }
            _ => false,
        }
    }
}

/// The view's commands: the filter (`vault.filter` for scripted tests, `vault.focusFilter`).
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    wb.commands.register(
        Cmd::new("vault.filter", "Test Filter Connections", |wb, _cx, a| {
            super::st(wb).filter = a.get("text").and_then(Value::as_str).unwrap_or("").to_string();
        })
        .test_only(),
    );
    wb.commands.register(Cmd::new("vault.focusFilter", "Focus Filter", |wb, cx, _| {
        super::show(wb, cx);
        super::st(wb).focus_filter = true;
    }).category("Vault"));
}
