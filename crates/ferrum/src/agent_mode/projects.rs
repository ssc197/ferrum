//! The Projects page: every project the user worked in, local,
//! WSL, SSH or container, one row each, pinned projects first, then by last activity.
//!
//! Sources: the folders of the chat index, `recent_folders` and `recent_remote_folders`,
//! without scratch folders and without the projects removed from the list
//! (`Index::hidden_projects`; the folder, its chats in the agents' stores and the index
//! entries stay, and the project returns when it is used again: `nav::opened`). Pinned
//! projects are `ui-state.json` `agentMode.pinnedProjects`. A project's key is the chat
//! index's folder key (a local path, or `<host label>:<path>`).
//!
//! Enter or a click starts a new chat in the project and returns to the chat (a remote
//! project: the host switch of `light::open_remote_project`). On hover, "New chat here" and
//! `···` (Open in Editor, Open in New Window, Pin / Unpin project, Remove from list). The
//! header's Add project offers "Open folder..." and "Connect to WSL, SSH or a container...".

use crate::icons::{self, Icon};
use crate::menu::MenuEntry;
use crate::theme::UiTheme;
use crate::workbench::{Focus, UI_SEMIBOLD, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

const ACTION: &str = "ferrum.agentMode.projectAction";
const ROW_H: f32 = 56.0;
const ROW_GAP: f32 = 6.0;

/// One row.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The chat index's folder key.
    pub key: String,
    pub name: String,
    pub parent: String,
    /// "WSL: Ubuntu", "SSH: box", "Container: web"; `None` on this machine.
    pub tag: Option<String>,
    pub chats: usize,
    /// Last activity (ms since the epoch; 0: only in the recent list).
    pub last_ms: i64,
    pub pinned: bool,
}

/// The page's state (`wb.am.pages.projects`).
#[derive(Default)]
pub struct ProjectsPage {
    pub rows: Vec<Project>,
    /// The keyboard row; `None`: the header's Add project button.
    focus: Option<usize>,
    hover: Option<(usize, Hit)>,
    add_hover: bool,
    scroll: f32,
    /// As painted.
    add: Rect,
    list: Rect,
    lines: Vec<(Rect, Rect, Rect)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Row,
    NewChat,
    More,
}

/// A remote recent key (`wsl+Ubuntu:/home/u/p`) in the chat index's form (`WSL: Ubuntu:/home/u/p`).
fn index_key_of_recent(k: &str) -> Option<String> {
    let (auth, path) = crate::trust::split_remote_key(k)?;
    let p = crate::host::launch::percent_decoded_path(path)?;
    Some(format!("{}:{}", crate::host::Authority::label_of_prefix(auth), p.display()))
}

/// The rows, built from the sources (see the module docs).
pub fn build(wb: &mut Workbench) -> Vec<Project> {
    let scratch_root = super::scratch::root().ok();
    let pinned = wb.am.nav.pinned_projects.clone();
    let ix = crate::agent::history::index(wb);
    let hidden = ix.hidden_projects.clone();
    let mut by_key: std::collections::BTreeMap<String, (usize, i64)> = Default::default();
    for e in ix.entries.iter().filter(|e| e.created_ms > 0 || e.updated_ms > 0) {
        let v = by_key.entry(e.folder.clone()).or_default();
        v.0 += 1;
        v.1 = v.1.max(e.updated_ms);
    }
    let mut keys: Vec<String> = by_key.keys().cloned().collect();
    // recent folders without chats keep their recent order after the others
    let mut recent: Vec<String> = wb.store.state.recent_folders.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let remote = wb.features.on(crate::features::Feature::Remote);
    recent.extend(wb.store.state.recent_remote_folders.iter().filter(|_| remote).filter_map(|k| index_key_of_recent(k)));
    for k in &recent {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    let mut rows: Vec<Project> = keys
        .into_iter()
        .filter(|k| !hidden.contains(k) && !super::nav::is_scratch_key(k, scratch_root.as_deref()))
        // Remote development off: remote projects are not offered.
        .filter(|k| remote || super::nav::split_key(k).0.is_none())
        .map(|k| {
            let (tag, path) = super::nav::split_key(&k);
            let trimmed = path.trim_end_matches(['/', '\\']);
            let parent = std::path::Path::new(trimmed).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let (chats, last_ms) = by_key.get(&k).copied().unwrap_or((0, 0));
            Project { name: super::nav::folder_name(&k), parent, tag: tag.map(str::to_string), chats, last_ms, pinned: pinned.contains(&k), key: k }
        })
        .collect();
    let order = |k: &str| recent.iter().position(|r| r == k).unwrap_or(usize::MAX);
    rows.sort_by(|a, b| {
        let pa = pinned.iter().position(|p| *p == a.key);
        let pb = pinned.iter().position(|p| *p == b.key);
        match (pa, pb) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.last_ms.cmp(&a.last_ms).then(order(&a.key).cmp(&order(&b.key))),
        }
    });
    rows
}

