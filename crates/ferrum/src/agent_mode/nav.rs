//! Agent Mode's navigation: New chat, Search, Projects,
//! Customize, the "By day / By project" control, the chat list and Settings.
//!
//! The list is Ferrum's own chat index (`<state>/chat-history.json`, `agent::history`)
//! across every folder; nothing is read from an agent's store to paint it. The model is
//! rebuilt only when the index changes (its version), the grouping, the query, the
//! collapsed sections or the day change; painting walks the visible rows only (a virtual
//! list). Search is the fuzzy matcher over titles, project names and agent names (no
//! message text in v1), on the UI thread.
//!
//! A chat of another folder opens with a light folder switch (`light::open_project`):
//! dormant services, the transcript read from the agent's store on the history thread,
//! nothing started until the next message resumes it there. While this window's agent
//! works the switch asks first (Stop and Switch / Open in New Window / Cancel).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ferrum_agent::history::Summary;
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

use crate::icons::{self, Icon};
use crate::mark::{self, Mark};
use crate::menu::MenuEntry;
use crate::theme::UiTheme;
use crate::workbench::{Focus, Workbench};

pub const NEW_CHAT: &str = "ferrum.agentMode.newChat";
pub const NEW_CHAT_NO_PROJECT: &str = "ferrum.agentMode.newChatNoProject";
pub const SEARCH: &str = "ferrum.agentMode.search";
/// The row actions (`{"do", "folder", "agent", "id"}`; the row menu runs it).
pub(crate) const CHAT_ACTION: &str = "ferrum.agentMode.chatAction";

/// Width limits of the nav, logical px.
pub const WIDTH_DEFAULT: f32 = 280.0;
pub const WIDTH_MIN: f32 = 220.0;
pub const WIDTH_MAX: f32 = 400.0;
pub(crate) const ROW_H: f32 = 30.0;
pub(crate) const HEADER_H: f32 = 28.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    Day,
    Project,
}

impl GroupBy {
    pub(crate) fn name(self) -> &'static str {
        match self {
            GroupBy::Day => "day",
            GroupBy::Project => "project",
        }
    }
}

/// The nav's parts in keyboard order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Part {
    #[default]
    NewChat,
    Search,
    Projects,
    Customize,
    Group,
    List,
    Settings,
}

const PARTS: [Part; 7] = [Part::NewChat, Part::Search, Part::Projects, Part::Customize, Part::Group, Part::List, Part::Settings];

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::NewChat => "newChat",
            Part::Search => "search",
            Part::Projects => "projects",
            Part::Customize => "customize",
            Part::Group => "group",
            Part::List => "list",
            Part::Settings => "settings",
        }
    }
}

/// A chat of the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub folder: String,
    pub agent: String,
    /// The agent's name as the chat index stored it. Untrusted text from a file: never
    /// painted raw; `mark` carries it revealed.
    pub agent_name: Option<String>,
    /// The agent's mark, built when the row is (the model rebuild), never at paint.
    pub mark: Mark,
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub updated_ms: i64,
    pub messages: Option<u32>,
    /// Matched byte positions of the title (search).
    pub highlights: Vec<usize>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub title: String,
    /// The folder key of a project section.
    pub folder: Option<String>,
    /// The host tag of a remote project ("WSL: Ubuntu").
    pub tag: Option<String>,
    pub collapsed: bool,
    pub rows: Vec<Row>,
}

/// One line of the list: a section header or a row (indices into the model).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Item {
    Header(usize),
    Row(usize, usize),
}

/// What the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hover {
    Part(Part),
    Segment(usize),
    Header(usize),
    HeaderPlus(usize),
    Row(usize, usize),
    More(usize, usize),
}

#[derive(Default)]
struct Geo {
    new_chat: Rect,
    search: Rect,
    projects: Rect,
    customize: Rect,
    group: Rect,
    segments: [Rect; 2],
    list: Rect,
    settings: Rect,
    /// (item, rect, the `···` or plus button) of the painted lines.
    lines: Vec<(Item, Rect, Rect)>,
}

#[derive(Clone, Debug, PartialEq)]
struct BuiltFor {
    version: u64,
    group_by: GroupBy,
    query: String,
    collapsed: BTreeSet<String>,
    day: i64,
    /// Remote development: the list leaves out remote projects while it is off.
    remote: bool,
    /// What the settings name the agents (the marks' names and icons).
    marks: u64,
}

pub struct Nav {
    pub visible: bool,
    /// Logical px.
    pub width: f32,
    pub group_by: GroupBy,
    /// The IDE chat's History tab remembers its own grouping (default by project).
    pub tab_group_by: GroupBy,
    /// The agent the History tab is filtered to (`agentMode.historyAgentFilter`), `None`: every agent.
    pub history_agent_filter: Option<String>,
    pub collapsed: BTreeSet<String>,
    pub pinned_projects: Vec<String>,
    pub search: TextInput,
    pub focus: Part,
    /// The keyboard row of the list (an index into `items`, always a row).
    focus_item: Option<usize>,
    scroll: f32,
    hover: Option<Hover>,
    sections: Vec<Section>,
    items: Vec<Item>,
    built: Option<BuiltFor>,
    geo: Geo,
    pub painted_rows: usize,
    /// Headless runs record the windows "Open in New Window" would start.
    pub new_windows: Vec<Vec<String>>,
    pub loaded: bool,
    /// A remote project is being opened for a chat: (its index key, what follows).
    after_open: Option<(String, Then)>,
}

impl Default for Nav {
    fn default() -> Nav {
        Nav {
            visible: true,
            width: WIDTH_DEFAULT,
            group_by: GroupBy::Day,
            tab_group_by: GroupBy::Project,
            history_agent_filter: None,
            collapsed: BTreeSet::new(),
            pinned_projects: Vec::new(),
            search: TextInput::new().with_placeholder("Search chats"),
            focus: Part::NewChat,
            focus_item: None,
            scroll: 0.0,
            hover: None,
            sections: Vec::new(),
            items: Vec::new(),
            built: None,
            geo: Geo::default(),
            painted_rows: 0,
            new_windows: Vec::new(),
            loaded: false,
            after_open: None,
        }
    }
}

// ---------------------------------------------------------------------------- state

/// The `agentMode` object of `ui-state.json`, read once per window.
pub fn load_state(wb: &mut Workbench, v: &Value) {
    let nav = &mut wb.am.nav;
    nav.loaded = true;
    let Some(a) = v.get("agentMode") else { return };
    if let Some(w) = a.get("navWidth").and_then(Value::as_f64) {
        nav.width = (w as f32).clamp(WIDTH_MIN, WIDTH_MAX);
    }
    if let Some(b) = a.get("navVisible").and_then(Value::as_bool) {
        nav.visible = b;
    }
    nav.group_by = if a.get("groupBy").and_then(Value::as_str) == Some("project") { GroupBy::Project } else { GroupBy::Day };
    nav.tab_group_by = if a.get("historyGroupBy").and_then(Value::as_str) == Some("day") { GroupBy::Day } else { GroupBy::Project };
    nav.history_agent_filter = a.get("historyAgentFilter").and_then(Value::as_str).filter(|f| filter_id_ok(f)).map(String::from);
    nav.collapsed = a.get("collapsed").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
    nav.pinned_projects = a.get("pinnedProjects").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
}

/// An agent id the History filter remembers: not empty, at most the agent-id bound
/// (`registry::CUSTOM_ID_MAX`, 64 bytes: no agent id is longer; changed: was the
/// chat-id bound), the same bound when it is chosen and when it is read back.
pub(crate) fn filter_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= ferrum_agent::registry::CUSTOM_ID_MAX
}

/// The `agentMode` object of `ui-state.json`.
pub fn state_json(wb: &Workbench) -> Value {
    let nav = &wb.am.nav;
    json!({
        "navWidth": nav.width,
        "navVisible": nav.visible,
        "groupBy": nav.group_by.name(),
        "historyGroupBy": nav.tab_group_by.name(),
        "historyAgentFilter": nav.history_agent_filter,
        "paneWidth": Value::Null,
        "collapsed": nav.collapsed,
        "pinnedProjects": nav.pinned_projects,
    })
}

/// Write the `agentMode` object (a user action changed it).
pub fn save_state(wb: &mut Workbench) {
    wb.save_agent_mode_state(state_json(wb));
}

// ---------------------------------------------------------------------------- model

/// The host tag and the path of an index folder key: a local path has no tag; a remote one
/// is `<host label>:<path>` (`agent::history::folder`).
pub(crate) fn split_key(key: &str) -> (Option<&str>, &str) {
    if Path::new(key).is_absolute() {
        return (None, key);
    }
    match key.find(":/") {
        Some(i) => (Some(&key[..i]), &key[i + 1..]),
        None => (None, key),
    }
}

/// The local folder of a key (`None`: a remote project).
pub(crate) fn local_path(key: &str) -> Option<PathBuf> {
    match split_key(key) {
        (None, p) => Some(PathBuf::from(p)),
        _ => None,
    }
}

pub(crate) fn folder_name(key: &str) -> String {
    let (_, p) = split_key(key);
    p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|s| !s.is_empty()).unwrap_or(p).to_string()
}

/// A scratch folder by its name and place only (no file system access while painting; the
/// trust rules check it again when it is opened).
pub(crate) fn is_scratch_key(key: &str, root: Option<&Path>) -> bool {
    if let (Some(_), path) = split_key(key) {
        // a remote host's scratch folder (`.../ferrum/scratch/<name>`): by its name and
        // place only, for the list; its server says what it is when it opens
        let mut parts = path.trim_end_matches('/').rsplit('/');
        return parts.next().is_some_and(ferrum_agent::scratch::is_scratch_name) && parts.next() == Some("scratch");
    }
    let (Some(root), Some(p)) = (root, local_path(key)) else { return false };
    p.parent() == Some(root) && p.file_name().is_some_and(|n| ferrum_agent::scratch::is_scratch_name(&n.to_string_lossy()))
}

