//! Painting the Connections section in the Agent Customizations view:
//! the header, the template / project / environment rows with their state marks and
//! counts, the banner, link and detail rows; the clicks on them. The customize view embeds
//! the section as `Row::C` / `Hit::C` (like the Routines sections) and paints only the
//! visible rows.
//!
//! The selection has one owner, the view: [`prepare`] mirrors it into `Tree.selected` at each
//! paint, and a command that selects a row (`connections.test.select`) leaves a
//! `Tree.select_request` the view takes before that.

use super::tree::{CKind, CRow, CState, Extra, PaintedRow, TreeInput};
use crate::icons::{self, Icon};
use crate::menu::MenuEntry;
use crate::view_kit;
use crate::workbench::Workbench;
use ferrum_connections::filter::Filter;
use ferrum_connections::model::{Auth, Instance, Reads, Reference, Template};
use ferrum_connections::service::Snapshot;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};
use serde_json::{Value, json};

/// What a click on the section hits.
#[derive(Clone, Debug, PartialEq)]
pub enum CHit {
    Header,
    HeaderAct(&'static str),
    /// A row (its key).
    Row(String),
    Twistie(String),
    Act(String, CAct),
    Switch(String),
    Link(&'static str, Value),
}

/// A row's inline actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CAct {
    AddInstance,
    ImportKeys,
    Test,
    ReplaceKeys,
    ShowLog,
    More,
}

impl CAct {
    /// The command the action runs with `{"key": <row key>}` (More opens the menu instead).
    pub fn command(self) -> &'static str {
        match self {
            CAct::AddInstance => "connections.addInstance",
            CAct::ImportKeys => "connections.importKeys",
            CAct::Test => "connections.test",
            CAct::ReplaceKeys => "connections.replaceKeys",
            CAct::ShowLog => "connections.showLog",
            CAct::More => "",
        }
    }
}

/// The header's "..." (a menu, not a command run).
pub const SECTION_MENU: &str = "connections.sectionMenu";

/// The header's actions on hover, left to right.
const HEADER_ACTS: [(Icon, &str); 3] = [(Icon::Add, "connections.addTemplate"), (Icon::Refresh, "connections.refresh"), (Icon::Ellipsis, SECTION_MENU)];

/// The header's "..." menu.
pub fn section_menu() -> Vec<MenuEntry> {
    vec![
        MenuEntry::item("Add Template...", "connections.addTemplate"),
        MenuEntry::Separator,
        MenuEntry::item("Clear Log", "connections.clearLog"),
        MenuEntry::Separator,
        MenuEntry::item("Refresh", "connections.refresh"),
    ]
}

/// A key of a selectable row (template, project, environment).
pub fn is_row_key(k: &str) -> bool {
    k.starts_with("t:") || k.starts_with("p:") || k.starts_with("i:")
}

/// Once per paint, before the view builds its rows: starts the service on first sight,
/// mirrors the view's selection, builds or reuses the tree. Returns the row count.
pub fn prepare(wb: &mut Workbench, selected: Option<&str>) -> usize {
    if !super::st(wb).started {
        super::ensure_started(wb);
    }
    let key = selected.filter(|k| is_row_key(k)).map(str::to_string);
    if super::st(wb).tree.selected != key {
        super::st(wb).tree.selected = key.clone();
        super::log::selection_changed(wb, key.as_deref());
    }
    super::st(wb).tree.painted.clear();
    let Some(snap) = super::st(wb).snap.clone() else { return 0 };
    let extra = Extra { banner: super::unlock::banner(wb), progress: super::testing::progress_row(wb), details: key.as_deref().map(|k| details(wb, k)).unwrap_or_default() };
    let filter = Filter::parse(&wb.agent.custom.filter);
    let folder = super::folder_key(wb);
    let now_secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let input = TreeInput { snap: &snap, filter: &filter, folder: folder.as_deref(), now_secs, extra: &extra };
    super::st(wb).tree.rows(&input).len()
}

