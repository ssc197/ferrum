//! The History tab of the IDE chat panel:
//! the folder's past chats listed IN the panel under the header, where the user clicked,
//! instead of the Quick Pick at the top of the window.
//!
//! * **Data.** The same model as Agent Mode's chat list: the rows are Ferrum's index merged
//!   with the agents' own stores (`history::start_tab` gathers those on background threads,
//!   as the pick does) and `agent_mode::nav::build` searches and groups them (by project or
//!   by day). Nothing here reads a file; nothing runs while the tab idles.
//! * **Look.** A search field, a "By project / By day" toggle at its right, then the rows of
//!   Agent Mode's list (30 px, headers 28 px): the agent's colour square, the one-line
//!   title, the relative time at the right. Only the rows in view are laid out and painted.
//! * **Agent filter.** A button left of the toggle ("All agents", or the chosen agent's mark and
//!   name) opens an anchored dropdown at itself (`dropdown::open_marked`) with every agent that has
//!   a chat in the list, each with its mark. The choice is kept in `ui-state.json`
//!   (`agentMode.historyAgentFilter`) and cleared at build when that agent has no chat left. The
//!   palette's "Filter History by Agent..." is the Quick Pick route.
//! * **Keys.** The search field has the focus; Up / Down / PageUp / PageDown (and Home / End
//!   when the field is empty or the list has the focus) move the selected row, Enter opens
//!   it, Escape clears the text and then leaves. Tab and Shift+Tab go search field, list,
//!   header buttons (the chat view's own focus ring), and round.
//! * **Time.** "2 h ago" is computed at paint from the clock; no timer keeps it fresh.
//!
//! The command palette and the key binding of "Show Chats..." still open the Quick Pick.

use std::collections::BTreeSet;

use ferrum_agent::history::{CLAUDE, CODEX, Listing, Summary};
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

use crate::agent_mode::nav::{self, GroupBy, HEADER_H, Item, ROW_H, Row, Section};
use crate::icons::{self, Icon};
use crate::mark::Mark;
use crate::menu::MenuEntry;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;

