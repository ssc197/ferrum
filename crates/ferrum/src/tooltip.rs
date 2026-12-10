//! Workbench hover tooltips (VS Code's "hover" widget for workbench items).
//!
//! One mechanism for every item that has a tooltip (tabs, activity bar, status bar, view
//! title buttons, Explorer rows, panel buttons):
//!
//! * The pointer rests on an item that has a tooltip: ONE one-shot timer
//!   ([`crate::workbench::TIMER_TOOLTIP`]) is armed for `workbench.hover.delay` (default
//!   500 ms, VS Code's value off macOS). Nothing else arms it, and it is not armed while the
//!   pointer is elsewhere, so an idle window has no tooltip timer at all.
//! * The timer fires: the tooltip is laid out once (wrapped at `max_width`, placed below /
//!   above / right of the item, clamped to the window) and one frame is requested. The
//!   software renderer damages only the tiles the tooltip covers, when it appears and when
//!   it goes away.
//! * Pointer move onto another item or off the item, a key press, a scroll, a click, a
//!   resize, the window losing focus, or an open menu / dialog hide it and cancel the timer.
//!   After a click or key press the same item does not show it again until the pointer has
//!   been somewhere else (VS Code behaviour).
//!
//! A tooltip never takes focus or input; it is painted on a top layer.
//!
//! Look: `ferrum.surface.raised` with a 1 px `ferrum.popup.border`,
//! radius 8, padding 6 10, `ui.label` text in `foreground`, elevation 1.

use crate::workbench::{Hit, Workbench};
use ferrum_gfx::{Cx, FontId, Point, Rect, Scene, TextStyle};
use std::time::Duration;

/// Where the tooltip sits relative to the item it describes (the first choice; it flips
/// when it does not fit).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Below,
    Above,
    Right,
}

/// What the pointer rests on: the item's rect and its tooltip.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub anchor: Rect,
    pub text: String,
    pub place: Place,
}

impl Target {
    pub fn new(anchor: Rect, text: impl Into<String>, place: Place) -> Target {
        Target { anchor, text: text.into(), place }
    }
}

/// A tooltip on screen.
#[derive(Clone, Debug)]
pub struct Shown {
    pub lines: Vec<String>,
    pub rect: Rect,
}

#[derive(Default)]
pub struct Tooltip {
    /// The item under the pointer that has a tooltip (timer armed, or shown).
    pub target: Option<Target>,
    pub shown: Option<Shown>,
    /// Hidden by a click / key: not shown again for this item until the pointer left it.
    pub dismissed: Option<Target>,
}

/// VS Code's `workbench.hover.delay` default.
pub const DEFAULT_DELAY_MS: u64 = 500;

/// Break `text` into lines no wider than `max_w`: at spaces when it can, inside a word
/// (a long path) when it must; explicit `\n` start a new line.
fn wrap(cx: &mut Cx, text: &str, fs: f32, max_w: f32) -> Vec<String> {
    let mut width = |s: &str| cx.text().shape(s, FontId::UI, fs, ferrum_gfx::Color::WHITE).width();
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        let mut words = para.split(' ').peekable();
        while let Some(word) = words.next() {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if width(&cand) <= max_w {
                line = cand;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            // The word alone is too wide: cut it by characters.
            let mut rest = word.to_string();
            while width(&rest) > max_w {
                let chars: Vec<char> = rest.chars().collect();
                // Largest prefix that fits (binary search), at least one character.
                let (mut lo, mut hi) = (1usize, chars.len());
                while lo < hi {
                    let mid = (lo + hi).div_ceil(2);
                    let s: String = chars[..mid].iter().collect();
                    if width(&s) <= max_w { lo = mid } else { hi = mid - 1 }
                }
                out.push(chars[..lo].iter().collect());
                rest = chars[lo..].iter().collect();
            }
            line = rest;
            let _ = words.peek();
        }
        out.push(line);
    }
    out
}