/// The host and folder of a remote index key (`WSL: Ubuntu:/home/u/p`): the recent remote
/// folder with that label and path when there is one (its authority as it was opened: a
/// container's user, a resolved distribution), else the authority the label names.
pub(crate) fn remote_target(wb: &Workbench, key: &str) -> Option<(crate::host::Authority, ferrum_remote::RemotePath)> {
    use crate::host::Authority;
    // Remote development off: a remote project cannot be opened from here.
    if !wb.features.on(crate::features::Feature::Remote) {
        return None;
    }
    let (Some(label), path) = split_key(key) else { return None };
    let rp = ferrum_remote::RemotePath::parse(path).ok().filter(ferrum_remote::RemotePath::is_absolute)?;
    for k in &wb.store.state.recent_remote_folders {
        if let Some((auth, p)) = crate::trust::split_remote_key(k)
            && Authority::label_of_prefix(auth) == label
            && crate::host::launch::percent_decoded_path(p).as_ref() == Some(&rp)
            && let Some(a) = Authority::parse(auth)
        {
            return Some((a, rp));
        }
    }
    let test = wb.start.test_mode && cfg!(not(windows));
    let a = if let Some(d) = label.strip_prefix("WSL: ") {
        if test { Authority::Test(d.to_string()) } else { Authority::Wsl(Some(d.to_string())) }
    } else if let Some(h) = label.strip_prefix("SSH: ") {
        Authority::Ssh(h.to_string())
    } else {
        Authority::Container { name: label.strip_prefix("Container: ")?.to_string(), user: None }
    };
    Some((a, rp))
}

/// What the settings name each agent a chat row may show: (agent id, name, icon): the terminal
/// agents of the user settings and the added ACP agents. Read when a model is built.
pub(crate) fn configured_agents(wb: &Workbench) -> Vec<(String, String, Option<char>)> {
    let terminal = wb.agent.term.agents.iter().map(|a| (a.agent_id(), a.name.clone(), a.icon));
    terminal.chain(wb.agent.entries.iter().map(|e| (e.id.clone(), e.display_name.clone(), None))).collect()
}

/// The mark of a chat of `agent` whose index entry stored `stored_name`: its configured name and
/// icon when the agent is still in the settings (`configured`: [`configured_agents`]).
pub(crate) fn mark_in(configured: &[(String, String, Option<char>)], agent: &str, stored_name: Option<&str>) -> Mark {
    mark::mark_for(agent, stored_name, configured.iter().find(|c| c.0 == agent).map(|c| (c.1.as_str(), c.2)))
}

/// A number that changes when what [`configured_agents`] reads does (no allocation): the models
/// are rebuilt then, so a renamed agent or a new icon reaches the rows.
pub(crate) fn marks_signature(wb: &Workbench) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for a in &wb.agent.term.agents {
        (&a.id, &a.name, a.icon).hash(&mut h);
    }
    for e in &wb.agent.entries {
        (&e.id, &e.display_name).hash(&mut h);
    }
    h.finish()
}

/// The mark's square in a row `rr` (a list's 30 px row): 14 px (`mark::SIZE`), 10 px from the
/// left, centred top to bottom. Painted and dumped from here.
pub(crate) fn mark_rect(m: &crate::workbench::Metrics, rr: Rect) -> Rect {
    let sq = m.px(mark::SIZE);
    Rect::new(rr.x + m.px(10.0), rr.y + ((rr.h - sq) * 0.5).round(), sq, sq)
}

/// The label of a chat row (its accessible name in this code base's sense): "<title> \u{2014} <mark
/// label>, <relative time>", and for a terminal chat of this window its state.
pub(crate) fn row_label(wb: &Workbench, r: &Row, now_ms: i64) -> String {
    let mut l = format!("{} \u{2014} {}", r.title, mark::label(&r.mark));
    let time = crate::agent::history_tab::relative(now_ms, r.updated_ms);
    if !time.is_empty() {
        l.push_str(&format!(", {time}"));
    }
    if crate::agent::termchat::is_terminal(&r.agent)
        && let Some(state) = crate::agent::termchat::row_state_in(wb, &r.folder, &r.agent, &r.id)
    {
        l.push_str(match state {
            "waiting" => ", waiting for you",
            "running" => ", running",
            _ => ", ended",
        });
    }
    l
}

/// The tooltip of a chat row: its title, then "<agent name> \u{b7} <project> \u{b7}
/// <date and time>" (a terminal agent's name says "(terminal)"), "N messages", and for a terminal
/// chat of this window its state.
pub(crate) fn row_tooltip(wb: &Workbench, r: &Row, project: &str, when: &str) -> String {
    let mut t = format!("{}\n{} \u{b7} {project}", r.title, mark::label(&r.mark));
    if !when.is_empty() {
        t.push_str(&format!(" \u{b7} {when}"));
    }
    if let Some(n) = r.messages {
        t.push_str(&format!("\n{n} message{}", if n == 1 { "" } else { "s" }));
    }
    // a terminal chat of this window: its state ("running; this agent sends no status")
    if crate::agent::termchat::is_terminal(&r.agent)
        && let Some(state) = crate::agent::termchat::state_text(wb, &r.id)
    {
        t.push_str(&format!("\n{state}"));
    }
    t
}

/// The project a row's tooltip names.
pub(crate) fn project_of(key: &str, scratch_root: Option<&Path>) -> String {
    if is_scratch_key(key, scratch_root) { "No project".to_string() } else { folder_name(key) }
}

pub(crate) fn day_now(wb: &mut Workbench) -> i64 {
    // the day boundary moves the Today / Yesterday sections; the zone is cached by History
    let (_, _) = crate::agent::history::when(wb, 1);
    crate::agent::history::grouping_now_ms() / 86_400_000
}

/// Rebuild the sections when what they are made of changed.
fn rebuild(wb: &mut Workbench) {
    let version = {
        let _ = crate::agent::history::index(wb);
        wb.agent.history.version
    };
    let want = BuiltFor { version, group_by: wb.am.nav.group_by, query: wb.am.nav.search.text().to_string(), collapsed: wb.am.nav.collapsed.clone(), day: day_now(wb), remote: wb.features.on(crate::features::Feature::Remote), marks: marks_signature(wb) };
    if wb.am.nav.built.as_ref() == Some(&want) {
        return;
    }
    let remote_on = wb.features.on(crate::features::Feature::Remote);
    // a terminal chat of this window that was not renamed shows its program's title of
    // now (through `title_text`; written to the index on exit)
    let live = crate::agent::termchat::live_titles(wb);
    let configured = configured_agents(wb);
    let ix = crate::agent::history::index(wb);
    let hidden_projects = ix.hidden_projects.clone();
    let rows: Vec<Row> = ix
        .entries
        .iter()
        .filter(|e| (e.created_ms > 0 || e.updated_ms > 0) && !hidden_projects.contains(&e.folder))
        // Remote development off: chats of remote projects are not listed (as the project rows).
        .filter(|e| remote_on || local_path(&e.folder).is_some())
        .map(|e| Row {
            folder: e.folder.clone(),
            agent: e.agent.clone(),
            agent_name: e.agent_name.clone(),
            mark: mark_in(&configured, &e.agent, e.agent_name.as_deref()),
            id: e.id.clone(),
            title: ferrum_agent::policy::reveal(e.renamed.as_deref().filter(|t| !t.is_empty()).or_else(|| live.iter().find(|(a, i, _)| *a == e.agent && *i == e.id).map(|(_, _, t)| t.as_str())).unwrap_or(if e.title.is_empty() { "(untitled chat)" } else { &e.title })),
            pinned: e.pinned,
            updated_ms: e.updated_ms,
            messages: e.messages,
            highlights: Vec::new(),
        })
        .collect();
    let (sections, items) = build(wb, rows, want.group_by, &want.query, &want.collapsed);
    let nav = &mut wb.am.nav;
    // the keyboard row follows its chat
    let focused = nav.focus_item.and_then(|i| nav.items.get(i)).and_then(|it| row_of(&nav.sections, *it)).map(|r| (r.folder.clone(), r.agent.clone(), r.id.clone()));
    nav.sections = sections;
    nav.items = items;
    nav.focus_item = focused.and_then(|(f, a, i)| nav.items.iter().position(|it| row_of(&nav.sections, *it).is_some_and(|r| r.folder == f && r.agent == a && r.id == i)));
    if nav.focus_item.is_none() && nav.focus == Part::List {
        nav.focus_item = first_row(&nav.items);
    }
    nav.built = Some(want);
}

/// The sections and lines of a chat list: `rows` sorted newest first, searched with the
/// fuzzy matcher (one flat section) or grouped by day or project (pinned chats first).
/// Agent Mode's list and the IDE chat's History tab both build theirs here.
pub(crate) fn build(wb: &mut Workbench, mut rows: Vec<Row>, group_by: GroupBy, query: &str, collapsed: &BTreeSet<String>) -> (Vec<Section>, Vec<Item>) {
    let scratch_root = super::scratch::root().ok();
    rows.sort_by(|a, b| b.updated_ms.cmp(&a.updated_ms).then_with(|| a.id.cmp(&b.id)));
    let query = query.trim().to_string();
    let mut sections: Vec<Section> = Vec::new();
    if !query.is_empty() {
        let mut scored: Vec<(i32, Row)> = Vec::new();
        for mut r in rows {
            let project = if is_scratch_key(&r.folder, scratch_root.as_deref()) { "No project".to_string() } else { folder_name(&r.folder) };
            let t = crate::fuzzy::fuzzy_match(&query, &r.title);
            let other = crate::fuzzy::fuzzy_match(&query, &project).map(|m| m.0).into_iter().chain(crate::fuzzy::fuzzy_match(&query, &mark::label(&r.mark)).map(|m| m.0)).max();
            let score = match (&t, other) {
                (Some((s, _)), o) => (*s).max(o.unwrap_or(i32::MIN)),
                (None, Some(o)) => o,
                (None, None) => continue,
            };
            if let Some((_, h)) = t {
                r.highlights = h;
            }
            scored.push((score, r));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.updated_ms.cmp(&a.1.updated_ms)));
        sections.push(Section { rows: scored.into_iter().map(|(_, r)| r).collect(), ..Default::default() });
    } else {
        let (pinned, rest): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(|r| r.pinned);
        if !pinned.is_empty() {
            sections.push(Section { title: "Pinned".into(), rows: pinned, ..Default::default() });
        }
        match group_by {
            GroupBy::Day => {
                for r in rest {
                    let (g, _) = crate::agent::history::when(wb, r.updated_ms);
                    match sections.iter_mut().find(|s| s.title == g && s.folder.is_none() && s.title != "Pinned") {
                        Some(s) => s.rows.push(r),
                        None => sections.push(Section { title: g.into(), rows: vec![r], ..Default::default() }),
                    }
                }
            }
            GroupBy::Project => {
                let mut scratch = Section { title: "No project".into(), folder: Some(String::new()), ..Default::default() };
                for r in rest {
                    if is_scratch_key(&r.folder, scratch_root.as_deref()) {
                        scratch.rows.push(r);
                        continue;
                    }
                    match sections.iter_mut().find(|s| s.folder.as_deref() == Some(r.folder.as_str())) {
                        Some(s) => s.rows.push(r),
                        None => {
                            let (tag, _) = split_key(&r.folder);
                            let tag = tag.map(String::from);
                            sections.push(Section { title: folder_name(&r.folder), folder: Some(r.folder.clone()), tag, rows: vec![r], ..Default::default() })
                        }
                    }
                }
                if !scratch.rows.is_empty() {
                    sections.push(scratch);
                }
                for s in &mut sections {
                    if let Some(f) = &s.folder {
                        s.collapsed = collapsed.contains(f);
                    }
                }
            }
        }
    }
    let mut items = Vec::new();
    for (si, s) in sections.iter().enumerate() {
        if !s.title.is_empty() {
            items.push(Item::Header(si));
        }
        if !s.collapsed {
            items.extend((0..s.rows.len()).map(|ri| Item::Row(si, ri)));
        }
    }
    (sections, items)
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

