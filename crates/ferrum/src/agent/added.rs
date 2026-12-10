//! The agents the user added to Ferrum.
//!
//! * The USER setting `ferrum.agent.addedAgents` lists the built-in agents (Claude Code,
//!   Codex) the user added. An agent the user defined (`ferrum.agent.customAgents`) is
//!   configuration the user wrote, so it is always added.
//! * Only added agents are ready choices: the new chat's "Start a chat with...", the handoff's
//!   choice, Chat: Select Agent... An installed agent that is not added is offered only in
//!   the add flow ("+ Add another agent", Chat: Add Agent..., Agent Customizations' More
//!   Actions) and in the first-run list, where choosing one adds it.
//! * Users from before the list (the setting is not there): the agent they chose
//!   (`ferrum.agent.defaultAgent`) and every agent they had a chat with (Ferrum's chat
//!   history) are added once, and the list is written, so nobody loses an agent they used.

use serde_json::json;

use super::welcome::{self, RowState};
use crate::dropdown::Break;
use crate::notify::Level;
use crate::workbench::Workbench;

pub const KEY: &str = "ferrum.agent.addedAgents";

/// The ids of the built-in agents (the ones that must be added).
fn builtin_ids() -> Vec<String> {
    ferrum_agent::registry::builtin().into_iter().map(|e| e.id).collect()
}

/// The setting's list (`None`: not set).
fn setting(wb: &Workbench) -> Option<Vec<String>> {
    let v = ferrum_workspace::settings::lookup(wb.settings.user_layer(), KEY)?;
    Some(v.as_array()?.iter().filter_map(|x| x.as_str().map(str::to_string)).filter(|s| !s.is_empty() && s.len() <= 64).collect())
}