impl Workbench {
    /// Hide the tooltip and forget the item (input happened: key, click, scroll, ...).
    /// `dismiss`: do not bring it back for the same item until the pointer has left it.
    pub fn tooltip_hide(&mut self, cx: &mut Cx, dismiss: bool) {
        if self.tip.target.is_none() && self.tip.shown.is_none() {
            return;
        }
        self.timers.cancel(cx, crate::workbench::TIMER_TOOLTIP);
        let t = self.tip.target.take();
        if dismiss {
            self.tip.dismissed = t;
        }
        if self.tip.shown.take().is_some() {
            cx.request_redraw();
        }
    }

    /// The pointer left the window or an event that ends hovering arrived.
    pub fn tooltip_reset(&mut self, cx: &mut Cx) {
        self.tip.dismissed = None;
        self.tooltip_hide(cx, false);
    }

    /// The pointer moved to `pos`: find the item with a tooltip under it, (re)arm the one
    /// timer when it is a different item, hide when it is not the one shown.
    pub fn tooltip_move(&mut self, pos: Point, cx: &mut Cx) {
        let blocked = self.mouse_down
            || self.modal.is_some()
            || self.menu_open.is_some()
            || self.context_menu.is_some()
            || self.dropdown.is_some()
            || self.quick.is_some()
            || !self.window_focused
            || self.drag.is_some();
        let t = if blocked { None } else { self.tooltip_target(pos) };
        if t != self.tip.dismissed {
            self.tip.dismissed = None;
        }
        if t == self.tip.target {
            return;
        }
        self.tooltip_hide(cx, false);
        let Some(t) = t else { return };
        if self.tip.dismissed.as_ref() == Some(&t) {
            return;
        }
        let delay = self.settings.value("workbench.hover.delay").as_u64().unwrap_or(DEFAULT_DELAY_MS).min(10_000);
        self.tip.target = Some(t);
        self.timers.request(cx, Duration::from_millis(delay), crate::workbench::TIMER_TOOLTIP);
    }

    /// The tooltip timer fired: lay the tooltip out and ask for a frame.
    pub fn tooltip_fired(&mut self, cx: &mut Cx) {
        let Some(t) = self.tip.target.clone() else { return };
        if self.tip.shown.is_some() {
            return;
        }
        let m = self.m;
        let win = Rect::new(0.0, 0.0, self.size.w, self.size.h);
        let margin = m.px(4.0);
        // Padding 6 10, `ui.label` (12 / 16).
        let pad_x = m.px(10.0);
        let pad_y = m.px(6.0);
        let fs = m.px(12.0);
        let max_w = m.px(500.0).min(win.w - margin * 2.0).max(m.px(40.0));
        let lines = wrap(cx, &t.text, fs, max_w - pad_x * 2.0);
        let line_h = m.px(16.0);
        let mut text_w: f32 = 0.0;
        for l in &lines {
            text_w = text_w.max(cx.text().shape(l, FontId::UI, fs, ferrum_gfx::Color::WHITE).width());
        }
        let w = (text_w + pad_x * 2.0).ceil().min(win.w - margin * 2.0);
        let h = (lines.len() as f32 * line_h + pad_y * 2.0).ceil();
        let gap = m.px(2.0);
        let a = t.anchor;
        let fits_y = |y: f32| y >= margin && y + h <= win.h - margin;
        let below = a.bottom() + gap;
        let above = a.y - gap - h;
        let (mut x, mut y) = match t.place {
            Place::Right => {
                let right_x = a.right() + gap;
                let x = if right_x + w <= win.w - margin { right_x } else { (a.x - gap - w).max(margin) };
                (x, a.y + (a.h - h) * 0.5)
            }
            Place::Below => (a.x, if fits_y(below) || !fits_y(above) { below } else { above }),
            Place::Above => (a.x, if fits_y(above) || !fits_y(below) { above } else { below }),
        };
        x = x.min(win.w - w - margin).max(margin);
        y = y.min(win.h - h - margin).max(margin);
        self.tip.shown = Some(Shown { lines, rect: Rect::new(x, y, w, h) });
        cx.request_redraw();
    }

