//! Layout and painting of the Settings editor: the top bar (search,
//! scope, Edit as JSON), the navigation, and the list of settings with their controls.

use super::schema_view::{self, Scope, Section};
use super::{ListLayout, NavItem, PRow, Painted, Part, RowL, SettingsEditor};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::{Metrics, UI_MEDIUM, UI_SEMIBOLD, Workbench};
use ferrum_gfx::ui::TextInputStyle;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, RectStyle, Scene};
use ferrum_workspace::settings_schema::{Kind, SettingDef};
use std::hash::{Hash, Hasher};

const NAV_W: f32 = 220.0;
const CONTENT_MAX: f32 = 820.0;
const TITLE_H: f32 = 20.0;
const LINE_H: f32 = 20.0;
const H2_H: f32 = 28.0;

/// The style of a Number / Text field.
pub fn field_style(wb: &Workbench) -> TextInputStyle {
    let mut st = crate::view_kit::input_style(&wb.theme, &wb.m);
    st.radius = wb.m.px(8.0);
    st.padding = wb.m.px(8.0);
    st
}

/// The width of a setting's control at the right of its block (0: below the text).
fn control_w(cx: &mut Cx, m: &Metrics, def: &SettingDef) -> f32 {
    match def.kind {
        Kind::Bool => m.px(40.0),
        Kind::Number { .. } => m.px(72.0),
        Kind::Text => m.px(240.0),
        Kind::Enum(_) => m.px(200.0),
        Kind::Segmented(c) => {
            let labels: Vec<&str> = c.iter().map(|(_, l)| *l).collect();
            crate::view_kit::segmented_width(cx, m, &labels)
        }
        Kind::Theme | Kind::Json => 0.0,
    }
}

fn theme_grid_h(m: &Metrics, n: usize) -> f32 {
    let rows = n.div_ceil(4).max(1) as f32;
    rows * (m.px(72.0) + m.px(8.0) + m.px(16.0)) + (rows - 1.0) * m.px(12.0)
}

/// Build the list layout (heights depend on wrapped descriptions; cached by its inputs).
fn layout(ed: &SettingsEditor, wb: &Workbench, cx: &mut Cx, cw: f32) -> ListLayout {
    let m = wb.m;
    let l = ed.listing(wb);
    let pad = m.settings_row_pad;
    let mut out = ListLayout { heading: l.heading.clone(), ..Default::default() };
    let mut y = m.px(8.0);
    if l.heading.is_some() {
        y += m.px(H2_H) + m.px(8.0);
    }
    let mut prev: Option<Section> = None;
    for (sec, def) in l.rows.iter().copied() {
        let mut heading_y = None;
        if let Some(s) = sec
            && prev != Some(s)
        {
            if prev.is_some() {
                y += m.px(32.0);
            }
            heading_y = Some(y);
            out.sections.push((s, y));
            y += m.px(H2_H) + m.px(8.0);
            prev = Some(s);
        }
        let cwid = control_w(cx, &m, def);
        let text_w = if cwid > 0.0 { cw - cwid - m.px(24.0) } else { cw };
        let desc = crate::view_kit::wrap_detail(def.description, text_w.max(m.px(80.0)), |s| cx.text().shape(s, FontId::UI, m.ui, Color::BLACK).width());
        let mut text_h = m.px(TITLE_H) + m.px(4.0) + desc.len() as f32 * m.px(LINE_H);
        if schema_view::note(wb, ed.scope, def).is_some() {
            text_h += m.px(4.0) + m.px(18.0);
        }
        if ed.error.as_ref().is_some_and(|e| e.0 == def.key) {
            text_h += m.px(4.0) + m.px(16.0);
        }
        match def.kind {
            Kind::Theme => text_h += m.px(14.0) + theme_grid_h(&m, ed.themes.len()),
            Kind::Json => text_h += m.px(8.0) + m.px(18.0),
            _ => {}
        }
        let mut h = pad * 2.0 + text_h;
        if cwid > 0.0 {
            h = h.max(pad * 2.0 + m.px(36.0));
        }
        out.rows.push(RowL { section: sec, def, heading_y, y, h, desc, last_in_section: false });
        y += h;
    }
    let n = out.rows.len();
    for i in 0..n {
        let next_sec = out.rows.get(i + 1).map(|r| r.section);
        out.rows[i].last_in_section = i + 1 == n || (out.rows[i].section.is_some() && next_sec != Some(out.rows[i].section));
    }
    out.height = y + m.px(24.0);
    out
}