/// The view's selection request (a command asked for a row), taken once.
pub fn take_select_request(wb: &mut Workbench) -> Option<String> {
    super::st(wb).tree.select_request.take()
}

/// The lines under the selected row: names, lengths, dates and rules; never a value (nor
/// anything of `Instance.extra`, which is not the model's to show).
pub fn details(wb: &Workbench, key: &str) -> Vec<String> {
    let Some(snap) = wb.agent.custom.connections.snap.as_deref() else { return Vec::new() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut out = if let Some(name) = key.strip_prefix("t:") {
        let mut d = template_details(snap, name);
        let state = super::actions::switch_state(wb);
        if state != super::actions::SwitchState::Enabled {
            d.push(state.reason().to_string());
        }
        d
    } else if let Some(rest) = key.strip_prefix("p:") {
        project_details(snap, rest)
    } else if let Some(r) = key.strip_prefix("i:").and_then(|r| Reference::parse(r).ok()) {
        environment_details(snap, &r, now)
    } else {
        return Vec::new();
    };
    out.extend(super::log::tail(wb, key));
    out
}

/// `Basic (public_key, secret_key)`.
fn auth_line(t: &Template) -> String {
    let scheme = match &t.auth {
        Auth::Bearer { .. } => "Bearer",
        Auth::Basic { .. } => "Basic",
        Auth::Header { .. } => "Header",
        Auth::Query { .. } => "Query parameter",
        Auth::None => return "Auth: None".into(),
    };
    format!("Auth: {scheme} ({})", t.auth_fields().join(", "))
}

fn template_details(snap: &Snapshot, name: &str) -> Vec<String> {
    let Some(t) = snap.connections.template(name) else { return Vec::new() };
    let envs: Vec<String> = t.environments.iter().map(|e| if e.protected { format!("{} (protected)", e.name) } else { e.name.clone() }).collect();
    let l = &t.limits;
    let mut out = vec![
        format!("Base URL: {}", t.base_url),
        auth_line(t),
        format!("Environments: {}", envs.join(", ")),
        format!("Limits: {} per second \u{b7} {} at a time \u{b7} {} s timeout", l.per_second, l.concurrent, l.timeout_secs),
        match &t.test {
            Some(r) => format!("Test request: {} {} (expects {})", r.method, r.path, r.expect),
            None => "No test request".into(),
        },
    ];
    if let Some(first) = t.notes.lines().map(str::trim).find(|l| !l.is_empty()) {
        out.push(format!("Notes: {first}"));
    }
    out
}

/// `<template>/<project>`: each environment and which of its keys are set.
fn project_details(snap: &Snapshot, key: &str) -> Vec<String> {
    let Some((name, project)) = key.split_once('/') else { return Vec::new() };
    let Some(t) = snap.connections.template(name) else { return Vec::new() };
    let secrets = t.secret_fields();
    t.environments
        .iter()
        .map(|e| {
            let inst = snap.connections.instances_of(name).find(|i| i.project.as_deref() == Some(project) && i.environment == e.name);
            let Some(i) = inst else { return format!("{}: no keys", e.name) };
            let fields: Vec<String> = secrets.iter().map(|f| format!("{f} {}", if i.fields_set.contains_key(*f) { "set" } else { "not set" })).collect();
            if fields.is_empty() { format!("{}: no keys needed", e.name) } else { format!("{}: {}", e.name, fields.join(" \u{b7} ")) }
        })
        .collect()
}

fn environment_details(snap: &Snapshot, r: &Reference, now: u64) -> Vec<String> {
    let Some(t) = snap.connections.template(&r.template) else { return Vec::new() };
    let Some(env) = t.environment(&r.environment) else { return Vec::new() };
    let fresh;
    let inst = match snap.connections.instance(r) {
        Some(i) => i,
        None => {
            fresh = Instance::new(r);
            &fresh
        }
    };
    let mut out = vec![
        match t.effective_base_url(inst) {
            Ok(u) => format!("Base URL: {u}"),
            Err(e) => format!("Base URL: not valid ({e})"),
        },
        auth_line(t),
    ];
    let plain = t.plain_fields();
    for f in t.auth_fields() {
        out.push(if plain.contains(&f) {
            match inst.plain.get(f) {
                Some(v) => format!("{f}: {v}"),
                None => format!("{f}: not set"),
            }
        } else {
            match inst.fields_set.get(f) {
                Some(i) => format!("{f}: set \u{b7} {} characters \u{b7} changed {}", i.len, i.changed),
                None => format!("{f}: not set"),
            }
        });
    }
    for v in &t.vars {
        out.push(match inst.vars.get(v) {
            Some(x) => format!("{v}: {x} (not secret)"),
            None => format!("{v}: not set"),
        });
    }
    out.push(format!("Reads: {}", if env.reads == Reads::Allow { "allow" } else { "ask" }));
    if env.protected {
        out.push("Protected environment".into());
    }
    out.push(format!("Methods: {}", t.methods.join(", ")));
    out.push(match &inst.last_test {
        Some(l) => {
            let mut parts: Vec<String> = Vec::new();
            match (l.status, &l.error) {
                (Some(s), _) => parts.push(s.to_string()),
                (None, Some(e)) => parts.push(e.clone()),
                (None, None) => parts.push(if l.ok { "passed" } else { "failed" }.into()),
            }
            if let Some(ms) = l.ms.filter(|_| l.status.is_some()) {
                parts.push(format!("{ms} ms"));
            }
            let ago = super::tree::ago(now, &l.at);
            if !ago.is_empty() {
                parts.push(ago);
            }
            format!("Last test: {}", parts.join(" \u{b7} "))
        }
        None => "Not tested".into(),
    });
    if snap.previous.contains(&r.to_string()) {
        out.push("Previous keys are kept".into());
    }
    out
}

/// A row's inline actions, left to right: (action, command, tooltip). The template's ON /
/// OFF switch sits before its More (it is not an action of this list).
pub fn row_actions(kind: CKind) -> &'static [(CAct, &'static str, &'static str)] {
    match kind {
        CKind::Template => &[
            (CAct::AddInstance, "connections.addInstance", "Add Instance..."),
            (CAct::ImportKeys, "connections.importKeys", "Import Keys..."),
            (CAct::Test, "connections.test", "Test All"),
            (CAct::More, "", "More Actions..."),
        ],
        CKind::Project => &[(CAct::Test, "connections.test", "Test"), (CAct::ReplaceKeys, "connections.replaceKeys", "Replace Keys..."), (CAct::More, "", "More Actions...")],
        CKind::Environment => &[
            (CAct::Test, "connections.test", "Test"),
            (CAct::ReplaceKeys, "connections.replaceKeys", "Replace Keys..."),
            (CAct::ShowLog, "connections.showLog", "Show Log"),
            (CAct::More, "", "More Actions..."),
        ],
        _ => &[],
    }
}

