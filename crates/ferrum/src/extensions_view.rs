//! The Extensions side bar view: one section, "Built-in",
//! with a row for each feature that can be switched, its state and its size, and an Enable or Disable
//! button. The buttons call [`crate::features::set`], which asks first when something is in use.
//!
//! The view keeps nothing but the pointer, the focused row and whether the section is folded; the
//! state it shows is read from the window at each paint, and there are a handful of rows. It arms no
//! timer and does nothing while idle.

use crate::commands::Command;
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
fn description(f: Feature) -> &'static str {
    match f {
        Feature::Agents => "Chat, Agent Mode, routines, review and MCP.",
        Feature::Collaboration => "Share a folder with others in real time.",
        Feature::Vault => "API keys and MCP tokens for agents.",
        Feature::Remote => "Open folders in WSL, over SSH and in containers.",
        Feature::LanguageServers => "Diagnostics, completion and navigation from language servers on your machine.",
    }
}

/// Its size in the binary. Literals, measured once: they go stale at the next release,
/// which is why the text says "about".
fn size(f: Feature) -> &'static str {
    match f {
        Feature::Agents => "about 4.2 MB",
        Feature::Collaboration => "about 0.7 MB",
        Feature::Vault => "about 2.1 MB",
        Feature::Remote => "about 0.7 MB",
        Feature::LanguageServers => "about 1.0 MB",
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Header,
    Row(usize),
    Button(usize),
}

pub struct ExtensionsView {
    folded: bool,
    /// The row with the keyboard focus (an index into [`listed`]).
    sel: usize,
    focused: bool,
    hover: Option<Hit>,
    /// Painted this frame: hit areas, and the rows' rects for the dump.
    hits: Vec<(Rect, Hit)>,
    rows: Vec<(Feature, Rect, Rect)>,
}

impl ExtensionsView {
    pub fn new() -> ExtensionsView {
        ExtensionsView { folded: false, sel: 0, focused: false, hover: None, hits: Vec::new(), rows: Vec::new() }
    }

    fn button_label(wb: &Workbench, f: Feature) -> &'static str {
        if wb.features.on(f) { "Disable" } else { "Enable" }
    }

    fn toggle(wb: &mut Workbench, cx: &mut Cx, f: Feature) {
        let on = wb.features.on(f);
        features::set(wb, cx, f, !on);
        cx.request_redraw();
    }
}

impl Default for ExtensionsView {
    fn default() -> Self {
        Self::new()
    }
}