/// The chat on screen in this window: (folder key, agent, id).
pub(crate) fn current(wb: &Workbench) -> Option<(String, String, String)> {
    let (key, _) = crate::agent::history::folder(wb)?;
    let (a, i) = crate::agent::history::current(wb)?;
    Some((key, a, i))
}

/// The title of the chat on screen (the user's rename, else the index title), if it is in
/// the index.
pub fn current_title(wb: &mut Workbench) -> Option<String> {
    let (f, a, i) = current(wb)?;
    let e = crate::agent::history::index(wb).entries.iter().find(|e| e.folder == f && e.agent == a && e.id == i)?;
    let t = e.renamed.as_deref().filter(|t| !t.is_empty()).unwrap_or(&e.title);
    (!t.is_empty()).then(|| ferrum_agent::policy::reveal(t))
}

fn is_current(cur: &Option<(String, String, String)>, r: &Row) -> bool {
    cur.as_ref().is_some_and(|(f, a, i)| *f == r.folder && *a == r.agent && *i == r.id)
}

/// The state slot of the chat on screen: waiting for the user, a turn running, idle.
fn live_state(wb: &Workbench) -> &'static str {
    let waiting = wb.agent.cards.values().any(|c| c.answer.is_none()) || wb.agent.send.phase().holds_message();
    if waiting {
        "waiting"
    } else if wb.agent.any_running() {
        "running"
    } else {
        "idle"
    }
}

fn row_state(wb: &Workbench, cur: &Option<(String, String, String)>, r: &Row) -> &'static str {
    if crate::agent::handoff::handed_off(wb, &r.agent, &r.id).is_some() {
        return "handedOff";
    }
    // a terminal chat's state slot is its program's signals, on screen or not
    if crate::agent::termchat::is_terminal(&r.agent) {
        return crate::agent::termchat::row_state_in(wb, &r.folder, &r.agent, &r.id).unwrap_or("idle");
    }
    if is_current(cur, r) { live_state(wb) } else { "idle" }
}

/// This window's agent works: a turn runs, a message is held or queued, a card waits
/// or a terminal chat's program runs (the switch stops it).
pub fn busy(wb: &Workbench) -> bool {
    acp_busy(wb) || crate::agent::termchat::running(wb) > 0
}

/// [`busy`] for the window's ACP agent only.
fn acp_busy(wb: &Workbench) -> bool {
    wb.agent.any_running()
        || wb.agent.send.phase().holds_message()
        || !wb.agent.send.queued.is_empty()
        || wb.agent.cards.values().any(|c| c.answer.is_none())
        || wb.agent.conns.values().any(|c| c.queued.is_some())
}

/// The agents the project-switch question names ("Stop and Switch" stops
/// every one): the window's ACP agent while it works, else the first running terminal chat's
/// agent ("<name> (terminal agent)"), then how many more terminal chats run: "<first> is", or
/// "<first> and N [other] terminal(s) are". `true`: more than one (the detail says "them").
fn busy_agents_text(wb: &Workbench) -> (String, bool) {
    use crate::agent::termchat::State;
    let terms: Vec<String> = wb.agent.term.chats.iter().filter(|c| matches!(c.state, State::Starting | State::Running)).map(|c| c.name.clone()).collect();
    let acp = acp_busy(wb) || terms.is_empty();
    let (first, more, other) = match acp {
        true => (crate::agent::history::agent_name(wb, &wb.agent.selected.clone()), terms.len(), ""),
        false => (terms[0].clone(), terms.len() - 1, "other "),
    };
    match more {
        0 => (format!("{first} is"), false),
        1 => (format!("{first} and 1 {other}terminal are"), true),
        n => (format!("{first} and {n} {other}terminals are"), true),
    }
}

/// The agent colour of a chat (the chat header's agent square); it lives with the
/// marks.
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use crate::mark::agent_colour;

// ---------------------------------------------------------------------------- layout

/// Where the nav's "New chat" is painted (`None`: the nav is not on screen).
pub(crate) fn new_chat_rect(wb: &Workbench) -> Option<Rect> {
    (wb.am.nav.visible && wb.layout.sidebar.w > 0.0).then_some(wb.am.nav.geo.new_chat).filter(|r| r.w > 0.0)
}

/// The + of a project section's header `rr`, painted (on hover) and read again by the agent menu.
fn header_plus(m: &crate::workbench::Metrics, rr: Rect) -> Rect {
    Rect::new(rr.right() - m.px(8.0) - m.px(20.0), rr.y + ((rr.h - m.px(20.0)) * 0.5).round(), m.px(20.0), m.px(20.0))
}

/// Where the + of the header of project `key` is (the section is on screen, the nav shown); `None`:
/// it is not.
pub(crate) fn header_plus_rect(wb: &Workbench, key: &str) -> Option<Rect> {
    if !wb.am.nav.visible || wb.layout.sidebar.w <= 0.0 {
        return None;
    }
    let si = wb.am.nav.sections.iter().position(|s| s.folder.as_deref() == Some(key))?;
    let (_, rr, _) = wb.am.nav.geo.lines.iter().find(|(it, _, _)| *it == Item::Header(si))?;
    Some(header_plus(&wb.m, *rr))
}

/// The nav's rects inside the panel `r`.
fn geometry(wb: &Workbench, r: Rect) -> Geo {
    let m = wb.m;
    let inner = r.inset(m.px(8.0));
    let mut y = inner.y;
    let row = |y: f32, h: f32| Rect::new(inner.x, y, inner.w, m.px(h));
    let new_chat = row(y, 36.0);
    y = new_chat.bottom() + m.px(6.0);
    let search = row(y, 32.0);
    y = search.bottom() + m.px(8.0);
    let projects = row(y, 32.0);
    let customize = row(projects.bottom(), 32.0);
    y = customize.bottom() + m.px(12.0);
    let group = row(y, 28.0);
    let pad = m.px(3.0);
    let half = ((group.w - pad * 2.0) * 0.5).floor();
    let segments = [Rect::new(group.x + pad, group.y + pad, half, group.h - pad * 2.0), Rect::new(group.x + pad + half, group.y + pad, group.w - pad * 2.0 - half, group.h - pad * 2.0)];
    let settings = Rect::new(inner.x, inner.bottom() - m.px(32.0), inner.w, m.px(32.0));
    let list_top = group.bottom() + m.px(8.0);
    let list = Rect::new(inner.x, list_top, inner.w, (settings.y - m.px(7.0) - list_top).max(0.0));
    Geo { new_chat, search, projects, customize, group, segments, list, settings, lines: Vec::new() }
}

fn item_h(wb: &Workbench, it: Item) -> f32 {
    match it {
        Item::Header(_) => wb.m.px(HEADER_H),
        Item::Row(..) => wb.m.px(ROW_H),
    }
}

/// The top of item `i` in the list's content (before the scroll).
fn item_top(wb: &Workbench, i: usize) -> f32 {
    wb.am.nav.items.iter().take(i).map(|it| item_h(wb, *it)).sum()
}

fn content_h(wb: &Workbench) -> f32 {
    wb.am.nav.items.iter().map(|it| item_h(wb, *it)).sum()
}

// ---------------------------------------------------------------------------- paint

pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme) {
    let r = wb.layout.sidebar;
    if r.w <= 0.0 || r.h <= 0.0 {
        wb.am.nav.painted_rows = 0;
        return;
    }
    rebuild(wb);
    // the nav is a list of the chats' rows: a hidden terminal chat's title wakes now
    crate::agent::termchat::sync_lists(wb, true);
    let m = wb.m;
    crate::view_kit::panel(scene, r, th.sidebar_bg);
    let mut geo = geometry(wb, r);
    let focused = wb.focus == Focus::Sidebar && wb.quick.is_none() && wb.modal.is_none();
    let kb = focused && wb.window_focused;
    let hover = wb.am.nav.hover;
    let part = wb.am.nav.focus;
    scene.push_clip(r);

    // New chat
    let nc = geo.new_chat;
    scene.fill_rounded(nc, m.px(8.0), if hover == Some(Hover::Part(Part::NewChat)) { th.list_active_bg } else { th.surface_active });
    let isz = m.px(16.0);
    icons::draw(scene, Icon::Add, Rect::new(nc.x + m.px(10.0), nc.y + ((nc.h - isz) * 0.5).round(), isz, isz), th.text_strong);
    let label = cx.text().shape("New chat", FontId::UI, m.ui, th.text_strong);
    scene.draw_text_line(&label, Point::new(nc.x + m.px(36.0), nc.y), nc.h);
    if let Some(k) = wb.keymap.label_for(NEW_CHAT) {
        let kl = cx.text().shape(&k, FontId::UI, m.ui_small, th.text_subtle);
        scene.draw_text_line(&kl, Point::new((nc.right() - m.px(10.0) - kl.width()).round(), nc.y), nc.h);
    }
    if kb && part == Part::NewChat {
        crate::view_kit::focus_ring(scene, th, &m, nc, m.px(8.0));
    }

    // Search
    let mut style = crate::view_kit::input_style(th, &m);
    style.radius = m.px(8.0);
    style.padding = m.px(28.0);
    let sr = geo.search;
    {
        let s = &mut wb.am.nav.search;
        s.style = style;
        s.set_focused(focused && part == Part::Search);
        s.paint(scene, cx, sr);
    }
    let ssz = m.px(13.0);
    icons::draw(scene, Icon::Search, Rect::new(sr.x + m.px(9.0), sr.y + ((sr.h - ssz) * 0.5).round(), ssz, ssz), th.icon_subtle);

    // Projects, Customize
    let waiting = customize_waiting(wb);
    let page = super::pages::page(wb);
    for (p, rect, icon, text, pg) in [
        (Part::Projects, geo.projects, Icon::Folder, "Projects", super::pages::AgentPage::Projects),
        (Part::Customize, geo.customize, Icon::Customize, "Customize", super::pages::AgentPage::Customize),
    ] {
        nav_row(scene, cx, wb, th, rect, icon, text, hover == Some(Hover::Part(p)), kb && part == p, page == pg);
        if p == Part::Customize && waiting {
            let d = m.px(7.0);
            scene.fill_rounded(Rect::new(rect.right() - m.px(10.0) - d, rect.y + ((rect.h - d) * 0.5).round(), d, d), d * 0.5, th.state_warning);
        }
    }

    // By day / By project
    let g = geo.group;
    scene.fill_rounded(g, m.px(8.0), th.editor_bg);
    let sel = if wb.am.nav.group_by == GroupBy::Day { 0 } else { 1 };
    for (i, (seg, text)) in geo.segments.iter().zip(["By day", "By project"]).enumerate() {
        if i == sel {
            scene.fill_rounded(*seg, m.px(6.0), th.list_active_bg);
        } else if hover == Some(Hover::Segment(i)) {
            scene.fill_rounded(*seg, m.px(6.0), th.list_hover_bg);
        }
        let l = cx.text().shape(text, FontId::UI, m.ui_small, if i == sel { th.text_strong } else { th.desc_fg });
        scene.draw_text_line(&l, Point::new((seg.x + (seg.w - l.width()) * 0.5).round(), seg.y), seg.h);
    }
    if kb && part == Part::Group {
        crate::view_kit::focus_ring(scene, th, &m, g, m.px(8.0));
    }

    // The list
    paint_list(wb, scene, cx, th, &mut geo, focused, kb);

    // Settings, pinned to the bottom
    let st = geo.settings;
    scene.fill_rect(Rect::new(st.x, st.y - m.px(7.0), st.w, 1.0), th.panel_divider);
    nav_row(scene, cx, wb, th, st, Icon::Gear, "Settings", hover == Some(Hover::Part(Part::Settings)), kb && part == Part::Settings, page == super::pages::AgentPage::Settings);

    scene.pop_clip();
    crate::view_kit::panel_finish(scene, r, m.px(crate::workbench::paint::PANEL_RADIUS), th.frame_bg, th.panel_outline);
    wb.am.nav.geo = geo;
}

#[allow(clippy::too_many_arguments)]
fn nav_row(scene: &mut Scene, cx: &mut Cx, wb: &Workbench, th: &UiTheme, r: Rect, icon: Icon, text: &str, hover: bool, ring: bool, active: bool) {
    let m = wb.m;
    // the row of the page on screen
    if active {
        scene.fill_rounded(r, m.px(6.0), th.surface_active);
    } else if hover {
        scene.fill_rounded(r, m.px(6.0), th.list_hover_bg);
    }
    let isz = m.px(16.0);
    icons::draw(scene, icon, Rect::new(r.x + m.px(10.0), r.y + ((r.h - isz) * 0.5).round(), isz, isz), th.icon_subtle);
    let l = cx.text().shape(text, FontId::UI, m.ui, if active { th.text_strong } else { th.sidebar_fg });
    scene.draw_text_line(&l, Point::new(r.x + m.px(36.0), r.y), r.h);
    if ring {
        crate::view_kit::focus_ring(scene, th, &m, r, m.px(6.0));
    }
}

/// A routine waits for approval or a Vault card waits (the Customize dot): the
/// routines keep no "waits for approval" state yet and Vault has not shipped, so no
/// dot is shown.
fn customize_waiting(wb: &Workbench) -> bool {
    let _ = wb;
    false
}

#[allow(clippy::too_many_arguments)]
fn paint_list(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, th: &UiTheme, geo: &mut Geo, focused: bool, kb: bool) {
    let m = wb.m;
    let list = geo.list;
    let total = content_h(wb);
    let max = (total - list.h).max(0.0);
    wb.am.nav.scroll = wb.am.nav.scroll.clamp(0.0, max);
    let scroll = wb.am.nav.scroll;
    let bar = total > list.h;
    let row_w = list.w - if bar { m.px(6.0) } else { 0.0 };
    let cur = current(wb);
    let live = live_state(wb);
    let hover = wb.am.nav.hover;
    let focus_item = if wb.am.nav.focus == Part::List { wb.am.nav.focus_item } else { None };
    // what the marks sit on: the side bar and its row states
    let bgs = mark::row_backgrounds(th);
    let mut painted = 0;
    if wb.am.nav.items.is_empty() {
        let text = if wb.am.nav.search.text().trim().is_empty() { "No chats yet. Start one with New chat." } else { "No chats match." };
        let l = crate::view_kit::ellipsize(cx, text, FontId::UI, m.ui, list.w - m.px(20.0), th.text_subtle);
        scene.draw_text_line(&l, Point::new((list.x + (list.w - l.width()) * 0.5).round(), list.y + m.px(12.0)), m.px(22.0));
    }
    scene.push_clip(list);
    let mut y = list.y - scroll;
    let n = wb.am.nav.items.len();
    for i in 0..n {
        let it = wb.am.nav.items[i];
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
                let s = &wb.am.nav.sections[si];
                let mut x = rr.x + m.px(10.0);
                if s.folder.is_some() {
                    let c = m.px(8.0);
                    icons::draw(scene, if s.collapsed { Icon::ChevronRight } else { Icon::ChevronDown }, Rect::new(x, rr.y + ((h - c) * 0.5).round(), c, c), th.icon_subtle);
                    x += c + m.px(6.0);
                }
                let tl = cx.text().shape(&s.title, crate::workbench::UI_SEMIBOLD, m.ui_small, th.desc_fg);
                scene.draw_text_line(&tl, Point::new(x, rr.y), h);
                x += tl.width() + m.px(6.0);
                if let Some(tag) = &s.tag {
                    let tg = cx.text().shape(tag, FontId::UI, m.ui_small, th.fg);
                    let tr = Rect::new(x, rr.y + ((h - m.px(18.0)) * 0.5).round(), tg.width() + m.px(12.0), m.px(18.0));
                    let bg = if tag.starts_with("WSL") { th.tag_success_bg } else { th.tag_info_bg };
                    scene.fill_rounded(tr, m.px(4.0), bg);
                    scene.draw_text_line(&tg, Point::new(tr.x + m.px(6.0), tr.y), tr.h);
                }
                let plus = header_plus(&m, rr);
                let show_plus = s.folder.as_deref().is_some_and(|f| !f.is_empty()) && matches!(hover, Some(Hover::Header(x) | Hover::HeaderPlus(x)) if x == si);
                if show_plus {
                    crate::view_kit::icon_button(scene, th, plus, hover == Some(Hover::HeaderPlus(si)), |sc, r, c| icons::draw(sc, Icon::Add, r, c));
                }
                geo.lines.push((it, rr, if show_plus { plus } else { Rect::ZERO }));
            }
            Item::Row(si, ri) => {
                painted += 1;
                let row = wb.am.nav.sections[si].rows[ri].clone();
                let on_screen = is_current(&cur, &row);
                let hovered = matches!(hover, Some(Hover::Row(a, b) | Hover::More(a, b)) if a == si && b == ri);
                if on_screen {
                    scene.fill_rounded(rr, m.px(6.0), if focused { th.list_active_bg } else { th.list_inactive_bg });
                } else if hovered {
                    scene.fill_rounded(rr, m.px(6.0), th.list_hover_bg);
                }
                let keyboard = kb && focus_item == Some(i);
                if keyboard {
                    scene.border(rr, 1.0, m.px(6.0), th.list_focus_outline);
                }
                let mr = mark_rect(&m, rr);
                let tx = mr.right() + m.px(8.0);
                let more = Rect::new(rr.right() - m.px(8.0) - m.px(22.0), rr.y + ((h - m.px(22.0)) * 0.5).round(), m.px(22.0), m.px(22.0));
                let fg = if on_screen { th.text_strong } else { th.sidebar_fg };
                // the state slot: exactly one of the warning dot, the running dot, the pin, or a word
                // ("handed off", "ended"); the title's text ends 8 px before it, whatever the word's width
                let handed = crate::agent::handoff::handed_off(wb, &row.agent, &row.id).is_some();
                let term_state = crate::agent::termchat::is_terminal(&row.agent).then(|| crate::agent::termchat::row_state_in(wb, &row.folder, &row.agent, &row.id)).flatten();
                let word = if handed {
                    Some("handed off")
                } else if term_state == Some("ended") {
                    Some("ended")
                } else {
                    None
                };
                let word_l = word.map(|w| cx.text().shape(w, FontId::UI, m.ui_small, th.text_subtle));
                let slot_x = word_l.as_ref().map_or(more.x, |l| (more.right() - l.width()).min(more.x));
                let tw = (slot_x - m.px(8.0) - tx).max(0.0);
                let title = if row.highlights.is_empty() {
                    crate::view_kit::ellipsize(cx, &row.title, FontId::UI, m.ui, tw, fg)
                } else {
                    crate::quick_input::shape_highlighted(cx, &row.title, &row.highlights, m.ui, fg, th.list_highlight_fg)
                };
                scene.push_clip(Rect::new(tx, rr.y, tw, h));
                scene.draw_text_line(&title, Point::new(tx, rr.y), h);
                scene.pop_clip();
                // the slot and the mark are painted after the title
                if hovered || keyboard {
                    crate::view_kit::icon_button(scene, th, more, hover == Some(Hover::More(si, ri)), |sc, r, c| icons::draw(sc, Icon::Ellipsis, r, c));
                } else if let Some(l) = &word_l {
                    scene.draw_text_line(l, Point::new(more.right() - l.width(), rr.y), h);
                } else if let Some(ts) = term_state {
                    // a terminal chat: the Brass dot while it waits, the grey dot while
                    // its program reports working ("ended" is the word above)
                    let d = m.px(6.0);
                    let dot = Rect::new(more.right() - m.px(8.0) - d, rr.y + ((h - d) * 0.5).round(), d, d);
                    match ts {
                        "waiting" => scene.fill_rounded(dot, d * 0.5, th.state_warning),
                        "running" => scene.fill_rounded(dot, d * 0.5, th.desc_fg),
                        _ => {}
                    }
                } else {
                    let d = m.px(6.0);
                    let dot = Rect::new(more.right() - m.px(8.0) - d, rr.y + ((h - d) * 0.5).round(), d, d);
                    match (on_screen, live, row.pinned) {
                        (true, "waiting", _) => scene.fill_rounded(dot, d * 0.5, th.state_warning),
                        (true, "running", _) => scene.fill_rounded(dot, d * 0.5, th.desc_fg),
                        (_, _, true) => paint_pin(scene, Rect::new(more.right() - m.px(12.0) - m.px(5.0), rr.y + ((h - m.px(12.0)) * 0.5).round(), m.px(12.0), m.px(12.0)), th.icon_subtle),
                        _ => {}
                    }
                }
                // the agent's mark: a logo, drawn as it is, or the shape of its kind; never dimmed
                mark::paint_on(scene, cx, th, &m, mr, &row.mark, &row.agent, &bgs);
                geo.lines.push((it, rr, more));
            }
        }
    }
    scene.pop_clip();
    if bar {
        let track = Rect::new(list.right() - m.px(6.0), list.y, m.px(6.0), list.h);
        let th_h = (list.h * list.h / total).max(m.px(20.0));
        let ty = track.y + (track.h - th_h) * (scroll / max.max(1.0));
        scene.fill_rounded(Rect::new(track.x + m.px(1.0), ty, m.px(4.0), th_h), m.px(2.0), th.slider);
    }
    wb.am.nav.painted_rows = painted;
}

