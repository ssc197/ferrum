//! The agent's status bar item: idle / working (step N) / waiting for you / paused /
//! error. Click focuses the chat. The step count changes the text at most once per
//! [`super::STATUS_MS`] (a flood of tool reports must not repaint the window).

use ferrum_agent::runtime::RunState;
use ferrum_gfx::Cx;

use crate::statusbar::StatusItem;
use crate::workbench::Workbench;

pub const ID: &str = "status.agent";

fn state_text(wb: &Workbench) -> Option<(String, String, bool)> {
    let a = &wb.agent;
    let id = &a.selected;
    let c = a.conns.get(id)?;
    let name = c.name.clone();
    if let Some(e) = &c.exited {
        return Some((format!("{name}: stopped"), e.clone(), false));
    }
    let rt = c.rt.as_ref()?;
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
        Some((text, tip, counting)) => {
            let (shown, at) = wb.agent.status_shown.clone();
            let same_kind = shown.split(" (step").next() == text.split(" (step").next();
            if counting && same_kind && shown != text && now.saturating_sub(at) < super::STATUS_MS {
                wb.agent.want_work_timer = true;
                return;
            }
            if shown != text {
                wb.agent.status_shown = (text.clone(), now);
            }
            wb.status.set(StatusItem::new(ID, text).right(300).command("workbench.action.chat.open").tooltip(&tip));
        }
    }
}
