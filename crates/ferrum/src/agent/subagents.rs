//! Stopping one subagent from the chat, and the timer that keeps the elapsed time of the
//! running subagent rows on screen current.
//!
//! A stop is a request to the agent ([`ferrum_agent::runtime::AgentRuntime::stop_subagent`]).
//! The row changes only when the agent reports the stop; here a request is remembered while it
//! is pending (its button is disabled) and when the agent refused it (the row says so).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ferrum_gfx::Cx;

use crate::workbench::{TIMER_USER_BASE, Workbench};

/// One-shot timer: the elapsed time of a running subagent row on screen is due to change.
pub const TIMER_SUBAGENT: u64 = TIMER_USER_BASE + 0xA6E2;

/// The tooltip of a row's stop button.
pub const STOP_TIP: &str = "Stop this subagent";
/// What a row says when the agent did not accept the stop.
pub const COULD_NOT_STOP: &str = "Could not stop this subagent";

/// A stop of one subagent that has not ended it (yet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Asked; the agent has not answered.
    Pending(i64),
    /// The agent refused, or the request failed.
    Failed,
}

/// The stops of the subagents of every chat, by (connection, session, launching call).
#[derive(Default)]
pub struct Stops {
    map: HashMap<(String, String, String), Stop>,
}

impl Stops {
    /// How many stops are remembered (dump-state).
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&self, conn: &str, session: &str, launch: &str) -> Option<Stop> {
        self.map.get(&(conn.to_string(), session.to_string(), launch.to_string())).copied()
    }

    fn set(&mut self, conn: &str, session: &str, launch: &str, s: Option<Stop>) {
        let k = (conn.to_string(), session.to_string(), launch.to_string());
        match s {
            Some(s) => {
                self.map.insert(k, s);
            }
            None => {
                self.map.remove(&k);
            }
        }
    }
}

/// Ask the agent of `conn` to stop the subagent started by tool call `launch` of `session`. A
/// stop already asked for and unanswered is not asked again.
pub fn stop(wb: &mut Workbench, conn: &str, session: &str, launch: &str) {
    if matches!(wb.agent.subagent_stops.get(conn, session, launch), Some(Stop::Pending(_))) {
        return;
    }
    let asked = super::with_rt(wb, conn, |rt, _| rt.stop_subagent(session, launch)).flatten();
    // no request: the subagent ended meanwhile, or its agent cannot stop it alone
    let s = asked.map(|r| Stop::Pending(r.0));
    wb.agent.subagent_stops.set(conn, session, launch, s);
    wb.agent.chat_dirty = true;
}

/// The answer to a stop request: true when `req` was one. An agent that accepted it changes
/// nothing here (the row follows the agent's own report); a refusal is remembered.
pub fn ext_done(wb: &mut Workbench, conn: &str, req: i64, result: &Result<serde_json::Value, String>) -> bool {
    let found = wb.agent.subagent_stops.map.iter().find(|((c, _, _), s)| c == conn && **s == Stop::Pending(req)).map(|(k, _)| k.clone());
    let Some((c, s, l)) = found else { return false };
    wb.agent.subagent_stops.set(&c, &s, &l, result.is_err().then_some(Stop::Failed));
    wb.agent.chat_dirty = true;
    true
}