/// The tooltip of a hit of the section (inline actions, the switch).
pub fn tooltip(wb: &Workbench, h: &CHit) -> Option<String> {
    match h {
        CHit::Act(k, a) => {
            let kind = wb.agent.custom.connections.tree.cached().iter().find(|r| &r.key == k)?.kind;
            row_actions(kind).iter().find(|(x, _, _)| x == a).map(|(_, _, t)| t.to_string())
        }
        CHit::Switch(k) => {
            let on = wb.agent.custom.connections.tree.cached().iter().find(|r| &r.key == k)?.on?;
            let state = super::actions::switch_state(wb);
            if state != super::actions::SwitchState::Enabled {
                return Some(state.reason().into());
            }
            Some(if on { "On for this folder" } else { "Off for this folder" }.into())
        }
        CHit::HeaderAct(cmd) => Some(
            match *cmd {
                "connections.addTemplate" => "Add Connection Template...",
                "connections.refresh" => "Refresh",
                _ => "More Actions...",
            }
            .into(),
        ),
        _ => None,
    }
}

/// The context menu's entries of a row kind: (label, command). `previous`: the row has
/// previous keys to restore or forget.
pub fn menu_items(kind: CKind, previous: bool) -> Vec<(&'static str, &'static str)> {
    let (template, project, env) = (kind == CKind::Template, kind == CKind::Project, kind == CKind::Environment);
    if !(template || project || env) {
        return Vec::new();
    }
    let mut v = vec![("Edit...", "connections.edit")];
    if template || project {
        v.push(("Rename...", "connections.rename"));
    }
    if template {
        v.push(("Duplicate Template...", "connections.duplicateTemplate"));
    }
    v.push(("", ""));
    v.push(("Replace Keys...", "connections.replaceKeys"));
    if previous {
        v.push(("Restore Previous Keys", "connections.restorePrevious"));
        v.push(("Forget Previous Keys", "connections.forgetPrevious"));
    }
    v.push(("Remove Keys", "connections.removeKeys"));
    v.push(("Delete", "connections.delete"));
    v.push(("", ""));
    if env {
        v.push(("Copy Reference", "connections.copyReference"));
    }
    if template || env {
        v.push(("Show Log", "connections.showLog"));
        v.push(("Clear Log", "connections.clearLog"));
    }
    if template {
        v.push(("Open API Notes", "connections.openNotes"));
    }
    v.push(("Test", "connections.test"));
    v
}