fn layout_key(ed: &SettingsEditor, wb: &Workbench, cw: f32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ed.scope.name().hash(&mut h);
    ed.search.text().hash(&mut h);
    (cw.round() as i64).hash(&mut h);
    (wb.m.zoom.to_bits()).hash(&mut h);
    (wb.m.settings_row_pad.to_bits()).hash(&mut h);
    wb.is_trusted().hash(&mut h);
    schema_view::workspace_available(wb).hash(&mut h);
    ed.error.as_ref().map(|e| e.0).hash(&mut h);
    ed.themes.len().hash(&mut h);
    // a front entry comes and goes with what the app offers
    ferrum_workspace::settings_schema::SCHEMA.iter().filter(|d| d.front).for_each(|d| schema_view::front_listed(wb, d).hash(&mut h));
    // `@modified` depends on the files.
    if ed.search.text().trim() == "@modified" {
        schema_view::layer(wb, ed.scope).len().hash(&mut h);
        serde_json::to_string(schema_view::layer(wb, ed.scope)).unwrap_or_default().hash(&mut h);
    }
    h.finish()
}

/// A small tag: `ui.small` on `bg`, radius 4, padding 1 6. Returns its width.
#[allow(clippy::too_many_arguments)]
fn tag(scene: &mut Scene, cx: &mut Cx, m: &Metrics, x: f32, cy: f32, text: &str, fg: Color, bg: Color) -> f32 {
    let l = cx.text().shape(text, UI_MEDIUM, m.px(11.0), fg);
    let h = m.px(16.0);
    let w = l.width().ceil() + m.px(12.0);
    let r = Rect::new(x, (cy - h * 0.5).round(), w, h);
    scene.fill_rounded(r, m.px(4.0), bg);
    scene.draw_text_line(&l, Point::new(r.x + m.px(6.0), r.y), r.h);
    w
}

/// A link: text in `textLink.foreground`; returns its hit rect (at least 22 high).
fn link(scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, x: f32, cy: f32, text: &str) -> Rect {
    let l = cx.text().shape(text, FontId::UI, m.px(12.0), th.link_fg);
    let h = m.px(22.0);
    let r = Rect::new(x, (cy - h * 0.5).round(), l.width().ceil(), h);
    scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
    r
}