/// Arm the one timer for the next change of an elapsed time, or disarm it. `counting`: for each
/// running subagent row painted on screen, when it started (milliseconds, the runtime's clock).
/// `minutes`: the same for times shown in whole minutes (the list above the message box).
/// `asked`: how long the list's "Stop?" is still shown.
/// Nothing is armed when none is painted or the window is hidden: a quiet chat has no timer.
pub fn arm(wb: &mut Workbench, cx: &mut Cx, counting: &[u64], minutes: &[u64], asked: Option<Duration>) {
    let now = ferrum_agent::util::now_ms();
    let next = if cx.is_occluded() { None } else {
        let secs = counting.iter().map(|s| ferrum_agent::subagent::next_text_change_ms(now.saturating_sub(*s)));
        let mins = minutes.iter().map(|s| 60_000 - now.saturating_sub(*s) % 60_000);
        secs.chain(mins).chain(asked.map(|d| d.as_millis() as u64)).min()
    };
    let Some(ms) = next else {
        if wb.timers.list.iter().any(|t| t.1 == TIMER_SUBAGENT) {
            wb.timers.cancel(cx, TIMER_SUBAGENT);
        }
        return;
    };
    // a little after the change, so the repaint reads the new second
    let after = Duration::from_millis(ms + 10);
    let due = Instant::now() + after;
    // already armed for this change (every paint of the row comes here): leave it
    let armed = wb.timers.list.iter().find(|t| t.1 == TIMER_SUBAGENT).map(|t| t.0);
    if armed.is_some_and(|a| a.max(due) - a.min(due) < Duration::from_millis(40)) {
        return;
    }
    wb.timers.request(cx, after, TIMER_SUBAGENT);
}

/// The timer of the dot before "Working…".
pub const TIMER_PULSE: u64 = TIMER_USER_BASE + 0xA6E3;
/// One step of the dot: four a second, eight in a round.
const PULSE_EVERY: Duration = Duration::from_millis(250);

/// How strong the dot is drawn now: by its step while it may move, else full, so that the last
/// frame before it stops never leaves it faint.
pub fn pulse_strength(wb: &Workbench, cx: &Cx) -> f32 {
    let step = if may_pulse(wb, cx) { wb.agent.pulse } else { 0 };
    [1.0, 0.85, 0.65, 0.45, 0.3, 0.45, 0.65, 0.85][usize::from(step % 8)]
}

fn may_pulse(wb: &Workbench, cx: &Cx) -> bool {
    // (still in a run without a window, so pictures are the same each time)
    wb.window_focused && !cx.is_occluded() && (!wb.headless || wb.blink.headless_test)
}

/// Arm the next step of the dot. `shown`: it was painted on screen in this frame. No timer when
/// it was not, the window is hidden or another window has the focus.
pub fn arm_pulse(wb: &mut Workbench, cx: &mut Cx, shown: bool) {
    let armed = wb.timers.list.iter().any(|t| t.1 == TIMER_PULSE);
    if shown && may_pulse(wb, cx) {
        if !armed {
            wb.timers.request(cx, PULSE_EVERY, TIMER_PULSE);
        }
    } else {
        if armed {
            wb.timers.cancel(cx, TIMER_PULSE);
        }
        wb.agent.pulse = 0;
    }
}

/// The dot's timer fired: its next step, or the still dot when it may not move now.
pub fn pulse_fired(wb: &mut Workbench, cx: &mut Cx) {
    wb.agent.pulse = if may_pulse(wb, cx) { (wb.agent.pulse + 1) % 8 } else { 0 };
    cx.request_redraw();
}

/// The timer fired: one repaint (which arms the next, if a running row is still on screen).
pub fn timer_fired(cx: &mut Cx) {
    cx.request_redraw();
}

/// The lines of a subagent's task (its prompt) the row shows.
pub struct TaskLines {
    pub lines: Vec<String>,
    /// There are more lines than shown (or, with `all`, a longer text than the most shown).
    pub more: bool,
}

/// The task's first lines, revealed (the agent wrote them); all of them, up to a bound, when
/// `all`. Blank lines at the start and end are left out.
pub fn task_lines(prompt: &str, all: bool) -> TaskLines {
    const FIRST: usize = 6;
    const MOST: usize = 60;
    const CHARS: usize = 300;
    let lines: Vec<&str> = prompt.trim().lines().collect();
    let shown = if all { MOST } else { FIRST };
    TaskLines {
        lines: lines.iter().take(shown).map(|l| ferrum_agent::policy::reveal(l).chars().take(CHARS).collect()).collect(),
        more: lines.len() > FIRST,
    }
}