/// The context menu of a row (empty for a row without one); every entry runs its command
/// with `{"key": <row key>}`.
pub fn context_menu(wb: &Workbench, key: &str) -> Vec<MenuEntry> {
    let Some(kind) = wb.agent.custom.connections.tree.cached().iter().find(|r| r.key == key).map(|r| r.kind) else { return Vec::new() };
    let previous = wb.agent.custom.connections.snap.as_deref().is_some_and(|s| super::actions::refs_of(s, key).iter().any(|r| s.previous.contains(&r.to_string())));
    menu_items(kind, previous)
        .into_iter()
        .map(|(label, cmd)| if cmd.is_empty() { MenuEntry::Separator } else { MenuEntry::with_args(label, cmd, json!({"key": key})) })
        .collect()
}

/// The cached row `i` (of the last [`prepare`]).
pub fn row(wb: &Workbench, i: usize) -> Option<&CRow> {
    wb.agent.custom.connections.tree.cached().get(i)
}

/// The selection key of row `i` when it is selectable.
pub fn key_of(wb: &Workbench, i: usize) -> Option<String> {
    row(wb, i).filter(|r| matches!(r.kind, CKind::Template | CKind::Project | CKind::Environment)).map(|r| r.key.clone())
}

/// What the dump keeps of a painted row: its rect, its twistie's and its actions'.
pub fn painted(i: usize, rr: Rect, hits: &[(Rect, CHit)]) -> PaintedRow {
    // left to right
    let mut actions: Vec<(&'static str, Rect)> = hits
        .iter()
        .filter_map(|(r, h)| match h {
            CHit::HeaderAct(cmd) => Some((*cmd, *r)),
            CHit::Act(_, CAct::More) => Some(("more", *r)),
            CHit::Act(_, a) => Some((a.command(), *r)),
            CHit::Switch(_) => Some(("switch", *r)),
            _ => None,
        })
        .collect();
    actions.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
    PaintedRow { i, rect: rr, twistie: hits.iter().find(|(_, h)| matches!(h, CHit::Twistie(_))).map(|(r, _)| *r), actions }
}

/// The rows the frame painted (for the dump).
pub fn set_painted(wb: &mut Workbench, rows: Vec<PaintedRow>) {
    super::st(wb).tree.painted = rows;
}

/// An inline action's glyph in `r`.
fn act_glyph(sc: &mut Scene, act: CAct, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 14.0).clamp(1.0, 2.0);
    match act {
        CAct::AddInstance => icons::draw(sc, Icon::Add, r, c),
        CAct::ImportKeys => {
            // an arrow down into a tray
            sc.line(p(0.0, -0.4), p(0.0, 0.12), lw, c);
            sc.line(p(-0.18, -0.06), p(0.0, 0.12), lw, c);
            sc.line(p(0.18, -0.06), p(0.0, 0.12), lw, c);
            sc.line(p(-0.36, 0.1), p(-0.36, 0.36), lw, c);
            sc.line(p(-0.36, 0.36), p(0.36, 0.36), lw, c);
            sc.line(p(0.36, 0.36), p(0.36, 0.1), lw, c);
        }
        CAct::Test => {
            // play
            sc.line(p(-0.2, -0.3), p(-0.2, 0.3), lw, c);
            sc.line(p(-0.2, -0.3), p(0.3, 0.0), lw, c);
            sc.line(p(-0.2, 0.3), p(0.3, 0.0), lw, c);
        }
        CAct::ReplaceKeys => {
            // a key: a ring and a bit
            let d = s * 0.32;
            let o = p(-0.2, 0.0);
            sc.border(Rect::new(o.x - d * 0.5, o.y - d * 0.5, d, d), lw, d * 0.5, c);
            sc.line(p(-0.04, 0.0), p(0.38, 0.0), lw, c);
            sc.line(p(0.24, 0.0), p(0.24, 0.16), lw, c);
            sc.line(p(0.36, 0.0), p(0.36, 0.14), lw, c);
        }
        CAct::ShowLog => {
            // lines of text
            for y in [-0.26, -0.08, 0.1, 0.28] {
                sc.line(p(-0.32, y), p(if y > 0.2 { 0.1 } else { 0.32 }, y), lw, c);
            }
        }
        CAct::More => icons::draw(sc, Icon::Ellipsis, r, c),
    }
}