/// The page is shown: its rows are read now (the index is in memory; the recent lists are).
pub fn refresh(wb: &mut Workbench) {
    let rows = build(wb);
    let pg = &mut wb.am.pages.projects;
    if pg.focus.is_some_and(|i| i >= rows.len()) {
        pg.focus = rows.len().checked_sub(1);
    }
    pg.rows = rows;
}

/// When the page shows: the first row has the keyboard.
pub fn shown(wb: &mut Workbench) {
    refresh(wb);
    let pg = &mut wb.am.pages.projects;
    pg.focus = if pg.rows.is_empty() { None } else { Some(0) };
    pg.scroll = 0.0;
}

fn rect_json(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

/// The date of the last activity, as the chat list says it ("Today", "3 days ago"...).
fn when(wb: &mut Workbench, ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    crate::agent::history::when(wb, ms).1
}

/// Paint the page's body (below the 44 px header) and the header's Add project button left
/// of `back` (the header's "Back to chat").
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme, (head, back): (Rect, Rect), body: Rect, focused: bool) {
    let m = wb.m;
    if wb.am.pages.projects.rows.is_empty() && wb.am.pages.projects.lines.is_empty() {
        refresh(wb);
    }
    // header: Add project (secondary, 30 high)
    let al = cx.text().shape("Add project", FontId::UI, m.px(12.0), th.button_secondary_fg);
    let aw = al.width().ceil() + m.px(24.0);
    let add = Rect::new((back.x - m.px(8.0) - aw).round(), (head.y + (head.h - m.px(30.0)) * 0.5).round(), aw, m.px(30.0));
    let pg_focus = wb.am.pages.projects.focus;
    scene.fill_rounded(add, m.px(8.0), if wb.am.pages.projects.add_hover { th.button_secondary_hover_bg } else { th.button_secondary_bg });
    scene.draw_text_line(&al, Point::new(add.x + m.px(12.0), add.y), add.h);
    if focused && pg_focus.is_none() {
        crate::view_kit::focus_ring(scene, th, &m, add, m.px(8.0));
    }
    // the list
    let list = Rect::new(body.x, body.y + m.px(12.0), body.w, (body.h - m.px(12.0)).max(0.0));
    let rows = wb.am.pages.projects.rows.clone();
    let mut lines = Vec::with_capacity(rows.len());
    if rows.is_empty() {
        let l = crate::view_kit::ellipsize(cx, "No projects yet. Add one with Add project.", FontId::UI, m.ui, list.w, th.text_subtle);
        scene.draw_text_line(&l, Point::new((list.x + (list.w - l.width()) * 0.5).round(), list.y + m.px(12.0)), m.px(22.0));
    }
    let step = m.px(ROW_H + ROW_GAP);
    let total = rows.len() as f32 * step;
    let max = (total - list.h).max(0.0);
    let pg = &mut wb.am.pages.projects;
    // the keyboard row stays visible
    if let Some(i) = pg.focus {
        let top = i as f32 * step;
        if top < pg.scroll {
            pg.scroll = top;
        } else if top + m.px(ROW_H) > pg.scroll + list.h {
            pg.scroll = top + m.px(ROW_H) - list.h;
        }
    }
    pg.scroll = pg.scroll.clamp(0.0, max);
    let (scroll, hover) = (pg.scroll, pg.hover);
    scene.push_clip(list);
    for (i, p) in rows.iter().enumerate() {
        let r = Rect::new(list.x, list.y + i as f32 * step - scroll, list.w, m.px(ROW_H));
        if r.bottom() <= list.y || r.y >= list.bottom() {
            lines.push((r, Rect::ZERO, Rect::ZERO));
            continue;
        }
        let hovered = hover.is_some_and(|(h, _)| h == i);
        let kb = focused && pg_focus == Some(i);
        if hovered || kb {
            scene.fill_rounded(r, m.px(8.0), th.list_hover_bg);
        }
        if kb {
            scene.border(r, 1.0, m.px(8.0), th.list_focus_outline);
        }
        let pad = m.px(12.0);
        let more = Rect::new(r.right() - pad - m.px(22.0), r.y + ((r.h - m.px(22.0)) * 0.5).round(), m.px(22.0), m.px(22.0));
        let plus = Rect::new(more.x - m.px(6.0) - m.px(22.0), more.y, m.px(22.0), m.px(22.0));
        let show_buttons = hovered || kb;
        let line_h = m.px(22.0);
        let y1 = r.y + m.px(6.0);
        let y2 = y1 + line_h;
        // right column: "N chats" over the date, or the two buttons on hover
        let right_edge = if show_buttons { plus.x - m.px(8.0) } else { r.right() - pad };
        let mut text_right = right_edge;
        if !show_buttons {
            let chats = match p.chats {
                0 => String::new(),
                1 => "1 chat".to_string(),
                n => format!("{n} chats"),
            };
            let cl = cx.text().shape(&chats, FontId::UI, m.px(12.0), th.text_subtle);
            scene.draw_text_line(&cl, Point::new(right_edge - cl.width(), y1), line_h);
            let date = when(wb, p.last_ms);
            let dl = cx.text().shape(&date, FontId::UI, m.px(12.0), th.text_subtle);
            scene.draw_text_line(&dl, Point::new(right_edge - dl.width(), y2), line_h);
            text_right = right_edge - cl.width().max(dl.width()) - m.px(12.0);
        }
        // line 1: the name and the host tag
        let mut x = r.x + pad;
        let name_w = (text_right - x).max(0.0);
        let nl = crate::view_kit::ellipsize(cx, &p.name, UI_SEMIBOLD, m.ui, name_w, th.text_strong);
        scene.draw_text_line(&nl, Point::new(x, y1), line_h);
        x += nl.width() + m.px(8.0);
        if let Some(tag) = &p.tag {
            let tg = cx.text().shape(tag, FontId::UI, m.ui_small, th.fg);
            let tr = Rect::new(x, y1 + ((line_h - m.px(18.0)) * 0.5).round(), tg.width() + m.px(12.0), m.px(18.0));
            if tr.right() <= text_right {
                let bg = if tag.starts_with("WSL") { th.tag_success_bg } else { th.tag_info_bg };
                scene.fill_rounded(tr, m.px(4.0), bg);
                scene.draw_text_line(&tg, Point::new(tr.x + m.px(6.0), tr.y), tr.h);
                x = tr.right() + m.px(8.0);
            }
        }
        // a pinned project: the chat list's pin mark after the name (and tag)
        if p.pinned && x + m.px(12.0) <= text_right {
            super::nav::paint_pin(scene, Rect::new(x, y1 + ((line_h - m.px(12.0)) * 0.5).round(), m.px(12.0), m.px(12.0)), th.icon_subtle);
        }
        // line 2: the parent path, middle-elided
        let chars = ((text_right - r.x - pad) / m.px(6.5)).max(8.0) as usize;
        let pl = crate::view_kit::ellipsize(cx, &crate::pathfmt::middle(&p.parent, chars), FontId::UI, m.px(12.0), (text_right - r.x - pad).max(0.0), th.text_subtle);
        scene.draw_text_line(&pl, Point::new(r.x + pad, y2), line_h);
        if show_buttons {
            crate::view_kit::icon_button(scene, th, plus, hover == Some((i, Hit::NewChat)), |sc, rr, c| icons::draw(sc, Icon::Add, rr, c));
            crate::view_kit::icon_button(scene, th, more, hover == Some((i, Hit::More)), |sc, rr, c| icons::draw(sc, Icon::Ellipsis, rr, c));
        }
        lines.push((r, if show_buttons { plus } else { Rect::ZERO }, if show_buttons { more } else { Rect::ZERO }));
    }
    scene.pop_clip();
    let pg = &mut wb.am.pages.projects;
    pg.add = add;
    pg.list = list;
    pg.lines = lines;
}

