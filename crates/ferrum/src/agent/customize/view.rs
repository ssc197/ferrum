//! The "AGENT CUSTOMIZATIONS" side bar view: a filter box and a Show selector, the
//! Restricted Mode banner, the Add MCP Server form, then one collapsible section per kind
//! (MCP Servers, Skills, Plugins, Commands, Subagents, Hooks, Instructions) with each item's
//! agent, scope and state, inline actions on hover and a context menu — styled like the
//! Extensions and Source Control views.

use super::{Custom, Form, Show, TestState, rows};
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::menu::MenuEntry;
use crate::view_kit::{self, Glyph};
use crate::workbench::Workbench;
use crate::workbench::views::SidebarView;
use ferrum_agent::customize::{Agent, Item, Scope, Section, State};
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, TextInput, visible_range};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};
use crate::vault::form_view::{self, FHit};
use std::any::Any;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Test,
    Open,
    Edit,
    Restart,
    Update,
    More,
}

impl Act {
    fn command(self) -> &'static str {
        match self {
            Act::Test => "agentCustomizations.test",
            Act::Open => "agentCustomizations.open",
            Act::Edit => "agentCustomizations.edit",
            Act::Restart => "agentCustomizations.restart",
            Act::Update => "agentCustomizations.update",
            Act::More => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Filter,
    Name,
    Target,
    Args,
    Var,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Field(Field),
    ShowPick,
    Trust,
    Header(Section),
    HeaderAdd(Section),
    Row(usize),
    RowAct(usize, Act),
    /// The inline ON / OFF switch of a row.
    Toggle(usize),
    /// The view's "More Actions..." menu.
    MoreActions,
    /// This folder's master switch (all project customizations).
    ProjectSwitch,
    /// This folder's "Load this project's instructions".
    InstructionsSwitch,
    /// This folder's "Load this project's skills, commands and subagents".
    SkillsSwitch,
    FormAgent,
    FormTest,
    FormSave,
    FormCancel,
    VarReveal(usize),
    VarRemove(usize),
    /// A hit of the Routines sections (an index into `CustomView::rhits`).
    R(u16),
    /// A hit of the Vault section (an index into `CustomView::chits`).
    C(u16),
    /// A hit of the template form (an index into `CustomView::fhits`).
    F(u16),
}

#[derive(Clone, Debug)]
enum Row {
    Header(Section, usize),
    /// Boxed: a row is moved twice per paint, and the Vault section can add 13 000.
    Item(Box<Item>, State),
    /// The reason / test result under the selected item.
    Detail(String, Color),
    Empty(&'static str),
    /// A row of the Routines sections (`crate::routines::view`).
    R(crate::routines::view::RRow),
    /// A row of the Vault section: an index into the tree's cached rows.
    C(u32),
}

pub struct CustomView {
    filter: TextInput,
    name: TextInput,
    target: TextInput,
    args: TextInput,
    var: TextInput,
    focus: Option<Field>,
    form_rev: u64,
    collapsed: Vec<Section>,
    selected: Option<String>,
    hover: Option<Hit>,
    hits: Vec<(Rect, Hit)>,
    list_rect: Rect,
    scroll: f32,
    scrollbar: Scrollbar,
    row_h: f32,
    rows_len: usize,
    /// Selectable rows in order (keys / headers) for the keyboard.
    order: Vec<Hit>,
    focused: bool,
    /// Characters of a detail line (wrapping the reason under the selected item).
    wrap_chars: usize,
    /// The Routines sections' hits of the last paint, and their collapsed sections.
    rhits: Vec<crate::routines::view::RHit>,
    rcollapsed: Vec<crate::routines::view::RSec>,
    /// The Vault section's hits of the last paint.
    chits: Vec<crate::vault::view::CHit>,
    /// The template form's hits of the last paint, its rect, and whether it has the keyboard
    /// (its rows take keys: single-key bindings stay off).
    fhits: Vec<FHit>,
    form_rect: Rect,
    form_keys: bool,
    /// A key moved the selection: the next paint scrolls the selected row into view.
    reveal: bool,
}

impl CustomView {
    pub fn new() -> CustomView {
        CustomView {
            filter: TextInput::new().with_placeholder("Filter (e.g. github, skill, hook)"),
            name: TextInput::new().with_placeholder("name"),
            target: TextInput::new().with_placeholder("command or URL"),
            args: TextInput::new().with_placeholder("arguments"),
            var: TextInput::new().with_placeholder("add KEY=value"),
            focus: None,
            form_rev: 0,
            collapsed: Vec::new(),
            selected: None,
            hover: None,
            hits: Vec::new(),
            list_rect: Rect::ZERO,
            scroll: 0.0,
            scrollbar: Scrollbar::vertical(),
            row_h: 22.0,
            rows_len: 0,
            order: Vec::new(),
            focused: false,
            wrap_chars: 40,
            rhits: Vec::new(),
            rcollapsed: Vec::new(),
            chits: Vec::new(),
            fhits: Vec::new(),
            form_rect: Rect::ZERO,
            form_keys: false,
            reveal: false,
        }
    }

    fn input(&mut self, f: Field) -> &mut TextInput {
        match f {
            Field::Filter => &mut self.filter,
            Field::Name => &mut self.name,
            Field::Target => &mut self.target,
            Field::Args => &mut self.args,
            Field::Var => &mut self.var,
        }
    }

    fn set_focus(&mut self, f: Option<Field>) {
        for x in [Field::Filter, Field::Name, Field::Target, Field::Args, Field::Var] {
            let on = Some(x) == f;
            self.input(x).set_focused(on);
        }
        self.focus = f;
    }

    fn sync_form(&mut self, c: &Custom) {
        let Some(f) = &c.form else {
            self.form_rev = 0;
            return;
        };
        if f.rev != self.form_rev {
            self.form_rev = f.rev;
            self.name.set_text(f.name.clone());
            self.target.set_text(f.target());
            self.args.set_text(f.args_text());
        }
    }

    fn build_rows(&self, wb: &Workbench) -> Vec<Row> {
        let all = rows(wb);
        let live = super::live(wb, Agent::Claude);
        let th = &wb.theme;
        let mut out = Vec::new();
        // the Vault section sits after MCP Servers
        // (and only with Vault on: with it off the section is absent)
        let vault_rows = if wb.features.on(crate::features::Feature::Vault) { wb.agent.custom.vault.tree.cached().len() as u32 } else { 0 };
        let connections = |out: &mut Vec<Row>| out.extend((0..vault_rows).map(Row::C));
        for sec in Section::ALL {
            let items: Vec<&(Item, State)> = all.iter().filter(|(i, _)| i.section == sec).collect();
            out.push(Row::Header(sec, items.len()));
            if self.collapsed.contains(&sec) {
                if sec == Section::Mcp {
                    connections(&mut out);
                }
                continue;
            }
            if items.is_empty() {
                out.push(Row::Empty(match sec {
                    Section::Mcp => "No MCP servers. Add one with +.",
                    Section::Skills => "No skills. Create one with +.",
                    Section::Plugins => "No plugins installed.",
                    Section::Commands => "No slash commands.",
                    Section::Subagents => "No subagents.",
                    Section::Hooks => "No hooks.",
                    Section::Instructions => "No CLAUDE.md or AGENTS.md.",
                }));
            }
            for (it, st) in items {
                out.push(Row::Item(Box::new(it.clone()), st.clone()));
                // what the last action of the row did ("Updated to 1.1", an error)
                if let Some((t, err, _)) = wb.agent.custom.progress.notes.get(&it.key()) {
                    out.push(Row::Detail(t.clone(), if *err { th.error_fg } else { th.state_info }));
                }
                if self.selected.as_deref() == Some(&it.key()) {
                    let th_err = th.error_fg;
                    if let Some(t) = wb.agent.custom.tests.get(&it.key()) {
                        let (text, col) = test_text(t, th);
                        out.push(Row::Detail(text, col.unwrap_or(th.desc_fg)));
                    }
                    if let Some((s, e)) = live.get(&it.name).filter(|_| it.section == Section::Mcp && it.agent == Agent::Claude) {
                        out.push(Row::Detail(format!("Running agent: {s}{}", if e.is_empty() { String::new() } else { format!(" — {e}") }), if s == "failed" { th_err } else { th.desc_fg }));
                    }
                    let reason = st.reason();
                    if !reason.is_empty() {
                        out.push(Row::Detail(reason.to_string(), if matches!(st, State::Error(_)) { th_err } else { th.desc_fg }));
                    }
                    let grey = th.desc_fg;
                    if let Some(p) = it.mcp.as_ref().and_then(ferrum_agent::customize::control::package_pin) {
                        out.push(Row::Detail(match &p.version {
                            Some(v) => format!("Package {} pinned to {v} (Use Latest Version / Pin Version... in the menu)", p.package),
                            None => format!("Package {} — not pinned: {} takes the latest at each start (Pin Version... in the menu)", p.package, p.manager),
                        }, grey));
                    }
                    if it.section == Section::Plugins && !it.marketplace {
                        let x = &it.extra;
                        let ver = x.get("version").and_then(Value::as_str).unwrap_or("");
                        match x.get("latest").and_then(Value::as_str) {
                            Some(l) => out.push(Row::Detail(format!("Version {ver} · {l} available"), th.state_info)),
                            None if !ver.is_empty() => out.push(Row::Detail(format!("Version {ver} · no newer version known (... > Check for Plugin Updates)"), grey)),
                            None => {}
                        }
                        if let Some(a) = x.pointer("/manifest/author/name").and_then(Value::as_str) {
                            out.push(Row::Detail(format!("By {a}"), grey));
                        }
                        for (k, label) in [("skills", "Skills"), ("commands", "Commands"), ("agents", "Subagents"), ("hooks", "Hooks"), ("mcpServers", "MCP servers")] {
                            let names: Vec<&str> = x.pointer(&format!("/contributes/{k}")).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                            if !names.is_empty() {
                                out.push(Row::Detail(format!("{label} ({}): {}", names.len(), names.iter().take(12).copied().collect::<Vec<_>>().join(", ")), grey));
                            }
                        }
                    }
                    if !it.detail.is_empty() && !matches!(it.section, Section::Mcp | Section::Plugins) {
                        out.push(Row::Detail(it.detail.clone(), th.desc_fg));
                    }
                }
            }
            if sec == Section::Mcp {
                connections(&mut out);
            }
        }
        out.extend(crate::routines::view::rows(wb, &self.rcollapsed, self.selected.as_deref(), self.wrap_chars.max(10)).into_iter().map(Row::R));
        // detail lines wrap (by characters: no text shaping here)
        let n = self.wrap_chars.max(10);
        let mut wrapped = Vec::with_capacity(out.len());
        for r in out {
            match r {
                Row::Detail(t, c) => {
                    let mut line = String::new();
                    for word in t.split(' ') {
                        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > n {
                            wrapped.push(Row::Detail(std::mem::take(&mut line), c));
                        }
                        if !line.is_empty() {
                            line.push(' ');
                        }
                        line.push_str(word);
                    }
                    if !line.is_empty() {
                        wrapped.push(Row::Detail(line, c));
                    }
                }
                other => wrapped.push(other),
            }
        }
        wrapped
    }