/// Ellipsized text drawn inside `max_w` (clipped there too); returns its width.
#[allow(clippy::too_many_arguments)]
fn fit(scene: &mut Scene, cx: &mut Cx, text: &str, font: FontId, size: f32, col: Color, at: Point, max_w: f32, h: f32) -> f32 {
    if max_w <= 0.0 || text.is_empty() {
        return 0.0;
    }
    let l = view_kit::ellipsize(cx, text, font, size, max_w, col);
    scene.push_clip(Rect::new(at.x, at.y, max_w, h));
    scene.draw_text_line(&l, at, h);
    scene.pop_clip();
    l.width().min(max_w)
}

/// The state mark in the 16 px box `b`: ✓ tested, ✕ failed, ● protected, `!` no keys.
fn mark(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, b: Rect, st: CState) {
    let (th, m) = (&wb.theme, &wb.m);
    let p = |x: f32, y: f32| Point::new(b.x + x * b.w, b.y + y * b.h);
    let lw = m.px(1.5);
    match st {
        CState::None => {}
        CState::Ok => {
            scene.line(p(0.2, 0.55), p(0.42, 0.75), lw, th.state_success);
            scene.line(p(0.42, 0.75), p(0.8, 0.28), lw, th.state_success);
        }
        CState::Failed => {
            scene.line(p(0.25, 0.25), p(0.75, 0.75), lw, th.error_fg);
            scene.line(p(0.75, 0.25), p(0.25, 0.75), lw, th.error_fg);
        }
        CState::Protected => {
            let d = m.px(6.0);
            scene.fill_rounded(Rect::new(b.x + (b.w - d) * 0.5, b.y + (b.h - d) * 0.5, d, d), d * 0.5, th.state_warning);
        }
        CState::NoKeys => {
            let l = cx.text().shape("!", crate::workbench::UI_SEMIBOLD, m.ui, th.state_warning);
            scene.draw_text_line(&l, Point::new(b.x + (b.w - l.width()) * 0.5, b.y), b.h);
        }
    }
}