    /// Paint the tooltip on a top layer (after every other popup but before nothing: it
    /// never covers a menu or dialog because it is hidden while those are open).
    pub fn paint_tooltip(&self, scene: &mut Scene, cx: &mut Cx) {
        let Some(s) = &self.tip.shown else { return };
        let th = &self.theme;
        let m = &self.m;
        scene.push_layer();
        // Radius 8, `ferrum.surface.raised`, a 1 px popup border, elevation 1.
        crate::view_kit::popup_box(scene, th, m, s.rect, m.px(8.0), th.surface_raised, th.popup_border, 1);
        let line_h = m.px(16.0);
        let fs = m.px(12.0);
        for (i, l) in s.lines.iter().enumerate() {
            let shaped = cx.text().shape_line(l, FontId::UI, fs, &[(0..l.len(), TextStyle::color(th.fg))]);
            scene.draw_text_line(&shaped, Point::new(s.rect.x + m.px(10.0), s.rect.y + m.px(6.0) + i as f32 * line_h), line_h);
        }
        scene.pop_layer();
    }

    /// `Title (Ctrl+K)`: VS Code's tooltip format for an item that runs a command.
    pub fn tip_with_key(&self, title: &str, command: &str) -> String {
        match self.keymap.label_for(command) {
            Some(k) => format!("{title} ({k})"),
            None => title.to_string(),
        }
    }

    /// A find widget button's tooltip: VS Code's title and the key the keymap has for it.
    pub fn find_tip(&self, h: crate::editor::find::FindHit) -> Option<String> {
        let (title, cmd) = h.tip()?;
        let label = match h.tip_context() {
            "" => self.keymap.label_for(cmd),
            ctx => self.keymap.label_in(cmd, ctx),
        };
        Some(match label {
            Some(k) => format!("{title} ({k})"),
            None => title.to_string(),
        })
    }