/// The context menu's command (hidden): `do` is "rename" or "delete", the chat is named by
/// its agent, id and title.
pub const ACTION: &str = "agent.historyTab.action";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hover {
    Group(usize),
    Filter,
    Header(usize),
    Row(usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
struct Built {
    version: u64,
    sources: u64,
    group_by: GroupBy,
    query: String,
    collapsed: BTreeSet<String>,
    day: i64,
    key: String,
    /// What the settings name the agents (the marks' names and icons).
    marks: u64,
    agent_filter: Option<String>,
}

#[derive(Default)]
struct Geo {
    search: Rect,
    /// The agent filter's button, and the square of its mark.
    filter: Rect,
    filter_mark: Rect,
    toggle: [Rect; 2],
    list: Rect,
    /// The painted lines (items in view) and their rects.
    lines: Vec<(Item, Rect)>,
}

/// Where the keyboard is inside the tab: the search field or the list (Tab moves on to the
/// header buttons, which the chat view focuses).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zone {
    Search,
    List,
}

/// A title being edited in its row (the row menu's Rename).
struct Rename {
    agent: String,
    id: String,
    input: TextInput,
    rect: Rect,
}

pub struct Tab {
    pub search: TextInput,
    zone: Zone,
    renaming: Option<Rename>,
    /// The chats whose title is empty (listed as "(untitled chat)"): Rename starts empty.
    untitled: BTreeSet<(String, String)>,
    group_by: GroupBy,
    /// The agent whose chats alone are listed (remembered in `ui-state.json`); `None`: every agent.
    agent_filter: Option<String>,
    /// The filter in effect for the list as built: `agent_filter`, or `None` for a list that does not
    /// hold its agent's chats while that agent's own store has not answered in full (the choice stays, in memory and in `ui-state.json`).
    shown_filter: Option<String>,
    collapsed: BTreeSet<String>,
    sections: Vec<Section>,
    items: Vec<Item>,
    /// Every agent that has a chat in the folder's list (before the filter), with its mark: the
    /// filter's choices, built with the list and never per paint.
    options: Vec<(String, Mark)>,
    /// The filter's mark and name for the button (the chosen agent's), built with the list.
    filter_mark: Option<Mark>,
    /// `mark::label` of `filter_mark`, built with it (never per paint).
    filter_label: Option<String>,
    built: Option<Built>,
    /// The selected row (an index into `items`, always a row).
    selected: Option<usize>,
    /// The selection is placed on the chat on screen (else the first row) at the next build.
    place: bool,
    scroll: f32,
    hover: Option<Hover>,
    geo: Geo,
    rect: Rect,
    /// `Workbench::frame_count` of the last paint of the tab (the tab stays open under a view
    /// that does not paint it: its rects are then not on screen).
    painted_frame: u64,
    sources: Vec<Listing>,
    /// Whether Claude Code's and Codex's own stores answered the last gather in full (asked, and no
    /// error); `None`: no gather for this folder yet.
    answered: Option<[bool; 2]>,
    sources_version: u64,
    closed: bool,
    /// What the last paint drew (dump-state).
    painted: Value,
    pub painted_rows: usize,
}

impl Tab {
    fn new(group_by: GroupBy, agent_filter: Option<String>) -> Tab {
        Tab {
            search: TextInput::new().with_placeholder("Search chats\u{2026}"),
            zone: Zone::Search,
            renaming: None,
            untitled: BTreeSet::new(),
            group_by,
            agent_filter,
            shown_filter: None,
            collapsed: BTreeSet::new(),
            sections: Vec::new(),
            items: Vec::new(),
            options: Vec::new(),
            filter_mark: None,
            filter_label: None,
            built: None,
            selected: None,
            place: true,
            scroll: 0.0,
            hover: None,
            geo: Geo::default(),
            rect: Rect::ZERO,
            painted_frame: 0,
            sources: Vec::new(),
            answered: None,
            sources_version: 0,
            closed: false,
            painted: Value::Null,
            painted_rows: 0,
        }
    }

    /// The agents' own listings arrived (`history::gather_done`); `answered`: whether Claude Code's
    /// and Codex's stores answered in full.
    pub fn set_sources(&mut self, s: Vec<Listing>, answered: [bool; 2]) {
        self.sources = s;
        self.answered = Some(answered);
        self.sources_version += 1;
    }
}

/// The header's History tab was clicked: show the list in the panel.
pub fn open(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(why) = super::unavailable_reason(wb) {
        wb.notify(crate::notify::Level::Info, &why);
        return;
    }
    // the History tab takes the body: an open add form closes (nothing written)
    super::termchat::form::close(wb);
    if wb.agent.history.tab.is_none() {
        wb.agent.history.tab = Some(Tab::new(wb.am.nav.tab_group_by, wb.am.nav.history_agent_filter.clone()));
    }
    super::history::start_tab(wb, cx);
    super::open_chat(wb, cx);
    cx.request_redraw();
}

/// Back to the chat (the Chat tab, Escape, a chosen row, New Chat).
pub fn close(wb: &mut Workbench) {
    if wb.agent.history.tab.take().is_some() {
        wb.agent.focus_input = true;
    }
}

/// Tab / Shift+Tab inside the tab: search field to list and back. False when the key leaves
/// the tab (the list's Tab, the search field's Shift+Tab): the chat view then focuses a header
/// button.
pub fn tab_move(wb: &mut Workbench, shift: bool) -> bool {
    let Some(t) = wb.agent.history.tab.as_mut() else { return false };
    if t.renaming.is_some() {
        return true;
    }
    match (t.zone, shift) {
        (Zone::Search, false) => t.zone = Zone::List,
        (Zone::List, true) => t.zone = Zone::Search,
        _ => return false,
    }
    true
}

/// Back from the header buttons: Tab past the last one lands in the search field, Shift+Tab
/// before the first in the list.
pub fn enter_from_buttons(wb: &mut Workbench, from_end: bool) {
    if let Some(t) = wb.agent.history.tab.as_mut() {
        t.zone = if from_end { Zone::Search } else { Zone::List };
    }
}

pub fn is_open(wb: &Workbench) -> bool {
    wb.agent.history.tab.is_some()
}

// ---------------------------------------------------------------------------- model

fn summary(r: &Row) -> Summary {
    Summary { agent: r.agent.clone(), agent_name: r.agent_name.clone(), id: r.id.clone(), title: r.title.clone(), created_ms: 0, updated_ms: r.updated_ms, messages: r.messages }
}

fn current_ids(wb: &Workbench) -> Option<(String, String)> {
    super::history::current(wb)
}

fn rebuild(wb: &mut Workbench, t: &mut Tab) {
    let Some((key, _)) = super::history::folder(wb) else {
        t.sections.clear();
        t.items.clear();
        return;
    };
    let _ = super::history::index(wb);
    // The agents' listings were gathered for one folder and `Index::merge` trusts them as the
    // folder's own (it filters only Ferrum's entries): another folder's listings are dropped.
    if t.built.as_ref().is_some_and(|b| b.key != key) {
        t.sources.clear();
        // no gather for this folder yet: nothing is known of its stores
        t.answered = None;
        t.sources_version += 1;
    }
    let mut want = Built { version: wb.agent.history.version, sources: t.sources_version, group_by: t.group_by, query: t.search.text().to_string(), collapsed: t.collapsed.clone(), day: nav::day_now(wb), key: key.clone(), marks: nav::marks_signature(wb), agent_filter: t.agent_filter.clone() };
    if t.built.as_ref() == Some(&want) {
        return;
    }
    // a terminal chat of this window that was not renamed shows its program's title of
    // now (through `title_text`; written to the index on exit)
    let live = super::termchat::live_titles(wb);
    let ix = super::history::index(wb);
    let renamed: BTreeSet<(String, String)> = ix.entries.iter().filter(|e| e.folder == key && e.renamed.is_some()).map(|e| (e.agent.clone(), e.id.clone())).collect();
    let mut listed = ix.merge(&key, &t.sources);
    for s in listed.iter_mut().filter(|s| !renamed.contains(&(s.agent.clone(), s.id.clone()))) {
        if let Some((_, _, title)) = live.iter().find(|(a, i, _)| *a == s.agent && *i == s.id) {
            s.title = title.clone();
        }
    }
    t.untitled = listed.iter().filter(|s| s.title.is_empty()).map(|s| (s.agent.clone(), s.id.clone())).collect();
    let configured = nav::configured_agents(wb);
    let mut rows: Vec<Row> = listed
        .into_iter()
        .map(|s| Row {
            folder: key.clone(),
            mark: nav::mark_in(&configured, &s.agent, s.agent_name.as_deref()),
            agent: s.agent,
            agent_name: s.agent_name,
            id: s.id,
            title: ferrum_agent::policy::reveal(if s.title.is_empty() { "(untitled chat)" } else { &s.title }),
            pinned: false,
            updated_ms: s.updated_ms,
            messages: s.messages,
            highlights: Vec::new(),
        })
        .collect();
    // the agents the filter offers: every agent with a chat in the list, whatever the search says
    let mut options = options_of(&configured, &rows);
    // A filter whose agent has no chat in the list (once the agents' own stores have answered: their
    // chats are not in the list before) is not in effect for this list. It is forgotten (in memory, and
    // in `ui-state.json` with the next write; never from the paint) only when a gather for this folder
    // showed it: that agent's own store answered in full (Claude Code's and Codex's: asked, no error;
    // any other agent's chats are Ferrum's own index). A store that was not asked, failed, or a folder
    // switch with no gather yet keeps the choice.
    t.shown_filter = t.agent_filter.clone();
    if let Some(f) = t.agent_filter.clone()
        && t.sources_version > 0
        && !options.iter().any(|(a, _)| *a == f)
    {
        t.shown_filter = None;
        let store_answered = t.answered.is_some_and(|[claude, codex]| match f.as_str() {
            CLAUDE => claude,
            CODEX => codex,
            _ => true,
        });
        if store_answered {
            t.agent_filter = None;
            wb.am.nav.history_agent_filter = None;
            want.agent_filter = None;
        }
    }
    t.filter_mark = t.shown_filter.as_ref().map(|f| options.iter().find(|(a, _)| a == f).map_or_else(|| nav::mark_in(&configured, f, None), |(_, m)| m.clone()));
    t.filter_label = t.filter_mark.as_ref().map(crate::mark::label);
    if let Some(f) = &t.shown_filter {
        rows.retain(|r| r.agent == *f);
    }
    let (sections, items) = nav::build(wb, rows, want.group_by, &want.query, &want.collapsed);
    std::mem::swap(&mut t.options, &mut options);
    // the selection follows its chat
    let keep = t.selected.and_then(|i| t.items.get(i)).and_then(|it| row_of(&t.sections, *it)).map(|r| (r.agent.clone(), r.id.clone()));
    t.sections = sections;
    t.items = items;
    t.selected = keep.and_then(|(a, i)| t.items.iter().position(|it| row_of(&t.sections, *it).is_some_and(|r| r.agent == a && r.id == i)));
    if t.place || (t.selected.is_none() && !t.items.is_empty()) {
        let cur = current_ids(wb).filter(|_| want.query.trim().is_empty());
        t.selected = cur.and_then(|(a, i)| t.items.iter().position(|it| row_of(&t.sections, *it).is_some_and(|r| r.agent == a && r.id == i))).or_else(|| first_row(&t.items));
        if t.place && !t.items.is_empty() {
            t.place = false;
            // the chat on screen is in view
            if let Some(i) = t.selected {
                t.scroll = (item_top(wb, t, i) - wb.m.px(ROW_H) * 2.0).max(0.0);
            }
        }
    }
    t.built = Some(want);
}

/// The filter's choices: each agent that has a row, with its mark (the newest stored name of its
/// chats names an agent the settings no longer have); Claude Code and Codex first, then by name.
fn options_of(configured: &[(String, String, Option<char>)], rows: &[Row]) -> Vec<(String, Mark)> {
    let mut out: Vec<(String, Mark)> = Vec::new();
    for r in rows {
        if !out.iter().any(|(a, _)| *a == r.agent) {
            let newest = rows.iter().filter(|x| x.agent == r.agent && x.agent_name.is_some()).max_by_key(|x| x.updated_ms).and_then(|x| x.agent_name.as_deref());
            out.push((r.agent.clone(), nav::mark_in(configured, &r.agent, newest)));
        }
    }
    let rank = |a: &str| match a {
        CLAUDE => 0,
        CODEX => 1,
        _ => 2,
    };
    out.sort_by_cached_key(|(a, m)| (rank(a), crate::mark::label(m).to_lowercase(), a.clone()));
    out
}

/// What the empty list says: under a search "No chats match", under a filter "No chats of <name>."
/// (its agent's chats are not listed yet), else "No chats yet". `None`: the list has rows.
fn empty_text(empty: bool, no_query: bool, filter: Option<&str>) -> Option<String> {
    if !empty {
        return None;
    }
    Some(match (no_query, filter) {
        (false, _) => "No chats match".to_string(),
        (true, Some(name)) => format!("No chats of {name}."),
        (true, None) => "No chats yet".to_string(),
    })
}

fn row_of(sections: &[Section], it: Item) -> Option<&Row> {
    match it {
        Item::Row(si, ri) => sections.get(si).and_then(|s| s.rows.get(ri)),
        Item::Header(_) => None,
    }
}

fn first_row(items: &[Item]) -> Option<usize> {
    items.iter().position(|i| matches!(i, Item::Row(..)))
}

fn item_h(wb: &Workbench, it: Item) -> f32 {
    match it {
        Item::Header(_) => wb.m.px(HEADER_H),
        Item::Row(..) => wb.m.px(ROW_H),
    }
}

fn item_top(wb: &Workbench, t: &Tab, i: usize) -> f32 {
    t.items.iter().take(i).map(|it| item_h(wb, *it)).sum()
}

fn content_h(wb: &Workbench, t: &Tab) -> f32 {
    t.items.iter().map(|it| item_h(wb, *it)).sum()
}

/// "now", "5 min ago", "2 h ago", "3 d ago", "2 w ago", "4 mo ago", "1 y ago".
pub(crate) fn relative(now_ms: i64, ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let s = ((now_ms - ms) / 1000).max(0);
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86_399 => format!("{} h ago", s / 3600),
        86_400..=604_799 => format!("{} d ago", s / 86_400),
        604_800..=2_591_999 => format!("{} w ago", s / 604_800),
        2_592_000..=31_535_999 => format!("{} mo ago", s / 2_592_000),
        _ => format!("{} y ago", s / 31_536_000),
    }
}