pub fn paint(ed: &mut SettingsEditor, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
    let th = wb.theme.clone();
    let m = wb.m;
    let mut p = Painted { rect, ..Default::default() };
    let kf = focused && ed.key_focus;
    let ws_ok = schema_view::workspace_available(wb);
    if ed.scope == Scope::Workspace && !ws_ok {
        ed.scope = Scope::User;
    }

    // ---- top bar: padding 20 32 12, 16 px between parts
    let bar = Rect::new(rect.x + m.px(32.0), rect.y + m.px(20.0), (rect.w - m.px(64.0)).max(0.0), m.px(38.0));
    let ej = cx.text().shape("Edit as JSON", FontId::UI, m.px(12.0), th.link_fg);
    let ej_r = Rect::new((bar.right() - ej.width().ceil()).round(), bar.y + (bar.h - m.px(22.0)) * 0.5, ej.width().ceil(), m.px(22.0));
    scene.draw_text_line(&ej, Point::new(ej_r.x, ej_r.y), ej_r.h);
    if kf && ed.part == Part::EditAsJson {
        crate::view_kit::focus_ring(scene, &th, &m, ej_r, m.px(4.0));
    }
    p.edit_json = ej_r;
    let labels = ["User", "Workspace"];
    let sw = crate::view_kit::segmented_width(cx, &m, &labels);
    let sh = m.px(36.0);
    let sc = Rect::new((ej_r.x - m.px(16.0) - sw).round(), (bar.y + (bar.h - sh) * 0.5).round(), sw, sh);
    let sel = if ed.scope == Scope::User { 0 } else { 1 };
    let segs = crate::view_kit::paint_segmented(scene, cx, &th, &m, sc, &labels, sel, &[true, ws_ok]);
    p.scopes = [segs[0], segs[1]];
    if kf && ed.part == Part::Scope {
        crate::view_kit::focus_ring(scene, &th, &m, segs[sel], m.px(6.0));
    }
    let search = Rect::new(bar.x, bar.y, (sc.x - m.px(16.0) - bar.x).max(m.px(80.0)), bar.h);
    let search_focus = focused && ed.part == Part::Search;
    scene.rect(
        search,
        RectStyle { fill: th.input_bg, border_color: if search_focus { th.focus_border } else { th.input_border }, border_width: 1.0, radius: m.px(10.0) },
    );
    let ic = m.px(15.0);
    icons::draw(scene, Icon::Search, Rect::new(search.x + m.px(12.0), (search.y + (search.h - ic) * 0.5).round(), ic, ic), th.desc_fg);
    let mut st = crate::view_kit::input_style(&th, &m);
    st.background = Color::TRANSPARENT;
    st.border = Color::TRANSPARENT;
    st.focus_border = Color::TRANSPARENT;
    st.font_size = m.ui;
    ed.search.style = st;
    ed.search.set_focused(search_focus);
    let inner = Rect::new(search.x + m.px(34.0), search.y + 1.0, (search.w - m.px(42.0)).max(0.0), search.h - 2.0);
    ed.search.paint(scene, cx, inner);
    p.search = search;

    let top = bar.bottom() + m.px(12.0);
    let body_h = (rect.bottom() - top).max(0.0);

    // ---- navigation: 220 wide, padding 8 16 8 24, rows 32 high 2 apart
    let flat = !ed.search.text().trim().is_empty();
    let items = ed.nav_items(wb);
    let active = ed.active_section();
    let mut ny = top + m.px(8.0);
    let nx = rect.x + m.px(24.0);
    let nw = m.px(NAV_W - 40.0);
    scene.push_clip(Rect::new(rect.x, top, m.px(NAV_W), body_h));
    for (i, it) in items.iter().enumerate() {
        let r = Rect::new(nx, ny, nw, m.px(32.0));
        let is_active = !flat && matches!(it, NavItem::Section(s) if Some(*s) == active);
        if is_active {
            scene.fill_rounded(r, m.px(8.0), th.surface_active);
        }
        let fg = if is_active { th.text_strong } else if flat { th.desc_fg.fade(0.55) } else { th.desc_fg };
        let l = crate::view_kit::ellipsize(cx, it.title(), FontId::UI, m.ui, r.w - m.px(24.0), fg);
        scene.draw_text_line(&l, Point::new(r.x + m.px(12.0), r.y), r.h);
        if kf && ed.part == Part::Nav && ed.nav_focus == i {
            scene.border(r.inset(1.0), 1.0, m.px(8.0), th.focus_border);
        }
        p.nav.push((*it, r));
        ny += m.px(34.0);
    }
    scene.pop_clip();

    // ---- content: padding 8 48 24 24, max 820 wide
    let x0 = rect.x + m.px(NAV_W) + m.px(24.0);
    let cw = m.px(CONTENT_MAX).min((rect.right() - m.px(48.0) - x0).max(m.px(160.0))).floor();
    let content = Rect::new(rect.x + m.px(NAV_W), top, (rect.w - m.px(NAV_W)).max(0.0), body_h);
    p.content = content;
    let key = layout_key(ed, wb, cw);
    if ed.cache.as_ref().is_none_or(|c| c.0 != key) {
        let l = layout(ed, wb, cx, cw);
        ed.cache = Some((key, l));
    }
    let lay = ed.cache.as_ref().map(|c| c.1.clone()).unwrap_or_default();
    ed.max_scroll = (lay.height - content.h).max(0.0);
    if let Some(s) = ed.pending_jump.take()
        && let Some((_, y)) = lay.sections.iter().find(|(x, _)| *x == s)
    {
        ed.scroll = *y;
    }
    ed.scroll = ed.scroll.clamp(0.0, ed.max_scroll);
    let scroll = ed.scroll;
    scene.push_clip(content);
    if let Some(h) = &lay.heading {
        let y = content.y + m.px(8.0) - scroll;
        let t = cx.text().shape(h, UI_SEMIBOLD, m.px(22.0), th.text_strong);
        scene.draw_text_line(&t, Point::new(x0, y), m.px(H2_H));
        if lay.rows.is_empty() {
            p.clear_link = Some(link(scene, cx, &th, &m, x0, y + m.px(H2_H) + m.px(20.0), "Clear search"));
        }
    }
    let pad = m.settings_row_pad;
    let gear_row = ed.hover_row.or(if focused && matches!(ed.part, Part::List | Part::Field) { ed.focused } else { None });
    for (i, row) in lay.rows.iter().enumerate() {
        if let Some(hy) = row.heading_y {
            let y = content.y + hy - scroll;
            if y < content.bottom() && y + m.px(H2_H) > content.y {
                let t = cx.text().shape(row.section.map(|s| s.title()).unwrap_or(""), UI_SEMIBOLD, m.px(22.0), th.text_strong);
                scene.draw_text_line(&t, Point::new(x0, y), m.px(H2_H));
            }
        }
        let sy = content.y + row.y - scroll;
        if sy > content.bottom() {
            break;
        }
        if sy + row.h < content.y {
            continue;
        }
        let pr = paint_row(ed, wb, scene, cx, &th, &m, i, row, Rect::new(x0, sy, cw, row.h), focused);
        // (a front entry has no gear: it is in no settings file, so nothing to reset or copy)
        if gear_row == Some(i) && !row.def.front {
            let g = Rect::new(x0 - m.px(26.0), sy + pad - 1.0, m.px(22.0), m.px(22.0));
            icons::draw(scene, Icon::Gear, g.inset(m.px(3.0)), th.desc_fg);
            p.gear = Some((i, g));
        }
        if !row.last_in_section {
            scene.fill_rect(Rect::new(x0, (sy + row.h - 1.0).round(), cw, 1.0), th.panel_divider);
        }
        if kf && ed.part == Part::List && ed.focused == Some(i) {
            scene.border(Rect::new(x0 - m.px(30.0), sy + 1.0, cw + m.px(38.0), row.h - 2.0), 1.0, m.px(6.0), th.focus_border);
        }
        p.rows.push(pr);
    }
    scene.pop_clip();
    ed.painted = p;
}