/// A pin mark: a round head on a short needle.
pub(crate) fn paint_pin(scene: &mut Scene, r: Rect, c: Color) {
    let head = (r.w * 0.55).round();
    scene.fill_rounded(Rect::new(r.x + (r.w - head) * 0.5, r.y, head, head), head * 0.5, c);
    let w = (r.w * 0.14).max(1.0);
    scene.fill_rect(Rect::new((r.x + (r.w - w) * 0.5).round(), r.y + head - 1.0, w, r.h - head + 1.0), c);
}

// ---------------------------------------------------------------------------- pointer

fn hit(wb: &Workbench, pos: Point) -> Option<Hover> {
    let g = &wb.am.nav.geo;
    if !wb.layout.sidebar.contains(pos) {
        return None;
    }
    for (p, r) in [(Part::NewChat, g.new_chat), (Part::Search, g.search), (Part::Projects, g.projects), (Part::Customize, g.customize), (Part::Settings, g.settings)] {
        if r.contains(pos) {
            return Some(Hover::Part(p));
        }
    }
    for (i, s) in g.segments.iter().enumerate() {
        if s.contains(pos) {
            return Some(Hover::Segment(i));
        }
    }
    if !g.list.contains(pos) {
        return None;
    }
    for (it, r, b) in &g.lines {
        if !r.contains(pos) {
            continue;
        }
        return Some(match *it {
            Item::Header(si) if b.contains(pos) => Hover::HeaderPlus(si),
            Item::Header(si) => Hover::Header(si),
            Item::Row(si, ri) if b.contains(pos) => Hover::More(si, ri),
            Item::Row(si, ri) => Hover::Row(si, ri),
        });
    }
    None
}

/// The tooltip of the nav item under `pos`: a chat row's full title, then
/// "<agent> · <project or No project> · <date and time>" and "N messages"; the row's
/// `···` button and the header plus are named.
pub fn tooltip_at(wb: &mut Workbench, pos: Point) -> Option<(Rect, String)> {
    let h = hit(wb, pos)?;
    let rect_of = |wb: &Workbench, it: Item| wb.am.nav.geo.lines.iter().find(|(i, _, _)| *i == it).map(|(_, r, b)| (*r, *b));
    match h {
        Hover::Row(si, ri) => {
            let r = wb.am.nav.sections.get(si)?.rows.get(ri)?.clone();
            let (rect, _) = rect_of(wb, Item::Row(si, ri))?;
            let root = super::scratch::root().ok();
            let project = project_of(&r.folder, root.as_deref());
            let (_, when) = crate::agent::history::when(wb, r.updated_ms);
            Some((rect, row_tooltip(wb, &r, &project, &when)))
        }
        Hover::More(si, ri) => rect_of(wb, Item::Row(si, ri)).map(|(_, b)| (b, "More actions".to_string())),
        Hover::HeaderPlus(si) => {
            let name = wb.am.nav.sections.get(si)?.title.clone();
            rect_of(wb, Item::Header(si)).map(|(_, b)| (b, format!("New chat in {name}")))
        }
        _ => None,
    }
}

/// Pointer events over the nav (the workbench routes them here in Agent Mode). Returns:
/// used.
pub fn pointer(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    match ev {
        Event::MouseMove { pos, .. } => {
            let h = hit(wb, *pos);
            if h != wb.am.nav.hover {
                wb.am.nav.hover = h;
                cx.request_redraw();
            }
            if wb.am.nav.search.is_focused() {
                wb.am.nav.search.event(ev, cx);
            }
            h.is_some()
        }
        Event::MouseLeave => {
            wb.am.nav.hover = None;
            false
        }
        Event::Scroll { delta, pos, .. } if wb.am.nav.geo.list.contains(*pos) => {
            wb.am.nav.scroll += delta.y;
            cx.request_redraw();
            true
        }
        Event::MouseUp { .. } => {
            wb.am.nav.search.event(ev, cx);
            false
        }
        Event::MouseDown { button, pos, .. } => {
            let h = hit(wb, *pos);
            wb.am.nav.hover = h;
            cx.request_redraw();
            match (h, button) {
                (Some(Hover::Part(Part::Search)), MouseButton::Left) => {
                    wb.am.nav.focus = Part::Search;
                    wb.am.nav.search.event(ev, cx);
                }
                (Some(Hover::Part(p)), MouseButton::Left) => {
                    wb.am.nav.focus = p;
                    activate(wb, cx, p, false);
                }
                (Some(Hover::Segment(i)), MouseButton::Left) => {
                    wb.am.nav.focus = Part::Group;
                    set_group(wb, if i == 0 { GroupBy::Day } else { GroupBy::Project });
                }
                (Some(Hover::Header(si)), MouseButton::Left) => toggle_section(wb, si, None),
                (Some(Hover::HeaderPlus(si)), MouseButton::Left) => {
                    if let Some(f) = wb.am.nav.sections.get(si).and_then(|s| s.folder.clone()) {
                        let at = header_plus_rect(wb, &f).map(|r| (crate::agent::menu::Control::SectionPlus(f.clone()), r));
                        new_chat_in(wb, cx, &f, at, false);
                    }
                }
                (Some(Hover::Row(si, ri)), MouseButton::Left) => {
                    focus_row_at(wb, si, ri);
                    if let Some(r) = wb.am.nav.sections.get(si).and_then(|s| s.rows.get(ri)).cloned() {
                        open_row(wb, cx, r);
                    }
                }
                (Some(Hover::More(si, ri) | Hover::Row(si, ri)), _) => {
                    focus_row_at(wb, si, ri);
                    if let Some(r) = wb.am.nav.sections.get(si).and_then(|s| s.rows.get(ri)).cloned() {
                        row_menu(wb, *pos, &r);
                    }
                }
                _ => {}
            }
            true
        }
        _ => false,
    }
}

fn focus_row_at(wb: &mut Workbench, si: usize, ri: usize) {
    let nav = &mut wb.am.nav;
    nav.focus = Part::List;
    nav.focus_item = nav.items.iter().position(|it| *it == Item::Row(si, ri));
}

fn set_group(wb: &mut Workbench, g: GroupBy) {
    if wb.am.nav.group_by != g {
        wb.am.nav.group_by = g;
        wb.am.nav.scroll = 0.0;
        save_state(wb);
    }
}

/// Collapse or expand a project section (`want`: the state; `None`: toggle). Stored.
fn toggle_section(wb: &mut Workbench, si: usize, want: Option<bool>) {
    let Some(f) = wb.am.nav.sections.get(si).and_then(|s| s.folder.clone()) else { return };
    let collapsed = wb.am.nav.collapsed.contains(&f);
    let to = want.unwrap_or(!collapsed);
    if to == collapsed {
        return;
    }
    if to {
        wb.am.nav.collapsed.insert(f);
    } else {
        wb.am.nav.collapsed.remove(&f);
    }
    save_state(wb);
}

fn row_menu(wb: &mut Workbench, pos: Point, r: &Row) {
    let a = |what: &str| json!({"do": what, "folder": r.folder, "agent": r.agent, "id": r.id, "title": r.title});
    let mut entries = vec![
        MenuEntry::with_args(if r.pinned { "Unpin" } else { "Pin" }, CHAT_ACTION, a(if r.pinned { "unpin" } else { "pin" })),
        MenuEntry::with_args("Rename...", CHAT_ACTION, a("rename")),
        MenuEntry::with_args("Open in New Window", CHAT_ACTION, a("newWindow")),
        MenuEntry::with_args("Open in Editor", CHAT_ACTION, a("openInEditor")),
        MenuEntry::with_args("Delete...", CHAT_ACTION, a("delete")),
    ];
    // a terminal chat whose program runs in this window: stop exactly it
    if crate::agent::termchat::is_terminal(&r.agent) && crate::agent::termchat::is_running_in(wb, &r.folder, &r.agent, &r.id) {
        // the Terminal entry says "Stop Terminal"; an old definition keeps its words
        let label = if crate::agent::termchat::is_shell(&r.agent) { "Stop Terminal" } else { "Stop Terminal Agent" };
        entries.push(MenuEntry::with_args(label, "workbench.action.chat.terminal.stop", json!({"chat": r.id})));
    }
    wb.open_context_menu(pos, entries);
}

// ---------------------------------------------------------------------------- keyboard