// ---------------------------------------------------------------------------- paint

/// Paint the tab in `rect` (the chat's content under its header).
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
    let Some(mut t) = wb.agent.history.tab.take() else { return };
    paint_tab(wb, &mut t, scene, cx, rect, focused);
    if !t.closed {
        wb.agent.history.tab = Some(t);
    }
}

fn paint_tab(wb: &mut Workbench, t: &mut Tab, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
    rebuild(wb, t);
    let th = wb.theme.clone();
    let m = wb.m;
    t.rect = rect;
    t.painted_frame = wb.frame_count;
    let pad = m.px(12.0);
    // search field, then the grouping toggle at the right
    let search = Rect::new(rect.x + pad, rect.y + m.px(8.0), (rect.w - pad * 2.0).max(0.0), m.px(32.0));
    let mut style = crate::view_kit::input_style(&th, &m);
    style.radius = m.px(8.0);
    style.padding = m.px(28.0);
    t.search.style = style;
    // While a title is being renamed only its edit field shows the focus (not the search field or a row).
    let renaming = t.renaming.is_some();
    t.search.set_focused(focused && t.zone == Zone::Search && !renaming);
    t.search.paint(scene, cx, search);
    let ssz = m.px(13.0);
    icons::draw(scene, Icon::Search, Rect::new(search.x + m.px(9.0), search.y + ((search.h - ssz) * 0.5).round(), ssz, ssz), th.icon_subtle);
    // what the marks sit on: the chat panel (the editor's colour in Agent Mode, the side bar's in the IDE)
    let bgs = crate::mark::list_backgrounds(&th, panel_bg(wb, &th));
    let row_y = search.bottom() + m.px(6.0);
    let toggle_h = m.px(24.0);
    let labels = ["By project", "By day"];
    let which = [GroupBy::Project, GroupBy::Day];
    let shaped: Vec<_> = labels.iter().zip(which).map(|(l, g)| cx.text().shape(l, FontId::UI, m.ui_small, if g == t.group_by { th.text_strong } else { th.desc_fg })).collect();
    let dot = cx.text().shape("\u{00b7}", FontId::UI, m.ui_small, th.text_subtle);
    let seg_pad = m.px(6.0);
    let w1 = shaped[0].width() + seg_pad * 2.0;
    let w0 = shaped[1].width() + seg_pad * 2.0;
    let total = w1 + dot.width() + w0;
    let x0 = (search.right() - total).round();
    let t0 = Rect::new(x0, row_y, w1, toggle_h);
    let t1 = Rect::new(x0 + w1 + dot.width(), row_y, w0, toggle_h);
    for (i, r) in [t0, t1].into_iter().enumerate() {
        if t.hover == Some(Hover::Group(i)) {
            scene.fill_rounded(r, m.px(6.0), th.list_hover_bg);
        }
        scene.draw_text_line(&shaped[i], Point::new(r.x + seg_pad, r.y), r.h);
    }
    scene.draw_text_line(&dot, Point::new(x0 + w1, row_y), toggle_h);
    // the agent filter, left of the toggle: "All agents", or the chosen agent's mark and name, and a chevron
    let filter = paint_filter(wb, t, scene, cx, Rect::new(search.x, row_y, (x0 - m.px(8.0) - search.x).max(0.0), toggle_h), &bgs);
    let list_top = row_y + toggle_h + m.px(4.0);
    let list = Rect::new(rect.x + m.px(8.0), list_top, (rect.w - m.px(16.0)).max(0.0), (rect.bottom() - list_top).max(0.0));
    t.geo = Geo { search, filter: filter.0, filter_mark: filter.1, toggle: [t0, t1], list, lines: Vec::new() };

    let total_h = content_h(wb, t);
    let max = (total_h - list.h).max(0.0);
    t.scroll = t.scroll.clamp(0.0, max);
    let scroll = t.scroll;
    let bar = total_h > list.h;
    let row_w = list.w - if bar { m.px(6.0) } else { 0.0 };
    let cur = current_ids(wb);
    let now = super::history::grouping_now_ms();
    let mut painted_rows = Vec::new();
    let mut painted_headers = Vec::new();
    let mut count = 0;
    let mut row_outlines = 0;
    let empty_text = empty_text(t.items.is_empty(), t.search.text().trim().is_empty(), t.filter_label.as_deref());
    if let Some(text) = &empty_text {
        let l = crate::view_kit::ellipsize(cx, text, FontId::UI, m.ui, list.w - m.px(20.0), th.text_subtle);
        scene.draw_text_line(&l, Point::new((list.x + (list.w - l.width()) * 0.5).round(), list.y + m.px(12.0)), m.px(22.0));
    }
    scene.push_clip(list);
    let mut y = list.y - scroll;
    for i in 0..t.items.len() {
        let it = t.items[i];
        let h = item_h(wb, it);
        let top = y;
        y += h;
        if top + h <= list.y {
            continue;
        }
        if top >= list.bottom() {
            break;
        }
        let rr = Rect::new(list.x, top, row_w, h);
        match it {
            Item::Header(si) => {
                let s = &t.sections[si];
                let mut x = rr.x + m.px(10.0);
                if s.folder.is_some() {
                    let c = m.px(8.0);
                    icons::draw(scene, if s.collapsed { Icon::ChevronRight } else { Icon::ChevronDown }, Rect::new(x, rr.y + ((h - c) * 0.5).round(), c, c), th.icon_subtle);
                    x += c + m.px(6.0);
                }
                let tl = cx.text().shape(&s.title, crate::workbench::UI_SEMIBOLD, m.ui_small, th.desc_fg);
                scene.draw_text_line(&tl, Point::new(x, rr.y), h);
                painted_headers.push(json!({"title": s.title, "rect": rj(rr)}));
                t.geo.lines.push((it, rr));
            }
            Item::Row(si, ri) => {
                count += 1;
                let row = &t.sections[si].rows[ri];
                let on_screen = cur.as_ref().is_some_and(|(a, id)| *a == row.agent && *id == row.id);
                let hovered = t.hover == Some(Hover::Row(si, ri));
                let selected = t.selected == Some(i);
                if on_screen {
                    scene.fill_rounded(rr, m.px(6.0), if focused { th.list_active_bg } else { th.list_inactive_bg });
                } else if hovered {
                    scene.fill_rounded(rr, m.px(6.0), th.list_hover_bg);
                }
                if selected && focused && !renaming {
                    scene.border(rr, 1.0, m.px(6.0), th.list_focus_outline);
                    row_outlines += 1;
                }
                let mr = nav::mark_rect(&m, rr);
                let tx = mr.right() + m.px(8.0);
                let time = relative(now, row.updated_ms);
                let tl = cx.text().shape(&time, FontId::UI, m.ui_small, th.text_subtle);
                let mut time_x = (rr.right() - m.px(10.0) - tl.width()).round();
                // the state slot of a terminal chat, left of the time: the Brass dot while it
                // waits, the grey dot while its program reports working, "ended" after its exit
                let term_state = super::termchat::is_terminal(&row.agent).then(|| super::termchat::row_state(wb, &row.agent, &row.id)).flatten();
                if let Some(ts) = term_state {
                    let d = m.px(6.0);
                    match ts {
                        "waiting" | "running" => {
                            time_x -= d + m.px(8.0);
                            let dot = Rect::new(time_x + tl.width() + m.px(8.0), rr.y + ((h - d) * 0.5).round(), d, d);
                            scene.fill_rounded(dot, d * 0.5, if ts == "waiting" { th.state_warning } else { th.desc_fg });
                        }
                        _ => {
                            let l = cx.text().shape("ended", FontId::UI, m.ui_small, th.text_subtle);
                            time_x -= l.width() + m.px(8.0);
                            scene.draw_text_line(&l, Point::new(time_x + tl.width() + m.px(8.0), rr.y), h);
                        }
                    }
                }
                let fg = if on_screen { th.text_strong } else { th.sidebar_fg };
                let tw = (time_x - m.px(8.0) - tx).max(0.0);
                let title = if row.highlights.is_empty() {
                    crate::view_kit::ellipsize(cx, &row.title, FontId::UI, m.ui, tw, fg)
                } else {
                    crate::quick_input::shape_highlighted(cx, &row.title, &row.highlights, m.ui, fg, th.list_highlight_fg)
                };
                if let Some(rn) = t.renaming.as_mut().filter(|rn| rn.agent == row.agent && rn.id == row.id) {
                    // the title is an edit field in its row (no time while editing)
                    let er = Rect::new(tx - m.px(6.0), rr.y + m.px(3.0), (rr.right() - m.px(6.0) - (tx - m.px(6.0))).max(0.0), h - m.px(6.0));
                    let mut st = crate::view_kit::input_style(&th, &m);
                    st.radius = m.px(6.0);
                    st.padding = m.px(6.0);
                    rn.input.style = st;
                    rn.input.set_focused(true);
                    rn.input.paint(scene, cx, er);
                    rn.rect = er;
                } else {
                    scene.push_clip(Rect::new(tx, rr.y, tw, h));
                    scene.draw_text_line(&title, Point::new(tx, rr.y), h);
                    scene.pop_clip();
                    scene.draw_text_line(&tl, Point::new(time_x, rr.y), h);
                }
                // the agent's mark, after the title and the state slot; a logo is never dimmed
                crate::mark::paint_on(scene, cx, &th, &m, mr, &row.mark, &row.agent, &bgs);
                painted_rows.push(json!({"title": row.title, "time": time, "agent": row.agent, "id": row.id, "rect": rj(rr), "current": on_screen, "selected": selected, "hover": hovered, "state": term_state}));
                t.geo.lines.push((it, rr));
            }
        }
    }
    scene.pop_clip();
    if bar {
        let track = Rect::new(list.right() - m.px(6.0), list.y, m.px(6.0), list.h);
        let th_h = (list.h * list.h / total_h).max(m.px(20.0));
        let ty = track.y + (track.h - th_h) * (scroll / max.max(1.0));
        scene.fill_rounded(Rect::new(track.x + m.px(1.0), ty, m.px(4.0), th_h), m.px(2.0), th.slider);
    }
    t.painted_rows = count;
    t.painted = json!({
        "rect": rj(rect),
        "search": {"rect": rj(search), "text": t.search.text(), "focused": t.search.is_focused(), "placeholder": "Search chats\u{2026}"},
        // the boxes that look focused at once: the search field, a row outline, the rename field
        "focusBoxes": {"search": t.search.is_focused(), "rowOutlines": row_outlines, "rename": t.renaming.is_some()},
        "groupBy": t.group_by.name(),
        "zone": if t.zone == Zone::Search { "search" } else { "list" },
        "rename": t.renaming.as_ref().map(|r| json!({"agent": r.agent, "id": r.id, "text": r.input.text(), "rect": rj(r.rect), "placeholder": "Chat title"})),
        "toggle": [
            {"label": "By project", "rect": rj(t0), "active": t.group_by == GroupBy::Project},
            {"label": "By day", "rect": rj(t1), "active": t.group_by == GroupBy::Day},
        ],
        "list": rj(list),
        "filter": {"agent": t.shown_filter, "text": t.filter_label.as_deref().unwrap_or("All agents"), "rect": rj(filter.0)},
        "empty": empty_text,
        "headers": painted_headers,
        "rows": painted_rows,
        "paintedRows": count,
        "totalRows": t.sections.iter().map(|s| s.rows.len()).sum::<usize>(),
        "scroll": scroll,
    });
}