fn hit(wb: &Workbench, pos: Point) -> Option<(usize, Hit)> {
    let pg = &wb.am.pages.projects;
    if !pg.list.contains(pos) {
        return None;
    }
    for (i, (r, plus, more)) in pg.lines.iter().enumerate() {
        if more.contains(pos) {
            return Some((i, Hit::More));
        }
        if plus.contains(pos) {
            return Some((i, Hit::NewChat));
        }
        if r.contains(pos) {
            return Some((i, Hit::Row));
        }
    }
    None
}

/// Where the + of the row of project `key` is (its row when the + is not painted); `None`: the Projects
/// page is not what is on screen.
pub(crate) fn new_chat_rect(wb: &Workbench, key: &str) -> Option<Rect> {
    if super::pages::page(wb) != super::pages::AgentPage::Projects {
        return None;
    }
    let pg = &wb.am.pages.projects;
    let i = pg.rows.iter().position(|p| p.key == key)?;
    let (row, plus, _) = pg.lines.get(i)?;
    Some(if plus.w > 0.0 { *plus } else { *row }).filter(|r| r.w > 0.0)
}

/// The tooltip of a project row's "+" and "..." buttons under `pos`.
pub fn tooltip_at(wb: &Workbench, pos: Point) -> Option<(Rect, String)> {
    if super::pages::page(wb) != super::pages::AgentPage::Projects {
        return None;
    }
    let (i, h) = hit(wb, pos)?;
    let pg = &wb.am.pages.projects;
    let (_, plus, more) = pg.lines.get(i)?;
    match h {
        Hit::NewChat => Some((*plus, format!("New chat in {}", pg.rows.get(i)?.name))),
        Hit::More => Some((*more, "More Actions...".to_string())),
        Hit::Row => None,
    }
}

