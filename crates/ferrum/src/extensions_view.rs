//! The Extensions side bar view: one section, "Built-in",
//! with a row for each feature that can be switched, its state and its size, and an Enable or Disable
//! button. The buttons call [`crate::features::set`], which asks first when something is in use.
//! Below the features come the optional components of this platform's manifest (Install, Cancel,
//! Uninstall) and the links "Install from File...", "Install from Folder..." and, when the store
//! holds components of older versions, "Remove components of older versions".
//!
//! The view keeps nothing but the pointer, the focused row, the scroll offset and whether the section
//! is folded; the state it shows is read from the window at each paint. A component's state is the
//! cache of the scan (`components::State::rows`, computed on a short-lived thread): painting touches
//! no file. It arms no timer and does nothing while idle.

use crate::commands::Command;
use crate::components;
use crate::features::{self, Feature};
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::view_kit;
use crate::workbench::Workbench;
use crate::workbench::views::SidebarView;
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};
use std::any::Any;

pub const VIEW_ID: &str = "workbench.view.extensions";

/// The features the view lists, in `Feature::ALL` order. Vault only once its switch is built: until
/// then a row would switch nothing.
fn listed() -> impl Iterator<Item = Feature> {
    Feature::ALL.into_iter().filter(|f| *f != Feature::Vault || features::VAULT_SWITCH_BUILT)
}

/// What a feature does, one sentence.
pub(crate) fn description(f: Feature) -> &'static str {
    match f {
        Feature::Agents => "Chat, Agent Mode, routines, review and MCP.",
        Feature::TerminalAgents => "Run your shell in a chat.",
        Feature::Collaboration => "Share a folder with others in real time.",
        Feature::Vault => "Saved connections with their API keys and tokens, in a view of their own.",
        Feature::Remote => "Open folders in WSL, over SSH and in containers.",
        Feature::LanguageServers => "Diagnostics, completion and navigation from language servers on your machine.",
    }
}

/// Its size in the binary. Literals, measured once: they go stale at the next release,
/// which is why the text says "about".
fn size(f: Feature) -> &'static str {
    match f {
        Feature::Agents => "about 4.2 MB",
        // Its code is not built yet (Step 0b): measured when built.
        Feature::TerminalAgents => "under 0.1 MB",
        Feature::Collaboration => "about 0.7 MB",
        Feature::Vault => "about 2.1 MB",
        Feature::Remote => "about 0.7 MB",
        Feature::LanguageServers => "about 1.0 MB",
    }
}

/// What a component is, one sentence.
fn component_description(id: &str) -> &'static str {
    match id {
        "symbols-font" => "Icons from the Nerd Fonts symbols set for the file tree and tabs.",
        _ if id.starts_with("server-") => "Runs on a remote host so Ferrum can open and run code there.",
        _ if id.starts_with("grammars-") => "Syntax highlighting for more languages.",
        _ if id.starts_with("lsp-") => "Completion, errors and navigation for a language.",
        _ => "An optional part of Ferrum.",
    }
}

/// A row of the list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    Feature(Feature),
    /// A component of the manifest, by id.
    Component(String),
}

/// The rows: the features, then the components the last scan found (none before the first answer, and
/// none in a build with no component list).
fn items(wb: &Workbench) -> Vec<Item> {
    let mut v: Vec<Item> = listed().map(Item::Feature).collect();
    v.extend(wb.components.rows.iter().map(|r| Item::Component(r.id.clone())));
    v
}

/// Why a row cannot be switched now: a feature whose [`Feature::needs`] is off (Terminal agents
/// while Agents is off; the tooltip, the note under the row and the button's accessible name say
/// it), or a component this platform cannot use.
pub(crate) fn blocked(wb: &Workbench, item: &Item) -> Option<&'static str> {
    match item {
        Item::Feature(f) if f.needs().is_some_and(|n| !wb.features.on(n)) => Some(features::TERMINAL_AGENTS_NEED_AGENTS),
        // A grammar library of another platform is never offered.
        Item::Component(id) if !components::available_here(id) => Some("This component is not available for this platform."),
        _ => None,
    }
}