/// The secondary button style.
#[allow(clippy::too_many_arguments)]
fn secondary_button(scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme, m: &crate::workbench::Metrics, r: Rect, label: &str, hover: bool) {
    let bg = if hover { th.button_secondary_hover_bg } else { th.button_secondary_bg };
    scene.fill_rounded(r, m.px(8.0), bg);
    let l = cx.text().shape(label, FontId::UI, m.ui_small, th.button_secondary_fg);
    scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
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

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        self.hits.clear();
        self.rows.clear();
        let m = wb.m;
        let th = wb.theme.clone();
        let n = listed().count();
        self.sel = self.sel.min(n.saturating_sub(1));
        scene.push_clip(rect);
        // ---- section header: chevron, title, count badge
        let hh = m.row_h;
        let head = Rect::new(rect.x, rect.y, rect.w, hh);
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
        if !self.folded {
            let (title_h, line_h, pad) = (m.px(26.0), m.px(18.0), m.px(6.0));
            let mut y = head.bottom();
            for (i, f) in listed().enumerate() {
                if y > rect.bottom() {
                    break;
                }
                let x_in = rect.x + m.px(20.0);
                let w = rect.w - m.px(20.0) - m.px(12.0);
                // The description wraps (a clipped description would hide what the feature does).
                let desc = view_kit::wrap_detail(description(f), w, |t| cx.text().shape(t, FontId::UI, m.ui_small, th.desc_fg).width());
                let row_h = pad + title_h + (desc.len() as f32 + 1.0) * line_h + pad;
                let rr = Rect::new(rect.x, y, rect.w, row_h);
                let focus = focused && self.sel == i;
                if self.hover == Some(Hit::Row(i)) || self.hover == Some(Hit::Button(i)) {
                    scene.fill_rect(rr, th.list_hover_bg);
                }
                if focus {
                    scene.fill_rect(rr, th.list_active_bg);
                    scene.stroke_rect(rr, 1.0, th.list_focus_outline);
                }
                let right = rr.right() - m.px(12.0);
                let on = wb.features.on(f);
                let label = Self::button_label(wb, f);
                let bl = cx.text().shape(label, FontId::UI, m.ui_small, th.button_secondary_fg);
                let (bw, bh) = (bl.width() + m.px(20.0), m.px(22.0));
                let button = Rect::new(right - bw, rr.y + pad + (title_h - bh) * 0.5, bw, bh);
                secondary_button(scene, cx, &th, &m, button, label, self.hover == Some(Hit::Button(i)));
                let t = view_kit::ellipsize(cx, f.title(), crate::workbench::UI_SEMIBOLD, m.ui, button.x - m.px(8.0) - x_in, th.fg);
                scene.draw_text_line(&t, Point::new(x_in, rr.y + pad), title_h);
                let mut ly = rr.y + pad + title_h;
                for line in &desc {
                    let l = cx.text().shape(line, FontId::UI, m.ui_small, th.desc_fg);
                    scene.draw_text_line(&l, Point::new(x_in, ly), line_h);
                    ly += line_h;
                }
                let state = format!("{} \u{b7} {}", if on { "Enabled" } else { "Disabled" }, size(f));
                let s = view_kit::ellipsize(cx, &state, FontId::UI, m.ui_small, w, th.desc_fg);
                scene.draw_text_line(&s, Point::new(x_in, ly), line_h);
                self.hits.push((rr, Hit::Row(i)));
                self.hits.push((button, Hit::Button(i)));
                self.rows.push((f, rr, button));
                y += row_h;
            }
        }
        scene.pop_clip();
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        let at = |hits: &[(Rect, Hit)], pos: Point| hits.iter().rev().find(|(r, _)| r.contains(pos)).map(|(_, h)| *h);
        match ev {
            Event::KeyDown { key, mods, .. } if !mods.has_command_mods() => {
                let n = listed().count();
                match key {
                    Key::Down => self.sel = (self.sel + 1).min(n.saturating_sub(1)),
                    Key::Up => self.sel = self.sel.saturating_sub(1),
                    Key::Enter => {
                        if let Some(f) = listed().nth(self.sel).filter(|_| !self.folded) {
                            Self::toggle(wb, cx, f);
                        }
                    }
                    _ => return false,
                }
                cx.request_redraw();
                true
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
                    if let Some(f) = listed().nth(i) {
                        Self::toggle(wb, cx, f);
                    }
                    true
                }
                None => false,
            },
            _ => false,
        }
    }
}

/// `/extensions` of the state dump: the rows as painted last. `Null` while the view is not painted yet.
pub fn dump(wb: &mut Workbench) -> Value {
    let on: Vec<bool> = Feature::ALL.into_iter().map(|f| wb.features.on(f)).collect();
    crate::workbench::views::with_sidebar_of::<ExtensionsView, _>(wb, VIEW_ID, |v, _| {
        let rows: Vec<Value> = v
            .rows
            .iter()
            .map(|(f, rect, button)| {
                let enabled = on[Feature::ALL.iter().position(|g| g == f).unwrap_or(0)];
                json!({
                    "id": f.id(), "kind": "feature", "title": f.title(),
                    "state": if enabled { "Enabled" } else { "Disabled" },
                    "size": size(*f),
                    "buttons": [if enabled { "Disable" } else { "Enable" }],
                    "buttonRects": [crate::script::rect_json(*button)],
                    "rect": crate::script::rect_json(*rect),
                })
            })
            .collect();
        json!({ "rows": rows, "folded": v.folded })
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