/// A key or text event while the nav has the keyboard.
pub fn key(wb: &mut Workbench, ev: &Event, cx: &mut Cx) {
    cx.request_redraw();
    let part = wb.am.nav.focus;
    let (k, mods) = match ev {
        Event::KeyDown { key, mods, .. } => (Some(*key), *mods),
        _ => (None, ferrum_gfx::Modifiers::NONE),
    };
    // Tab / Shift+Tab move between the parts
    if k == Some(Key::Tab) {
        let i = PARTS.iter().position(|p| *p == part).unwrap_or(0);
        let next = if mods.shift { (i + PARTS.len() - 1) % PARTS.len() } else { (i + 1) % PARTS.len() };
        set_part(wb, PARTS[next]);
        return;
    }
    if part == Part::Search {
        if k == Some(Key::Escape) {
            if wb.am.nav.search.text().is_empty() {
                back_to_composer(wb, cx);
            } else {
                wb.am.nav.search.set_text("");
            }
            return;
        }
        if k == Some(Key::Down) {
            set_part(wb, Part::List);
            return;
        }
        if k == Some(Key::Enter) {
            set_part(wb, Part::List);
            if let Some(r) = focused_row(wb) {
                open_row(wb, cx, r);
            }
            return;
        }
        wb.am.nav.search.event(ev, cx);
        wb.am.nav.scroll = 0.0;
        return;
    }
    // typing moves the focus to Search with the character
    if let Event::TextInput(t) = ev {
        if part == Part::List && !t.is_empty() && !t.chars().any(char::is_control) {
            set_part(wb, Part::Search);
            let s = &mut wb.am.nav.search;
            let cur = format!("{}{t}", s.text());
            s.set_text(cur);
        }
        return;
    }
    let Some(k) = k else { return };
    if k == Key::Escape {
        back_to_composer(wb, cx);
        return;
    }
    match part {
        Part::Group => match k {
            Key::Left => set_group(wb, GroupBy::Day),
            Key::Right => set_group(wb, GroupBy::Project),
            Key::Enter | Key::Space => set_group(wb, if wb.am.nav.group_by == GroupBy::Day { GroupBy::Project } else { GroupBy::Day }),
            _ => {}
        },
        Part::List => list_key(wb, cx, k, mods),
        p => {
            if matches!(k, Key::Enter | Key::Space) {
                activate(wb, cx, p, true);
            }
        }
    }
}

fn list_key(wb: &mut Workbench, cx: &mut Cx, k: Key, mods: ferrum_gfx::Modifiers) {
    let rows: Vec<usize> = wb.am.nav.items.iter().enumerate().filter(|(_, it)| matches!(it, Item::Row(..))).map(|(i, _)| i).collect();
    let cur = wb.am.nav.focus_item;
    let pos = cur.and_then(|c| rows.iter().position(|r| *r == c));
    let go = |wb: &mut Workbench, i: Option<usize>| {
        if let Some(i) = i {
            wb.am.nav.focus_item = Some(i);
            reveal_item(wb, i);
        }
    };
    match k {
        Key::Down => go(wb, pos.map_or(rows.first().copied(), |p| rows.get(p + 1).or(rows.get(p)).copied())),
        Key::Up => go(wb, pos.map_or(rows.first().copied(), |p| rows.get(p.saturating_sub(1)).copied())),
        Key::Home => go(wb, rows.first().copied()),
        Key::End => go(wb, rows.last().copied()),
        Key::Enter => {
            if let Some(r) = focused_row(wb) {
                open_row(wb, cx, r);
            }
        }
        Key::F(2) => {
            if let Some(r) = focused_row(wb) {
                rename_row(wb, r);
            }
        }
        Key::Delete => {
            if let Some(r) = focused_row(wb) {
                delete_row(wb, r);
            }
        }
        Key::F(10) if mods.shift => menu_for_focused(wb),
        Key::ContextMenu => menu_for_focused(wb),
        Key::Left | Key::Right => {
            // a project's section: Left collapses, Right expands
            if let Some(Item::Row(si, _)) = cur.and_then(|c| wb.am.nav.items.get(c).copied()) {
                toggle_section(wb, si, Some(k == Key::Left));
                rebuild(wb);
                let first_of = wb.am.nav.items.iter().position(|it| matches!(it, Item::Row(s, _) if *s == si));
                if first_of.is_some() {
                    wb.am.nav.focus_item = first_of;
                } else {
                    // collapsed: the focus goes to the next visible row
                    wb.am.nav.focus_item = wb.am.nav.items.iter().position(|it| matches!(it, Item::Row(s, _) if *s > si)).or(first_row(&wb.am.nav.items));
                }
            }
        }
        _ => {}
    }
}

fn menu_for_focused(wb: &mut Workbench) {
    let Some(r) = focused_row(wb) else { return };
    let i = wb.am.nav.focus_item.unwrap_or(0);
    let at = wb.am.nav.geo.lines.iter().find(|(it, _, _)| Some(*it) == wb.am.nav.items.get(i).copied()).map(|(_, rr, _)| Point::new(rr.x + rr.w * 0.5, rr.bottom()));
    let pos = at.unwrap_or(Point::new(wb.layout.sidebar.x + 20.0, wb.layout.sidebar.y + 200.0));
    row_menu(wb, pos, &r);
}

fn reveal_item(wb: &mut Workbench, i: usize) {
    let top = item_top(wb, i);
    let h = wb.m.px(ROW_H);
    let list_h = wb.am.nav.geo.list.h;
    let nav = &mut wb.am.nav;
    if top < nav.scroll {
        nav.scroll = top;
    } else if top + h > nav.scroll + list_h && list_h > 0.0 {
        nav.scroll = top + h - list_h;
    }
}

fn focused_row(wb: &Workbench) -> Option<Row> {
    let nav = &wb.am.nav;
    nav.focus_item.and_then(|i| nav.items.get(i)).and_then(|it| row_of(&nav.sections, *it)).cloned()
}

fn set_part(wb: &mut Workbench, p: Part) {
    rebuild(wb);
    let nav = &mut wb.am.nav;
    nav.focus = p;
    if p == Part::List && nav.focus_item.is_none_or(|i| !matches!(nav.items.get(i), Some(Item::Row(..)))) {
        nav.focus_item = first_row(&nav.items);
    }
    if p == Part::Search {
        nav.search.set_focused(true);
        nav.search.select_all();
    }
}

/// Give the nav the keyboard at `p` (shows it when hidden).
pub fn focus(wb: &mut Workbench, cx: &mut Cx, p: Part) {
    if !wb.am.nav.visible {
        wb.am.nav.visible = true;
        save_state(wb);
    }
    wb.focus_sidebar(cx);
    set_part(wb, p);
    cx.request_redraw();
}

fn back_to_composer(wb: &mut Workbench, cx: &mut Cx) {
    wb.am.nav.search.set_focused(false);
    crate::agent::open_chat(wb, cx);
}

/// Enter / a click on a part.
fn activate(wb: &mut Workbench, cx: &mut Cx, p: Part, keyboard: bool) {
    match p {
        // in a project: the agent menu at this button, nothing starts until a row is picked (the
        // flows after a switch and without a project call `agent::new_chat`, the cards show)
        Part::NewChat if wb.workspace.is_some() && !wb.trust.scratch => {
            let at = wb.am.nav.geo.new_chat;
            crate::agent::menu::open_agent_menu(wb, cx, Some((crate::agent::menu::Control::NavNewChat, at)), keyboard);
        }
        Part::NewChat => {
            wb.run_command(cx, NEW_CHAT, &Value::Null);
        }
        Part::Search => set_part(wb, Part::Search),
        Part::Projects => super::pages::show(wb, cx, super::pages::AgentPage::Projects),
        Part::Customize => super::pages::show(wb, cx, super::pages::AgentPage::Customize),
        Part::Settings => super::pages::show(wb, cx, super::pages::AgentPage::Settings),
        Part::Group => set_group(wb, if wb.am.nav.group_by == GroupBy::Day { GroupBy::Project } else { GroupBy::Day }),
        Part::List => {}
    }
}

// ---------------------------------------------------------------------------- project pick

/// The project chip of an empty chat: a Quick Pick "Start this chat in" with "No
/// project", the projects of the Projects page (local and remote, with their host tags),
/// "Open folder..." and "Connect to WSL, SSH or a container...".
pub(crate) fn projects_pick(wb: &mut Workbench) {
    use crate::quick_input::QuickItem;
    let mut items = vec![QuickItem { label: "No project".into(), description: "a private scratch folder".into(), id: "none".into(), ..Default::default() }];
    for p in super::projects::build(wb).into_iter().take(30) {
        let description = match &p.tag {
            Some(t) => format!("{} [{t}]", p.parent),
            None => p.parent.clone(),
        };
        items.push(QuickItem { label: p.name, description, id: format!("project:{}", p.key), ..Default::default() });
    }
    items.push(QuickItem { label: "Open folder...".into(), id: "open".into(), ..Default::default() });
    // (The remote menu command is core: with Remote off the entry would do nothing.)
    if wb.features.on(crate::features::Feature::Remote) {
        items.push(QuickItem { label: "Connect to WSL, SSH or a container...".into(), id: "connect".into(), ..Default::default() });
    }
    crate::quick_input::open_pick(wb, "Start this chat in", items, |wb, cx, it| match it.id.as_str() {
        "none" => {
            wb.run_command(cx, NEW_CHAT_NO_PROJECT, &Value::Null);
        }
        "open" => {
            wb.run_command(cx, "workbench.action.files.openFolder", &Value::Null);
        }
        "connect" => {
            wb.run_command(cx, "workbench.action.remote.showMenu", &Value::Null);
        }
        id => {
            if let Some(k) = id.strip_prefix("project:") {
                new_chat_in(wb, cx, k, None, true);
            }
        }
    });
}

// ---------------------------------------------------------------------------- actions

fn summary(r: &Row) -> Summary {
    Summary { agent: r.agent.clone(), agent_name: None, id: r.id.clone(), title: r.title.clone(), created_ms: 0, updated_ms: r.updated_ms, messages: r.messages }
}

fn rename_row(wb: &mut Workbench, r: Row) {
    let title = r.title.clone();
    crate::quick_input::open_prompt(wb, "Rename the chat (empty: the agent's own title)", &title, Some(0..title.len()), move |wb, _cx, t| {
        crate::agent::history::rename_in(wb, &r.folder, &r.agent, &r.id, &t);
    });
}

fn delete_row(wb: &mut Workbench, r: Row) {
    let s = summary(&r);
    crate::agent::history::delete_in(wb, &r.folder, s);
}

/// Where a switch goes.
#[derive(Clone, Debug)]
enum Target {
    Folder(PathBuf),
    /// A remote project: the window connects to its host and opens it light there.
    Remote(crate::host::Authority, ferrum_remote::RemotePath, String),
    NoProject,
}

