//! The agent menu: what New Chat opens. A fixed
//! **Terminal** entry, a separator, the heading **AI agents** with the added agents (Claude Code,
//! Codex and the others, as the cards list them, a not-ready one with its state word), a
//! separator, and **+ Add more agents**, always. No agent is the default: the menu starts
//! nothing by itself, the user picks. It opens at the control that was clicked (an anchored
//! `dropdown::open_menu`); with no control on screen (the palette with the chat hidden) the Quick
//! Pick shows the same rows. Opened with the keyboard the row of the agent used last is
//! highlighted (Enter takes it), opened with the mouse none is.

use crate::dropdown::Break;
use crate::mark::Mark;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;
use ferrum_gfx::{Cx, Rect};

/// The control an agent menu belongs to: each frame the menu reads that control's rect again (a resize
/// moves it) and closes, starting nothing, when the control is gone (the chat hidden, the nav hidden,
/// another page). No timer: `dropdown::sync` runs on frames that happen anyway.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    /// The + button of the chat header.
    ChatPlus,
    /// Agent Mode's nav "New chat".
    NavNewChat,
    /// Agent Mode's title-bar + (shown while the nav is hidden).
    TitleNewChat,
    /// The + of a project section of the nav (the project's folder key).
    SectionPlus(String),
    /// The + (else the row) of a project on the Projects page (the project's key).
    ProjectsRow(String),
}

/// Where `c` is on screen now (`None`: it is not).
pub fn control_rect(wb: &mut Workbench, c: &Control) -> Option<Rect> {
    let agent = wb.mode == crate::agent_mode::WindowMode::Agent;
    match c {
        Control::ChatPlus => {
            if !super::chat_visible(wb) {
                return None;
            }
            crate::workbench::views::with_aux_of::<super::chat::ChatView, _>(wb, super::VIEW_ID, |v, _| v.new_chat_rect()).flatten()
        }
        Control::NavNewChat => agent.then(|| crate::agent_mode::nav::new_chat_rect(wb)).flatten(),
        Control::TitleNewChat => agent.then(|| crate::agent_mode::layout::left_buttons(wb).1).flatten(),
        Control::SectionPlus(key) => agent.then(|| crate::agent_mode::nav::header_plus_rect(wb, key)).flatten(),
        Control::ProjectsRow(key) => agent.then(|| crate::agent_mode::projects::new_chat_rect(wb, key)).flatten(),
    }
}

/// The last row, always.
pub const ADD_MORE_LABEL: &str = "+ Add more agents";
/// The heading above the agents.
pub const AI_AGENTS_HEADING: &str = "AI agents";
/// The one row of the add list when every agent is added.
pub const ALL_ADDED_TEXT: &str = "Every agent Ferrum knows is already added.";
const ADD_MORE_ID: &str = "\u{0}add-more-agents";

struct Rows {
    items: Vec<QuickItem>,
    marks: Vec<Option<(Mark, String)>>,
    breaks: Vec<Break>,
}

/// The menu's rows, in order: Terminal (while the feature is in effect and the folder is trusted),
/// the added agents under their heading, in a debug test run the old definitions, "+ Add more agents".
fn rows(wb: &Workbench) -> Rows {
    let configured = crate::agent_mode::nav::configured_agents(wb);
    let mark_of = |id: &str| Some((crate::agent_mode::nav::mark_in(&configured, id, None), id.to_string()));
    let mut r = Rows { items: Vec::new(), marks: Vec::new(), breaks: Vec::new() };
    fn push(r: &mut Rows, item: QuickItem, mark: Option<(Mark, String)>, brk: Break) {
        r.items.push(item);
        r.marks.push(mark);
        r.breaks.push(brk);
    }
    if super::termchat::shell_on(wb) && wb.agents_trusted() {
        push(&mut r, QuickItem { label: ferrum_agent::terminal_agent::SHELL_NAME.into(), id: ferrum_agent::terminal_agent::SHELL_ID.into(), ..Default::default() }, mark_of(ferrum_agent::terminal_agent::SHELL_ID), Break::None);
    }
    // the agents the user added, as `pick_agent` listed them: the cards' state words
    let agents: Vec<QuickItem> = wb
        .agent
        .entries
        .iter()
        .filter(|e| super::added::is_added(wb, &e.id))
        .map(|e| QuickItem { label: e.display_name.clone(), description: super::welcome::row_state(wb, &e.id).label().into(), detail: e.quirks.notes.first().cloned().unwrap_or_default(), id: e.id.clone(), ..Default::default() })
        .collect();
    // a debug test run still has the old definitions (`termchat::old_definitions_on`): after the agents
    let old: Vec<QuickItem> = match super::termchat::old_definitions_on(wb) {
        true => super::termchat::rows(wb)
            .into_iter()
            .map(|row| QuickItem { label: crate::mark::label(&crate::agent_mode::nav::mark_in(&configured, &row.id, None)), description: row.state.label().into(), detail: super::termchat::form::STATEMENT_SHORT.into(), id: row.id, ..Default::default() })
            .collect(),
        false => Vec::new(),
    };
    let mut heading_due = true;
    for item in agents.into_iter().chain(old) {
        let brk = match heading_due {
            // the line above the heading is drawn by the menu except above the first row
            true => Break::Heading(AI_AGENTS_HEADING.into()),
            false => Break::None,
        };
        heading_due = false;
        let mark = mark_of(&item.id);
        push(&mut r, item, mark, brk);
    }
    // a separator above it, except when it is the only row
    let sep = if r.items.is_empty() { Break::None } else { Break::Separator };
    push(&mut r, QuickItem { label: ADD_MORE_LABEL.into(), id: ADD_MORE_ID.into(), ..Default::default() }, None, sep);
    r
}