/// The filter button in `room` (its width is what its content needs, at most `room`): returns its rect
/// and the square of its mark. The mark and the name are those built with the list; nothing is
/// built here (the dump has `{agent, text, rect, options, mark}`).
fn paint_filter(wb: &Workbench, t: &Tab, scene: &mut Scene, cx: &mut Cx, room: Rect, bgs: &crate::mark::Backgrounds) -> (Rect, Rect) {
    let (th, m) = (&wb.theme, &wb.m);
    let text = t.filter_label.as_deref().unwrap_or("All agents");
    let pad = m.px(6.0);
    let (sq, chev, gap) = (m.px(crate::mark::SIZE), m.px(8.0), m.px(6.0));
    let lead = if t.filter_mark.is_some() { sq + gap } else { 0.0 };
    let fg = if t.shown_filter.is_some() { th.text_strong } else { th.desc_fg };
    let full = cx.text().shape(text, FontId::UI, m.ui_small, fg).width();
    let w = (pad + lead + full + gap + chev + pad).min(room.w).max(0.0);
    let r = Rect::new(room.x, room.y, w, room.h);
    if t.hover == Some(Hover::Filter) {
        scene.fill_rounded(r, m.px(6.0), th.list_hover_bg);
    }
    let mut x = r.x + pad;
    let mut mr = Rect::ZERO;
    if let Some(mark) = &t.filter_mark {
        mr = Rect::new(x, r.y + ((r.h - sq) * 0.5).round(), sq, sq);
        crate::mark::paint_on(scene, cx, th, m, mr, mark, t.shown_filter.as_deref().unwrap_or(""), bgs);
        x += lead;
    }
    let tw = (r.right() - pad - chev - gap - x).max(0.0);
    let l = crate::view_kit::ellipsize(cx, text, FontId::UI, m.ui_small, tw, fg);
    scene.draw_text_line(&l, Point::new(x, r.y), r.h);
    icons::draw(scene, Icon::ChevronDown, Rect::new(r.right() - pad - chev, r.y + ((r.h - chev) * 0.5).round(), chev, chev), th.icon_subtle);
    (r, mr)
}