#[allow(clippy::too_many_arguments)]
fn paint_row(ed: &mut SettingsEditor, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme, m: &Metrics, i: usize, row: &RowL, r: Rect, focused: bool) -> PRow {
    let def = row.def;
    let pad = m.settings_row_pad;
    let mut pr = PRow { idx: i, key: def.key, rect: r, ..Default::default() };
    let value = schema_view::value(wb, ed.scope, def);
    let cwid = control_w(cx, m, def);
    let text_w = if cwid > 0.0 { r.w - cwid - m.px(24.0) } else { r.w };
    // Line 1: the title and its tags.
    let ty = r.y + pad;
    let title = crate::view_kit::ellipsize(cx, &def.display_title(), UI_SEMIBOLD, m.ui, text_w, th.text_strong);
    scene.draw_text_line(&title, Point::new(r.x, ty), m.px(TITLE_H));
    let mut tx = r.x + title.width() + m.px(8.0);
    let tcy = ty + m.px(TITLE_H) * 0.5;
    if schema_view::is_modified(wb, ed.scope, def.key) {
        tx += tag(scene, cx, m, tx, tcy, "Modified", th.link_fg, th.list_active_bg) + m.px(8.0);
    }
    if ed.scope == Scope::User && schema_view::also_in_workspace(wb, def) {
        pr.also_link = Some(link(scene, cx, th, m, tx, tcy, "Also modified in Workspace"));
    }
    // Line 2: the description.
    let mut y = ty + m.px(TITLE_H) + m.px(4.0);
    for line in &row.desc {
        let l = cx.text().shape(line, FontId::UI, m.ui, th.desc_fg);
        scene.draw_text_line(&l, Point::new(r.x, y), m.px(LINE_H));
        y += m.px(LINE_H);
    }
    if let Some(note) = schema_view::note(wb, ed.scope, def) {
        y += m.px(4.0);
        let l = cx.text().shape(note, FontId::UI, m.px(12.0), th.state_warning);
        scene.draw_text_line(&l, Point::new(r.x, y), m.px(18.0));
        pr.trust_link = Some(link(scene, cx, th, m, r.x + l.width() + m.px(12.0), y + m.px(9.0), "Manage Workspace Trust"));
        y += m.px(18.0);
    }
    if let Some((_, why)) = ed.error.as_ref().filter(|e| e.0 == def.key) {
        y += m.px(4.0);
        let l = cx.text().shape(why, FontId::UI, m.px(12.0), th.state_danger);
        scene.draw_text_line(&l, Point::new(r.x, y), m.px(16.0));
        y += m.px(16.0);
    }
    // The control.
    let cy = r.y + r.h * 0.5;
    let cx0 = r.right() - cwid;
    match def.kind {
        Kind::Bool => {
            let c = Rect::new(cx0, (cy - m.px(11.0)).round(), m.px(40.0), m.px(22.0));
            crate::view_kit::paint_switch(scene, th, m, c, value.as_bool().unwrap_or(false));
            pr.control = Some(c);
        }
        Kind::Number { .. } | Kind::Text => {
            let c = Rect::new(cx0, (cy - m.px(16.0)).round(), cwid, m.px(32.0));
            let editing = ed.field.as_mut().filter(|(k, _)| *k == def.key);
            let bad = ed.error.as_ref().is_some_and(|e| e.0 == def.key);
            if let Some((_, input)) = editing {
                input.style = field_style(wb);
                if bad {
                    input.style.border = th.state_danger;
                    input.style.focus_border = th.state_danger;
                }
                input.set_focused(focused && ed.part == Part::Field);
                input.paint(scene, cx, c);
            } else {
                let border = if bad { th.state_danger } else { th.input_border };
                scene.rect(c, RectStyle { fill: th.input_bg, border_color: border, border_width: 1.0, radius: m.px(8.0) });
                let t = crate::view_kit::ellipsize(cx, &schema_view::field_text(&value), FontId::UI, m.ui, c.w - m.px(16.0), th.input_fg);
                scene.draw_text_line(&t, Point::new(c.x + m.px(8.0), c.y), c.h);
            }
            pr.control = Some(c);
        }
        Kind::Enum(_) => {
            let c = Rect::new(cx0, (cy - m.px(16.0)).round(), cwid, m.px(32.0));
            scene.rect(c, RectStyle { fill: th.input_bg, border_color: th.input_border, border_width: 1.0, radius: m.px(8.0) });
            let t = crate::view_kit::ellipsize(cx, def.display_value(value.as_str().unwrap_or("")), FontId::UI, m.ui, c.w - m.px(36.0), th.input_fg);
            scene.draw_text_line(&t, Point::new(c.x + m.px(10.0), c.y), c.h);
            let ch = m.px(14.0);
            icons::draw(scene, Icon::ChevronDown, Rect::new(c.right() - m.px(10.0) - ch, (c.y + (c.h - ch) * 0.5).round(), ch, ch), th.desc_fg);
            pr.control = Some(c);
        }
        Kind::Segmented(choices) => {
            let labels: Vec<&str> = choices.iter().map(|(_, l)| *l).collect();
            let c = Rect::new(cx0, (cy - m.px(18.0)).round(), cwid, m.px(36.0));
            let sel = choices.iter().position(|(k, _)| Some(*k) == value.as_str()).unwrap_or(0);
            let segs = crate::view_kit::paint_segmented(scene, cx, th, m, c, &labels, sel, &[]);
            pr.segments = choices.iter().map(|(k, _)| *k).zip(segs).collect();
            pr.control = Some(c);
        }
        Kind::Theme => {
            let gy = y + m.px(14.0);
            let gap = m.px(12.0);
            let cwd = ((r.w - gap * 3.0) / 4.0).floor();
            let ch = m.px(72.0) + m.px(8.0) + m.px(16.0);
            let cur = value.as_str().unwrap_or("");
            for (k, t) in ed.themes.iter().enumerate() {
                let (col, rr) = (k % 4, k / 4);
                let cr = Rect::new(r.x + col as f32 * (cwd + gap), gy + rr as f32 * (ch + gap), cwd, ch);
                let current = if ed.scope == Scope::User { wb.theme.is_named(&t.name) } else { t.name.eq_ignore_ascii_case(cur) };
                crate::view_kit::paint_theme_card(scene, cx, th, m, cr, t, current);
                pr.cards.push((t.name.clone(), cr));
            }
        }
        Kind::Json => {
            pr.json_link = Some(link(scene, cx, th, m, r.x, y + m.px(8.0) + m.px(9.0), "Edit in settings.json"));
        }
    }
    pr
}