/// What follows the switch.
#[derive(Clone, Debug)]
pub(crate) enum Then {
    Open(Row),
    NewChat,
}

/// Open chat `r`: in this folder as "Show Chats..." does; in another one after a light
/// folder switch (asked first while this window's agent works).
pub(crate) fn open_row(wb: &mut Workbench, cx: &mut Cx, r: Row) {
    let here = crate::agent::history::folder(wb).map(|(k, _)| k);
    if here.as_deref() == Some(r.folder.as_str()) {
        crate::agent::history::open_past(wb, cx, summary(&r));
        crate::agent::open_chat(wb, cx);
        return;
    }
    let Some(path) = local_path(&r.folder) else {
        // a remote project: the host switch, then the chat
        match remote_target(wb, &r.folder) {
            Some((a, rp)) => guarded_switch(wb, cx, Target::Remote(a, rp, r.folder.clone()), Then::Open(r)),
            None => wb.notify(crate::notify::Level::Info, &format!("{} cannot be opened from here.", folder_name(&r.folder))),
        }
        return;
    };
    if !path.is_dir() {
        wb.notify(crate::notify::Level::Warning, &format!("The folder {} does not exist any more.", crate::pathfmt::path(&path)));
        return;
    }
    guarded_switch(wb, cx, Target::Folder(path), Then::Open(r));
}

/// Whether a new chat in project `key` is this window's project, in a project (not a scratch chat):
/// the New chat controls of that project open the agent menu and start nothing.
pub(crate) fn menu_here(wb: &Workbench, key: &str) -> bool {
    wb.workspace.is_some() && !wb.trust.scratch && crate::agent::history::folder(wb).is_some_and(|(k, _)| k == key)
}

/// A new chat in project `key` (the section's plus, the Projects page). In the project this window is
/// in, the agent menu opens at `at` (the control and where it is; `keyboard`: the agent used last is
/// highlighted) and nothing starts until a row is picked; `at: None` (no control: the command by a
/// script or the palette): the menu where Ctrl+N opens it. Another project: the switch, then the
/// chat as before.
pub(crate) fn new_chat_in(wb: &mut Workbench, cx: &mut Cx, key: &str, at: Option<(crate::agent::menu::Control, Rect)>, keyboard: bool) {
    let here = crate::agent::history::folder(wb).map(|(k, _)| k);
    if here.as_deref() == Some(key) {
        match at.filter(|_| menu_here(wb, key)) {
            Some(at) => crate::agent::menu::open_agent_menu(wb, cx, Some(at), keyboard),
            None => {
                wb.run_command(cx, NEW_CHAT, &Value::Null);
            }
        }
        return;
    }
    if local_path(key).is_none() {
        match remote_target(wb, key) {
            Some((a, rp)) => guarded_switch(wb, cx, Target::Remote(a, rp, key.to_string()), Then::NewChat),
            None => wb.notify(crate::notify::Level::Info, &format!("{} cannot be opened from here.", folder_name(key))),
        }
        return;
    }
    match local_path(key).filter(|p| p.is_dir()) {
        Some(p) => guarded_switch(wb, cx, Target::Folder(p), Then::NewChat),
        None => wb.notify(crate::notify::Level::Info, &format!("{} cannot be opened from here.", folder_name(key))),
    }
}

/// `ferrum --agent` arguments that open project `key` in a window of its own.
pub(crate) fn window_args(wb: &Workbench, key: &str) -> Option<Vec<String>> {
    if let Some(p) = local_path(key) {
        return Some(vec!["--agent".into(), p.to_string_lossy().into_owned()]);
    }
    let (a, rp) = remote_target(wb, key)?;
    let auth = crate::host::RemoteHost::new(a, None).authority_arg();
    Some(vec!["--agent".into(), "--remote".into(), auth, rp.display().into_owned()])
}

/// The window's folder opened light (local or remote): what a remote row asked for
/// follows (the chat, or a new chat), and a project removed from the list returns.
pub(crate) fn opened(wb: &mut Workbench, cx: &mut Cx) {
    let here = crate::agent::history::folder(wb).map(|(k, _)| k);
    if let Some(k) = here.as_deref()
        && crate::agent::history::index(wb).hidden_projects.iter().any(|h| h == k)
    {
        crate::agent::history::index(wb).hide_project(k, false);
        crate::agent::history::save(wb);
    }
    let Some((key, then)) = wb.am.nav.after_open.take() else { return };
    if here.as_deref() != Some(key.as_str()) {
        return;
    }
    crate::agent::history::skip_reopen(wb);
    match then {
        Then::Open(r) => {
            crate::agent::history::open_past(wb, cx, summary(&r));
            crate::agent::open_chat(wb, cx);
        }
        Then::NewChat => {
            crate::agent::new_chat(wb, cx);
            crate::agent::open_chat(wb, cx);
        }
    }
    cx.request_redraw();
}