    /// The tooltip of the item under `pos`, if it has one.
    fn tooltip_target(&mut self, pos: Point) -> Option<Target> {
        let l = self.layout.clone();
        // A toast floats above everything: a button whose label is elided shows it whole.
        if !self.toasts.list.is_empty() {
            let area = self.toast_area();
            if let Some((r, text, close)) = self.toasts.button_tip_at(area, &self.m, pos) {
                // an elided label shows above its button, the close cross's tooltip below it
                return Some(Target::new(r, text, if close { Place::Below } else { Place::Above }));
            }
        }
        // Status bar: above the item, like VS Code.
        if l.status.contains(pos) {
            let i = self.status.hit(pos)?;
            let it = self.status.item(i)?;
            if it.tooltip.is_empty() {
                return None;
            }
            let r = self.status.rect_of(&it.id)?;
            return Some(Target::new(r, it.tooltip.clone(), Place::Above));
        }
        // Agent Mode's chat list
        if self.mode == crate::agent_mode::WindowMode::Agent && l.sidebar.contains(pos) {
            return crate::agent_mode::nav::tooltip_at(self, pos).map(|(r, t)| Target::new(r, t, Place::Right));
        }
        if let Some((r, h)) = self.hits.hit_rect(pos) {
            match h {
                Hit::Activity(i) => {
                    let slot = i;
                    let i = self.activity_slot_view(slot).unwrap_or_else(|k| self.sidebar.views.len() + k);
                    let (title, cmd) = match self.sidebar.views.get(i).and_then(|v| v.as_ref()) {
                        Some(v) if v.id() == crate::agent::customize::VIEW_ID => {
                            let mut t = self.tip_with_key(crate::agent::customize::TOOLTIP, v.id());
                            if let Some(why) = crate::agent::customize::needs_attention(self) {
                                t.push_str(&format!("\n{why}"));
                            }
                            return Some(Target::new(r, t, Place::Right));
                        }
                        Some(v) => (v.title(), v.id().to_string()),
                        None => match i - self.sidebar.views.len() {
                            0 => ("Search".to_string(), "workbench.view.search".to_string()),
                            _ => ("Source Control".to_string(), "workbench.view.scm".to_string()),
                        },
                    };
                    return Some(Target::new(r, self.tip_with_key(&title, &cmd), Place::Right));
                }
                Hit::ActivityManage => return Some(Target::new(r, "Manage", Place::Right)),
                Hit::CommandCenter => {
                    let key = |cmd: &str| self.spaced_key(cmd).map(|k| format!(" ({k})")).unwrap_or_default();
                    let t = format!("Search files{} · Commands{}", key("workbench.action.quickOpen"), key("workbench.action.showCommands"));
                    return Some(Target::new(r, t, Place::Below));
                }
                Hit::TitleNav(i) => {
                    let (title, cmd) = if i == 0 { ("Go Back", "workbench.action.navigateBack") } else { ("Go Forward", "workbench.action.navigateForward") };
                    return Some(Target::new(r, self.tip_with_key(title, cmd), Place::Below));
                }
                Hit::TitleShare => return Some(Target::new(r, "Collaboration session".to_string(), Place::Below)),
                Hit::TitleAvatars => return Some(Target::new(r, crate::collab::ui::avatars_tooltip(self), Place::Below)),
                Hit::TitleNavToggle => {
                    let t = if self.am.nav.visible && self.layout.sidebar.w > 0.0 { "Hide chat list" } else { "Show chat list" };
                    return Some(Target::new(r, self.tip_with_key(t, "workbench.action.toggleSidebarVisibility"), Place::Below));
                }
                Hit::TitleNewChat => return Some(Target::new(r, self.tip_with_key("New chat", crate::agent_mode::nav::NEW_CHAT), Place::Below)),
                Hit::TitleOpenInEditor => {
                    let mut t = self.tip_with_key("Open in Editor", crate::agent_mode::OPEN_IN_EDITOR);
                    let n = crate::agent_mode::unsaved_count(self);
                    if n > 0 {
                        t.push_str(&format!("\n{n} unsaved file{} in the editor", if n == 1 { "" } else { "s" }));
                    }
                    // terminals keep running hidden
                    let terms = crate::terminal::running_count(self);
                    if terms > 0 {
                        t.push_str(&format!("\n{terms} terminal{} running", if terms == 1 { "" } else { "s" }));
                    }
                    return Some(Target::new(r, t, Place::Below));
                }
                Hit::TitleAgentMode => return Some(Target::new(r, self.tip_with_key("Switch to Agent Mode", crate::agent_mode::SWITCH_TO_AGENT), Place::Below)),
                Hit::TitleChat => {
                    let n = crate::agent::attention_count(self);
                    let mut t = self.tip_with_key("Toggle Chat", "workbench.action.chat.open");
                    if n > 0 {
                        t.push_str(&format!("\n{n} request{} waiting for you", if n == 1 { "" } else { "s" }));
                    }
                    return Some(Target::new(r, t, Place::Below));
                }
                Hit::TitleLayout(i) => {
                    let (title, cmd) = match i {
                        0 => ("Toggle Primary Side Bar", "workbench.action.toggleSidebarVisibility"),
                        1 => ("Toggle Panel", "workbench.action.togglePanel"),
                        _ => ("Toggle Secondary Side Bar", "workbench.action.toggleAuxiliaryBar"),
                    };
                    return Some(Target::new(r, self.tip_with_key(title, cmd), Place::Below));
                }
                Hit::PanelMaximize => {
                    let t = if self.panel_maximized { "Restore Panel Size" } else { "Maximize Panel Size" };
                    return Some(Target::new(r, t, Place::Above));
                }
                Hit::PanelClose => return Some(Target::new(r, "Hide Panel", Place::Above)),
                _ => {}
            }
        }
        // A folded line's `⋯`: how many lines it hides.
        for g in &self.groups {
            if let Some(v) = g.active_view()
                && let Some((r, h)) = v.fold_markers.iter().find(|(r, _)| r.contains(pos))
                && let Some(f) = v.folds.collapsed.iter().find(|f| f.0 == *h)
            {
                let n = f.1 - f.0;
                return Some(Target::new(*r, format!("{n} line{} folded", if n == 1 { "" } else { "s" }), Place::Below));
            }
        }
        // The find widget's buttons: only in a group that is on screen (Agent Mode and a
        // maximized panel give the groups a zero rect while the widget keeps its last one).
        for g in &self.groups {
            if g.rect.contains(pos)
                && let Some(v) = g.active_view()
                && let Some((r, h)) = v.find.tooltip_at(pos)
            {
                return Some(Target::new(r, self.find_tip(h)?, Place::Below));
            }
        }
        // Agent Mode's side pane (its header buttons) and the sign-in sheet's close button.
        if self.mode == crate::agent_mode::WindowMode::Agent
            && let Some((r, t)) = crate::agent_mode::pane::tooltip_at(self, pos)
        {
            return Some(Target::new(r, t, Place::Below));
        }
        // Agent Mode's Projects page.
        if self.mode == crate::agent_mode::WindowMode::Agent
            && l.aux.contains(pos)
            && let Some((r, t)) = crate::agent_mode::projects::tooltip_at(self, pos)
        {
            return Some(Target::new(r, t, Place::Below));
        }
        // Editor groups: tabs, their close buttons, the toolbar.
        for g in &self.groups {
            match g.hit(pos) {
                Some(crate::tabs::TabHit::Tab(i)) => {
                    let r = g.tab_rect(i)?.intersect(&g.strip);
                    let t = g.tabs.get(i)?;
                    let Some(doc) = t.doc().and_then(|d| self.docs.get(d)) else {
                        return Some(Target::new(r, t.title(&self.docs), Place::Below));
                    };
                    // The participants whose file it is.

                    let names = crate::collab::presence::tab_names(self, doc.id);
                    let tip = if names.is_empty() { doc.tab_tooltip() } else { format!("{}\n{}", doc.tab_tooltip(), names.join(", ")) };
                    return Some(Target::new(r, tip, Place::Below));
                }
                Some(crate::tabs::TabHit::Close(i)) => {
                    let r = g.close_rect(i)?;
                    return Some(Target::new(r, "Close (Ctrl+F4)", Place::Below));
                }
                Some(crate::tabs::TabHit::Split) => {
                    let r = g.split_button();
                    return Some(Target::new(r, self.tip_with_key("Split Editor Right", "workbench.action.splitEditor"), Place::Below));
                }
                _ => {}
            }
        }
        // A pane tab's own buttons (the Settings editor's gear).
        if let Some(gi) = self.groups.iter().position(|g| g.rect.contains(pos) && !g.strip.contains(pos) && g.active_tab().is_some_and(|t| t.pane_kind().is_some())) {
            let ti = self.groups[gi].active;
            return crate::workbench::pane::with_pane(self, gi, ti, |p, wb| p.tooltip_at(wb, pos)).flatten();
        }
        // The bottom panel's view: its own buttons (the terminal's New and Kill).
        if l.panel.contains(pos) && self.panel.visible {
            let pi = self.panel.active;
            return crate::workbench::views::with_panel(self, pi, |v, wb| v.tooltip_at(wb, pos)).flatten();
        }
        // Side bar: the view's own items, and the title row's "more actions" button.
        if l.sidebar.contains(pos) {
            let more = self.sidebar_more_button();
            if more.contains(pos) {
                return Some(Target::new(more, "Views and More Actions...", Place::Below));
            }
            // (Agent Mode paints its nav here: the side bar view's rects are stale)
            if self.mode == crate::agent_mode::WindowMode::Agent {
                return None;
            }
            let ai = self.sidebar.active;
            return crate::workbench::views::with_sidebar(self, ai, |v, wb| v.tooltip_at(wb, pos)).flatten();
        }
        // Secondary Side Bar: the view's own items (the chat's title actions).
        if l.aux.contains(pos) {
            // (Agent Mode: a page or the side pane in the centre leaves the chat unpainted, its rects stale)
            if self.mode == crate::agent_mode::WindowMode::Agent && (crate::agent_mode::pages::on_page(self) || crate::agent_mode::pane::replaces_centre(self)) {
                return None;
            }
            let ai = self.aux.active;
            return crate::workbench::views::with_aux(self, ai, |v, wb| v.tooltip_at(wb, pos)).flatten();
        }
        None
    }
}