/// The row to highlight when the menu is opened with the keyboard: the agent used last
/// (`last_choice`, else the agent selected), when it has a row; with neither, the first AI agent row
/// (Enter then does something predictable). Never Terminal.
fn used_last(wb: &Workbench, items: &[QuickItem]) -> Option<usize> {
    [wb.agent.last_choice.as_deref(), Some(wb.agent.selected.as_str())]
        .into_iter()
        .flatten()
        .find_map(|id| items.iter().position(|it| it.id == id && !super::termchat::is_terminal(&it.id)))
        .or_else(|| first_ai_row(wb, items))
}

/// The first AI agent row, preferring an agent that is ready (Enter then starts a chat); when none
/// is ready, the first AI row.
fn first_ai_row(wb: &Workbench, items: &[QuickItem]) -> Option<usize> {
    let ai = |it: &QuickItem| !super::termchat::is_shell(&it.id) && it.id != ADD_MORE_ID;
    items
        .iter()
        .position(|it| ai(it) && super::welcome::row_state(wb, &it.id) == super::welcome::RowState::Ready)
        .or_else(|| items.iter().position(ai))
}

/// Open the menu at `at` (the control that was clicked and where it is; `None`: no control on screen,
/// the Quick Pick shows the rows). `keyboard`: highlight the agent used last.
pub fn open_agent_menu(wb: &mut Workbench, _cx: &mut Cx, at: Option<(Control, Rect)>, keyboard: bool) {
    super::ensure_detect(wb, false);
    let Rows { items, marks, breaks } = rows(wb);
    let highlight = keyboard.then(|| used_last(wb, &items)).flatten();
    let pick = {
        let at = at.clone();
        move |wb: &mut Workbench, cx: &mut Cx, it: &QuickItem| picked(wb, cx, it, at, keyboard)
    };
    match at {
        Some((control, a)) => {
            crate::dropdown::open_menu(wb, a, None, items, marks, breaks, highlight, Box::new(pick));
            if let Some(d) = wb.dropdown.as_mut() {
                d.control = Some(control);
            }
        }
        None => {
            // no separators in the Quick Pick: the group label marks the agents
            let mut items = items;
            if let Some(i) = breaks.iter().position(|b| matches!(b, Break::Heading(_))) {
                items[i].group = Some(AI_AGENTS_HEADING.into());
            }
            // no default: the row preselected is the agent used last, else the first agent; Terminal
            // only when it is the one row that starts anything
            let pre = used_last(wb, &items).unwrap_or(0);
            crate::quick_input::open_pick(wb, "Start a chat with", items, pick);
            if let Some(q) = wb.quick.as_mut() {
                q.selected = pre.min(q.items.len().saturating_sub(1));
                q.move_selection(0);
                // emptying the filter again selects it again
                q.preselect = q.items.get(q.selected).map(|it| it.id.clone());
            }
        }
    }
}

/// A row was picked: Terminal starts the shell, an agent its chat (no cards after it: the choice is
/// made), "+ Add more agents" the add list at the same control.
fn picked(wb: &mut Workbench, cx: &mut Cx, it: &QuickItem, at: Option<(Control, Rect)>, keyboard: bool) {
    if it.id == ADD_MORE_ID {
        super::added::show_add_at(wb, at, keyboard);
        return;
    }
    // a pick on the Projects page starts the chat on the chat page; its row is gone with the page,
    // so what follows (the Windows question) is anchored at a control that is still on screen
    let at = match at {
        Some((Control::ProjectsRow(_), _)) => {
            crate::agent_mode::pages::close(wb, cx);
            super::menu_control(wb)
        }
        other => other,
    };
    if super::termchat::is_shell(&it.id) {
        // the entry's start, at this control; the selected ACP agent is never a terminal id
        super::history_tab::close(wb);
        wb.agent.choice = None;
        super::pick_terminal(wb, cx, at, keyboard);
        return;
    }
    if super::termchat::is_terminal(&it.id) {
        super::new_chat_with(wb, cx, &it.id);
        return;
    }
    // the agent used last is remembered when it can start (a not-ready one shows its own step)
    if super::welcome::row_state(wb, &it.id) == super::welcome::RowState::Ready {
        wb.agent.last_choice = Some(it.id.clone());
    }
    super::start_chat_with(wb, cx, &it.id, false);
}