fn rj(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

/// The chat panel's background: the editor's colour in Agent Mode (Hearth), the side bar's in the IDE.
fn panel_bg(wb: &Workbench, th: &crate::theme::UiTheme) -> ferrum_gfx::Color {
    if crate::agent_mode::is_agent(wb) { th.editor_bg } else { th.sidebar_bg }
}

/// dump-state `/chat/historyTab`: what the last paint drew, and for each row its mark, label and
/// tooltip (built here, for the dump only).
pub fn dump(wb: &Workbench) -> Value {
    let Some(t) = wb.agent.history.tab.as_ref() else { return Value::Null };
    let mut v = t.painted.clone();
    let (m, th, now) = (wb.m, &wb.theme, super::history::grouping_now_ms());
    let root = crate::agent_mode::scratch::root().ok();
    // the filter's mark and choices (built here, for the dump only)
    if let Some(f) = v.get_mut("filter").filter(|f| f.is_object()) {
        f["mark"] = t.filter_mark.as_ref().map_or(Value::Null, |mk| crate::mark::json(mk, Some(t.geo.filter_mark), th));
        f["options"] = Value::Array(t.options.iter().map(|(a, mk)| json!({"agent": a, "name": crate::mark::label(mk), "mark": crate::mark::json(mk, None, th)})).collect());
    }
    if let Some(rows) = v.get_mut("rows").and_then(Value::as_array_mut) {
        for pr in rows {
            let (agent, id) = (pr["agent"].as_str().unwrap_or(""), pr["id"].as_str().unwrap_or(""));
            let Some(row) = t.sections.iter().flat_map(|s| s.rows.iter()).find(|r| r.agent == agent && r.id == id) else { continue };
            let rect = pr["rect"].as_array().and_then(|a| Some(Rect::new(a.first()?.as_f64()? as f32, a.get(1)?.as_f64()? as f32, a.get(2)?.as_f64()? as f32, a.get(3)?.as_f64()? as f32)));
            let project = nav::project_of(&row.folder, root.as_deref());
            pr["mark"] = crate::mark::json(&row.mark, rect.map(|r| nav::mark_rect(&m, r)), th);
            pr["label"] = json!(nav::row_label(wb, row, now));
            pr["tooltip"] = json!(nav::row_tooltip(wb, row, &project, &super::history::when_text(wb, row.updated_ms)));
        }
    }
    v
}

/// The tooltip of the History tab's row under `pos`: its title, the agent, the project and the
/// time, and the state of a terminal chat of this window. Through the one
/// tooltip mechanism (`tooltip.rs`), as every other row. Only while the tab is what the last
/// paint drew (its rects are those of that paint).
pub fn tooltip_at(wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
    let t = wb.agent.history.tab.as_ref()?;
    if t.painted_frame != wb.frame_count || t.renaming.is_some() || !t.geo.list.contains(pos) {
        return None;
    }
    let (it, rect) = t.geo.lines.iter().find(|(_, r)| r.contains(pos))?;
    let row = row_of(&t.sections, *it)?;
    let root = crate::agent_mode::scratch::root().ok();
    let text = nav::row_tooltip(wb, row, &nav::project_of(&row.folder, root.as_deref()), &super::history::when_text(wb, row.updated_ms));
    Some(crate::tooltip::Target::new(*rect, text, crate::tooltip::Place::Below))
}

// ---------------------------------------------------------------------------- input

fn hit(t: &Tab, pos: Point) -> Option<Hover> {
    if t.geo.filter.contains(pos) {
        return Some(Hover::Filter);
    }
    if t.geo.toggle[0].contains(pos) {
        return Some(Hover::Group(0));
    }
    if t.geo.toggle[1].contains(pos) {
        return Some(Hover::Group(1));
    }
    if !t.geo.list.contains(pos) {
        return None;
    }
    t.geo.lines.iter().find(|(_, r)| r.contains(pos)).map(|(it, _)| match *it {
        Item::Header(si) => Hover::Header(si),
        Item::Row(si, ri) => Hover::Row(si, ri),
    })
}

/// An event while the tab is shown. Returns: consumed (an event outside the tab's area, a
/// mouse move and a mouse up are left to the chat view as well).
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Some(mut t) = wb.agent.history.tab.take() else { return false };
    let used = handle(wb, &mut t, ev, cx);
    if !t.closed && wb.agent.history.tab.is_none() {
        wb.agent.history.tab = Some(t);
    }
    used
}

