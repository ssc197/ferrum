//! The Settings editor: a tab (an `EditorPane`) with VS Code's
//! behaviour — search, the User / Workspace scopes, the Modified indicator, Reset, sections
//! and the controls of the settings schema (`ferrum_workspace::settings_schema`).
//!
//! * It reads every value from `Workbench::settings` when it paints (external edits of
//!   either file show at once: `Settings` reloads on file events and the workbench
//!   repaints) and writes through `Settings::set_user` / `set_workspace` /
//!   `remove_user` / `remove_workspace`, then `Workbench::apply_settings`, as an edit of the
//!   file would. A failed write shows a toast with "Open settings.json"; the control shows
//!   the file's value again.
//! * The Workspace scope respects the trust rules exactly as the JSON file does: user-only
//!   settings are not listed, and in Restricted Mode the settings the restriction ignores
//!   are marked "Ignored in Restricted Mode".
//! * Nothing here arms a timer or reads a clock; the layout of the list is cached by its
//!   inputs, so an idle tab costs nothing.

mod controls;
pub mod schema_view;
pub mod search;

use crate::commands::{Command, CommandRegistry};
use crate::keymap::ContextKeys;
use crate::notify::{Level, ToastAction};
use crate::view_kit::ThemePreview;
use crate::workbench::pane::{self, EditorPane};
use crate::workbench::{Focus, Workbench};
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Cx, Event, Key, MouseButton, Point, Rect, Scene};
use ferrum_workspace::settings_schema::{Kind, SettingDef};
use schema_view::{Scope, Section};
use serde_json::{Value, json};
use std::any::Any;

pub const PANE_ID: &str = "settings";

/// Which part of the editor has the keyboard (its Tab order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Search,
    Scope,
    EditAsJson,
    Nav,
    List,
    /// A Number / Text field of the focused setting is being edited.
    Field,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Search => "search",
            Part::Scope => "scope",
            Part::EditAsJson => "editAsJson",
            Part::Nav => "nav",
            Part::List => "list",
            Part::Field => "field",
        }
    }
}

/// A navigation row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavItem {
    Section(Section),
    /// "Keyboard shortcuts": runs `workbench.action.openGlobalKeybindingsFile`.
    Keyboard,
}

impl NavItem {
    fn id(self) -> &'static str {
        match self {
            NavItem::Section(s) => s.id(),
            NavItem::Keyboard => "keyboard",
        }
    }
    fn title(self) -> &'static str {
        match self {
            NavItem::Section(s) => s.title(),
            NavItem::Keyboard => "Keyboard shortcuts",
        }
    }
}

/// One row of the cached list layout (content coordinates, before scrolling).
#[derive(Clone, Debug)]
struct RowL {
    section: Option<Section>,
    def: &'static SettingDef,
    /// A section heading sits above this row at `heading_y`.
    heading_y: Option<f32>,
    y: f32,
    h: f32,
    desc: Vec<String>,
    last_in_section: bool,
}

#[derive(Clone, Debug, Default)]
struct ListLayout {
    rows: Vec<RowL>,
    /// (section, the y of its heading).
    sections: Vec<(Section, f32)>,
    /// The flat list's heading ("7 settings found") at the top.
    heading: Option<String>,
    height: f32,
}

