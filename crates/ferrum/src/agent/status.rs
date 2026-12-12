//! The agent's status bar item: idle / working (step N) / waiting for you / paused /
//! error, or a terminal chat that waits for you. Click focuses the chat (that terminal chat
//! when the item names one). The step count changes the text at most once per
//! [`super::STATUS_MS`] (a flood of tool reports must not repaint the window).

use ferrum_agent::runtime::RunState;
use ferrum_gfx::Cx;

use crate::statusbar::StatusItem;
use crate::workbench::Workbench;

pub const ID: &str = "status.agent";

/// The item's (text, tooltip, counting, the waiting terminal chat it names): an ACP agent's card
/// that waits first, then a terminal chat whose program waits (as for a card that waits;
/// the name says "(terminal agent)"; its click shows that chat), then the
/// selected ACP agent's state.
fn state_text(wb: &Workbench) -> Option<(String, String, bool, Option<String>)> {
    let acp = acp_state_text(wb).map(|(t, tip, counting)| (t, tip, counting, None));
    if acp.as_ref().is_some_and(|(t, _, _, _)| t.ends_with(": waiting for you")) {
        return acp;
    }
    if let Some((text, tip, chat)) = super::termchat::signals::status(wb) {
        return Some((text, tip, false, Some(chat)));
    }
    acp
}

fn acp_state_text(wb: &Workbench) -> Option<(String, String, bool)> {
    let a = &wb.agent;
    let id = &a.selected;
    let c = a.conns.get(id)?;
    // The mode as the agent last reported it (never the one Ferrum asked for).
    let mode = c.rt.as_ref().zip(c.session.as_ref()).and_then(|(rt, sid)| rt.session(sid)).and_then(|s| {
        let m = s.mode.as_ref()?;
        Some(s.mode_names.iter().find(|(i, _)| i == m).map(|(_, n)| n.clone()).unwrap_or_else(|| m.clone()))
    });
    let name = match mode {
        Some(m) => format!("{} ({})", c.name, ferrum_agent::policy::reveal(&m)),
        None => c.name.clone(),
    };
    if let Some(e) = &c.exited {
        return Some((format!("{name}: stopped"), e.clone(), false));
    }
    let rt = c.rt.as_ref()?;
    if c.held.is_some() {
        return Some((format!("{name}: message held"), "The agent did not switch to the asking mode: your message was not sent. Open the chat to choose.".into(), false));
    }
    let waiting = a.cards.values().filter(|k| k.conn == *id && k.answer.is_none()).count();
    if waiting > 0 {
        return Some((format!("{name}: waiting for you"), format!("{waiting} request(s) need your answer: click to open the chat."), false));
    }
    match rt.running_turn().filter(|t| super::is_chat_turn(rt, t.id)) {
        Some(t) => {
            let steps = rt.activity().turn_entries(t.id).filter(|e| matches!(e.kind, ferrum_agent::activity::Kind::Tool { .. } | ferrum_agent::activity::Kind::Coalesced { .. })).count();
            let paused = matches!(rt.run_state(), RunState::Paused);
            if paused {
                Some((format!("{name}: paused"), "Paused before the next gated action: Resume or Step in the chat.".into(), false))
            } else {
                Some((format!("{name}: working (step {steps})"), "The agent is working; click to open the chat.".into(), true))
            }
        }
        None if !c.ready => Some((format!("{name}: starting"), "Starting the agent…".into(), false)),
        None => Some((name.clone(), format!("{name} is idle. Click to open the chat."), false)),
    }
}

/// Refresh the item (called on every agent wake; cheap).
pub fn update(wb: &mut Workbench, _cx: &mut Cx) {
    let now = ferrum_agent::util::now_ms();
    match state_text(wb) {
        None => wb.status.remove(ID),
        Some((text, tip, counting, term_chat)) => {
            let (shown, at) = wb.agent.status_shown.clone();
            let same_kind = shown.split(" (step").next() == text.split(" (step").next();
            if counting && same_kind && shown != text && now.saturating_sub(at) < super::STATUS_MS {
                wb.agent.want_work_timer = true;
                return;
            }
            if shown != text {
                wb.agent.status_shown = (text.clone(), now);
            }
            let mut it = StatusItem::new(ID, text).right(300).command("workbench.action.chat.open").tooltip(&tip);
            // a waiting terminal chat: the click shows that chat, whatever the chat view shows
            // (the command is not externally callable: run from the item, as from its toast)
            if let Some(chat) = term_chat {
                it = it.command(super::termchat::signals::SHOW_COMMAND);
                it.args = serde_json::json!({ "chat": chat });
            }
            // Auto and Auto-edit (modes that act without asking about some actions): VS
            // Code's warning colours, like a remote window that lost its connection
            if let Some(m) = reported_mode(wb)
                && super::modes::acts_without_asking(wb, &wb.agent.selected, &m)
            {
                it.background = Some(wb.theme.status_warning_bg);
                it.color = Some(wb.theme.status_warning_fg);
                it.tooltip = format!("{} This mode acts without asking you about some actions; the mode picker in the chat switches back to Manual.", it.tooltip);
            }
            wb.status.set(it);
        }
    }
}

/// The selected chat's mode id as the agent last reported it.
pub fn reported_mode(wb: &Workbench) -> Option<String> {
    let c = wb.agent.conns.get(&wb.agent.selected)?;
    c.rt.as_ref().zip(c.session.as_ref()).and_then(|(rt, sid)| rt.session(sid)).and_then(|s| s.mode.clone())
}