/// Pointer events over the page body. True when used.
pub fn pointer(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    match ev {
        Event::MouseMove { pos, .. } => {
            let h = hit(wb, *pos);
            let a = wb.am.pages.projects.add.contains(*pos);
            let pg = &mut wb.am.pages.projects;
            if h != pg.hover || a != pg.add_hover {
                pg.hover = h;
                pg.add_hover = a;
                cx.request_redraw();
            }
            false
        }
        Event::MouseDown { pos, button: MouseButton::Left, .. } => {
            if wb.am.pages.projects.add.contains(*pos) {
                add_menu(wb, Point::new(wb.am.pages.projects.add.x, wb.am.pages.projects.add.bottom()));
                return true;
            }
            match hit(wb, *pos) {
                Some((i, Hit::More)) => {
                    wb.am.pages.projects.focus = Some(i);
                    row_menu(wb, *pos, i);
                    true
                }
                Some((i, Hit::NewChat | Hit::Row)) => {
                    wb.am.pages.projects.focus = Some(i);
                    activate(wb, cx, i, false);
                    true
                }
                None => false,
            }
        }
        Event::MouseDown { pos, button: MouseButton::Right, .. } => match hit(wb, *pos) {
            Some((i, _)) => {
                wb.am.pages.projects.focus = Some(i);
                row_menu(wb, *pos, i);
                true
            }
            None => false,
        },
        Event::Scroll { delta, .. } => {
            wb.am.pages.projects.scroll += delta.y;
            cx.request_redraw();
            true
        }
        _ => false,
    }
}