/// A row as painted (screen coordinates), for hit tests and dump-state.
#[derive(Clone, Debug, Default)]
struct PRow {
    idx: usize,
    key: &'static str,
    rect: Rect,
    control: Option<Rect>,
    segments: Vec<(&'static str, Rect)>,
    cards: Vec<(String, Rect)>,
    json_link: Option<Rect>,
    also_link: Option<Rect>,
    trust_link: Option<Rect>,
}

#[derive(Clone, Debug, Default)]
struct Painted {
    rect: Rect,
    search: Rect,
    scopes: [Rect; 2],
    edit_json: Rect,
    nav: Vec<(NavItem, Rect)>,
    content: Rect,
    rows: Vec<PRow>,
    gear: Option<(usize, Rect)>,
    clear_link: Option<Rect>,
}

pub struct SettingsEditor {
    pub scope: Scope,
    search: TextInput,
    part: Part,
    /// The focus ring is drawn only for keyboard focus.
    key_focus: bool,
    nav_focus: usize,
    /// The focused row (index into the listing).
    focused: Option<usize>,
    scroll: f32,
    max_scroll: f32,
    /// The Number / Text field being edited: (key, input).
    field: Option<(&'static str, TextInput)>,
    /// A rejected value: (key, why).
    error: Option<(&'static str, String)>,
    hover_row: Option<usize>,
    themes: Vec<ThemePreview>,
    cache: Option<(u64, ListLayout)>,
    /// A navigation jump waiting for the first layout.
    pending_jump: Option<Section>,
    painted: Painted,
}

impl SettingsEditor {
    pub fn new(scope: Scope) -> SettingsEditor {
        let themes = crate::theme::list_themes().into_iter().map(|e| ThemePreview::of(&e.name, &crate::theme::load_theme(&e.name))).collect();
        let mut search = TextInput::new().with_placeholder("Search settings");
        search.set_focused(true);
        SettingsEditor {
            scope,
            search,
            part: Part::Search,
            key_focus: false,
            nav_focus: 0,
            focused: None,
            scroll: 0.0,
            max_scroll: 0.0,
            field: None,
            error: None,
            hover_row: None,
            themes,
            cache: None,
            pending_jump: None,
            painted: Painted::default(),
        }
    }

    pub fn query(&self) -> &str {
        self.search.text()
    }

    fn set_part(&mut self, p: Part, key: bool) {
        if self.part == Part::Field && p != Part::Field {
            self.field = None;
        }
        self.part = p;
        self.key_focus = key;
        self.search.set_focused(p == Part::Search);
        if let Some((_, f)) = self.field.as_mut() {
            f.set_focused(p == Part::Field);
        }
    }

    pub(crate) fn set_query(&mut self, q: &str) {
        self.search.set_text(q.to_string());
        self.search.end(false);
        self.query_changed();
    }

    fn query_changed(&mut self) {
        self.scroll = 0.0;
        self.focused = None;
        self.field = None;
        self.error = None;
    }

    fn set_scope(&mut self, wb: &Workbench, s: Scope) {
        if s == Scope::Workspace && !schema_view::workspace_available(wb) {
            return;
        }
        if self.scope != s {
            self.scope = s;
            self.focused = None;
            self.field = None;
            self.error = None;
            self.scroll = 0.0;
        }
    }

    fn nav_items(&self, wb: &Workbench) -> Vec<NavItem> {
        let defs = schema_view::defs_in(self.scope);
        let mut v: Vec<NavItem> = Section::all()
            .into_iter()
            .filter(|s| {
                defs.iter().any(|d| match s {
                    Section::Common => d.common,
                    Section::Cat(c) => d.category == *c,
                })
            })
            .map(NavItem::Section)
            .collect();
        let _ = wb;
        v.push(NavItem::Keyboard);
        v
    }

    /// The section the content is scrolled to (the navigation's active row).
    fn active_section(&self) -> Option<Section> {
        let (_, l) = self.cache.as_ref()?;
        if l.heading.is_some() {
            return None;
        }
        let top = self.scroll + 1.0;
        l.sections.iter().rev().find(|(_, y)| *y <= top).or(l.sections.first()).map(|(s, _)| *s)
    }

    /// Write `value` (`None`: reset) for `key` in the current scope.
    fn write(&mut self, wb: &mut Workbench, cx: &mut Cx, key: &str, value: Option<Value>) {
        write_setting(wb, cx, self.scope, key, value);
        self.error = None;
        self.cache = None;
    }

    fn listing(&self, wb: &Workbench) -> schema_view::Listing {
        schema_view::listing(wb, self.scope, self.search.text())
    }

    fn focused_def(&self, wb: &Workbench) -> Option<&'static SettingDef> {
        let l = self.listing(wb);
        self.focused.and_then(|i| l.rows.get(i)).map(|r| r.1)
    }

    /// Scroll so row `i` is on screen.
    fn reveal_row(&mut self, i: usize) {
        let Some((_, l)) = self.cache.as_ref() else { return };
        let Some(r) = l.rows.get(i) else { return };
        let view_h = self.painted.content.h;
        let top = r.heading_y.unwrap_or(r.y);
        if top < self.scroll {
            self.scroll = top;
        } else if r.y + r.h > self.scroll + view_h {
            self.scroll = (r.y + r.h - view_h).max(0.0);
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll.max(0.0));
    }

    fn jump(&mut self, wb: &mut Workbench, cx: &mut Cx, item: NavItem) {
        match item {
            NavItem::Keyboard => {
                wb.run_command(cx, "workbench.action.openGlobalKeybindingsFile", &Value::Null);
            }
            NavItem::Section(s) => {
                if !self.search.text().is_empty() {
                    self.set_query("");
                }
                // The layout must exist to know where the section is.
                if let Some((_, l)) = self.cache.as_ref()
                    && let Some((_, y)) = l.sections.iter().find(|(x, _)| *x == s)
                {
                    self.scroll = y.min(self.max_scroll.max(0.0)).max(0.0);
                } else {
                    self.pending_jump = Some(s);
                }
                cx.request_redraw();
            }
        }
    }

    /// Activate the control of row `i` (Enter / Space / a click on the control).
    fn activate(&mut self, wb: &mut Workbench, cx: &mut Cx, i: usize, from_key: bool) {
        let l = self.listing(wb);
        let Some((_, def)) = l.rows.get(i).copied() else { return };
        self.focused = Some(i);
        let v = schema_view::value(wb, self.scope, def);
        match def.kind {
            Kind::Bool => {
                let next = !v.as_bool().unwrap_or(false);
                self.write(wb, cx, def.key, Some(Value::Bool(next)));
            }
            Kind::Number { .. } | Kind::Text => {
                let mut t = TextInput::new();
                t.style = controls::field_style(wb);
                t.set_text(schema_view::field_text(&v));
                t.select_all();
                t.set_focused(true);
                self.field = Some((def.key, t));
                self.set_part(Part::Field, from_key);
            }
            Kind::Enum(_) => {
                let at = self.painted.rows.iter().find(|r| r.idx == i).and_then(|r| r.control).unwrap_or(Rect::new(self.painted.content.x, self.painted.content.y, 0.0, 0.0));
                // (a front entry: only the choices this window offers)
                let entries = schema_view::choices_here(wb, def)
                    .into_iter()
                    .map(|val| crate::menu::MenuEntry::Item {
                        label: def.display_value(val).to_string(),
                        command: "settings.action.setValue".into(),
                        args: json!({ "key": def.key, "value": val, "scope": self.scope.name() }),
                        key: None,
                    })
                    .collect();
                wb.open_context_menu(Point::new(at.x, at.bottom() + 2.0), entries);
                if from_key && let Some(m) = wb.context_menu.as_mut() {
                    m.move_selection(true);
                }
            }
            Kind::Segmented(_) | Kind::Theme | Kind::Json => {
                if def.kind == Kind::Json {
                    open_json_at(wb, cx, self.scope, def.key);
                }
            }
        }
        cx.request_redraw();
    }

    /// Move a segmented control or the theme of row `i` by `d`.
    fn step(&mut self, wb: &mut Workbench, cx: &mut Cx, i: usize, d: i32) {
        let l = self.listing(wb);
        let Some((_, def)) = l.rows.get(i).copied() else { return };
        let v = schema_view::value(wb, self.scope, def);
        match def.kind {
            Kind::Segmented(c) => {
                let cur = c.iter().position(|(k, _)| Some(*k) == v.as_str()).unwrap_or(0) as i32;
                let n = (cur + d).clamp(0, c.len() as i32 - 1) as usize;
                if n as i32 != cur {
                    self.write(wb, cx, def.key, Some(Value::String(c[n].0.into())));
                }
            }
            Kind::Theme => {
                let cur = self.themes.iter().position(|t| wb.theme.is_named(&t.name)).unwrap_or(0) as i32;
                let n = (cur + d).clamp(0, self.themes.len() as i32 - 1) as usize;
                if n as i32 != cur {
                    let name = self.themes[n].name.clone();
                    self.set_theme(wb, cx, &name);
                }
            }
            _ => {}
        }
    }

    fn set_theme(&mut self, wb: &mut Workbench, cx: &mut Cx, name: &str) {
        match self.scope {
            Scope::User => {
                wb.set_theme(name, true);
                wb.apply_settings(cx);
                cx.request_redraw();
            }
            Scope::Workspace => self.write(wb, cx, "workbench.colorTheme", Some(Value::String(name.into()))),
        }
    }

    fn commit_field(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        let Some((key, input)) = self.field.take() else { return };
        let Some(def) = schema_view::def(key) else { return };
        let text = input.text().to_string();
        let current = schema_view::value(wb, self.scope, def);
        match def.kind {
            Kind::Number { .. } => match ferrum_workspace::settings_schema::parse_number(def, &text) {
                Ok(n) => {
                    let v = if n.fract() == 0.0 && n.abs() < 1e15 { json!(n as i64) } else { json!(n) };
                    if v.as_f64() != current.as_f64() || !schema_view::is_modified(wb, self.scope, key) {
                        self.write(wb, cx, key, Some(v));
                    }
                }
                Err(why) => {
                    // Not written: the field shows the reason (and the file's value again).
                    self.error = Some((key, why));
                    self.cache = None;
                }
            },
            _ => {
                if current.as_str() != Some(text.as_str()) {
                    self.write(wb, cx, key, Some(Value::String(text)));
                }
            }
        }
        cx.request_redraw();
    }

    /// The gear menu of row `i`: Reset Setting, Copy Setting ID, Copy Setting as JSON.
    fn gear_menu(&mut self, wb: &mut Workbench, at: Point, i: usize) {
        let l = self.listing(wb);
        let Some((_, def)) = l.rows.get(i).copied() else { return };
        self.focused = Some(i);
        // a front entry is in no settings file: nothing to reset or copy
        if def.front {
            return;
        }
        let a = json!({ "key": def.key, "scope": self.scope.name() });
        let item = |label: &str, cmd: &str| crate::menu::MenuEntry::Item { label: label.into(), command: cmd.into(), args: a.clone(), key: None };
        wb.open_context_menu(
            at,
            vec![
                item("Reset Setting", "settings.action.resetSetting"),
                item("Copy Setting ID", "settings.action.copySettingId"),
                item("Copy Setting as JSON", "settings.action.copySettingAsJson"),
            ],
        );
    }

    fn key(&mut self, wb: &mut Workbench, cx: &mut Cx, ev: &Event) -> bool {
        let Event::KeyDown { key, mods, .. } = ev else {
            // Text input goes to the focused field.
            return match self.part {
                Part::Search => {
                    let r = self.search.event(ev, cx);
                    if r.changed {
                        self.query_changed();
                    }
                    cx.request_redraw();
                    r.handled
                }
                Part::Field => self.field.as_mut().map(|(_, f)| f.event(ev, cx).handled).unwrap_or(false),
                _ => false,
            };
        };
        let (key, mods) = (*key, *mods);
        // Tab order: search -> scope -> Edit as JSON -> navigation -> list.
        if key == Key::Tab && self.part != Part::Field {
            let order = [Part::Search, Part::Scope, Part::EditAsJson, Part::Nav, Part::List];
            let i = order.iter().position(|p| *p == self.part).unwrap_or(0);
            let n = if mods.shift { (i + order.len() - 1) % order.len() } else { (i + 1) % order.len() };
            if order[n] == Part::List && self.focused.is_none() {
                self.focused = Some(self.first_visible_row());
            }
            if order[n] == Part::Nav {
                let items = self.nav_items(wb);
                let active = self.active_section().map(NavItem::Section);
                self.nav_focus = active.and_then(|a| items.iter().position(|x| *x == a)).unwrap_or(0);
            }
            self.set_part(order[n], true);
            if order[n] == Part::List
                && let Some(f) = self.focused
            {
                self.reveal_row(f);
            }
            cx.request_redraw();
            return true;
        }
        match self.part {
            Part::Search => {
                if key == Key::Escape {
                    if self.search.text().is_empty() {
                        return false;
                    }
                    self.set_query("");
                    cx.request_redraw();
                    return true;
                }
                if key == Key::Down {
                    self.focused = Some(self.first_visible_row());
                    self.set_part(Part::List, true);
                    cx.request_redraw();
                    return true;
                }
                let r = self.search.event(ev, cx);
                if r.changed {
                    self.query_changed();
                }
                cx.request_redraw();
                r.handled
            }
            Part::Scope => {
                match key {
                    Key::Left => self.set_scope(wb, Scope::User),
                    Key::Right => self.set_scope(wb, Scope::Workspace),
                    Key::Enter | Key::Space => {
                        let s = if self.scope == Scope::User { Scope::Workspace } else { Scope::User };
                        self.set_scope(wb, s);
                    }
                    _ => return false,
                }
                cx.request_redraw();
                true
            }
            Part::EditAsJson => {
                if matches!(key, Key::Enter | Key::Space) {
                    open_scope_file(wb, cx, self.scope);
                    return true;
                }
                false
            }
            Part::Nav => {
                let items = self.nav_items(wb);
                match key {
                    Key::Up => self.nav_focus = self.nav_focus.saturating_sub(1),
                    Key::Down => self.nav_focus = (self.nav_focus + 1).min(items.len().saturating_sub(1)),
                    Key::Enter | Key::Space => {
                        if let Some(it) = items.get(self.nav_focus).copied() {
                            self.jump(wb, cx, it);
                        }
                    }
                    _ => return false,
                }
                cx.request_redraw();
                true
            }
            Part::List => {
                let n = self.listing(wb).rows.len();
                let cur = self.focused.unwrap_or(0).min(n.saturating_sub(1));
                match key {
                    Key::Up => self.focused = Some(cur.saturating_sub(1)),
                    Key::Down => self.focused = Some((cur + 1).min(n.saturating_sub(1))),
                    Key::Home => self.focused = Some(0),
                    Key::End => self.focused = Some(n.saturating_sub(1)),
                    Key::Left | Key::Right => self.step(wb, cx, cur, if key == Key::Left { -1 } else { 1 }),
                    Key::Space | Key::Enter => {
                        if let Some(def) = self.focused_def(wb)
                            && (key == Key::Enter || def.kind == Kind::Bool)
                        {
                            self.activate(wb, cx, cur, true);
                        }
                    }
                    Key::F(10) if mods.shift => {
                        let at = self.painted.rows.iter().find(|r| r.idx == cur).map(|r| Point::new(r.rect.x, r.rect.y + 24.0)).unwrap_or_default();
                        self.gear_menu(wb, at, cur);
                    }
                    Key::ContextMenu => {
                        let at = self.painted.rows.iter().find(|r| r.idx == cur).map(|r| Point::new(r.rect.x, r.rect.y + 24.0)).unwrap_or_default();
                        self.gear_menu(wb, at, cur);
                    }
                    Key::Escape => {
                        self.set_part(Part::Search, true);
                    }
                    _ => return false,
                }
                self.key_focus = true;
                if let Some(f) = self.focused {
                    self.reveal_row(f);
                }
                cx.request_redraw();
                true
            }
            Part::Field => {
                let Some((_, f)) = self.field.as_mut() else {
                    self.set_part(Part::List, true);
                    return false;
                };
                let r = f.event(ev, cx);
                if r.submitted {
                    self.commit_field(wb, cx);
                    self.set_part(Part::List, true);
                } else if r.cancelled {
                    self.field = None;
                    self.error = None;
                    self.set_part(Part::List, true);
                } else if key == Key::Tab {
                    self.commit_field(wb, cx);
                    self.set_part(Part::List, true);
                }
                cx.request_redraw();
                true
            }
        }
    }

    fn first_visible_row(&self) -> usize {
        let Some((_, l)) = self.cache.as_ref() else { return 0 };
        l.rows.iter().position(|r| r.y + r.h > self.scroll).unwrap_or(0)
    }

    fn mouse_down(&mut self, wb: &mut Workbench, cx: &mut Cx, pos: Point, button: MouseButton, ev: &Event) -> bool {
        let p = self.painted.clone();
        if !p.rect.contains(pos) {
            return false;
        }
        // A click elsewhere ends a field edit (blur commits it).
        if self.part == Part::Field && !self.field.as_ref().is_some_and(|(_, f)| f.rect().contains(pos)) {
            self.commit_field(wb, cx);
            self.set_part(Part::List, false);
        }
        if p.search.contains(pos) {
            self.set_part(Part::Search, false);
            self.search.event(ev, cx);
            cx.request_redraw();
            return true;
        }
        if button != MouseButton::Left {
            if button == MouseButton::Right
                && let Some(r) = p.rows.iter().find(|r| r.rect.contains(pos))
            {
                self.gear_menu(wb, pos, r.idx);
                cx.request_redraw();
            }
            return true;
        }
        for (i, r) in p.scopes.iter().enumerate() {
            if r.contains(pos) {
                self.set_scope(wb, if i == 0 { Scope::User } else { Scope::Workspace });
                self.set_part(Part::Scope, false);
                cx.request_redraw();
                return true;
            }
        }
        if p.edit_json.contains(pos) {
            open_scope_file(wb, cx, self.scope);
            return true;
        }
        if let Some(r) = p.clear_link
            && r.contains(pos)
        {
            self.set_query("");
            self.set_part(Part::Search, false);
            cx.request_redraw();
            return true;
        }
        if let Some((it, _)) = p.nav.iter().find(|(_, r)| r.contains(pos)).copied() {
            let items = self.nav_items(wb);
            self.nav_focus = items.iter().position(|x| *x == it).unwrap_or(0);
            self.set_part(Part::Nav, false);
            self.jump(wb, cx, it);
            return true;
        }
        if let Some((i, g)) = p.gear
            && g.contains(pos)
        {
            self.gear_menu(wb, Point::new(g.x, g.bottom() + 2.0), i);
            cx.request_redraw();
            return true;
        }
        let Some(row) = p.rows.iter().find(|r| r.rect.contains(pos) || r.control.is_some_and(|c| c.contains(pos))) else {
            return true;
        };
        self.focused = Some(row.idx);
        self.set_part(Part::List, false);
        if let Some((name, _)) = row.cards.iter().find(|(_, r)| r.contains(pos)) {
            let name = name.clone();
            self.set_theme(wb, cx, &name);
        } else if let Some((v, _)) = row.segments.iter().find(|(_, r)| r.contains(pos)) {
            let v = *v;
            if schema_view::value(wb, self.scope, schema_view::def(row.key).unwrap()).as_str() != Some(v) {
                self.write(wb, cx, row.key, Some(Value::String(v.into())));
            }
        } else if row.control.is_some_and(|c| c.contains(pos)) {
            let already = self.field.as_ref().is_some_and(|(k, _)| *k == row.key);
            if already {
                if let Some((_, f)) = self.field.as_mut() {
                    f.event(ev, cx);
                }
            } else {
                self.activate(wb, cx, row.idx, false);
            }
        } else if row.json_link.is_some_and(|r| r.contains(pos)) {
            open_json_at(wb, cx, self.scope, row.key);
        } else if row.also_link.is_some_and(|r| r.contains(pos)) {
            self.set_scope(wb, Scope::Workspace);
        } else if row.trust_link.is_some_and(|r| r.contains(pos)) {
            wb.run_command(cx, "workbench.trust.manage", &Value::Null);
        }
        cx.request_redraw();
        true
    }
}

impl EditorPane for SettingsEditor {
    fn id(&self) -> &'static str {
        PANE_ID
    }
    fn title(&self) -> String {
        "Settings".into()
    }
    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        controls::paint(self, wb, scene, cx, rect, focused);
    }
    fn tooltip_at(&mut self, _wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        // the row's gear (the one icon-only button of the editor): VS Code's "More Actions..."
        let (_, g) = self.painted.gear.filter(|(_, g)| g.contains(pos))?;
        Some(crate::tooltip::Target::new(g, "More Actions...", crate::tooltip::Place::Below))
    }
    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        match ev {
            Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. } => self.key(wb, cx, ev),
            Event::MouseDown { pos, button, .. } => self.mouse_down(wb, cx, *pos, *button, ev),
            Event::MouseMove { pos, .. } => {
                if self.part == Part::Search {
                    self.search.event(ev, cx);
                }
                let h = self.painted.rows.iter().find(|r| r.rect.contains(*pos)).map(|r| r.idx);
                if h != self.hover_row {
                    self.hover_row = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseUp { .. } => {
                self.search.event(ev, cx);
                false
            }
            Event::Scroll { delta, pos, .. } => {
                if !self.painted.content.contains(*pos) {
                    return false;
                }
                let s = (self.scroll + delta.y).clamp(0.0, self.max_scroll.max(0.0));
                if s != self.scroll {
                    self.scroll = s;
                    cx.request_redraw();
                }
                true
            }
            Event::MouseLeave => {
                if self.hover_row.take().is_some() {
                    cx.request_redraw();
                }
                false
            }
            _ => false,
        }
    }
    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("inSettingsEditor", true);
        keys.set("inSettingsSearch", focused && self.part == Part::Search);
        if focused && matches!(self.part, Part::Search | Part::Field) {
            keys.set("inputFocus", true);
        }
    }
    fn dump_state(&self) -> Value {
        json!({ "scope": self.scope.name(), "query": self.search.text() })
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

// ------------------------------------------------------------------ writes

/// Write (`Some`) or reset (`None`) `key` in `scope`'s file, then apply the settings as an
/// edit of the file would be. A refused write is a toast with "Open settings.json".
pub fn write_setting(wb: &mut Workbench, cx: &mut Cx, scope: Scope, key: &str, value: Option<Value>) {
    // "Protect the Vault with" is a front for the vault's form: nothing is written; a choice
    // starts the Vault's own guided switch (a reset does nothing).
    if key == ferrum_workspace::settings_schema::VAULT_PROTECTION {
        if let Some(Value::String(v)) = value {
            crate::vault::protect::choose_from_setting(wb, cx, &v);
        }
        cx.request_redraw();
        return;
    }
    // Turning a built-in feature's switch off asks first when the feature is in use. Turning one on
    // (`true`, or a reset) goes through `features::set` too while it is off, which also clears the
    // older `ferrum.agent.enabled: false` that would keep Agents off; a reset then removes the key.
    if scope == Scope::User
        && let Some(f) = crate::features::Feature::ALL.into_iter().find(|f| f.setting() == key)
    {
        match value {
            Some(Value::Bool(false)) => {
                crate::features::set(wb, cx, f, false);
                return;
            }
            Some(Value::Bool(true)) if !wb.features.on(f) => {
                crate::features::set(wb, cx, f, true);
                return;
            }
            None if !wb.features.on(f) => {
                crate::features::set(wb, cx, f, true);
                // (`set` wrote `true`; a reset leaves no key.)
                if wb.settings.remove_user(key).is_ok() {
                    wb.apply_settings(cx);
                }
                return;
            }
            _ => {}
        }
    }
    // The older key turning Agents off is the Agents switch: the same question first when Agents is
    // in use (a running turn, scheduled routines), and Cancel writes nothing. On the answer the new
    // key is written; `ferrum.agent.enabled` is left as it was.
    if scope == Scope::User && key == "ferrum.agent.enabled" && value == Some(Value::Bool(false)) && wb.features.on(crate::features::Feature::Agents) {
        crate::features::set(wb, cx, crate::features::Feature::Agents, false);
        return;
    }
    let r = match (scope, value) {
        (Scope::User, Some(v)) => wb.settings.set_user(key, v),
        (Scope::User, None) => wb.settings.remove_user(key),
        (Scope::Workspace, Some(v)) => wb.settings.set_workspace(key, v),
        (Scope::Workspace, None) => wb.settings.remove_workspace(key),
    };
    match r {
        Ok(()) => {
            wb.apply_settings(cx);
        }
        Err(e) => {
            let open = match scope {
                Scope::User => "workbench.action.openSettingsJson",
                Scope::Workspace => "workbench.action.openWorkspaceSettingsFile",
            };
            wb.toasts.push_keyed(
                "settings.writeFailed",
                Level::Error,
                &format!("Could not save the setting: {e:#}"),
                vec![ToastAction::new("Open settings.json", open, Value::Null)],
                false,
            );
            log::warn!("settings editor: {e:#}");
        }
    }
    cx.request_redraw();
}

/// Open `scope`'s settings file in a tab next to the Settings tab.
pub fn open_scope_file(wb: &mut Workbench, cx: &mut Cx, scope: Scope) {
    match scope {
        Scope::User => {
            wb.run_command(cx, "workbench.action.openSettingsJson", &Value::Null);
        }
        Scope::Workspace => {
            wb.run_command(cx, "workbench.action.openWorkspaceSettingsFile", &Value::Null);
        }
    }
}

/// "Edit in settings.json": the scope's file with the caret on `key` (when it is there).
fn open_json_at(wb: &mut Workbench, cx: &mut Cx, scope: Scope, key: &str) {
    let path = match scope {
        Scope::User => Some(wb.settings.user_path().to_path_buf()),
        Scope::Workspace => wb.settings.workspace_path().map(|p| p.to_path_buf()),
    };
    open_scope_file(wb, cx, scope);
    let Some(path) = path else { return };
    let needle = format!("\"{key}\"");
    let line = std::fs::read_to_string(&path).ok().and_then(|t| t.lines().position(|l| l.contains(&needle)));
    if let Some(l) = line {
        wb.open_file(cx, &path, crate::workbench::OpenOptions { goto: Some((l as u32 + 1, 1)), ..Default::default() });
    }
}

// ------------------------------------------------------------------ the tab

/// Open the Settings editor (one per window: opening again focuses it) in `scope`, with
/// `query` when given.
pub fn open(wb: &mut Workbench, cx: &mut Cx, scope: Scope, query: Option<&str>) {
    let scope = if scope == Scope::Workspace && !schema_view::workspace_available(wb) { Scope::User } else { scope };
    if let Some((gi, ti)) = pane::find_pane(wb, PANE_ID) {
        wb.active_group = gi;
        wb.groups[gi].activate(ti);
    } else {
        let id = wb.alloc_view_id();
        let gi = wb.active_group.min(wb.groups.len().saturating_sub(1));
        wb.groups[gi].add(crate::tabs::Tab::pane(id, Box::new(SettingsEditor::new(scope))), |_| false);
    }
    pane::with_pane_of::<SettingsEditor, _>(wb, PANE_ID, |s, wb| {
        s.set_scope(wb, scope);
        if let Some(q) = query {
            s.set_query(q);
        }
        s.set_part(Part::Search, false);
    });
    wb.focus = Focus::Editor;
    wb.schedule_session_save(cx);
    cx.request_redraw();
}

/// The query argument of `workbench.action.openSettings`: a string or `{"query": ...}`.
fn query_arg(a: &Value) -> Option<String> {
    a.as_str().map(str::to_string).or_else(|| a.get("query").and_then(Value::as_str).map(str::to_string))
}

fn scope_arg(a: &Value) -> Scope {
    a.get("scope").and_then(Value::as_str).and_then(Scope::parse).unwrap_or(Scope::User)
}

pub fn register(r: &mut CommandRegistry) {
    r.register(
        Command::new("workbench.action.openSettings", "Open Settings", |wb, cx, a| open(wb, cx, Scope::User, query_arg(a).as_deref())).category("Preferences"),
    );
    r.register(
        Command::new("workbench.action.openWorkspaceSettings", "Open Workspace Settings", |wb, cx, a| {
            if !schema_view::workspace_available(wb) {
                wb.notify(Level::Info, "Open a folder to use workspace settings.");
            }
            open(wb, cx, Scope::Workspace, query_arg(a).as_deref())
        })
        .category("Preferences"),
    );
    r.register(
        Command::new("workbench.action.openWorkspaceSettingsFile", "Open Workspace Settings (JSON)", |wb, cx, _| {
            let Some(p) = wb.settings.workspace_path().map(|p| p.to_path_buf()) else {
                wb.notify(Level::Info, "Open a folder to use workspace settings.");
                return;
            };
            crate::commands::workbench_cmds::open_settings_file(wb, cx, p, "{\n    \n}\n");
        })
        .category("Preferences"),
    );
    r.register(Command::new("settings.action.search", "Search Settings", |wb, cx, _| {
        if pane::find_pane(wb, PANE_ID).is_none() {
            open(wb, cx, Scope::User, None);
        }
        pane::with_pane_of::<SettingsEditor, _>(wb, PANE_ID, |s, _| {
            s.set_part(Part::Search, true);
            s.search.select_all();
        });
        cx.request_redraw();
    }));
    r.register(Command::new("settings.action.clearSearchResults", "Clear Settings Search Results", |wb, cx, _| {
        pane::with_pane_of::<SettingsEditor, _>(wb, PANE_ID, |s, _| s.set_query(""));
        cx.request_redraw();
    }));
    r.register(Command::new("settings.action.setValue", "Set Setting Value", |wb, cx, a| {
        let Some(key) = a.get("key").and_then(Value::as_str) else { return };
        let Some(v) = a.get("value").cloned() else { return };
        write_setting(wb, cx, scope_arg(a), key, Some(v));
        pane::with_pane_of::<SettingsEditor, _>(wb, PANE_ID, |s, _| s.cache = None);
    }));
    r.register(Command::new("settings.action.resetSetting", "Reset Setting", |wb, cx, a| {
        let Some(key) = a.get("key").and_then(Value::as_str) else { return };
        write_setting(wb, cx, scope_arg(a), key, None);
        pane::with_pane_of::<SettingsEditor, _>(wb, PANE_ID, |s, _| {
            s.cache = None;
            s.error = None;
        });
    }));
    r.register(Command::new("settings.action.copySettingId", "Copy Setting ID", |_wb, cx, a| {
        if let Some(key) = a.get("key").and_then(Value::as_str) {
            cx.clipboard_set(key.to_string());
        }
    }));
    r.register(Command::new("settings.action.copySettingAsJson", "Copy Setting as JSON", |wb, cx, a| {
        let Some(key) = a.get("key").and_then(Value::as_str) else { return };
        let Some(def) = schema_view::def(key) else { return };
        let v = schema_view::value(wb, scope_arg(a), def);
        cx.clipboard_set(format!("\"{key}\": {}", serde_json::to_string_pretty(&v).unwrap_or_default()));
    }));
}

// ------------------------------------------------------------------ dump-state

/// dump-state `/settingsEditor`: `null` while no Settings tab exists.
pub fn dump(wb: &mut Workbench) -> Value {
    pane::with_pane_of::<SettingsEditor, _>(wb, PANE_ID, |s, wb| s.dump(wb)).unwrap_or(Value::Null)
}

impl SettingsEditor {
    pub(crate) fn dump(&self, wb: &Workbench) -> Value {
        let rect = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        let l = self.listing(wb);
        let keys = l.keys();
        let p = &self.painted;
        let category = if l.flat() { Value::Null } else { self.active_section().map(|s| Value::from(s.id())).unwrap_or(Value::Null) };
        let mut controls = serde_json::Map::new();
        let mut segments = serde_json::Map::new();
        let mut cards = Vec::new();
        for r in &p.rows {
            if let Some(c) = r.control {
                controls.entry(r.key.to_string()).or_insert(rect(c));
            }
            if !r.segments.is_empty() {
                segments.entry(r.key.to_string()).or_insert(Value::Object(r.segments.iter().map(|(v, sr)| (v.to_string(), rect(*sr))).collect()));
            }
            if cards.is_empty() {
                cards = r.cards.iter().map(|(n, cr)| json!({ "name": n, "rect": rect(*cr), "current": wb.theme.is_named(n) })).collect();
            }
        }
        json!({
            "scope": self.scope.name(),
            "workspaceEnabled": schema_view::workspace_available(wb),
            "query": self.search.text(),
            "heading": l.heading,
            "category": category,
            "visible": keys,
            "modified": keys.iter().filter(|k| schema_view::is_modified(wb, self.scope, k)).collect::<Vec<_>>(),
            "values": keys.iter().filter_map(|k| schema_view::def(k).map(|d| (k.to_string(), schema_view::value(wb, self.scope, d)))).collect::<serde_json::Map<String, Value>>(),
            "notes": keys.iter().filter_map(|k| schema_view::def(k).and_then(|d| schema_view::note(wb, self.scope, d)).map(|n| (k.to_string(), Value::from(n)))).collect::<serde_json::Map<String, Value>>(),
            "focused": self.focused.and_then(|i| l.rows.get(i)).map(|r| r.1.key),
            "focusPart": self.part.name(),
            "error": self.error.as_ref().map(|e| e.1.clone()),
            "scroll": self.scroll,
            "rows": p.rows.iter().map(|r| json!({ "key": r.key, "rect": rect(r.rect) })).collect::<Vec<_>>(),
            "controls": controls,
            "segments": segments,
            "themeCards": cards,
            "gear": p.gear.map(|g| rect(g.1)),
            "nav": p.nav.iter().map(|(it, r)| (it.id().to_string(), rect(*r))).collect::<serde_json::Map<String, Value>>(),
            "scopes": { "user": rect(p.scopes[0]), "workspace": rect(p.scopes[1]) },
            "editAsJson": rect(p.edit_json),
            "search": rect(p.search),
        })
    }
}

#[cfg(test)]
mod tests {
    use ferrum_workspace::settings_schema::{SCHEMA, Scope};

    /// The schema's user-only settings are exactly the ones Ferrum reads from the user layer
    /// only (`trust::USER_ONLY_KEYS`, the agent settings): the Workspace scope hides them,
    /// as writing them to `.vscode/settings.json` would do nothing.
    #[test]
    fn user_only_matches_what_is_read_from_the_user_layer_only() {
        let user_only = |k: &str| crate::trust::USER_ONLY_KEYS.iter().any(|p| k.starts_with(p)) || k.starts_with("ferrum.agent.");
        for d in SCHEMA {
            assert_eq!(d.scope == Scope::UserOnly, user_only(d.key), "{}", d.key);
        }
    }

    #[test]
    fn agent_settings_listed_are_agent_keys() {
        for d in SCHEMA.iter().filter(|d| d.key.starts_with("ferrum.agent.")) {
            assert!(crate::agent::settings::KEYS.iter().any(|k| d.key == *k || d.key.starts_with(&format!("{k}."))), "{} is not an agent setting", d.key);
        }
    }
}