/// The count at the right edge `right` of a row: a badge for "all of them", else "2 of 3".
/// Returns its width.
#[allow(clippy::too_many_arguments)]
fn count(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, (n, of): (u32, u32), right: f32, yy: f32, row_h: f32, as_text: bool) -> f32 {
    let (th, m) = (&wb.theme, &wb.m);
    if n == of && !as_text {
        return if of > 0 { view_kit::paint_badge(scene, cx, th, m, right, yy + row_h * 0.5, of as usize) } else { 0.0 };
    }
    let l = cx.text().shape(&format!("{n} of {of}"), FontId::UI, m.ui_small, th.desc_fg);
    scene.draw_text_line(&l, Point::new(right - l.width(), yy), row_h);
    l.width()
}

/// Paint row `i` in `rr`; returns its hit rectangles (later ones win).
#[allow(clippy::too_many_arguments)]
pub fn paint_row(wb: &Workbench, scene: &mut Scene, cx: &mut Cx, i: usize, rr: Rect, hover: Option<&CHit>, selected: bool, focused: bool) -> Vec<(Rect, CHit)> {
    let mut hits = Vec::new();
    let Some(r) = row(wb, i) else { return hits };
    let (m, th) = (wb.m, &wb.theme);
    let (yy, row_h) = (rr.y, rr.h);
    let isz = m.px(16.0);
    let x0 = rr.x + m.px(4.0) + r.indent as f32 * m.px(16.0);
    // the label column: after the twistie and the state mark
    let lx = x0 + isz * 2.0 + m.px(4.0);
    match r.kind {
        CKind::Header => {
            scene.fill_rect(rr, th.section_header_bg);
            let ic = if r.expanded == Some(false) { Icon::ChevronRight } else { Icon::ChevronDown };
            icons::draw(scene, ic, Rect::new(rr.x + m.px(2.0), yy + (row_h - isz) * 0.5, isz, isz), th.section_header_fg);
            let l = cx.text().shape(&r.label, crate::workbench::UI_SEMIBOLD, m.ui_small, th.section_header_fg);
            scene.draw_text_line(&l, Point::new(rr.x + m.px(20.0), yy), row_h);
            hits.push((rr, CHit::Header));
            let mut right = rr.right() - m.px(8.0);
            if let Some(c) = r.count {
                // filtering: "12 of 156"
                right -= count(scene, cx, wb, c, right, yy, row_h, !wb.agent.custom.filter.trim().is_empty());
            }
            if matches!(hover, Some(CHit::Header | CHit::HeaderAct(_))) {
                let btn = m.px(20.0);
                right -= m.px(4.0);
                for (icon, cmd) in HEADER_ACTS.iter().rev() {
                    let b = Rect::new(right - btn, yy + (row_h - btn) * 0.5, btn, btn);
                    view_kit::icon_button(scene, th, b, hover == Some(&CHit::HeaderAct(cmd)), |sc, r, c| icons::draw(sc, *icon, r, c));
                    hits.push((b, CHit::HeaderAct(cmd)));
                    right -= btn + m.px(2.0);
                }
            }
        }
        CKind::Empty => {
            fit(scene, cx, &r.label, FontId::UI, m.ui_small, th.desc_fg, Point::new(rr.x + m.px(28.0), yy), rr.right() - rr.x - m.px(32.0), row_h);
        }
        CKind::Banner | CKind::Progress | CKind::Detail | CKind::Link => {
            let col = match r.kind {
                CKind::Banner => th.state_warning,
                CKind::Link => th.link_fg,
                _ => th.desc_fg,
            };
            let text = if r.label.is_empty() { r.text.clone() } else if r.text.is_empty() { r.label.clone() } else { format!("{} \u{00b7} {}", r.label, r.text) };
            let x = if r.kind == CKind::Detail { lx } else { rr.x + m.px(28.0) };
            let w = fit(scene, cx, &text, FontId::UI, m.ui_small, col, Point::new(x, yy), rr.right() - x - m.px(4.0), row_h);
            if let Some((cmd, args)) = &r.command {
                let hit = CHit::Link(cmd, args.clone());
                if hover == Some(&hit) {
                    scene.fill_rect(Rect::new(x, yy + row_h - m.px(4.0), w, 1.0), col);
                }
                hits.push((Rect::new(x - m.px(2.0), yy, w + m.px(4.0), row_h), hit));
            }
        }
        CKind::Template | CKind::Project | CKind::Environment => {
            let key = &r.key;
            let hovered = matches!(hover, Some(CHit::Row(k) | CHit::Twistie(k) | CHit::Act(k, _) | CHit::Switch(k)) if k == key);
            if selected {
                scene.fill_rect(rr, if focused { th.list_active_bg } else { th.list_inactive_bg });
                if focused {
                    scene.stroke_rect(rr, 1.0, th.list_focus_outline);
                }
            } else if hovered {
                scene.fill_rect(rr, th.list_hover_bg);
            }
            hits.push((rr, CHit::Row(key.clone())));
            if let Some(open) = r.expanded {
                let b = Rect::new(x0, yy + (row_h - isz) * 0.5, isz, isz);
                icons::draw(scene, if open { Icon::ChevronDown } else { Icon::ChevronRight }, b, th.icon_fg);
                hits.push((Rect::new(x0, yy, isz, row_h), CHit::Twistie(key.clone())));
            }
            mark(scene, cx, wb, Rect::new(x0 + isz, yy + (row_h - isz) * 0.5, isz, isz), r.state);
            let mut right = rr.right() - m.px(8.0);
            let enabled = super::actions::switch_state(wb) == super::actions::SwitchState::Enabled;
            if hovered || selected {
                // right to left: More, the template's switch, then the others
                let (hit_w, icon_w) = (m.px(22.0), m.px(20.0));
                for (act, _, _) in row_actions(r.kind).iter().rev() {
                    let hb = Rect::new(right - hit_w, yy + (row_h - hit_w) * 0.5, hit_w, hit_w);
                    let b = Rect::new(hb.x + (hit_w - icon_w) * 0.5, hb.y + (hit_w - icon_w) * 0.5, icon_w, icon_w);
                    let hit = CHit::Act(key.clone(), *act);
                    view_kit::icon_button(scene, th, b, hover == Some(&hit), |sc, rc, c| act_glyph(sc, *act, rc, c));
                    hits.push((hb, hit));
                    right -= hit_w + m.px(2.0);
                    if *act == CAct::More
                        && let Some(on) = r.on
                    {
                        let sw = Rect::new(right - m.px(32.0), yy + (row_h - m.px(18.0)) * 0.5, m.px(32.0), m.px(18.0));
                        view_kit::paint_switch_enabled(scene, th, &m, sw, on, enabled);
                        hits.push((sw.inset(-m.px(2.0)), CHit::Switch(key.clone())));
                        right = sw.x - m.px(4.0);
                    }
                }
                right -= m.px(4.0);
            }
            if let Some(c) = r.count {
                right -= count(scene, cx, wb, c, right, yy, row_h, false) + m.px(8.0);
            }
            let fg = if selected && focused { th.list_active_fg } else { th.sidebar_fg };
            let lw = fit(scene, cx, &r.label, FontId::UI, m.ui, fg, Point::new(lx, yy), right - lx, row_h);
            let tx = lx + lw + m.px(8.0);
            fit(scene, cx, &r.text, FontId::UI, m.ui_small, th.desc_fg, Point::new(tx, yy), right - tx, row_h);
        }
    }
    hits
}