/// A key while the page has the keyboard. True when used (Escape is not: the page closes).
pub fn key(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Event::KeyDown { key, mods, .. } = ev else { return false };
    let n = wb.am.pages.projects.rows.len();
    let pg = &mut wb.am.pages.projects;
    match key {
        Key::Down if n > 0 => pg.focus = Some(pg.focus.map_or(0, |i| (i + 1).min(n - 1))),
        Key::Up => pg.focus = pg.focus.and_then(|i| i.checked_sub(1)),
        Key::Home if n > 0 => pg.focus = Some(0),
        Key::End if n > 0 => pg.focus = Some(n - 1),
        Key::Tab => pg.focus = if pg.focus.is_none() && n > 0 { Some(0) } else { None },
        Key::Enter | Key::Space => match pg.focus {
            Some(i) => activate(wb, cx, i, true),
            None => {
                let a = wb.am.pages.projects.add;
                add_menu(wb, Point::new(a.x, a.bottom()));
            }
        },
        Key::F(10) if mods.shift => {
            if let Some(i) = pg.focus {
                let r = pg.lines.get(i).map(|l| l.0).unwrap_or_default();
                row_menu(wb, Point::new(r.x + r.w * 0.5, r.bottom()), i);
            }
        }
        Key::ContextMenu => {
            if let Some(i) = pg.focus {
                let r = pg.lines.get(i).map(|l| l.0).unwrap_or_default();
                row_menu(wb, Point::new(r.x + r.w * 0.5, r.bottom()), i);
            }
        }
        _ => return false,
    }
    cx.request_redraw();
    true
}

fn add_menu(wb: &mut Workbench, pos: Point) {
    let mut entries = vec![MenuEntry::with_args("Open folder...", ACTION, json!({"do": "openFolder"}))];
    // (The remote menu command is core: with Remote off the entry would do nothing.)
    if wb.features.on(crate::features::Feature::Remote) {
        entries.push(MenuEntry::with_args("Connect to WSL, SSH or a container...", ACTION, json!({"do": "connect"})));
    }
    wb.open_context_menu(pos, entries);
}

fn row_menu(wb: &mut Workbench, pos: Point, i: usize) {
    let Some(p) = wb.am.pages.projects.rows.get(i).cloned() else { return };
    let a = |what: &str| json!({"do": what, "key": p.key});
    let entries = vec![
        MenuEntry::with_args("Open in Editor", ACTION, a("openInEditor")),
        MenuEntry::with_args("Open in New Window", ACTION, a("newWindow")),
        MenuEntry::with_args(if p.pinned { "Unpin Project" } else { "Pin Project" }, ACTION, a(if p.pinned { "unpin" } else { "pin" })),
        MenuEntry::with_args("Remove from List", ACTION, a("remove")),
    ];
    wb.open_context_menu(pos, entries);
}