/// `(title, state, size, button)` of a row, read from the window's cached state.
fn row_texts(wb: &Workbench, item: &Item) -> Option<(String, String, String, &'static str)> {
    match item {
        Item::Feature(f) => {
            // (What the row's own switch says: for Terminal agents its own key, kept while Agents is
            // off; its state reads "Needs Agents" then.)
            let on = features::shown_on(wb, *f);
            let state = match blocked(wb, item) {
                Some(_) => "Needs Agents",
                None if on => "Enabled",
                None => "Disabled",
            };
            Some((f.title().to_string(), state.to_string(), size(*f).to_string(), if on { "Disable" } else { "Enable" }))
        }
        Item::Component(id) => {
            let r = wb.components.rows.iter().find(|r| r.id == *id)?;
            Some((components::title(id).to_string(), components::state_text(wb, r), components::megabytes(r.bytes), components::button_label(wb, r)))
        }
    }
}

/// The accessible name of a row's button: its label and the row's title, and why it does nothing
/// when it is blocked.
fn accessible_name(label: &str, title: &str, note: Option<&str>) -> String {
    match note {
        Some(n) => format!("{label} {title}, unavailable: {n}"),
        None => format!("{label} {title}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Header,
    Row(usize),
    Button(usize),
    Link(usize),
}

/// The links under the rows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Link {
    File,
    Folder,
    OldVersions,
}

fn links(wb: &Workbench) -> Vec<(Link, String)> {
    if wb.components.rows.is_empty() {
        return Vec::new();
    }
    let mut v = vec![(Link::File, "Install from File...".to_string()), (Link::Folder, "Install from Folder...".to_string())];
    if wb.components.old_versions_bytes > 0 {
        v.push((Link::OldVersions, format!("Remove components of older versions ({})", components::megabytes(wb.components.old_versions_bytes))));
    }
    v
}

pub struct ExtensionsView {
    folded: bool,
    /// The row with the keyboard focus (an index into [`items`]).
    sel: usize,
    focused: bool,
    hover: Option<Hit>,
    /// How far the list is scrolled (logical pixels), and the most it can be (from the last paint).
    scroll: f32,
    max_scroll: f32,
    /// Up or Down moved the focus: the next paint brings the focused row into view.
    reveal: bool,
    /// Painted this frame: hit areas, and the rows' rects for the dump (all rows, those scrolled out
    /// of view too).
    hits: Vec<(Rect, Hit)>,
    rows: Vec<(Item, Rect, Rect)>,
    footer: Vec<(Link, Rect)>,
    viewport: Rect,
}

impl ExtensionsView {
    pub fn new() -> ExtensionsView {
        ExtensionsView {
            folded: false,
            sel: 0,
            focused: false,
            hover: None,
            scroll: 0.0,
            max_scroll: 0.0,
            reveal: false,
            hits: Vec::new(),
            rows: Vec::new(),
            footer: Vec::new(),
            viewport: Rect::new(0.0, 0.0, 0.0, 0.0),
        }
    }

    /// (`features::set` runs while this view's slot is taken out of the side bar; features install
    /// their own views after the built-in ones, so no index below this one shifts.)
    fn toggle(wb: &mut Workbench, cx: &mut Cx, f: Feature) {
        let on = features::shown_on(wb, f);
        features::set(wb, cx, f, !on);
        cx.request_redraw();
    }

    /// What a row's button does.
    fn act(wb: &mut Workbench, cx: &mut Cx, item: &Item) {
        match item {
            // Feature switching goes only through `features::set`.
            Item::Feature(f) => {
                if blocked(wb, item).is_none() {
                    Self::toggle(wb, cx, *f);
                }
            }
            Item::Component(id) => {
                if blocked(wb, item).is_some() {
                    return;
                }
                let Some(r) = wb.components.rows.iter().find(|r| r.id == *id).cloned() else { return };
                match components::button_label(wb, &r) {
                    "Cancel" => components::cancel(wb, id),
                    "Retry" => components::retry(id),
                    "Uninstall" => components::uninstall(wb, id),
                    _ => components::download(wb, id, components::after_for(id)),
                }
                cx.request_redraw();
            }
        }
    }
}

impl Default for ExtensionsView {
    fn default() -> Self {
        Self::new()
    }
}

impl SidebarView for ExtensionsView {
    fn id(&self) -> &'static str {
        VIEW_ID
    }
    fn title(&self) -> String {
        "Extensions".into()
    }
    fn icon(&self) -> Icon {
        Icon::Extensions
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
    }
    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        if focused {
            // (Not `listFocus`: the list commands would take Up, Down and Enter before the view.)
            keys.set("extensionsFocus", true);
        }
    }
    fn dump_state(&self) -> Value {
        json!({ "folded": self.folded, "selected": self.sel })
    }
    /// A blocked row's button (Terminal agents while Agents is off) says why it does nothing.
    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        let (item, button) = self.rows.iter().find(|(_, _, b)| b.contains(pos)).map(|(i, _, b)| (i, *b))?;
        let note = blocked(wb, item)?;
        Some(crate::tooltip::Target::new(button, note, crate::tooltip::Place::Below))
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        // The first time the view is painted the scan of the component files starts (off this thread).
        components::view_shown(wb);
        self.hits.clear();
        self.rows.clear();
        self.footer.clear();
        self.viewport = rect;
        let m = wb.m;
        let th = wb.theme.clone();
        let list = items(wb);
        let n = list.len();
        self.sel = self.sel.min(n.saturating_sub(1));
        // ---- layout of everything, in content coordinates (0 = the top of the header)
        let hh = m.row_h;
        let (title_h, line_h, pad) = (m.px(26.0), m.px(18.0), m.px(6.0));
        let x_in = rect.x + m.px(20.0);
        let w = rect.w - m.px(20.0) - m.px(12.0);
        struct Laid {
            top: f32,
            h: f32,
            desc: Vec<String>,
            texts: (String, String, String, &'static str),
            note: Option<&'static str>,
        }
        let mut laid: Vec<Laid> = Vec::new();
        let mut y = hh;
        if !self.folded {
            for item in &list {
                let Some(texts) = row_texts(wb, item) else { continue };
                let text = match item {
                    Item::Feature(f) => description(*f),
                    Item::Component(id) => component_description(id),
                };
                // The description wraps (a clipped description would hide what the item does).
                let desc = view_kit::wrap_detail(text, w, |t| cx.text().shape(t, FontId::UI, m.ui_small, th.desc_fg).width());
                let note = blocked(wb, item);
                let h = pad + title_h + (desc.len() as f32 + 1.0 + f32::from(u8::from(note.is_some()))) * line_h + pad;
                laid.push(Laid { top: y, h, desc, texts, note });
                y += h;
            }
        }
        let link_h = m.px(24.0);
        let link_list = if self.folded { Vec::new() } else { links(wb) };
        let footer_top = y;
        if !link_list.is_empty() {
            y += m.px(6.0) + link_h * link_list.len() as f32 + m.px(6.0);
        }
        // ---- scroll: clamp, and bring the focused row into view after Up or Down
        self.max_scroll = (y - rect.h).max(0.0);
        if self.reveal {
            self.reveal = false;
            if let Some(l) = laid.get(self.sel) {
                if self.sel == 0 {
                    self.scroll = 0.0;
                } else if l.top < self.scroll {
                    self.scroll = l.top;
                } else if l.top + l.h > self.scroll + rect.h {
                    self.scroll = l.top + l.h - rect.h;
                }
            }
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
        let origin = rect.y - self.scroll;
        scene.push_clip(rect);
        // ---- section header: chevron, title, count badge
        let head = Rect::new(rect.x, origin, rect.w, hh);
        scene.fill_rect(head, th.section_header_bg);
        if self.hover == Some(Hit::Header) {
            scene.fill_rect(head, th.list_hover_bg);
        }
        let isz = m.px(16.0);
        let chevron = if self.folded { Icon::ChevronRight } else { Icon::ChevronDown };
        icons::draw(scene, chevron, Rect::new(head.x + m.px(2.0), head.y + (hh - isz) * 0.5, isz, isz), th.section_header_fg);
        let l = cx.text().shape("Built-in", crate::workbench::UI_SEMIBOLD, m.ui_small, th.section_header_fg);
        scene.draw_text_line(&l, Point::new(head.x + m.px(20.0), head.y), hh);
        view_kit::paint_badge(scene, cx, &th, &m, head.right() - m.px(8.0), head.y + hh * 0.5, n);
        self.hits.push((head, Hit::Header));
        // ---- rows: title and button, description, state and size
        let on_screen = |r: Rect| r.bottom() > rect.y && r.y < rect.bottom();
        for (i, (item, l)) in list.iter().zip(&laid).enumerate() {
            let rr = Rect::new(rect.x, origin + l.top, rect.w, l.h);
            let right = rr.right() - m.px(12.0);
            let (title, state, size_text, label) = &l.texts;
            let bl = cx.text().shape(label, FontId::UI, m.ui_small, th.button_secondary_fg);
            let (bw, bh) = (bl.width() + m.px(20.0), m.px(22.0));
            let button = Rect::new(right - bw, rr.y + pad + (title_h - bh) * 0.5, bw, bh);
            self.rows.push((item.clone(), rr, button));
            if !on_screen(rr) {
                continue;
            }
            let focus = focused && self.sel == i;
            if self.hover == Some(Hit::Row(i)) || self.hover == Some(Hit::Button(i)) {
                scene.fill_rect(rr, th.list_hover_bg);
            }
            if focus {
                scene.fill_rect(rr, th.list_active_bg);
                scene.stroke_rect(rr, 1.0, th.list_focus_outline);
            }
            let usable = l.note.is_none();
            view_kit::paint_secondary_button(scene, cx, &th, &m, button, label, usable && self.hover == Some(Hit::Button(i)));
            if !usable {
                // A button that does nothing is dimmed (no accent colour in the side bar).
                scene.fill_rounded(button, m.px(8.0), th.sidebar_bg.fade(0.5));
            }
            let t = view_kit::ellipsize(cx, title, crate::workbench::UI_SEMIBOLD, m.ui, button.x - m.px(8.0) - x_in, th.fg);
            scene.draw_text_line(&t, Point::new(x_in, rr.y + pad), title_h);
            let mut ly = rr.y + pad + title_h;
            for line in &l.desc {
                let sl = cx.text().shape(line, FontId::UI, m.ui_small, th.desc_fg);
                scene.draw_text_line(&sl, Point::new(x_in, ly), line_h);
                ly += line_h;
            }
            let line = match item {
                Item::Feature(_) => format!("{state} \u{b7} {size_text}"),
                // A download, a note and a not installed row already say what they need to.
                Item::Component(_) if state == "Installed" || state == "Damaged" => format!("{state} \u{b7} {size_text}"),
                Item::Component(_) => state.clone(),
            };
            let s = view_kit::ellipsize(cx, &line, FontId::UI, m.ui_small, w, th.desc_fg);
            scene.draw_text_line(&s, Point::new(x_in, ly), line_h);
            if let Some(note) = l.note {
                let n = cx.text().shape(note, FontId::UI, m.ui_small, th.desc_fg);
                scene.draw_text_line(&n, Point::new(x_in, ly + line_h), line_h);
            }
            self.hits.push((rr, Hit::Row(i)));
            self.hits.push((button, Hit::Button(i)));
        }
        // ---- the links under the rows
        for (k, (link, label)) in link_list.iter().enumerate() {
            let top = origin + footer_top + m.px(6.0) + link_h * k as f32;
            let sl = cx.text().shape(label, FontId::UI, m.ui_small, th.link_fg);
            let lr = Rect::new(x_in, top, sl.width(), link_h);
            self.footer.push((*link, lr));
            if !on_screen(lr) {
                continue;
            }
            if self.hover == Some(Hit::Link(k)) {
                scene.fill_rect(Rect::new(rect.x, top, rect.w, link_h), th.list_hover_bg);
            }
            scene.draw_text_line(&sl, Point::new(x_in, top), link_h);
            self.hits.push((lr, Hit::Link(k)));
        }
        scene.pop_clip();
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        let at = |hits: &[(Rect, Hit)], pos: Point| hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| *h);
        match ev {
            Event::KeyDown { key, mods, .. } if !mods.has_command_mods() => {
                let n = items(wb).len();
                match key {
                    Key::Down => {
                        self.sel = (self.sel + 1).min(n.saturating_sub(1));
                        self.reveal = true;
                    }
                    Key::Up => {
                        self.sel = self.sel.saturating_sub(1);
                        self.reveal = true;
                    }
                    Key::Enter => {
                        if let Some(item) = items(wb).get(self.sel).cloned().filter(|_| !self.folded) {
                            Self::act(wb, cx, &item);
                        }
                    }
                    _ => return false,
                }
                cx.request_redraw();
                true
            }
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                let was = self.scroll;
                self.scroll = (self.scroll + delta.y).clamp(0.0, self.max_scroll);
                if self.scroll != was {
                    cx.request_redraw();
                }
                self.max_scroll > 0.0
            }
            Event::MouseMove { pos, .. } => {
                let h = at(&self.hits, *pos);
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseLeave => {
                if self.hover.take().is_some() {
                    cx.request_redraw();
                }
                false
            }
            Event::MouseDown { button: MouseButton::Left, pos, .. } => match at(&self.hits, *pos) {
                Some(Hit::Header) => {
                    self.folded = !self.folded;
                    cx.request_redraw();
                    true
                }
                Some(Hit::Row(i)) => {
                    self.sel = i;
                    cx.request_redraw();
                    true
                }
                Some(Hit::Button(i)) => {
                    self.sel = i;
                    if let Some(item) = items(wb).get(i).cloned() {
                        Self::act(wb, cx, &item);
                    }
                    true
                }
                Some(Hit::Link(k)) => {
                    let command = match self.footer.get(k).map(|(l, _)| *l) {
                        Some(Link::File) => "ferrum.components.installFromFile",
                        Some(Link::Folder) => "ferrum.components.installFromFolder",
                        Some(Link::OldVersions) => "ferrum.components.removeOld",
                        None => return true,
                    };
                    wb.run_command(cx, command, &Value::Null);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }
}

/// `/extensions` of the state dump: the rows as painted last, each with what its state reads now.
/// `Null` while the view is not painted yet.
pub fn dump(wb: &mut Workbench) -> Value {
    crate::workbench::views::with_sidebar_of::<ExtensionsView, _>(wb, VIEW_ID, |v, wb| {
        let rows: Vec<Value> = v
            .rows
            .iter()
            .filter_map(|(item, rect, button)| {
                let (title, state, size, label) = row_texts(wb, item)?;
                let (id, kind) = match item {
                    Item::Feature(f) => (f.id().to_string(), "feature"),
                    Item::Component(id) => (id.clone(), "component"),
                };
                Some(json!({
                    "id": id, "kind": kind, "title": title, "state": state, "size": size,
                    "buttons": [label],
                    "note": blocked(wb, item),
                    "tooltip": blocked(wb, item),
                    "accessibleName": accessible_name(label, &title, blocked(wb, item)),
                    "buttonEnabled": blocked(wb, item).is_none(),
                    "buttonRects": [crate::script::rect_json(*button)],
                    "rect": crate::script::rect_json(*rect),
                }))
            })
            .collect();
        let footer: Vec<Value> = links(wb)
            .into_iter()
            .zip(&v.footer)
            .map(|((_, label), (_, rect))| json!({ "label": label, "rect": crate::script::rect_json(*rect) }))
            .collect();
        json!({ "rows": rows, "folded": v.folded, "selected": v.sel, "footer": footer, "scroll": v.scroll, "viewport": crate::script::rect_json(v.viewport) })
    })
    .unwrap_or(Value::Null)
}

/// Show the view and give it the keyboard.
fn show(wb: &mut Workbench, cx: &mut Cx, unfold: bool) {
    if let Some(i) = wb.sidebar.index_of(VIEW_ID) {
        wb.sidebar.active = i;
        wb.focus_sidebar(cx);
        if unfold {
            crate::workbench::views::with_sidebar_of::<ExtensionsView, _>(wb, VIEW_ID, |v, _| v.folded = false);
        }
        cx.request_redraw();
    }
}

pub fn install(wb: &mut Workbench) {
    wb.register_sidebar_view(Box::new(ExtensionsView::new()));
    wb.commands.register(Command::new(VIEW_ID, "Show Extensions", |wb, cx, _| show(wb, cx, false)).category("View"));
    wb.commands.register(Command::new("workbench.extensions.action.showBuiltinExtensions", "Show Built-in Extensions", |wb, cx, _| show(wb, cx, true)).category("Extensions"));
    wb.commands.register(Command::new("ferrum.features.show", "Features", |wb, cx, _| show(wb, cx, true)).category("Preferences"));
}