/// A left click on a hit of the section (`clicks`: 2 = double click).
pub fn click(wb: &mut Workbench, cx: &mut Cx, h: &CHit, pos: Point, clicks: u32, selected: &mut Option<String>) {
    match h {
        CHit::Header => {
            let t = &mut super::st(wb).tree;
            t.section_collapsed = !t.section_collapsed;
        }
        CHit::HeaderAct(cmd) if *cmd == SECTION_MENU => wb.open_context_menu(pos, section_menu()),
        CHit::HeaderAct(cmd) => {
            wb.run_command(cx, cmd, &json!({}));
        }
        CHit::Row(k) => {
            *selected = Some(k.clone());
            if clicks >= 2 {
                toggle(wb, k);
            }
        }
        CHit::Twistie(k) => super::st(wb).tree.toggle(k),
        CHit::Act(k, act) => {
            *selected = Some(k.clone());
            if *act == CAct::More {
                open_menu(wb, pos, k);
            } else {
                wb.run_command(cx, act.command(), &json!({"key": k}));
            }
        }
        // a disabled switch does nothing; its reason is its tooltip and the template's details
        CHit::Switch(k) if super::actions::switch_state(wb) == super::actions::SwitchState::Enabled => {
            wb.run_command(cx, "connections.turnOnForFolder", &json!({"key": k}));
        }
        CHit::Switch(k) => *selected = Some(k.clone()),
        CHit::Link(cmd, args) => {
            wb.run_command(cx, cmd, args);
        }
    }
}