/// An edit field is open in a row: it takes the keys and the text; Enter saves, Escape or a
/// click elsewhere cancels.
fn rename_event(wb: &mut Workbench, t: &mut Tab, ev: &Event, cx: &mut Cx) -> Option<bool> {
    t.renaming.as_ref()?;
    match ev {
        Event::KeyDown { key: Key::Enter, .. } => {
            if let Some(r) = t.renaming.take() {
                super::history::rename_to(wb, &r.agent, &r.id, r.input.text());
            }
        }
        Event::KeyDown { key: Key::Escape, .. } => t.renaming = None,
        Event::KeyDown { key: Key::Tab, .. } => {}
        Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. } => {
            if let Some(r) = t.renaming.as_mut() {
                r.input.event(ev, cx);
            }
        }
        Event::MouseDown { pos, .. } if t.rect.contains(*pos) => {
            if t.renaming.as_ref().is_some_and(|r| r.rect.contains(*pos)) {
                if let Some(r) = t.renaming.as_mut() {
                    r.input.event(ev, cx);
                }
            } else {
                t.renaming = None;
            }
        }
        Event::MouseDown { .. } => t.renaming = None,
        _ => return None,
    }
    cx.request_redraw();
    Some(true)
}

fn handle(wb: &mut Workbench, t: &mut Tab, ev: &Event, cx: &mut Cx) -> bool {
    if let Some(used) = rename_event(wb, t, ev, cx) {
        return used;
    }
    match ev {
        Event::MouseMove { pos, .. } => {
            let h = hit(t, *pos);
            if h != t.hover {
                t.hover = h;
                cx.request_redraw();
            }
            if t.search.is_focused() {
                t.search.event(ev, cx);
            }
            false
        }
        Event::MouseLeave => {
            t.hover = None;
            false
        }
        Event::MouseUp { .. } => {
            t.search.event(ev, cx);
            false
        }
        Event::Scroll { delta, pos, .. } if t.rect.contains(*pos) => {
            t.scroll += delta.y;
            cx.request_redraw();
            true
        }
        Event::MouseDown { button, pos, .. } if t.rect.contains(*pos) => {
            let h = hit(t, *pos);
            t.hover = h;
            cx.request_redraw();
            if t.geo.search.contains(*pos) {
                t.zone = Zone::Search;
                if *button == MouseButton::Left {
                    t.search.event(ev, cx);
                }
                return true;
            }
            match (h, button) {
                (Some(Hover::Filter), MouseButton::Left) => open_filter(wb, t),
                (Some(Hover::Group(i)), MouseButton::Left) => set_group(wb, t, if i == 0 { GroupBy::Project } else { GroupBy::Day }),
                (Some(Hover::Header(si)), MouseButton::Left) => toggle_section(t, si),
                (Some(Hover::Row(si, ri)), MouseButton::Left) => {
                    select(t, si, ri);
                    if let Some(r) = t.sections.get(si).and_then(|s| s.rows.get(ri)).cloned() {
                        open_row(wb, t, cx, &r);
                    }
                }
                (Some(Hover::Row(si, ri)), MouseButton::Right) => {
                    select(t, si, ri);
                    if let Some(r) = t.sections.get(si).and_then(|s| s.rows.get(ri)).cloned() {
                        let untitled = t.untitled.contains(&(r.agent.clone(), r.id.clone()));
                        row_menu(wb, *pos, &r, untitled);
                    }
                }
                _ => {}
            }
            true
        }
        Event::KeyDown { key, mods, .. } => {
            cx.request_redraw();
            key_down(wb, t, *key, mods.ctrl || mods.alt || mods.meta, ev, cx);
            true
        }
        Event::TextInput(_) | Event::ImePreedit { .. } => {
            t.zone = Zone::Search;
            let before = t.search.text().to_string();
            t.search.event(ev, cx);
            if t.search.text() != before {
                query_changed(t);
            }
            cx.request_redraw();
            true
        }
        _ => false,
    }
}