/// Switch this window's project, asking first while its agent works.
fn guarded_switch(wb: &mut Workbench, cx: &mut Cx, target: Target, then: Then) {
    if !busy(wb) {
        switch_now(wb, cx, target, then);
        return;
    }
    let (agents, several) = busy_agents_text(wb);
    let it = if several { "them" } else { "it" };
    let project = if wb.trust.scratch { "a chat without a project".to_string() } else { super::layout::project_name(wb) };
    let detail = match &target {
        Target::Folder(p) => format!("Switching to {} stops {it}. Open the chat in a new window to keep both.", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
        Target::Remote(_, _, key) => format!("Switching to {} stops {it}. Open the chat in a new window to keep both.", folder_name(key)),
        Target::NoProject => format!("Starting a chat without a project stops {it}. Open a new window to keep both."),
    };
    let m = crate::modal::Modal::new(&format!("{agents} still working in {project}."), &detail, &["Stop and Switch", "Open in New Window", "Cancel"], 2, move |wb, cx, c| match c {
        0 => switch_now(wb, cx, target.clone(), then.clone()),
        1 => {
            let args = match &target {
                Target::Folder(p) => vec!["--agent".to_string(), p.to_string_lossy().into_owned()],
                Target::Remote(_, _, key) => window_args(wb, key).unwrap_or_else(|| vec!["--agent".to_string()]),
                Target::NoProject => vec!["--agent".to_string()],
            };
            spawn_window(wb, args);
        }
        _ => {}
    })
    .irreversible(0);
    wb.show_modal(m);
}

/// Start `ferrum <args>` as a window of its own (scripted runs, headless or windowed, only
/// record it: `workbench_cmds::records_new_windows`).
pub(crate) fn spawn_window(wb: &mut Workbench, args: Vec<String>) {
    // Every caller is Agent Mode's navigation; reached some other way with Agents off it starts nothing.
    if crate::features::refused(wb, crate::features::Feature::Agents, "spawn_window") {
        return;
    }
    if crate::commands::workbench_cmds::records_new_windows(wb.headless, wb.commands.test_mode) {
        wb.am.nav.new_windows.push(args);
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            wb.notify(crate::notify::Level::Error, &format!("Could not open a new window: {e}"));
            return;
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(&args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    match ferrum_platform::process::spawn_detached(&mut cmd) {
        Ok(mut child) => {
            let _ = std::thread::Builder::new().name("new-window-reap".into()).spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => wb.notify(crate::notify::Level::Error, &format!("Could not open a new window: {e}")),
    }
}

fn switch_now(wb: &mut Workbench, cx: &mut Cx, target: Target, then: Then) {
    match target {
        Target::Folder(p) => {
            super::light::open_project(wb, cx, &p);
            let opened = wb.workspace.as_ref().and_then(|w| w.local_root()).is_some_and(|r| ferrum_platform::paths::eq(&r, &p));
            if !opened {
                return;
            }
            match then {
                Then::Open(r) => {
                    crate::agent::history::skip_reopen(wb);
                    crate::agent::history::open_past(wb, cx, summary(&r));
                    crate::agent::open_chat(wb, cx);
                }
                Then::NewChat => {
                    crate::agent::history::skip_reopen(wb);
                    crate::agent::new_chat(wb, cx);
                }
            }
        }
        Target::Remote(..) if !wb.features.on(crate::features::Feature::Remote) => {
            // (Nothing is left pending for a switch that cannot happen.)
            wb.notify(crate::notify::Level::Info, "Remote development is turned off.");
        }
        Target::Remote(a, rp, key) => {
            // the connection opens the folder later: the chat follows in `opened`
            wb.am.nav.after_open = Some((key, then));
            super::light::open_remote_project(wb, cx, a, rp);
        }
        Target::NoProject => {
            super::light::close_project(wb, cx);
            super::scratch::new_chat(wb);
            crate::agent::new_chat(wb, cx);
        }
    }
    cx.request_redraw();
}

/// New Chat (`ctrl+n`): a new chat in the current project; in a scratch chat, a new chat
/// without a project (its own scratch folder at its first message).
fn new_chat(wb: &mut Workbench, cx: &mut Cx) {
    if wb.trust.scratch && wb.workspace.is_some() {
        new_chat_no_project(wb, cx);
        return;
    }
    // in a project the key opens the agent menu (at the nav's New chat, else the title-bar +, else
    // the Quick Pick), the agent used last highlighted; nothing starts until a row is picked. With no
    // folder yet (a first run) the chat starts as before.
    if wb.workspace.is_some() {
        crate::agent::open_menu_by_command(wb, cx);
        return;
    }
    crate::agent::new_chat(wb, cx);
}

/// The title-bar + (nav hidden): in a project the agent menu opens at the button and starts nothing;
/// else the command as before.
pub(crate) fn title_new_chat(wb: &mut Workbench, cx: &mut Cx) {
    if wb.workspace.is_some() && !wb.trust.scratch {
        let at = crate::agent_mode::layout::left_buttons(wb).1.map(|r| (crate::agent::menu::Control::TitleNewChat, r));
        if at.is_some() {
            crate::agent::menu::open_agent_menu(wb, cx, at, false);
            return;
        }
    }
    wb.run_command(cx, NEW_CHAT, &Value::Null);
}

fn new_chat_no_project(wb: &mut Workbench, cx: &mut Cx) {
    if wb.workspace.is_none() {
        super::scratch::new_chat(wb);
        crate::agent::new_chat(wb, cx);
        return;
    }
    guarded_switch(wb, cx, Target::NoProject, Then::NewChat);
}

/// Next / previous chat in list order (`ctrl+tab`).
fn step_chat(wb: &mut Workbench, cx: &mut Cx, forward: bool) {
    rebuild(wb);
    let cur = current(wb);
    let rows: Vec<Row> = wb.am.nav.items.iter().filter_map(|it| row_of(&wb.am.nav.sections, *it)).cloned().collect();
    if rows.is_empty() {
        return;
    }
    let at = rows.iter().position(|r| is_current(&cur, r));
    let next = match at {
        Some(i) if forward => (i + 1) % rows.len(),
        Some(i) => (i + rows.len() - 1) % rows.len(),
        None => 0,
    };
    open_row(wb, cx, rows[next].clone());
}

/// A row action (the row menu).
fn chat_action(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    rebuild(wb);
    let found = wb.am.nav.sections.iter().flat_map(|sec| sec.rows.iter()).find(|r| r.folder == s("folder") && r.agent == s("agent") && r.id == s("id")).cloned();
    let Some(r) = found else { return };
    match s("do").as_str() {
        "open" => open_row(wb, cx, r),
        "pin" => crate::agent::history::pin_in(wb, &r.folder, &r.agent, &r.id, true),
        "unpin" => crate::agent::history::pin_in(wb, &r.folder, &r.agent, &r.id, false),
        "rename" => rename_row(wb, r),
        "delete" => delete_row(wb, r),
        "newWindow" => match window_args(wb, &r.folder) {
            Some(args) => spawn_window(wb, args),
            None => wb.notify(crate::notify::Level::Info, &format!("{} cannot be opened from here.", folder_name(&r.folder))),
        },
        "openInEditor" => {
            open_row(wb, cx, r.clone());
            let here = crate::agent::history::folder(wb).map(|(k, _)| k);
            if here.as_deref() == Some(r.folder.as_str()) {
                super::open_in_editor(wb, cx, None);
            }
        }
        _ => {}
    }
    cx.request_redraw();
}

/// Toggle the nav (`ctrl+b` in Agent Mode). Stored.
pub fn toggle(wb: &mut Workbench, cx: &mut Cx) {
    wb.am.nav.visible = !wb.am.nav.visible;
    if !wb.am.nav.visible && wb.focus == Focus::Sidebar {
        crate::agent::open_chat(wb, cx);
    }
    save_state(wb);
    cx.request_redraw();
}

/// The window gained the focus: another window may have changed the chat index.
pub fn window_focused(wb: &mut Workbench) {
    if wb.am.nav.visible && crate::agent::history::reload_if_changed(wb) {
        log::info!("agent mode: the chat index changed in another window");
    }
}

pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(Command::new(NEW_CHAT, "New Chat", |wb, cx, _| new_chat(wb, cx)).category("Ferrum"));
    c.register(Command::new(NEW_CHAT_NO_PROJECT, "New Chat Without a Project", |wb, cx, _| new_chat_no_project(wb, cx)).category("Ferrum"));
    c.register(Command::new(SEARCH, "Search Chats", |wb, cx, _| focus(wb, cx, Part::Search)).category("Ferrum"));
    c.register(Command::new("ferrum.agentMode.nextChat", "Next Chat", |wb, cx, _| step_chat(wb, cx, true)).category("Ferrum"));
    c.register(Command::new("ferrum.agentMode.previousChat", "Previous Chat", |wb, cx, _| step_chat(wb, cx, false)).category("Ferrum"));
    c.register(Command::new("ferrum.agentMode.showProjects", "Show Projects", |wb, cx, _| super::pages::show(wb, cx, super::pages::AgentPage::Projects)).category("Ferrum"));
    c.register(Command::new("ferrum.agentMode.showCustomize", "Show Customize", |wb, cx, _| super::pages::show(wb, cx, super::pages::AgentPage::Customize)).category("Ferrum"));
    c.register(Command::new("ferrum.agentMode.showSettings", "Show Settings", |wb, cx, _| super::pages::show(wb, cx, super::pages::AgentPage::Settings)).category("Ferrum"));
    c.register(
        Command::new("ferrum.agentMode.pinChat", "Pin or Unpin Chat", |wb, _cx, _| {
            let Some((f, a, i)) = current(wb) else { return };
            let pinned = crate::agent::history::index(wb).entries.iter().any(|e| e.folder == f && e.agent == a && e.id == i && e.pinned);
            crate::agent::history::pin_in(wb, &f, &a, &i, !pinned);
        })
        .category("Ferrum"),
    );
    c.register(
        Command::new("ferrum.agentMode.groupBy", "Group Chats By Day or Project", |wb, _cx, a| {
            let g = match a.get("by").and_then(Value::as_str) {
                Some("project") => GroupBy::Project,
                Some("day") => GroupBy::Day,
                _ if wb.am.nav.group_by == GroupBy::Day => GroupBy::Project,
                _ => GroupBy::Day,
            };
            set_group(wb, g);
        })
        .category("Ferrum"),
    );
    c.register(Command::new("ferrum.agentMode.focusList", "Focus Chat List", |wb, cx, _| focus(wb, cx, Part::List)).category("Ferrum"));
    c.register(Command::new(CHAT_ACTION, "Chat List Action", chat_action).hidden());
}

// ---------------------------------------------------------------------------- dump / bench

fn rect_json(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

/// dump-state `/agentMode/nav`.
pub fn dump(wb: &mut Workbench) -> Value {
    if wb.mode != super::WindowMode::Agent {
        return Value::Null;
    }
    rebuild(wb);
    let cur = current(wb);
    let (m, th, now, root) = (wb.m, wb.theme.clone(), crate::agent::history::grouping_now_ms(), super::scratch::root().ok());
    let nav = &wb.am.nav;
    let painted: Vec<(Item, Rect, Rect)> = nav.geo.lines.clone();
    let rect_of = |it: Item| painted.iter().find(|(i, _, _)| *i == it).map(|(_, r, b)| (*r, *b));
    let sections: Vec<Value> = nav
        .sections
        .iter()
        .enumerate()
        .map(|(si, s)| {
            json!({
                "title": s.title,
                "tag": s.tag,
                "folder": s.folder,
                "collapsed": s.collapsed,
                "rect": rect_of(Item::Header(si)).map(|(r, _)| rect_json(r)),
                // the header's + (painted while the pointer is on the header)
                "plus": s.folder.as_deref().filter(|f| !f.is_empty()).and(rect_of(Item::Header(si))).map(|(r, _)| rect_json(header_plus(&m, r))),
                "rows": s.rows.iter().enumerate().map(|(ri, r)| {
                    let rr = rect_of(Item::Row(si, ri));
                    json!({
                        "title": r.title,
                        "agent": r.agent,
                        "mark": mark::json(&r.mark, rr.map(|(r, _)| mark_rect(&m, r)), &th),
                        "label": row_label(wb, r, now),
                        "tooltip": row_tooltip(wb, r, &project_of(&r.folder, root.as_deref()), &crate::agent::history::when_text(wb, r.updated_ms)),
                        "folder": r.folder,
                        "pinned": r.pinned,
                        "state": row_state(wb, &cur, r),
                        "current": is_current(&cur, r),
                        "highlights": r.highlights,
                        "rect": rr.map(|(r, _)| rect_json(r)),
                        "more": rr.map(|(_, b)| rect_json(b)),
                    })
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    let focused = wb.focus == Focus::Sidebar;
    let g = &nav.geo;
    json!({
        "visible": nav.visible,
        "width": nav.width,
        "rect": rect_json(wb.layout.sidebar),
        "groupBy": nav.group_by.name(),
        "query": nav.search.text(),
        "focus": focused.then(|| nav.focus.name()),
        "focusRow": nav.focus_item.and_then(|i| nav.items.get(i)).and_then(|it| row_of(&nav.sections, *it)).filter(|_| focused && nav.focus == Part::List).map(|r| json!({"title": r.title, "folder": r.folder})),
        "sections": sections,
        // what the pointer is over (`null`: nothing of the nav)
        "hover": nav.hover.map(|h| format!("{h:?}")),
        "totalRows": nav.sections.iter().map(|s| s.rows.len()).sum::<usize>(),
        "paintedRows": nav.painted_rows,
        "empty": nav.items.is_empty().then(|| if nav.search.text().trim().is_empty() { "No chats yet. Start one with New chat." } else { "No chats match." }),
        "newChat": rect_json(g.new_chat),
        "search": rect_json(g.search),
        "projects": rect_json(g.projects),
        "customize": rect_json(g.customize),
        "groupControl": { "rect": rect_json(g.group), "segments": g.segments.iter().map(|r| rect_json(*r)).collect::<Vec<_>>() },
        "list": rect_json(g.list),
        "settings": rect_json(g.settings),
    })
}

/// `bench-nav-search <n> <query>`: the search over the index, `n` times, one keystroke
/// each (the query typed a character at a time, cycling); prints the times.
pub fn bench_search(wb: &mut Workbench, n: usize, query: &str) -> String {
    let mut times = Vec::with_capacity(n);
    let chars: Vec<char> = query.chars().collect();
    for k in 0..n.max(1) {
        let len = 1 + k % chars.len().max(1);
        let q: String = chars.iter().take(len).collect();
        wb.am.nav.search.set_text(q);
        let t0 = std::time::Instant::now();
        rebuild(wb);
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    wb.am.nav.search.set_text(query);
    rebuild(wb);
    times.sort_by(|a, b| a.total_cmp(b));
    let q = |f: f64| times[((times.len() - 1) as f64 * f).round() as usize];
    let entries = crate::agent::history::index(wb).entries.len();
    format!("bench-nav-search {} queries over {entries} entries: median {:.3} ms, p95 {:.3} ms, max {:.3} ms", times.len(), q(0.5), q(0.95), times[times.len() - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_keys() {
        assert_eq!(split_key("/home/u/p"), (None, "/home/u/p"));
        assert_eq!(split_key("WSL: Ubuntu:/home/u/proj"), (Some("WSL: Ubuntu"), "/home/u/proj"));
        assert_eq!(folder_name("WSL: Ubuntu:/home/u/proj"), "proj");
        assert_eq!(folder_name("/home/u/p/"), "p");
        assert_eq!(local_path("SSH: box:/srv/x"), None);
        let root = Path::new("/s");
        assert!(is_scratch_key("/s/20261130-a1b2c3", Some(root)));
        assert!(!is_scratch_key("/s/x/20261130-a1b2c3", Some(root)));
        assert!(!is_scratch_key("/t/20261130-a1b2c3", Some(root)));
        assert!(!is_scratch_key("/s/20261130-a1b2c3", None));
    }
}