/// Expand or collapse the row `key` when it has children (Enter, a double click).
pub fn toggle(wb: &mut Workbench, key: &str) {
    if super::st(wb).tree.cached().iter().any(|r| r.key == key && r.expanded.is_some()) {
        super::st(wb).tree.toggle(key);
    }
}

/// A right click on a hit of the section: the row's context menu (it selects the row), or
/// the header's menu.
pub fn right_click(wb: &mut Workbench, h: &CHit, pos: Point, selected: &mut Option<String>) {
    match h {
        CHit::Header | CHit::HeaderAct(_) => wb.open_context_menu(pos, section_menu()),
        CHit::Row(k) | CHit::Twistie(k) | CHit::Act(k, _) | CHit::Switch(k) => {
            *selected = Some(k.clone());
            open_menu(wb, pos, k);
        }
        CHit::Link(..) => {}
    }
}

fn open_menu(wb: &mut Workbench, pos: Point, key: &str) {
    let menu = context_menu(wb, key);
    if !menu.is_empty() {
        wb.open_context_menu(pos, menu);
    }
}

/// Register this part's commands: the scripted tests' selection and expansion.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command as Cmd;
    let key = |a: &Value| a.get("key").and_then(Value::as_str).map(str::to_string);
    wb.commands.register(
        Cmd::new("connections.test.select", "Test Select Connection", move |wb, _cx, a| {
            if let Some(k) = key(a) {
                super::st(wb).tree.select_request = Some(k);
            }
        })
        .test_only(),
    );
    wb.commands.register(
        Cmd::new("connections.test.toggle", "Test Toggle Connection", move |wb, _cx, a| {
            if let Some(k) = key(a) {
                super::st(wb).tree.toggle(&k);
            }
        })
        .test_only(),
    );
}

/// This part's dump-state: nothing (the rows are dumped with the tree, `/connections/tree`).
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(kind: CKind, previous: bool) -> Vec<&'static str> {
        menu_items(kind, previous).into_iter().filter(|(_, c)| !c.is_empty()).map(|(l, _)| l).collect()
    }

    #[test]
    fn previous_keys_add_restore_and_forget() {
        for kind in [CKind::Template, CKind::Project, CKind::Environment] {
            let (without, with) = (labels(kind, false), labels(kind, true));
            assert!(!without.contains(&"Restore Previous Keys") && !without.contains(&"Forget Previous Keys"));
            let at = with.iter().position(|l| *l == "Replace Keys...").unwrap();
            assert_eq!(with[at + 1..at + 3], ["Restore Previous Keys", "Forget Previous Keys"], "{kind:?}");
        }
        assert!(labels(CKind::Detail, true).is_empty());
    }

    #[test]
    fn every_menu_entry_and_action_names_a_connections_command() {
        for kind in [CKind::Template, CKind::Project, CKind::Environment] {
            for (_, c) in menu_items(kind, true).into_iter().filter(|(l, _)| !l.is_empty()) {
                assert!(c.starts_with("connections."), "{c}");
            }
            let acts = row_actions(kind);
            assert_eq!(acts.last().map(|a| a.0), Some(CAct::More), "More is last");
            for (a, c, tip) in acts {
                assert_eq!(a.command(), *c);
                assert!(!tip.is_empty());
            }
        }
    }
}