fn query_changed(t: &mut Tab) {
    t.scroll = 0.0;
    t.selected = None;
    t.place = false;
}

fn select(t: &mut Tab, si: usize, ri: usize) {
    t.selected = t.items.iter().position(|it| *it == Item::Row(si, ri));
}

fn set_group(wb: &mut Workbench, t: &mut Tab, g: GroupBy) {
    if t.group_by != g {
        t.group_by = g;
        t.scroll = 0.0;
        wb.am.nav.tab_group_by = g;
        nav::save_state(wb);
    }
}

/// The agent filter's dropdown, at the button (left edges aligned, the dropdown's own placement), with
/// "All agents" and every agent that has a chat in the list, each with its mark. The marks are those
/// built with the list, copied now.
fn open_filter(wb: &mut Workbench, t: &Tab) {
    let mut items = vec![QuickItem { label: "All agents".into(), id: "0".into(), detail: if t.shown_filter.is_none() { "current".into() } else { String::new() }, ..Default::default() }];
    let mut marks: Vec<Option<(Mark, String)>> = vec![None];
    let mut targets: Vec<Option<String>> = vec![None];
    for (n, (agent, mark, label, id_shown)) in labelled(&t.options).into_iter().enumerate() {
        items.push(QuickItem { label, description: id_shown, id: (n + 1).to_string(), detail: if t.shown_filter.as_deref() == Some(agent.as_str()) { "current".into() } else { String::new() }, ..Default::default() });
        marks.push(Some((mark, agent.clone())));
        targets.push(Some(agent));
    }
    crate::dropdown::open_marked(wb, t.geo.filter, None, items, marks, Box::new(move |wb, cx, it| {
        pick_target(wb, cx, &targets, it);
    }));
    if let Some(d) = wb.dropdown.as_mut() {
        d.history_filter = true;
        d.bounds = Some(t.rect);
    }
}

/// The filter's choices as listed: (agent, mark, label, description). Two agents with the same label
/// are told apart by their ids, revealed, in the description.
fn labelled(options: &[(String, Mark)]) -> Vec<(String, Mark, String, String)> {
    let labels: Vec<String> = options.iter().map(|(_, m)| crate::mark::label(m)).collect();
    options
        .iter()
        .zip(&labels)
        .map(|((agent, mark), label)| {
            let twin = labels.iter().filter(|l| *l == label).count() > 1;
            (agent.clone(), mark.clone(), label.clone(), if twin { ferrum_agent::policy::reveal(agent) } else { String::new() })
        })
        .collect()
}

/// A choice of the filter's dropdown or Quick Pick: by its position (the item's id is its index in
/// `targets`; 0 is "All agents"), never by comparing an agent id with a word, so any agent id the
/// index holds is that agent.
fn pick_target(wb: &mut Workbench, cx: &mut Cx, targets: &[Option<String>], it: &QuickItem) -> bool {
    let Some(target) = it.id.parse::<usize>().ok().and_then(|n| targets.get(n)) else { return false };
    apply_filter(wb, cx, target.clone());
    true
}

/// Where the filter's dropdown belongs: the button and the panel, only while the History tab is what
/// the last paint drew (`dropdown::sync`).
pub fn filter_anchor(wb: &Workbench) -> Option<(Rect, Rect)> {
    let t = wb.agent.history.tab.as_ref().filter(|t| t.painted_frame == wb.frame_count)?;
    Some((t.geo.filter, t.rect))
}

/// Filter the History tab to `agent` (`None`: every agent) and remember the choice in `ui-state.json`.
/// The tab, if open, starts at the top of its new list.
pub(crate) fn apply_filter(wb: &mut Workbench, cx: &mut Cx, agent: Option<String>) {
    if let Some(t) = wb.agent.history.tab.as_mut() {
        t.agent_filter = agent.clone();
        query_changed(t);
    }
    // remembered only within the bound `nav::load_state` reads back, so a choice never half-restores
    wb.am.nav.history_agent_filter = agent.filter(|a| nav::filter_id_ok(a));
    nav::save_state(wb);
    cx.request_redraw();
}

/// The agents the filter offers for the palette's Quick Pick: the open tab's list, else the folder's
/// chats in Ferrum's own index (the agents' own stores are read only while the tab is open).
pub(crate) fn filter_options(wb: &mut Workbench) -> Vec<(String, Mark)> {
    if let Some(t) = wb.agent.history.tab.as_ref().filter(|t| t.built.is_some()) {
        return t.options.clone();
    }
    let Some((key, _)) = super::history::folder(wb) else { return Vec::new() };
    let configured = nav::configured_agents(wb);
    let rows: Vec<Row> = super::history::index(wb)
        .entries
        .iter()
        .filter(|e| e.folder == key)
        .map(|e| Row { folder: key.clone(), mark: nav::mark_in(&configured, &e.agent, e.agent_name.as_deref()), agent: e.agent.clone(), agent_name: e.agent_name.clone(), id: e.id.clone(), title: String::new(), pinned: false, updated_ms: e.updated_ms, messages: None, highlights: Vec::new() })
        .collect();
    options_of(&configured, &rows)
}

/// The palette's "Filter History by Agent...": the Quick Pick (the palette route), then the History tab
/// shows the choice.
pub(crate) fn filter_pick(wb: &mut Workbench) {
    let current = wb.am.nav.history_agent_filter.clone();
    let mut items = vec![QuickItem { label: "All agents".into(), id: "0".into(), description: if current.is_none() { "current".into() } else { String::new() }, ..Default::default() }];
    let mut targets: Vec<Option<String>> = vec![None];
    for (n, (agent, _, label, id_shown)) in labelled(&filter_options(wb)).into_iter().enumerate() {
        // the id of a twin label first, then "current"
        let description = match (id_shown.is_empty(), current.as_deref() == Some(agent.as_str())) {
            (true, true) => "current".to_string(),
            (false, true) => format!("{id_shown} \u{b7} current"),
            (_, false) => id_shown,
        };
        items.push(QuickItem { label, description, id: (n + 1).to_string(), ..Default::default() });
        targets.push(Some(agent));
    }
    crate::quick_input::open_pick(wb, "Filter history by agent", items, move |wb, cx, it| {
        if !pick_target(wb, cx, &targets, it) {
            return;
        }
        // in the IDE the filtered list is shown (Agent Mode's nav has no filter)
        if !crate::agent_mode::is_agent(wb) {
            open(wb, cx);
        }
    });
}