    fn actions_for(it: &Item, _st: &State, live: bool) -> Vec<Act> {
        let mut v = Vec::new();
        match it.section {
            Section::Mcp => {
                if it.mcp.as_ref().is_some_and(|d| d.is_stdio()) {
                    v.push(Act::Test);
                }
                if live && it.agent == Agent::Claude {
                    v.push(Act::Restart);
                }
                v.push(Act::Edit);
            }
            Section::Hooks | Section::Skills | Section::Commands | Section::Subagents => v.push(Act::Edit),
            _ => {}
        }
        v.push(Act::Open);
        v.push(Act::More);
        v
    }

    /// Rows with an inline ON / OFF switch (everything Ferrum can switch).
    fn has_switch(it: &Item) -> bool {
        super::controls::has_switch(it)
    }

    /// Enable / Disable entries (VS Code's Extensions view: Enable, Enable (Workspace), ...).
    fn switch_entries(it: &Item, st: &State, v: &mut Vec<MenuEntry>) {
        let a = json!({"key": it.key()});
        let e = |l: &str, c: &str| MenuEntry::with_args(l, c, a.clone());
        if !Self::has_switch(it) {
            return;
        }
        let project_side = it.scope != Scope::User;
        match it.section {
            Section::Mcp if it.scope == Scope::Project => v.push(if st.is_on() { e("Turn Off for This Project", "agentCustomizations.turnOff") } else { e("Turn On for This Project", "agentCustomizations.turnOn") }),
            Section::Hooks => v.push(if matches!(st, State::Active) { e("Turn Off", "agentCustomizations.disable") } else { e("Turn On...", "agentCustomizations.enable") }),
            Section::Plugins if project_side => v.push(if st.is_on() { e("Disable for This Project", "agentCustomizations.disableHere") } else { e("Enable for This Project", "agentCustomizations.enableHere") }),
            _ => {
                if st.is_on() {
                    v.push(e("Disable", "agentCustomizations.disable"));
                    v.push(e("Disable for This Project", "agentCustomizations.disableHere"));
                } else {
                    v.push(e("Enable", "agentCustomizations.enable"));
                    if it.section == Section::Plugins {
                        v.push(e("Enable for This Project", "agentCustomizations.enableHere"));
                    }
                }
            }
        }
        v.push(MenuEntry::Separator);
    }

    fn context_menu(it: &Item, st: &State) -> Vec<MenuEntry> {
        let a = json!({"key": it.key()});
        let e = |l: &str, c: &str| MenuEntry::with_args(l, c, a.clone());
        let mut v = Vec::new();
        Self::switch_entries(it, st, &mut v);
        match it.section {
            Section::Mcp => {
                v.push(e("Edit...", "agentCustomizations.edit"));
                if it.mcp.as_ref().is_some_and(|d| d.is_stdio()) {
                    v.push(e("Test Server", "agentCustomizations.test"));
                }
                if it.agent == Agent::Claude {
                    v.push(e("Restart in Running Chats", "agentCustomizations.restart"));
                }
                if let Some(p) = it.mcp.as_ref().and_then(ferrum_agent::customize::control::package_pin) {
                    v.push(MenuEntry::Separator);
                    if p.version.is_some() {
                        v.push(e("Use Latest Version", "agentCustomizations.useLatest"));
                    }
                    v.push(e("Pin Version...", "agentCustomizations.pinVersion"));
                }
                v.push(MenuEntry::Separator);
                v.push(MenuEntry::item("Show Output", "agentCustomizations.showOutput"));
                v.push(e("Open Configuration", "agentCustomizations.open"));
                v.push(e("Remove Server", "agentCustomizations.remove"));
            }
            Section::Skills | Section::Commands | Section::Subagents => {
                v.push(e("Edit...", "agentCustomizations.edit"));
                v.push(e("Open", "agentCustomizations.open"));
                v.push(e("Rename...", "agentCustomizations.rename"));
                v.push(MenuEntry::Separator);
                if it.scope == Scope::User {
                    v.push(e("Copy to Project", "agentCustomizations.copyToProject"));
                } else {
                    v.push(e("Copy to User", "agentCustomizations.copyToUser"));
                }
                v.push(MenuEntry::Separator);
                v.push(e("Delete", "agentCustomizations.delete"));
            }
            Section::Plugins if it.marketplace => {
                v.push(e("Update Marketplace", "agentCustomizations.update"));
                v.push(e("Remove Marketplace", "agentCustomizations.remove"));
            }
            Section::Plugins => {
                v.push(e(if ferrum_agent::customize::control::plugin_update(it).is_some() { "Update" } else { "Update (check the marketplace)" }, "agentCustomizations.update"));
                v.push(e("Uninstall", "agentCustomizations.remove"));
                v.push(MenuEntry::Separator);
                v.push(e("Open Plugin Folder", "agentCustomizations.open"));
                v.push(MenuEntry::item("Show Output", "agentCustomizations.showOutput"));
            }
            Section::Hooks => {
                v.push(e("Edit...", "agentCustomizations.edit"));
                v.push(e("Open Configuration", "agentCustomizations.open"));
                if it.scope == Scope::User {
                    v.push(MenuEntry::item("Turn On All User Hooks", "agentCustomizations.userHooksOn"));
                }
            }
            Section::Instructions => v.push(e("Open", "agentCustomizations.open")),
        }
        v
    }