/// Enter / a click: a new chat in the project, back on the chat page.
///
/// For the project this window is in, the agent menu opens at the row's + and nothing starts until a
/// row is picked (the page closes with the pick).
fn activate(wb: &mut Workbench, cx: &mut Cx, i: usize, keyboard: bool) {
    let Some(p) = wb.am.pages.projects.rows.get(i).cloned() else { return };
    if super::nav::menu_here(wb, &p.key) {
        let at = new_chat_rect(wb, &p.key).map(|r| (crate::agent::menu::Control::ProjectsRow(p.key.clone()), r));
        if at.is_some() {
            crate::agent::menu::open_agent_menu(wb, cx, at, keyboard);
            return;
        }
    }
    action(wb, cx, &json!({"do": "newChat", "key": p.key}));
}

/// `ferrum.agentMode.projectAction {"do", "key"}` (the page's rows, menus and tests).
pub fn action(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let key = s("key");
    match s("do").as_str() {
        "newChat" => {
            super::pages::close(wb, cx);
            super::nav::new_chat_in(wb, cx, &key, None, true);
        }
        "openInEditor" => {
            let here = crate::agent::history::folder(wb).map(|(k, _)| k);
            super::pages::close(wb, cx);
            if here.as_deref() == Some(key.as_str()) {
                super::open_in_editor(wb, cx, None);
            } else {
                // the project opens (light, a new chat), then the editor
                super::nav::new_chat_in(wb, cx, &key, None, true);
                let now = crate::agent::history::folder(wb).map(|(k, _)| k);
                if now.as_deref() == Some(key.as_str()) {
                    super::open_in_editor(wb, cx, None);
                }
            }
        }
        "newWindow" => match super::nav::window_args(wb, &key) {
            Some(args) => super::nav::spawn_window(wb, args),
            None => wb.notify(crate::notify::Level::Info, &format!("{} cannot be opened from here.", super::nav::folder_name(&key))),
        },
        "pin" | "unpin" => {
            let pin = s("do") == "pin";
            let nav = &mut wb.am.nav;
            nav.pinned_projects.retain(|k| *k != key);
            if pin {
                nav.pinned_projects.push(key);
            }
            super::nav::save_state(wb);
            refresh(wb);
        }
        "remove" => {
            crate::agent::history::index(wb).hide_project(&key, true);
            crate::agent::history::save(wb);
            refresh(wb);
        }
        "openFolder" => {
            wb.run_command(cx, "workbench.action.files.openFolder", &Value::Null);
        }
        "connect" => {
            wb.run_command(cx, "workbench.action.remote.showMenu", &Value::Null);
        }
        _ => {}
    }
    cx.request_redraw();
}

pub fn register(wb: &mut Workbench) {
    wb.commands.register(crate::commands::Command::new(ACTION, "Project Action", action).hidden());
}

/// The keyboard is on the page (for `when` clauses nothing extra: no text input).
pub fn has_focus(wb: &Workbench) -> bool {
    wb.focus == Focus::Aux && super::pages::page(wb) == super::pages::AgentPage::Projects
}

/// dump-state `/agentMode/projects`.
pub fn dump(wb: &mut Workbench) -> Value {
    if wb.mode != super::WindowMode::Agent {
        return Value::Null;
    }
    let rows = build(wb);
    let pg = &wb.am.pages.projects;
    let shown = super::pages::page(wb) == super::pages::AgentPage::Projects;
    json!({
        "rows": rows.iter().enumerate().map(|(i, p)| {
            let painted = if shown { pg.lines.get(i) } else { None };
            json!({
                "key": p.key, "name": p.name, "parent": p.parent, "tag": p.tag, "chats": p.chats, "lastMs": p.last_ms, "pinned": p.pinned,
                "rect": painted.map(|l| rect_json(l.0)), "newChat": painted.filter(|l| l.1.w > 0.0).map(|l| rect_json(l.1)), "more": painted.filter(|l| l.2.w > 0.0).map(|l| rect_json(l.2)),
                "focused": shown && pg.focus == Some(i),
            })
        }).collect::<Vec<_>>(),
        "add": shown.then(|| rect_json(pg.add)),
        "addFocused": shown && pg.focus.is_none(),
    })
}