fn toggle_section(t: &mut Tab, si: usize) {
    let Some(f) = t.sections.get(si).and_then(|s| s.folder.clone()) else { return };
    if !t.collapsed.remove(&f) {
        t.collapsed.insert(f);
    }
}

fn key_down(wb: &mut Workbench, t: &mut Tab, key: Key, chord: bool, ev: &Event, cx: &mut Cx) {
    let rows: Vec<usize> = t.items.iter().enumerate().filter(|(_, it)| matches!(it, Item::Row(..))).map(|(i, _)| i).collect();
    let pos = t.selected.and_then(|c| rows.iter().position(|r| *r == c));
    let page = ((t.geo.list.h / wb.m.px(ROW_H)) as usize).saturating_sub(1).max(1);
    let go = |t: &mut Tab, wb: &Workbench, i: Option<usize>| {
        if let Some(i) = i {
            t.selected = Some(i);
            reveal(wb, t, i);
        }
    };
    match key {
        Key::Down => go(t, wb, pos.map_or(rows.first().copied(), |p| rows.get(p + 1).or(rows.get(p)).copied())),
        Key::Up => go(t, wb, pos.map_or(rows.first().copied(), |p| rows.get(p.saturating_sub(1)).copied())),
        Key::PageDown => go(t, wb, pos.map_or(rows.first().copied(), |p| rows.get((p + page).min(rows.len().saturating_sub(1))).copied())),
        Key::PageUp => go(t, wb, pos.map_or(rows.first().copied(), |p| rows.get(p.saturating_sub(page)).copied())),
        // Home / End are the list's when the field is empty or the list has the focus, else the field's
        Key::Home if !chord && (t.zone == Zone::List || t.search.text().is_empty()) => go(t, wb, rows.first().copied()),
        Key::End if !chord && (t.zone == Zone::List || t.search.text().is_empty()) => go(t, wb, rows.last().copied()),
        Key::Enter => {
            if let Some(r) = t.selected.and_then(|i| t.items.get(i)).and_then(|it| row_of(&t.sections, *it)).cloned() {
                open_row(wb, t, cx, &r);
            }
        }
        Key::Escape => {
            if t.search.text().is_empty() {
                t.closed = true;
                wb.agent.focus_input = true;
            } else {
                t.search.set_text("");
                query_changed(t);
            }
        }
        Key::Tab => {}
        _ => {
            t.zone = Zone::Search;
            let before = t.search.text().to_string();
            t.search.event(ev, cx);
            if t.search.text() != before {
                query_changed(t);
            }
        }
    }
}

/// Scroll so item `i` is in view.
fn reveal(wb: &Workbench, t: &mut Tab, i: usize) {
    let top = item_top(wb, t, i);
    let h = item_h(wb, t.items[i]);
    let view = t.geo.list.h;
    // a first row of a group shows its header with it
    let top = if i > 0 && matches!(t.items[i - 1], Item::Header(_)) { top - item_h(wb, t.items[i - 1]) } else { top };
    if top < t.scroll {
        t.scroll = top;
    } else if top + h > t.scroll + view {
        t.scroll = top + h - view;
    }
}

fn open_row(wb: &mut Workbench, t: &mut Tab, cx: &mut Cx, r: &Row) {
    t.closed = true;
    super::history::open_past(wb, cx, summary(r));
}

fn row_menu(wb: &mut Workbench, pos: Point, r: &Row, untitled: bool) {
    // the real title: an untitled chat is listed as "(untitled chat)" but renames from empty
    let title = if untitled { "" } else { r.title.as_str() };
    let a = |what: &str| json!({"do": what, "folder": r.folder, "agent": r.agent, "id": r.id, "title": title, "updated": r.updated_ms});
    wb.open_context_menu(pos, vec![MenuEntry::with_args("Rename", ACTION, a("rename")), MenuEntry::with_args("Delete", ACTION, a("delete"))]);
}

/// The context menu's command: Rename edits the title in its row, Delete is the history's own
/// action (the confirmation of the delete dialog).
pub fn action(wb: &mut Workbench, _cx: &mut Cx, a: &Value) {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let sum = Summary { agent: s("agent"), agent_name: None, id: s("id"), title: s("title"), created_ms: 0, updated_ms: a.get("updated").and_then(Value::as_i64).unwrap_or(0), messages: None };
    match s("do").as_str() {
        "rename" => match wb.agent.history.tab.as_mut() {
            // in the tab: an edit field in the row, prefilled with the real title
            Some(t) => {
                let mut input = TextInput::new().with_placeholder("Chat title");
                input.set_text(sum.title.clone());
                input.select_all();
                t.renaming = Some(Rename { agent: sum.agent, id: sum.id, input, rect: Rect::ZERO });
            }
            None => super::history::rename(wb, sum),
        },
        "delete" => super::history::delete(wb, sum),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{empty_text, relative};

    /// The empty list: "No chats match" under a search, "No chats of <name>." under a
    /// filter (its agent's chats are not listed yet), else "No chats yet".
    #[test]
    fn the_empty_texts() {
        assert_eq!(empty_text(false, true, None), None);
        assert_eq!(empty_text(true, true, None), Some("No chats yet".to_string()));
        assert_eq!(empty_text(true, false, None), Some("No chats match".to_string()));
        assert_eq!(empty_text(true, true, Some("Gemini CLI (terminal)")), Some("No chats of Gemini CLI (terminal).".to_string()));
        assert_eq!(empty_text(true, false, Some("Zeta")), Some("No chats match".to_string()));
    }

    #[test]
    fn relative_times() {
        let now = 1_000_000_000_000;
        assert_eq!(relative(now, now - 30_000), "now");
        assert_eq!(relative(now, now - 5 * 60_000), "5 min ago");
        assert_eq!(relative(now, now - 2 * 3_600_000), "2 h ago");
        assert_eq!(relative(now, now - 3 * 86_400_000), "3 d ago");
        assert_eq!(relative(now, now - 14 * 86_400_000), "2 w ago");
        assert_eq!(relative(now, now - 90 * 86_400_000), "3 mo ago");
        assert_eq!(relative(now, now - 800 * 86_400_000), "2 y ago");
        assert_eq!(relative(now, 0), "");
    }
}