    fn header_add(sec: Section) -> Option<(&'static str, &'static str)> {
        Some(match sec {
            Section::Mcp => ("workbench.mcp.addConfiguration", "Add Server..."),
            Section::Skills => ("agentCustomizations.newSkill", "New Skill..."),
            Section::Commands => ("agentCustomizations.newCommand", "New Command..."),
            Section::Subagents => ("agentCustomizations.newSubagent", "New Subagent..."),
            Section::Plugins => ("agentCustomizations.installPlugin", "Install Plugin..."),
            Section::Instructions => ("agentCustomizations.createClaudeMd", "Create CLAUDE.md"),
            Section::Hooks => ("agentCustomizations.addHook", "Add Hook..."),
        })
    }
}

impl Default for CustomView {
    fn default() -> Self {
        Self::new()
    }
}

fn test_text(t: &TestState, th: &crate::theme::UiTheme) -> (String, Option<Color>) {
    match t {
        TestState::Running => ("Testing: starting the server and asking for its tools...".into(), None),
        TestState::Confirm(p) => (format!("Waiting for your answer: the program is inside this folder ({p})"), Some(th.state_warning)),
        TestState::Done(o) if o.ok => (
            format!("✓ {} tool{}: {}", o.tools.len(), if o.tools.len() == 1 { "" } else { "s" }, o.tools.iter().map(|t| t.0.as_str()).take(12).collect::<Vec<_>>().join(", ")),
            Some(th.state_success),
        ),
        TestState::Done(o) => (format!("✗ Test failed: {}", o.error), Some(th.error_fg)),
    }
}

fn state_color(wb: &Workbench, st: &State) -> Color {
    let th = &wb.theme;
    match st {
        State::Active => th.state_success,
        State::Error(_) => th.error_fg,
        State::Maybe(_) => th.warning_icon,
        State::Off(_) | State::Disabled(_) => th.desc_fg,
    }
}

fn draw_state(scene: &mut Scene, r: Rect, st: &State, c: Color) {
    let d = r.w.min(r.h) * 0.5;
    let cr = Rect::new(r.x + (r.w - d) * 0.5, r.y + (r.h - d) * 0.5, d, d);
    match st {
        State::Active => scene.fill_rounded(cr, d * 0.5, c),
        State::Error(_) => {
            scene.fill_rounded(cr, d * 0.5, c);
        }
        State::Maybe(_) => {
            scene.border(cr, 1.5, d * 0.5, c);
            scene.fill_rounded(Rect::new(cr.x, cr.y + d * 0.5, d, d * 0.5), d * 0.25, c);
        }
        State::Off(_) => scene.border(cr, 1.2, d * 0.5, c),
        State::Disabled(_) => {
            scene.border(cr, 1.2, d * 0.5, c);
            scene.line(Point::new(cr.x + d * 0.15, cr.bottom() - d * 0.15), Point::new(cr.right() - d * 0.15, cr.y + d * 0.15), 1.2, c);
        }
    }
}

fn act_glyph(sc: &mut Scene, act: Act, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 14.0).clamp(1.0, 2.0);
    match act {
        Act::Open => view_kit::draw_glyph(sc, Glyph::OpenFile, r, c),
        Act::Edit => {
            // a pencil
            sc.line(p(-0.28, 0.28), p(0.2, -0.2), lw * 1.6, c);
            sc.line(p(0.2, -0.2), p(0.3, -0.3), lw, c);
            sc.line(p(-0.32, 0.32), p(-0.24, 0.2), lw, c);
        }
        Act::Restart => icons::draw(sc, Icon::Refresh, r, c),
        Act::Update => {}
        Act::Test => {
            // play
            sc.line(p(-0.2, -0.3), p(-0.2, 0.3), lw, c);
            sc.line(p(-0.2, -0.3), p(0.3, 0.0), lw, c);
            sc.line(p(-0.2, 0.3), p(0.3, 0.0), lw, c);
        }
        Act::More => {
            for x in [-0.24, 0.0, 0.24] {
                let o = p(x, 0.0);
                sc.fill_rounded(Rect::new(o.x - lw, o.y - lw, lw * 2.0, lw * 2.0), lw, c);
            }
        }
    }
}


#[allow(clippy::too_many_arguments)]
fn shape_clip(scene: &mut Scene, cx: &mut Cx, text: &str, size: f32, col: Color, at: Point, max_w: f32, h: f32) -> f32 {
    let l = cx.text().shape(text, FontId::UI, size, col);
    let w = l.width().min(max_w.max(0.0));
    scene.push_clip(Rect::new(at.x, at.y, max_w.max(0.0), h));
    scene.draw_text_line(&l, at, h);
    scene.pop_clip();
    w
}

impl SidebarView for CustomView {
    fn id(&self) -> &'static str {
        super::VIEW_ID
    }
    fn title(&self) -> String {
        "Agent Customizations".into()
    }
    fn icon(&self) -> Icon {
        // the agents' spark (the agent avatar's mark), in the agent accent: the activity bar
        // draws it in `ferrum.activityBar.agentForeground`
        Icon::AgentSpark
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn actions(&self) -> Vec<(Icon, &'static str, &'static str)> {
        vec![(Icon::Add, "workbench.mcp.addConfiguration", "Add MCP Server..."), (Icon::Refresh, "agentCustomizations.refresh", "Refresh"), (Icon::Collapse, "agentCustomizations.show", "Show...")]
    }
    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        // the template form's icon buttons
        if let Some((r, i)) = self.hits.iter().rev().find_map(|(r, h)| match h {
            Hit::F(i) if r.contains(pos) => Some((*r, *i)),
            _ => None,
        }) {
            let text = form_view::tooltip(wb, self.fhits.get(i as usize)?)?;
            return Some(crate::tooltip::Target::new(r, text, crate::tooltip::Place::Below));
        }
        // the Vault section's inline actions and switch
        let (r, i) = self.hits.iter().rev().find_map(|(r, h)| match h {
            Hit::C(i) if r.contains(pos) => Some((*r, *i)),
            _ => None,
        })?;
        let text = crate::vault::view::tooltip(wb, self.chits.get(i as usize)?)?;
        Some(crate::tooltip::Target::new(r, text, crate::tooltip::Place::Below))
    }
    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if !focused {
            self.set_focus(None);
        }
    }
    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        if focused {
            keys.set("agentCustomizationsFocus", true);
            // The list takes its own keys (Up, Down, Enter, Space, Delete...): not `listFocus`,
            // whose `list.*` bindings drive the Explorer (as the SCM view does).
            if self.focus.is_some() || self.form_keys {
                keys.set("inputFocus", true);
            }
        }
    }
    fn on_wake(&mut self, _wb: &mut Workbench, _cx: &mut Cx) -> bool {
        // answers repaint through `customize::on_wake`
        false
    }
    fn dump_state(&self) -> Value {
        // the Routines sections' hits of the last paint (header actions show on hover)
        let rhits: Vec<Value> = self.hits.iter().filter_map(|(r, h)| match h {
            Hit::R(i) => self.rhits.get(*i as usize).map(|x| json!({"hit": format!("{x:?}"), "rect": [r.x, r.y, r.w, r.h]})),
            _ => None,
        }).collect();
        let lr = self.list_rect;
        json!({ "selected": self.selected, "focus": self.focus.map(|f| format!("{f:?}")), "collapsed": self.collapsed.iter().map(|s| s.id()).collect::<Vec<_>>(), "rows": self.rows_len, "routineHits": rhits, "listRect": [lr.x, lr.y, lr.w, lr.h] })
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        // first time on screen (or something changed while hidden): scan
        if wb.agent.custom.dirty && !wb.agent.custom.scanning {
            super::rescan(wb);
        }
        // Codex Cloud enabled and never listed: list once (background, no tokens)
        crate::routines::cloud_ui::on_view_shown(wb);
        if std::mem::take(&mut wb.agent.custom.focus_filter) {
            self.set_focus(Some(Field::Filter));
        }
        self.sync_form(&wb.agent.custom);
        self.hits.clear();
        let m = wb.m;
        let th = wb.theme.clone();
        let row_h = m.px(22.0);
        self.row_h = row_h;
        let pad = m.px(8.0);
        let st = view_kit::input_style(&th, &m);
        for f in [Field::Filter, Field::Name, Field::Target, Field::Args, Field::Var] {
            self.input(f).style = st;
        }
        let mut y = rect.y + m.px(6.0);
        // ---- filter + Show
        let show_label = format!("{} \u{25be}", wb.agent.custom.show.name());
        let sl = cx.text().shape(&show_label, FontId::UI, m.ui_small, th.desc_fg);
        let show_w = sl.width() + m.px(12.0);
        // right to left: the "..." button, the Show picker, then the field (which never runs
        // under the picker)
        let mb = Rect::new(rect.right() - pad - m.px(22.0), y + m.px(1.0), m.px(22.0), m.px(22.0));
        let sr = Rect::new(mb.x - m.px(4.0) - show_w, y, show_w, m.px(24.0));
        let fr = Rect::new(rect.x + pad, y, (sr.x - m.px(4.0) - rect.x - pad).max(0.0), m.px(24.0));
        self.filter.paint(scene, cx, fr);
        self.hits.push((fr, Hit::Field(Field::Filter)));
        view_kit::icon_button(scene, &th, mb, self.hover == Some(Hit::MoreActions), |sc, r, c| icons::draw(sc, Icon::Ellipsis, r, c));
        self.hits.push((mb, Hit::MoreActions));
        if self.hover == Some(Hit::ShowPick) {
            scene.fill_rounded(sr, m.px(6.0), th.list_hover_bg);
        }
        scene.draw_text_line(&sl, Point::new(sr.x + m.px(6.0), sr.y), sr.h);
        self.hits.push((sr, Hit::ShowPick));
        y = fr.bottom() + m.px(6.0);
        // ---- this folder's master switch
        if wb.workspace.is_some() {
            let on = !super::launch_ctx(wb).project_off;
            let lr = Rect::new(rect.x + pad, y, rect.w - pad * 2.0, m.px(20.0));
            let text = if on { "Project customizations" } else { "Project customizations: all off here" };
            shape_clip(scene, cx, text, m.ui_small, if on { th.desc_fg } else { th.warning_icon }, Point::new(lr.x, lr.y), lr.w - m.px(40.0), lr.h);
            let sw = Rect::new(lr.right() - m.px(30.0), lr.y + (lr.h - m.px(14.0)) * 0.5, m.px(28.0), m.px(14.0));
            paint_switch(scene, &th, sw, on, self.hover == Some(Hit::ProjectSwitch));
            self.hits.push((Rect::new(sw.x - m.px(3.0), sw.y - m.px(3.0), sw.w + m.px(6.0), sw.h + m.px(6.0)), Hit::ProjectSwitch));
            y = lr.bottom() + m.px(4.0);
            // "Load this project's instructions" (Claude Code with the safe launch)
            let ctx = super::launch_ctx(wb);
            if !ctx.claude_project_settings {
                let on = ctx.loads_project_instructions();
                let lr = Rect::new(rect.x + pad, y, rect.w - pad * 2.0, m.px(20.0));
                let text = "Load this project's instructions (CLAUDE.md, rules) \u{2014} without its settings, hooks or MCP servers";
                shape_clip(scene, cx, text, m.ui_small, th.desc_fg, Point::new(lr.x, lr.y), lr.w - m.px(40.0), lr.h);
                let sw = Rect::new(lr.right() - m.px(30.0), lr.y + (lr.h - m.px(14.0)) * 0.5, m.px(28.0), m.px(14.0));
                paint_switch(scene, &th, sw, on, self.hover == Some(Hit::InstructionsSwitch));
                self.hits.push((Rect::new(sw.x - m.px(3.0), sw.y - m.px(3.0), sw.w + m.px(6.0), sw.h + m.px(6.0)), Hit::InstructionsSwitch));
                y = lr.bottom() + m.px(4.0);
                // "Load this project's skills, commands and subagents" (the project setting source)
                let on = ctx.loads_project_skills();
                let lr = Rect::new(rect.x + pad, y, rect.w - pad * 2.0, m.px(20.0));
                let text = "Load this project's skills, commands and subagents (also its settings; hooks and MCP stay off)";
                shape_clip(scene, cx, text, m.ui_small, th.desc_fg, Point::new(lr.x, lr.y), lr.w - m.px(40.0), lr.h);
                let sw = Rect::new(lr.right() - m.px(30.0), lr.y + (lr.h - m.px(14.0)) * 0.5, m.px(28.0), m.px(14.0));
                paint_switch(scene, &th, sw, on, self.hover == Some(Hit::SkillsSwitch));
                self.hits.push((Rect::new(sw.x - m.px(3.0), sw.y - m.px(3.0), sw.w + m.px(6.0), sw.h + m.px(6.0)), Hit::SkillsSwitch));
                y = lr.bottom() + m.px(4.0);
            }
        }
        // ---- Restricted Mode
        let restricted = wb.workspace.is_some() && !wb.agents_trusted();
        if restricted {
            let text = "Restricted Mode: this folder's customizations are shown read-only. Nothing runs and nothing changes here.";
            let lines = wrap(cx, text, m.ui_small, rect.w - pad * 3.0);
            let bh = lines.len() as f32 * m.px(16.0) + m.px(40.0);
            let br = Rect::new(rect.x + pad, y, rect.w - pad * 2.0, bh);
            scene.fill_rounded(br, m.px(4.0), th.get("inputValidation.warningBackground", th.tag_warning_bg));
            scene.border(br, 1.0, m.px(4.0), th.warning_icon);
            for (i, l) in lines.iter().enumerate() {
                let s = cx.text().shape(l, FontId::UI, m.ui_small, th.fg);
                scene.draw_text_line(&s, Point::new(br.x + m.px(8.0), br.y + m.px(4.0) + i as f32 * m.px(16.0)), m.px(16.0));
            }
            let b = Rect::new(br.x + m.px(8.0), br.bottom() - m.px(30.0), br.w - m.px(16.0), m.px(24.0));
            view_kit::paint_button(scene, cx, &th, &m, b, "Trust this folder to use them", self.hover == Some(Hit::Trust), true);
            self.hits.push((b, Hit::Trust));
            y = br.bottom() + m.px(6.0);
        }
        // ---- the Add MCP Server form
        if let Some(f) = wb.agent.custom.form.clone() {
            y = self.paint_form(wb, scene, cx, &f, Rect::new(rect.x, y, rect.w, rect.bottom() - y), restricted);
        } else if matches!(self.focus, Some(Field::Name | Field::Target | Field::Args | Field::Var)) {
            // the form closed (the template form replaced it): its fields have no focus
            self.set_focus(None);
        }
        // ---- the template form (at most 60 % of the view; it scrolls by itself)
        let fhover = match self.hover {
            Some(Hit::F(i)) => self.fhits.get(i as usize).cloned(),
            _ => None,
        };
        self.fhits.clear();
        self.form_rect = Rect::ZERO;
        crate::vault::st(wb).form_view.width = rect.w;
        let fh = form_view::height(wb, (rect.bottom() - y).min(rect.h * 0.6));
        if fh > 0.0 {
            if self.focus.is_some() && form_view::has_focus(wb) {
                form_view::blur(wb);
            }
            crate::vault::st(wb).form_view.hover = fhover.clone();
            let area = Rect::new(rect.x, y, rect.w, fh);
            self.form_rect = area;
            for (r, h) in form_view::paint(wb, scene, cx, area, focused && self.focus.is_none()) {
                self.hits.push((r, Hit::F(self.fhits.len() as u16)));
                self.fhits.push(h);
            }
            y = area.bottom() + m.px(6.0);
            scene.fill_rect(Rect::new(rect.x, y - m.px(4.0), rect.w, m.px(1.0)), th.input_border);
        }
        if let Some(h) = fhover {
            self.hover = self.fhits.iter().position(|x| *x == h).map(|i| Hit::F(i as u16));
        }
        self.form_keys = focused && form_view::has_focus(wb);
        // ---- the list
        let body = Rect::new(rect.x, y, rect.w, (rect.bottom() - y).max(0.0));
        self.list_rect = body;
        self.wrap_chars = ((body.w - m.px(58.0)) / (m.ui_small * 0.55)).max(10.0) as usize;
        // a running action: VS Code's thin progress bar under the view's title, and the one
        // spinner timer (only while something runs)
        super::progress::kick(wb, cx);
        if super::progress::any(wb) {
            let spin = wb.agent.custom.progress.spin;
            let bw = (rect.w * 0.25).max(m.px(20.0));
            let x = rect.x + (rect.w + bw) * (spin as f32 / 12.0) - bw;
            let bar = Rect::new(x.max(rect.x), rect.y, (x + bw).min(rect.right()) - x.max(rect.x), m.px(2.0));
            scene.fill_rect(bar, th.progress);
        }
        if let Some(k) = crate::vault::view::take_select_request(wb) {
            self.selected = Some(k);
        }
        crate::vault::view::prepare(wb, self.selected.as_deref());
        let rows = self.build_rows(wb);
        self.rows_len = rows.len();
        // `vault.open`: the Vault section at the top, the keys on the list, its first row selected
        // (kept until the first snapshot has made the section's rows)
        let first = rows.iter().position(|r| matches!(r, Row::C(_)));
        if crate::vault::st(wb).reveal && (first.is_some() || crate::vault::st(wb).loaded) {
            crate::vault::st(wb).reveal = false;
            self.set_focus(None);
            if let Some(i) = first {
                self.scroll = i as f32 * row_h;
                if !self.selected.as_deref().is_some_and(crate::vault::view::is_row_key)
                    && let Some(k) = (i..rows.len()).find_map(|j| match &rows[j] {
                        Row::C(c) if crate::vault::view::selectable(wb, *c as usize) => crate::vault::view::key_of(wb, *c as usize),
                        _ => None,
                    })
                {
                    self.selected = Some(k);
                }
            }
        }
        self.order = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| match r {
                Row::Header(s, _) => Some(Hit::Header(*s)),
                Row::Item(..) => Some(Hit::Row(i)),
                Row::R(x) if x.key().is_some() => Some(Hit::Row(i)),
                Row::C(c) if crate::vault::view::selectable(wb, *c as usize) => Some(Hit::Row(i)),
                _ => None,
            })
            .collect();
        // the hovered hit of the last frame (the lists are refilled below)
        let rhover = match self.hover {
            Some(Hit::R(i)) => self.rhits.get(i as usize).cloned(),
            _ => None,
        };
        let chover = match self.hover {
            Some(Hit::C(i)) => self.chits.get(i as usize).cloned(),
            _ => None,
        };
        self.rhits.clear();
        self.chits.clear();
        let mut cpainted = Vec::new();
        let n = rows.len();
        let content_h = n as f32 * row_h;
        self.scroll = self.scroll.clamp(0.0, (content_h - body.h).max(0.0));
        // a key moved the selection: scroll its row into view
        if std::mem::take(&mut self.reveal)
            && let Some(k) = self.selected.clone()
            && let Some(i) = (0..n).find(|i| Self::key_of(wb, &rows, *i).as_deref() == Some(k.as_str()))
        {
            let top = i as f32 * row_h;
            if top < self.scroll {
                self.scroll = top;
            } else if top + row_h > self.scroll + body.h {
                self.scroll = (top + row_h - body.h).max(0.0);
            }
        }
        let range = visible_range(self.scroll, body.h, row_h, n, 1);
        scene.push_clip(body);
        if wb.agent.custom.inv.is_none() {
            let msg = wb.agent.custom.error.clone().unwrap_or_else(|| "Looking for MCP servers, skills, plugins...".into());
            for (i, l) in wrap(cx, &msg, m.ui, body.w - m.px(40.0)).iter().enumerate() {
                let s = cx.text().shape(l, FontId::UI, m.ui, if wb.agent.custom.error.is_some() { th.error_fg } else { th.desc_fg });
                scene.draw_text_line(&s, Point::new(body.x + m.px(20.0), body.y + m.px(4.0) + i as f32 * row_h), row_h);
            }
            scene.pop_clip();
            return;
        }
        let sel_bg = if focused && self.focus.is_none() { th.list_active_bg } else { th.list_inactive_bg };
        let busy = wb.agent.custom.busy.clone();
        let live = super::live(wb, Agent::Claude);
        for vi in range {
            let yy = body.y + vi as f32 * row_h - self.scroll;
            let rr = Rect::new(body.x, yy, body.w - m.px(10.0), row_h);
            let btn = m.px(20.0);
            let by = yy + (row_h - btn) * 0.5;
            match &rows[vi] {
                Row::Header(sec, count) => {
                    scene.fill_rect(rr, th.section_header_bg);
                    let hovered = matches!(self.hover, Some(Hit::Header(s)) | Some(Hit::HeaderAdd(s)) if s == *sec);
                    let isz = m.px(16.0);
                    let ic = if self.collapsed.contains(sec) { Icon::ChevronRight } else { Icon::ChevronDown };
                    icons::draw(scene, ic, Rect::new(rr.x + m.px(2.0), yy + (row_h - isz) * 0.5, isz, isz), th.section_header_fg);
                    // sentence case, ui.small 600
                    let title = sec.title();
                    let l = cx.text().shape(title, crate::workbench::UI_SEMIBOLD, m.ui_small, th.section_header_fg);
                    scene.draw_text_line(&l, Point::new(rr.x + m.px(20.0), yy), row_h);
                    self.hits.push((rr, Hit::Header(*sec)));
                    let bw = if !wb.agent.custom.filter.trim().is_empty() {
                        // filtering: "12 of 57"
                        let t = format!("{count} of {}", super::section_total(wb, *sec));
                        let l = cx.text().shape(&t, FontId::UI, m.ui_small, th.desc_fg);
                        scene.draw_text_line(&l, Point::new(rr.right() - m.px(8.0) - l.width(), yy), row_h);
                        l.width()
                    } else if *count > 0 {
                        view_kit::paint_badge(scene, cx, &th, &m, rr.right() - m.px(8.0), yy + row_h * 0.5, *count)
                    } else {
                        0.0
                    };
                    if hovered && Self::header_add(*sec).is_some() {
                        let b = Rect::new(rr.right() - m.px(8.0) - bw - m.px(4.0) - btn, by, btn, btn);
                        view_kit::icon_button(scene, &th, b, self.hover == Some(Hit::HeaderAdd(*sec)), |sc, r, c| icons::draw(sc, Icon::Add, r, c));
                        self.hits.push((b, Hit::HeaderAdd(*sec)));
                    }
                }
                Row::Empty(t) => {
                    let s = cx.text().shape(t, FontId::UI, m.ui_small, th.desc_fg);
                    scene.draw_text_line(&s, Point::new(rr.x + m.px(28.0), yy), row_h);
                }
                Row::Detail(t, col) => {
                    shape_clip(scene, cx, t, m.ui_small, *col, Point::new(rr.x + m.px(42.0), yy), rr.w - m.px(48.0), row_h);
                }
                Row::R(x) => {
                    let hover = rhover.clone();
                    let sel = x.key().is_some_and(|k| self.selected.as_deref() == Some(k.as_str()));
                    let collapsed = matches!(x, crate::routines::view::RRow::Header(s, _) if self.rcollapsed.contains(s));
                    for (r, h) in crate::routines::view::paint_row(wb, scene, cx, x, rr, hover.as_ref(), sel, focused && self.focus.is_none(), collapsed) {
                        self.hits.push((r, Hit::R(self.rhits.len() as u16)));
                        self.rhits.push(h);
                    }
                }
                Row::C(c) => {
                    let hover = chover.clone();
                    let c = *c as usize;
                    let sel = crate::vault::view::key_of(wb, c).is_some_and(|k| self.selected.as_deref() == Some(k.as_str()));
                    let hits = crate::vault::view::paint_row(wb, scene, cx, c, rr, hover.as_ref(), sel, focused && self.focus.is_none() && !self.form_keys);
                    cpainted.push(crate::vault::view::painted(wb, c, rr, &hits));
                    for (r, h) in hits {
                        self.hits.push((r, Hit::C(self.chits.len() as u16)));
                        self.chits.push(h);
                    }
                }
                Row::Item(it, stt) => {
                    let key = it.key();
                    let selected = self.selected.as_deref() == Some(key.as_str());
                    let hovered = matches!(self.hover, Some(Hit::Row(i)) | Some(Hit::RowAct(i, _)) if i == vi);
                    if selected {
                        scene.fill_rect(rr, sel_bg);
                        if focused && self.focus.is_none() {
                            scene.stroke_rect(rr, 1.0, th.list_focus_outline);
                        }
                    } else if hovered {
                        scene.fill_rect(rr, th.list_hover_bg);
                    }
                    self.hits.push((rr, Hit::Row(vi)));
                    let col = state_color(wb, stt);
                    draw_state(scene, Rect::new(rr.x + m.px(20.0), yy, m.px(14.0), row_h), stt, col);
                    // right side: the ON / OFF switch, then actions on hover, else the
                    // Update button, agent · scope and the state
                    let mut right = rr.right() - m.px(4.0);
                    // a running action: the row's buttons give way to "Updating…" and a
                    // spinner, and nothing else of the row can be clicked meanwhile
                    let pending = super::progress::busy_label(wb, &key);
                    let optimistic = wb.agent.custom.progress.optimistic.get(&key).copied();
                    if Self::has_switch(it) {
                        let sw = Rect::new(right - m.px(28.0), yy + (row_h - m.px(14.0)) * 0.5, m.px(28.0), m.px(14.0));
                        let on = optimistic.unwrap_or(stt.is_on());
                        if pending.is_some() || optimistic.is_some() {
                            // dimmed until the change is applied
                            paint_switch(scene, &th, sw, on, false);
                            scene.fill_rounded(Rect::new(sw.x - 1.0, sw.y - 1.0, sw.w + 2.0, sw.h + 2.0), sw.h * 0.5, th.sidebar_bg.fade(0.55));
                        } else {
                            paint_switch(scene, &th, sw, on, self.hover == Some(Hit::Toggle(vi)));
                            self.hits.push((Rect::new(sw.x - m.px(3.0), sw.y - m.px(3.0), sw.w + m.px(6.0), sw.h + m.px(6.0)), Hit::Toggle(vi)));
                        }
                        right = sw.x - m.px(6.0);
                    }
                    if let Some(label) = &pending {
                        let col = th.desc_fg;
                        let lw = cx.text().shape(label, FontId::UI, m.ui_small, col).width();
                        let lx = right - lw - m.px(4.0);
                        shape_clip(scene, cx, label, m.ui_small, col, Point::new(lx, yy), lw + 1.0, row_h);
                        let sr = Rect::new(lx - m.px(18.0), yy + (row_h - m.px(14.0)) * 0.5, m.px(14.0), m.px(14.0));
                        paint_spinner(scene, sr, wb.agent.custom.progress.spin, th.fg);
                        let x = rr.x + m.px(40.0);
                        let fg = th.sidebar_fg.fade(0.7);
                        shape_clip(scene, cx, &it.name, m.ui, fg, Point::new(x, yy), sr.x - x - m.px(6.0), row_h);
                        continue;
                    }
                    let is_live = it.section == Section::Mcp && live.contains_key(&it.name);
                    if it.section == Section::Plugins
                        && let Some(v) = ferrum_agent::customize::control::plugin_update(it)
                    {
                        let label = "Update";
                        let l = cx.text().shape(label, FontId::UI, m.ui_small, th.button_fg);
                        let b = Rect::new(right - l.width() - m.px(12.0), yy + m.px(3.0), l.width() + m.px(12.0), row_h - m.px(6.0));
                        let bg = th.get("extensionButton.prominentBackground", th.button_bg);
                        scene.fill_rounded(b, m.px(8.0), if self.hover == Some(Hit::RowAct(vi, Act::Update)) { bg.fade(0.85) } else { bg });
                        scene.draw_text_line(&l, Point::new(b.x + m.px(6.0), b.y), b.h);
                        self.hits.push((b, Hit::RowAct(vi, Act::Update)));
                        right = b.x - m.px(6.0);
                        let _ = v;
                    }
                    if hovered || selected {
                        for act in Self::actions_for(it, stt, is_live).into_iter().rev() {
                            let b = Rect::new(right - btn, by, btn, btn);
                            view_kit::icon_button(scene, &th, b, self.hover == Some(Hit::RowAct(vi, act)), |sc, r, c| act_glyph(sc, act, r, c));
                            self.hits.push((b, Hit::RowAct(vi, act)));
                            right -= btn + m.px(2.0);
                        }
                    }
                    if !(hovered || selected) {
                        let mut tag = String::new();
                        if let Some(b) = busy.get(&key) {
                            tag = format!("{b}...");
                        } else if let Some(TestState::Done(o)) = wb.agent.custom.tests.get(&key) {
                            tag = if o.ok { format!("{} tools", o.tools.len()) } else { "Test failed".into() };
                        } else if let Some((s, _)) = live.get(&it.name).filter(|_| it.section == Section::Mcp && it.agent == Agent::Claude) {
                            tag = match s.as_str() {
                                "connected" => "Connected".into(),
                                "failed" => "Failed".into(),
                                other => other.to_string(),
                            };
                        } else if !matches!(stt, State::Active) {
                            tag = stt.label().to_string();
                        } else if it.section == Section::Instructions {
                            // instruction files: say WHO reads them
                            tag = if it.agent == Agent::Codex { "Read by Codex".into() } else if it.scope == Scope::User { "Loaded".into() } else { "Loaded by Ferrum".into() };
                        }
                        let scope = format!("{}{}", if it.agent == Agent::Codex { "Codex · " } else { "" }, if it.marketplace { "Marketplace" } else { it.scope.name() });
                        let sw = cx.text().shape(&scope, FontId::UI, m.ui_small, th.desc_fg).width();
                        let sx = right - sw - m.px(4.0);
                        shape_clip(scene, cx, &scope, m.ui_small, th.desc_fg, Point::new(sx, yy), sw + 1.0, row_h);
                        right = sx - m.px(8.0);
                        if !tag.is_empty() {
                            let tcol = if matches!(stt, State::Error(_)) || tag == "Failed" || tag == "Test failed" { th.error_fg } else if tag == "Connected" || tag.ends_with("tools") { state_color(wb, &State::Active) } else { th.desc_fg };
                            let tw = cx.text().shape(&tag, FontId::UI, m.ui_small, tcol).width();
                            let tx = right - tw;
                            shape_clip(scene, cx, &tag, m.ui_small, tcol, Point::new(tx, yy), tw + 1.0, row_h);
                            right = tx - m.px(8.0);
                        }
                    }
                    let x = rr.x + m.px(40.0);
                    let fg = if selected && focused && self.focus.is_none() { th.list_active_fg } else { th.sidebar_fg };
                    let nw = shape_clip(scene, cx, &it.name, m.ui, fg, Point::new(x, yy), right - x, row_h);
                    let desc = if it.section == Section::Mcp { it.detail.clone() } else { it.description.clone() };
                    if !desc.is_empty() && x + nw + m.px(8.0) < right {
                        shape_clip(scene, cx, &desc, m.ui_small, th.desc_fg, Point::new(x + nw + m.px(8.0), yy), right - x - nw - m.px(8.0), row_h);
                    }
                }
            }
        }
        scene.pop_clip();
        crate::vault::view::set_painted(wb, cpainted);
        // the hover follows its hit into this frame's lists
        if let Some(h) = rhover {
            self.hover = self.rhits.iter().position(|x| *x == h).map(|i| Hit::R(i as u16));
        }
        if let Some(h) = chover {
            self.hover = self.chits.iter().position(|x| *x == h).map(|i| Hit::C(i as u16));
        }
        let track = Rect::new(body.right() - m.px(10.0), body.y, m.px(10.0), body.h);
        let sm = ScrollMetrics { viewport: body.h, content: content_h, offset: self.scroll };
        let style = crate::editor::paint_style(&th);
        self.scrollbar.paint(scene, track, sm, &style);
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        // the user acts in the view: a `vault.open` reveal still waiting for the first
        // snapshot must not take the focus and the scroll from them
        if matches!(ev, Event::KeyDown { .. } | Event::TextInput(_) | Event::MouseDown { .. } | Event::Scroll { .. }) {
            crate::vault::st(wb).reveal = false;
        }
        // the template form's rows and buttons
        if self.focus.is_none() && form_view::has_focus(wb) && matches!(ev, Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. }) {
            let used = form_view::event(wb, ev, cx);
            self.form_keys = form_view::has_focus(wb);
            if used {
                return true;
            }
        }
        // text fields
        if let Some(f) = self.focus {
            match ev {
                Event::KeyDown { key: Key::Escape, .. } => {
                    self.set_focus(None);
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { key: Key::Enter, .. } if f == Field::Var => {
                    let t = self.var.text().to_string();
                    if !t.trim().is_empty() {
                        wb.run_command(cx, "agentCustomizations.form.set", &json!({"addVar": t}));
                        self.var.set_text("");
                    }
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { key: Key::Enter, .. } if f != Field::Filter => {
                    wb.run_command(cx, "agentCustomizations.form.save", &json!({}));
                    return true;
                }
                Event::KeyDown { key: Key::Tab, mods, .. } => {
                    let order = [Field::Filter, Field::Name, Field::Target, Field::Args, Field::Var];
                    let have_form = wb.agent.custom.form.is_some();
                    let i = order.iter().position(|x| *x == f).unwrap_or(0) as i32;
                    let next = if !have_form { None } else { order.get((i + if mods.shift { -1 } else { 1 }).rem_euclid(5) as usize).copied() };
                    self.set_focus(next);
                    cx.request_redraw();
                    return true;
                }
                Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. } => {
                    let r = self.input(f).event(ev, cx);
                    if r.changed {
                        let t = self.input(f).text().to_string();
                        match f {
                            Field::Filter => wb.agent.custom.filter = t,
                            Field::Name => {
                                if let Some(x) = wb.agent.custom.form.as_mut() {
                                    x.name = t;
                                }
                            }
                            Field::Target => {
                                if let Some(x) = wb.agent.custom.form.as_mut() {
                                    x.set_target(&t);
                                }
                            }
                            Field::Args => {
                                if let Some(x) = wb.agent.custom.form.as_mut() {
                                    x.error = x.set_args(&t).err();
                                }
                            }
                            Field::Var => {}
                        }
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
                form_view::blur(wb);
                self.set_focus(Some(Field::Filter));
                cx.request_redraw();
                true
            }
            // Tab from the list goes into the template form
            Event::KeyDown { key: Key::Tab, mods, .. } if wb.agent.custom.vault.form.is_some() => {
                form_view::enter(wb, mods.shift);
                cx.request_redraw();
                true
            }
            Event::KeyDown { key, mods, .. } => {
                // a text field or the template form has the keyboard: the keys it did not
                // take never act on the list's selection
                if self.focus.is_some() || form_view::has_focus(wb) {
                    return false;
                }
                // a selected connections row: its own keys first
                if self.selected.as_deref().is_some_and(crate::vault::view::is_row_key) && crate::vault::view::key(wb, cx, *key, *mods, &mut self.selected) {
                    self.reveal = true;
                    cx.request_redraw();
                    return true;
                }
                if mods.has_command_mods() || !matches!(key, Key::Down | Key::Up | Key::Home | Key::End | Key::Enter) {
                    return false;
                }
                // the rows once per key; the selectable ones in order (the section headers
                // are skipped)
                let rows = self.build_rows(wb);
                let key_at = |r: usize| Self::key_of(wb, &rows, r);
                let sel: Vec<usize> = self.order.iter().filter_map(|h| if let Hit::Row(r) = h { Some(*r) } else { None }).collect();
                let cur = self.selected.as_ref().and_then(|k| sel.iter().position(|r| key_at(*r).as_ref() == Some(k)));
                match key {
                    Key::Down | Key::Up | Key::Home | Key::End => {
                        let Some(last) = sel.len().checked_sub(1) else { return false };
                        let i = match (key, cur) {
                            (Key::Down, Some(c)) => (c + 1).min(last),
                            (Key::Up, Some(c)) => c.saturating_sub(1),
                            (Key::Down | Key::Home, _) => 0,
                            _ => last,
                        };
                        self.selected = key_at(sel[i]);
                        if *key == Key::Home {
                            // the headers above the first row too
                            self.scroll = 0.0;
                        }
                    }
                    _ => {
                        if let Some(k) = self.selected.clone() {
                            if let Some(id) = k.strip_prefix("routine:") {
                                wb.run_command(cx, "routines.edit", &json!({"id": id}));
                            } else if !k.starts_with("cloud:") && !k.starts_with("claudeai:") {
                                wb.run_command(cx, "agentCustomizations.open", &json!({"key": k}));
                            }
                        }
                    }
                }
                self.reveal = true;
                cx.request_redraw();
                true
            }
            Event::MouseMove { pos, .. } => {
                let h = self.hits.iter().rev().find(|(r, _)| r.contains(*pos)).map(|(_, h)| *h);
                let h = match h {
                    Some(Hit::Row(_) | Hit::RowAct(..) | Hit::Toggle(_) | Hit::Header(_) | Hit::HeaderAdd(_) | Hit::R(_) | Hit::C(_)) if !self.list_rect.contains(*pos) => None,
                    other => other,
                };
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
                form_view::scroll_by(wb, delta.y);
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
                let hit = self.hits.iter().rev().find(|(r, h)| r.contains(*pos) && (!matches!(h, Hit::Row(_) | Hit::RowAct(..) | Hit::Toggle(_) | Hit::Header(_) | Hit::HeaderAdd(_) | Hit::R(_) | Hit::C(_)) || self.list_rect.contains(*pos))).map(|(_, h)| *h);
                if *button == MouseButton::Right
                    && let Some(Hit::R(i)) = hit
                {
                    if let Some(crate::routines::view::RHit::Row(k) | crate::routines::view::RHit::Act(k, _)) = self.rhits.get(i as usize).cloned() {
                        self.selected = Some(k.clone());
                        let menu = crate::routines::view::context_menu(wb, &k);
                        wb.open_context_menu(*pos, menu);
                        cx.request_redraw();
                    }
                    return true;
                }
                if *button == MouseButton::Right
                    && let Some(Hit::C(i)) = hit
                {
                    if let Some(h) = self.chits.get(i as usize).cloned() {
                        crate::vault::view::right_click(wb, &h, *pos, &mut self.selected);
                        cx.request_redraw();
                    }
                    return true;
                }
                if *button == MouseButton::Right {
                    if let Some(Hit::Row(r) | Hit::RowAct(r, _) | Hit::Toggle(r)) = hit
                        && let Some((it, st)) = self.row_item(wb, r)
                    {
                        self.selected = Some(it.key());
                        wb.open_context_menu(*pos, Self::context_menu(&it, &st));
                        cx.request_redraw();
                        return true;
                    }
                    return hit.is_some();
                }
                if *button != MouseButton::Left {
                    return hit.is_some();
                }
                match hit {
                    Some(Hit::Field(f)) => {
                        form_view::blur(wb);
                        self.set_focus(Some(f));
                        let _ = self.input(f).event(ev, cx);
                    }
                    Some(Hit::F(i)) => {
                        self.set_focus(None);
                        // a click in the focused text control places its caret
                        if !form_view::event(wb, ev, cx)
                            && let Some(h) = self.fhits.get(i as usize).cloned()
                        {
                            form_view::click(wb, cx, &h);
                        }
                        self.form_keys = form_view::has_focus(wb);
                    }
                    Some(h) => {
                        form_view::blur(wb);
                        self.set_focus(None);
                        self.click(wb, cx, h, *pos, *click_count);
                    }
                    None => {
                        form_view::blur(wb);
                        self.set_focus(None);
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

fn wrap(cx: &mut Cx, text: &str, size: f32, w: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let t = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if cx.text().shape(&t, FontId::UI, size, Color::rgb(0)).width() > w && !line.is_empty() {
            lines.push(std::mem::take(&mut line));
            line = word.to_string();
        } else {
            line = t;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

impl CustomView {
    /// Select an item (scripted tests, screenshots).
    pub fn select(&mut self, key: &str) {
        self.selected = Some(key.to_string());
    }

    fn row_item(&self, wb: &Workbench, r: usize) -> Option<(Item, State)> {
        match self.build_rows(wb).into_iter().nth(r)? {
            Row::Item(i, s) => Some((*i, s)),
            _ => None,
        }
    }

    /// The selection key of `rows[r]`.
    fn key_of(wb: &Workbench, rows: &[Row], r: usize) -> Option<String> {
        match rows.get(r)? {
            Row::Item(i, _) => Some(i.key()),
            Row::R(x) => x.key(),
            Row::C(c) => crate::vault::view::key_of(wb, *c as usize),
            _ => None,
        }
    }

    fn click(&mut self, wb: &mut Workbench, cx: &mut Cx, h: Hit, pos: Point, clicks: u32) {
        match h {
            Hit::ShowPick => {
                wb.run_command(cx, "agentCustomizations.show", &json!({}));
            }
            Hit::MoreActions => {
                wb.run_command(cx, "agentCustomizations.moreActions", &json!({"x": pos.x, "y": pos.y}));
            }
            Hit::ProjectSwitch => {
                let off = super::launch_ctx(wb).project_off;
                wb.run_command(cx, if off { "agentCustomizations.projectOn" } else { "agentCustomizations.projectOff" }, &json!({}));
            }
            Hit::SkillsSwitch => {
                let on = super::launch_ctx(wb).project_skills;
                wb.run_command(cx, if on { "agentCustomizations.projectSkillsOff" } else { "agentCustomizations.projectSkillsOn" }, &json!({}));
            }
            Hit::InstructionsSwitch => {
                let off = super::launch_ctx(wb).instructions_off;
                wb.run_command(cx, if off { "agentCustomizations.instructionsOn" } else { "agentCustomizations.instructionsOff" }, &json!({}));
            }
            Hit::Toggle(r) => {
                if let Some((it, _)) = self.row_item(wb, r) {
                    self.selected = Some(it.key());
                    wb.run_command(cx, "agentCustomizations.toggle", &json!({"key": it.key()}));
                }
            }
            Hit::Trust => {
                wb.run_command(cx, "workbench.trust.manage", &json!({}));
            }
            Hit::Header(s) => {
                if let Some(i) = self.collapsed.iter().position(|x| *x == s) {
                    self.collapsed.remove(i);
                } else {
                    self.collapsed.push(s);
                }
            }
            Hit::HeaderAdd(s) => {
                if let Some((c, _)) = Self::header_add(s) {
                    wb.run_command(cx, c, &json!({}));
                }
            }
            Hit::Row(r) => {
                if let Some((it, _)) = self.row_item(wb, r) {
                    let k = it.key();
                    if clicks >= 2 {
                        wb.run_command(cx, "agentCustomizations.open", &json!({"key": k}));
                    }
                    self.selected = if self.selected.as_deref() == Some(&k) && clicks < 2 { None } else { Some(k) };
                }
            }
            Hit::RowAct(r, act) => {
                if let Some((it, st)) = self.row_item(wb, r) {
                    self.selected = Some(it.key());
                    if act == Act::More {
                        wb.open_context_menu(pos, Self::context_menu(&it, &st));
                    } else {
                        wb.run_command(cx, act.command(), &json!({"key": it.key()}));
                    }
                }
            }
            Hit::FormAgent => {
                let next = match wb.agent.custom.form.as_ref().map(|f| f.agent) {
                    Some(Agent::Claude) => "codex",
                    _ => "claude",
                };
                wb.run_command(cx, "agentCustomizations.form.set", &json!({"agent": next}));
            }
            Hit::FormTest => {
                wb.run_command(cx, "agentCustomizations.test", &json!({"key": "form"}));
            }
            Hit::FormSave => {
                wb.run_command(cx, "agentCustomizations.form.save", &json!({}));
            }
            Hit::FormCancel => {
                wb.run_command(cx, "agentCustomizations.form.cancel", &json!({}));
            }
            Hit::VarReveal(i) | Hit::VarRemove(i) => {
                let Some(k) = wb.agent.custom.form.as_ref().and_then(|f| f.vars().get(i).map(|v| v.0.clone())) else { return };
                let a = if matches!(h, Hit::VarReveal(_)) { json!({"reveal": k}) } else { json!({"removeVar": k}) };
                wb.run_command(cx, "agentCustomizations.form.set", &a);
            }
            Hit::Field(_) | Hit::F(_) => {}
            Hit::R(i) => {
                if let Some(h) = self.rhits.get(i as usize).cloned() {
                    crate::routines::view::click(wb, cx, &h, pos, clicks, &mut self.selected, &mut self.rcollapsed);
                }
            }
            Hit::C(i) => {
                if let Some(h) = self.chits.get(i as usize).cloned() {
                    crate::vault::view::click(wb, cx, &h, pos, clicks, &mut self.selected);
                }
            }
        }
    }

    /// The form; returns the y below it.
    fn paint_form(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, f: &Form, area: Rect, restricted: bool) -> f32 {
        let m = wb.m;
        let th = wb.theme.clone();
        let pad = m.px(8.0);
        let lh = m.px(24.0);
        let gap = m.px(6.0);
        let x0 = area.x + pad;
        let w = area.w - pad * 2.0;
        let label_w = m.px(70.0);
        let mut y = area.y;
        // header strip
        let hr = Rect::new(area.x, y, area.w, m.px(22.0));
        scene.fill_rect(hr, th.section_header_bg);
        let title = match &f.editing {
            Some(it) => format!("Edit MCP server · {}", it.scope.name()),
            None => format!("Add MCP server{}", if f.queue.is_empty() { String::new() } else { format!(" (1 of {})", f.queue.len() + 1) }),
        };
        let l = cx.text().shape(&title, crate::workbench::UI_SEMIBOLD, m.ui_small, th.section_header_fg);
        scene.draw_text_line(&l, Point::new(hr.x + m.px(20.0), hr.y), hr.h);
        if f.editing.is_none() {
            let kind = cx.text().shape(&format!("from {}", f.kind), FontId::UI, m.ui_small, th.desc_fg);
            scene.draw_text_line(&kind, Point::new(hr.right() - kind.width() - m.px(10.0), hr.y), hr.h);
        }
        y = hr.bottom() + gap;
        let label = |scene: &mut Scene, cx: &mut Cx, t: &str, y: f32| {
            let s = cx.text().shape(t, FontId::UI, m.ui_small, th.desc_fg);
            scene.draw_text_line(&s, Point::new(x0, y), lh);
        };
        let fields: Vec<(&str, Field)> = if f.def.is_stdio() { vec![("Name", Field::Name), ("Command", Field::Target), ("Arguments", Field::Args)] } else { vec![("Name", Field::Name), ("URL", Field::Target)] };
        for (t, fld) in fields {
            label(scene, cx, t, y);
            let r = Rect::new(x0 + label_w, y, w - label_w, lh);
            self.input(fld).paint(scene, cx, r);
            self.hits.push((r, Hit::Field(fld)));
            y += lh + gap;
        }
        // agent
        label(scene, cx, "For", y);
        let ag = format!("{} \u{25be}", f.agent.name());
        let s = cx.text().shape(&ag, FontId::UI, m.ui, th.fg);
        let ar = Rect::new(x0 + label_w, y, s.width() + m.px(16.0), lh);
        scene.fill_rounded(ar, m.px(6.0), if self.hover == Some(Hit::FormAgent) { th.list_hover_bg } else { th.input_bg });
        scene.border(ar, 1.0, m.px(6.0), th.input_border);
        scene.draw_text_line(&s, Point::new(ar.x + m.px(8.0), ar.y), lh);
        self.hits.push((ar, Hit::FormAgent));
        let tr = cx.text().shape(&format!("transport: {}", f.def.transport()), FontId::UI, m.ui_small, th.desc_fg);
        scene.draw_text_line(&tr, Point::new(ar.right() + m.px(10.0), y), lh);
        y += lh + gap;
        // variables
        label(scene, cx, if f.def.is_stdio() { "Environment" } else { "Headers" }, y);
        for (i, (k, v, secret)) in f.vars().iter().enumerate() {
            let rr = Rect::new(x0 + label_w, y, w - label_w, lh);
            let text = format!("{k} = {v}");
            let col = if *secret { th.warning_icon } else { th.fg };
            shape_clip(scene, cx, &text, m.ui_small + 1.0, col, Point::new(rr.x + m.px(4.0), rr.y), rr.w - m.px(52.0), lh);
            let b = m.px(20.0);
            let rm = Rect::new(rr.right() - b, rr.y + (lh - b) * 0.5, b, b);
            view_kit::icon_button(scene, &th, rm, self.hover == Some(Hit::VarRemove(i)), |sc, r, c| icons::draw(sc, Icon::Close, r, c));
            self.hits.push((rm, Hit::VarRemove(i)));
            if *secret {
                let rv = Rect::new(rm.x - b - m.px(2.0), rm.y, b, b);
                let revealed = f.revealed.contains(k);
                view_kit::icon_button(scene, &th, rv, self.hover == Some(Hit::VarReveal(i)), |sc, r, c| {
                    // an eye (struck through when revealed)
                    let cxx = r.x + r.w * 0.5;
                    let cyy = r.y + r.h * 0.5;
                    let d = r.w * 0.36;
                    sc.border(Rect::new(cxx - d, cyy - d * 0.55, d * 2.0, d * 1.1), 1.2, d * 0.55, c);
                    sc.fill_rounded(Rect::new(cxx - d * 0.3, cyy - d * 0.3, d * 0.6, d * 0.6), d * 0.3, c);
                    if revealed {
                        sc.line(Point::new(r.x + 2.0, r.bottom() - 2.0), Point::new(r.right() - 2.0, r.y + 2.0), 1.2, c);
                    }
                });
                self.hits.push((rv, Hit::VarReveal(i)));
            }
            y += lh;
        }
        let vr = Rect::new(x0 + label_w, y, w - label_w, lh);
        self.var.placeholder = if f.def.is_stdio() { "add KEY=value, Enter".into() } else { "add Header: value, Enter".into() };
        self.var.paint(scene, cx, vr);
        self.hits.push((vr, Hit::Field(Field::Var)));
        y += lh + gap;
        // test result
        if let Some(t) = &f.test {
            let (text, col) = test_text(t, &th);
            for l in wrap(cx, &text, m.ui_small, w).into_iter().take(3) {
                let s = cx.text().shape(&l, FontId::UI, m.ui_small, col.unwrap_or(th.desc_fg));
                scene.draw_text_line(&s, Point::new(x0, y), m.px(18.0));
                y += m.px(18.0);
            }
            y += m.px(2.0);
        }
        if let Some(e) = &f.error {
            for l in wrap(cx, e, m.ui_small, w).into_iter().take(3) {
                let s = cx.text().shape(&l, FontId::UI, m.ui_small, th.error_fg);
                scene.draw_text_line(&s, Point::new(x0, y), m.px(18.0));
                y += m.px(18.0);
            }
        }
        if !f.def.literal_secrets().is_empty() && f.editing.as_ref().is_none_or(|i| i.scope == Scope::Project) {
            for l in wrap(cx, "Secrets are masked. Saved for the team (.mcp.json), they become ${VAR} references and the value stays yours.", m.ui_small, w) {
                let s = cx.text().shape(&l, FontId::UI, m.ui_small, th.desc_fg);
                scene.draw_text_line(&s, Point::new(x0, y), m.px(18.0));
                y += m.px(18.0);
            }
        }
        // buttons
        let bw = (w - gap * 2.0) / 3.0;
        let bh = m.px(26.0);
        let can_test = f.def.is_stdio() && !restricted && !matches!(f.test, Some(TestState::Running));
        let tb = Rect::new(x0, y, bw, bh);
        secondary_button(scene, cx, &th, &m, tb, "Test", self.hover == Some(Hit::FormTest), can_test);
        self.hits.push((tb, Hit::FormTest));
        let sb = Rect::new(tb.right() + gap, y, bw, bh);
        view_kit::paint_button(scene, cx, &th, &m, sb, if f.saving { "Saving..." } else if f.editing.is_some() { "Save" } else { "Save..." }, self.hover == Some(Hit::FormSave), !restricted && !f.saving);
        self.hits.push((sb, Hit::FormSave));
        let cb = Rect::new(sb.right() + gap, y, bw, bh);
        secondary_button(scene, cx, &th, &m, cb, "Cancel", self.hover == Some(Hit::FormCancel), true);
        self.hits.push((cb, Hit::FormCancel));
        y += bh + m.px(10.0);
        scene.fill_rect(Rect::new(area.x, y - m.px(4.0), area.w, 1.0), th.input_border);
        y
    }
}

/// A spinner: 12 spokes, the bright one at `step`.
fn paint_spinner(scene: &mut Scene, r: Rect, step: u8, c: Color) {
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let (r0, r1) = (r.w * 0.22, r.w * 0.48);
    for i in 0..12u8 {
        let a = (i as f32) * std::f32::consts::TAU / 12.0;
        let age = (step + 12 - i) % 12;
        let col = c.fade(1.0 - age as f32 / 13.0);
        scene.line(Point::new(cx + a.cos() * r0, cy + a.sin() * r0), Point::new(cx + a.cos() * r1, cy + a.sin() * r1), 1.4, col);
    }
}

/// An ON / OFF switch (a pill with a knob; `ferrum.switch.*`: ivory when on in Forge).
fn paint_switch(scene: &mut Scene, th: &crate::theme::UiTheme, r: Rect, on: bool, hover: bool) {
    let bg = if on { th.switch_on_bg } else { th.switch_off_bg };
    scene.fill_rounded(r, r.h * 0.5, if hover { bg.fade(0.85) } else { bg });
    scene.border(r, 1.0, r.h * 0.5, if on { th.switch_on_bg } else { th.switch_off_border });
    let d = r.h - 4.0;
    let x = if on { r.right() - d - 2.0 } else { r.x + 2.0 };
    scene.fill_rounded(Rect::new(x, r.y + 2.0, d, d), d * 0.5, if on { th.switch_on_knob } else { th.switch_off_knob });
}

#[allow(clippy::too_many_arguments)]
fn secondary_button(scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme, m: &crate::workbench::Metrics, r: Rect, label: &str, hover: bool, enabled: bool) {
    let bg = th.button_secondary_bg;
    let bg = if hover && enabled { th.button_secondary_hover_bg } else { bg };
    scene.fill_rounded(r, m.px(8.0), if enabled { bg } else { bg.fade(0.5) });
    let fg = th.button_secondary_fg;
    let l = cx.text().shape(label, FontId::UI, m.ui, if enabled { fg } else { fg.fade(0.6) });
    scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
}

#[allow(dead_code)]
fn show_name(s: Show) -> &'static str {
    s.name()
}