/// The built-in agents a user from before the list gets: the chosen agent and every agent
/// of a chat in the history, in that order, each once, built-in agents only.
pub fn migrate(chosen: Option<&str>, used: &[String], builtin: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in chosen.into_iter().map(str::to_string).chain(used.iter().cloned()) {
        if builtin.contains(&id) && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Is `id` added (a built-in agent in the list, or any agent the user defined)?
pub fn is_added(wb: &Workbench, id: &str) -> bool {
    // a terminal agent is configuration the user wrote (none is configured while the feature is off)
    if super::termchat::is_terminal(id) {
        // the fixed Terminal entry is always added (while the feature is in effect)
        if super::termchat::is_shell(id) {
            return super::termchat::shell_on(wb);
        }
        return super::termchat::agent(wb, id).is_some();
    }
    if !builtin_ids().iter().any(|b| b == id) {
        return wb.agent.entry(id).is_some();
    }
    setting(wb).unwrap_or_default().iter().any(|a| a == id)
}

/// Users from before the list: add the chosen agent and the agents of past chats once (the
/// setting is written). Nothing while the user has not chosen an agent and has no chat (the
/// first-run list adds the one they choose).
pub fn migrate_once(wb: &mut Workbench) {
    if setting(wb).is_some() {
        return;
    }
    let chosen = wb.agent.settings.default_chosen.then(|| wb.agent.settings.default_agent.clone());
    let mut used = super::history::agents_used(wb);
    used.extend(wb.agent.conns.keys().cloned());
    let list = migrate(chosen.as_deref(), &used, &builtin_ids());
    if chosen.is_none() && list.is_empty() {
        return;
    }
    if let Err(e) = wb.settings.set_user(KEY, json!(list)) {
        log::warn!("agents: the added agents could not be saved ({e:#})");
    } else {
        log::info!("agents: added {list:?} (the agent you chose and the agents of your chats)");
    }
}

/// Add `id` (written to the user settings).
pub fn add(wb: &mut Workbench, id: &str) {
    if !builtin_ids().iter().any(|b| b == id) {
        return;
    }
    let mut list = setting(wb).unwrap_or_default();
    if list.iter().any(|a| a == id) {
        return;
    }
    list.push(id.to_string());
    if let Err(e) = wb.settings.set_user(KEY, json!(list)) {
        wb.notify(Level::Warning, &format!("{} could not be added to your settings ({e:#}).", wb.agent.display_name(id)));
    }
    wb.agent.chat_dirty = true;
}

/// The agents that are not added (the add flow lists them with their state).
pub fn not_added(wb: &Workbench) -> Vec<String> {
    wb.agent.entries.iter().map(|e| e.id.clone()).filter(|id| !is_added(wb, id)).collect()
}

/// "Add Agent..." (`workbench.action.chat.addAgent`): the agents not added yet, with what
/// Ferrum found about each. Choosing one adds it; a ready one opens a new chat with it, one
/// that needs a sign-in or an install shows that step.
pub fn show_add(wb: &mut Workbench) {
    show_add_at(wb, None, false);
}

/// [`show_add`] as the agent menu's "+ Add more agents": with `anchor` a menu at that control (the
/// one the user clicked; `keyboard`: its first row highlighted), else the Quick Pick. When every
/// agent is added the menu says so in its one row (the Quick Pick route: a toast, as before).
pub fn show_add_at(wb: &mut Workbench, at: Option<(super::menu::Control, ferrum_gfx::Rect)>, keyboard: bool) {
    let (control, anchor) = match at {
        Some((c, r)) => (Some(c), Some(r)),
        None => (None, None),
    };
    super::ensure_detect(wb, false);
    let rows: Vec<welcome::Row> = welcome::rows(wb).into_iter().filter(|r| !is_added(wb, &r.id)).collect();
    // the last item, "Add a terminal agent...", while the feature is in effect (and only where the old definitions exist)
    let terminal = crate::features::terminal_agents_on(wb) && super::termchat::old_definitions_on(wb);
    if rows.is_empty() && !terminal {
        match anchor {
            // one row that says so; picking it does nothing
            Some(a) => {
                let item = crate::quick_input::QuickItem { label: super::menu::ALL_ADDED_TEXT.into(), id: "\u{0}all-added".into(), ..Default::default() };
                crate::dropdown::open_menu(wb, a, None, vec![item], vec![None], vec![Break::None], keyboard.then_some(0), Box::new(|_, _, _| {}));
                if let Some(d) = wb.dropdown.as_mut() {
                    d.control = control;
                }
            }
            None => wb.notify(Level::Info, "Every agent Ferrum knows is already added. Your own ACP agents are added in the setting ferrum.agent.customAgents."),
        }
        return;
    }
    let mut items: Vec<crate::quick_input::QuickItem> = rows
        .iter()
        .map(|r| crate::quick_input::QuickItem {
            label: r.name.clone(),
            description: r.shown.clone(),
            detail: match r.state {
                RowState::Ready => "Installed and signed in: adds it to your agents.".into(),
                RowState::SignInNeeded => "Installed: adds it and shows its own sign-in.".into(),
                RowState::NotInstalled => "Not installed: adds it and shows how to install it.".into(),
                RowState::NotUsable(_) => "Adds it and shows why it cannot be used here.".into(),
                RowState::Checking => "Still being checked.".into(),
            },
            id: r.id.clone(),
            ..Default::default()
        })
        .collect();
    if terminal {
        items.push(crate::quick_input::QuickItem { label: super::chat::ADD_TERMINAL_AGENT_LABEL.into(), id: super::chat::ADD_TERMINAL_AGENT_ITEM.into(), ..Default::default() });
    }
    match anchor {
        Some(a) => {
            // the agents' marks, as the menu paints them
            let configured = crate::agent_mode::nav::configured_agents(wb);
            let marks = items.iter().map(|it| (it.id != super::chat::ADD_TERMINAL_AGENT_ITEM).then(|| (crate::agent_mode::nav::mark_in(&configured, &it.id, None), it.id.clone()))).collect();
            let breaks = vec![Break::None; items.len()];
            crate::dropdown::open_menu(wb, a, None, items, marks, breaks, keyboard.then_some(0), Box::new(added_pick));
            if let Some(d) = wb.dropdown.as_mut() {
                d.control = control;
            }
        }
        None => crate::quick_input::open_pick(wb, "Add an agent to Ferrum", items, added_pick),
    }
}

/// A row of the add list was picked: the agent is added, and a ready one starts a chat.
fn added_pick(wb: &mut Workbench, cx: &mut ferrum_gfx::Cx, it: &crate::quick_input::QuickItem) {
    if it.id == super::chat::ADD_TERMINAL_AGENT_ITEM {
        super::termchat::form::open(wb, cx);
        return;
    }
    let id = it.id.clone();
    add(wb, &id);
    match welcome::row_state(wb, &id) {
        RowState::Ready => {
            wb.agent.last_choice = Some(id.clone());
            wb.agent.choice = None;
            wb.agent.selected = id;
            super::new_chat_for_selected(wb, cx);
        }
        _ => {
            // its own step (sign-in, install, why not usable), in the chat
            wb.agent.welcome.forced = true;
            welcome::pick(wb, cx, &id);
            super::open_chat(wb, cx);
        }
    }
    wb.agent.chat_dirty = true;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_from_before_the_list_keep_the_agents_they_used() {
        let b = vec!["claude-code".to_string(), "codex".to_string()];
        // chose Claude Code, never used Codex: Codex is not added
        assert_eq!(migrate(Some("claude-code"), &[], &b), vec!["claude-code"]);
        // a chat with Codex in the history: added too, once, after the chosen one
        assert_eq!(migrate(Some("claude-code"), &["codex".into(), "claude-code".into(), "codex".into()], &b), vec!["claude-code", "codex"]);
        // no choice but a chat
        assert_eq!(migrate(None, &["codex".into()], &b), vec!["codex"]);
        // user-defined agents are always added: never listed
        assert_eq!(migrate(Some("fake"), &["fake".into()], &b), Vec::<String>::new());
        assert_eq!(migrate(None, &[], &b), Vec::<String>::new());
    }
}
