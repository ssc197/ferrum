//! The chat's send state: where the ONE message the user sent last is on its way to the
//! agent, and what happens to it on every edge.
//!
//! ```text
//! idle -> gating -> starting -> sending -> streaming -> idle
//! ```
//!
//! * **gating**: the folder's agent configuration is being checked (a background scan) or
//!   its dialog is up;
//! * **starting**: the agent process / its session is starting;
//! * **sending**: the prompt waits for its checks (the folder snapshot that precedes the
//!   turn, the configuration check before a prompt);
//! * **streaming**: the prompt is with the agent, the turn runs.
//!
//! While a message is before `streaming` it is held here (text, attachments), not in the
//! input box and not in the transcript. Every edge that ends the attempt without the
//! message reaching the agent (Cancel in the configuration dialog, a failed or refused
//! start, a prompt the agent did not take, the agent's exit, a trust change, Stop) puts it
//! BACK INTO THE INPUT BOX and returns to `idle`; a folder switch discards it (nothing
//! typed for one folder is ever sent, or shown, in another). So the chat can always send
//! again: there is no state from which Send does not work.
//!
//! [`Machine`] is the pure table (tested for every phase and event); [`reconcile`] is the
//! safety net run on every agent wake: when the machine says a message is on its way but
//! nothing in the app is working on it any more, the message is restored and the state is
//! `idle` again (logged: it means an edge was missed).

use serde_json::{Value, json};

use super::Extra;
use crate::workbench::Workbench;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Gating,
    Starting,
    Sending,
    Streaming,
}

impl Phase {
    pub fn name(&self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Gating => "gating",
            Phase::Starting => "starting",
            Phase::Sending => "sending",
            Phase::Streaming => "streaming",
        }
    }

    /// A message is held (not yet with the agent).
    pub fn holds_message(&self) -> bool {
        matches!(self, Phase::Gating | Phase::Starting | Phase::Sending)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The user sent a message.
    Submit,
    /// A held message was released by the user (mode picked / Send Held Message).
    Released,
    /// The configuration check runs, or its dialog is up.
    GateWaits,
    /// Nothing to ask, or the user chose Start Agent.
    GatePassed,
    /// The user chose Cancel in the configuration dialog.
    GateDeclined,
    /// The check could not be made, or this agent cannot be started with Ferrum's limits.
    GateFailed,
    /// A start or a prompt was refused because the configuration is not the accepted one:
    /// it is checked (and asked about) again.
    ConfigChanged,
    /// The agent process or its session could not be started.
    StartFailed,
    /// The session exists: the prompt goes to its checks.
    SessionReady,
    /// The agent refused the asking mode: the message is held for the user's choice.
    Held,
    /// The agent has the prompt: the turn runs.
    PromptSent,
    /// The agent (or a check before it) did not take the prompt.
    PromptFailed,
    TurnEnded,
    AgentExited,
    /// Trust revoked / granted, or agents became unavailable in this window.
    TrustChanged,
    FolderSwitched,
    /// Stop / Escape while the message is not with the agent yet.
    Cancel,
    /// [`reconcile`] found nothing working on the message.
    Lost,
}

pub const EVENTS: &[Event] = &[
    Event::Submit,
    Event::Released,
    Event::GateWaits,
    Event::GatePassed,
    Event::GateDeclined,
    Event::GateFailed,
    Event::ConfigChanged,
    Event::StartFailed,
    Event::SessionReady,
    Event::Held,
    Event::PromptSent,
    Event::PromptFailed,
    Event::TurnEnded,
    Event::AgentExited,
    Event::TrustChanged,
    Event::FolderSwitched,
    Event::Cancel,
    Event::Lost,
];

pub const PHASES: &[Phase] = &[Phase::Idle, Phase::Gating, Phase::Starting, Phase::Sending, Phase::Streaming];

/// What happens to the held message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing: the message (if any) stays where it is.
    None,
    /// A new message is taken (it leaves the input box).
    Take,
    /// Refused: another message is still on its way. The new one stays in the input box.
    Busy,
    /// The held message goes back into the input box.
    Restore,
    /// The held message is dropped (folder switch).
    Discard,
    /// The held message is now the agent's (in the transcript) or in the held slot.
    Release,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Machine {
    pub phase: Phase,
}

impl Machine {
    /// The transition table. Total: every event in every phase has a defined result.
    pub fn on(&mut self, ev: Event) -> Effect {
        use Event as E;
        use Phase as P;
        let (next, effect) = match (self.phase, ev) {
            // a new message: only while none is on its way (a running turn of one agent
            // does not keep a message from going to another; the agent itself refuses a
            // second prompt)
            (P::Idle | P::Streaming, E::Submit) => (P::Gating, Effect::Take),
            (P::Idle | P::Streaming, E::Released) => (P::Sending, Effect::Take),
            (_, E::Submit | E::Released) => (self.phase, Effect::Busy),
            // the way forward
            (P::Gating, E::GateWaits) => (P::Gating, Effect::None),
            (P::Gating, E::GatePassed) => (P::Starting, Effect::None),
            (P::Starting, E::SessionReady) => (P::Sending, Effect::None),
            (p, E::PromptSent) if p.holds_message() => (P::Streaming, Effect::Release),
            (P::Streaming, E::TurnEnded) => (P::Idle, Effect::None),
            // back to the question
            (P::Starting | P::Sending, E::ConfigChanged) => (P::Gating, Effect::None),
            // the message is held for the user's mode choice (its own commands)
            (p, E::Held) if p.holds_message() => (P::Idle, Effect::Release),
            // every failure, refusal and cancel: the message returns to the input box
            (p, E::GateDeclined | E::GateFailed | E::StartFailed | E::PromptFailed | E::Cancel | E::Lost | E::TrustChanged) if p.holds_message() => (P::Idle, Effect::Restore),
            // the agent's exit ends a start or a prompt in progress; a check that runs
            // before any process exists is not affected by an older process ending
            (P::Starting | P::Sending, E::AgentExited) => (P::Idle, Effect::Restore),
            (P::Gating, E::AgentExited) => (P::Gating, Effect::None),
            // another folder: never restored there
            (p, E::FolderSwitched) if p.holds_message() => (P::Idle, Effect::Discard),
            // a turn that is over in any way
            (P::Streaming, E::AgentExited | E::TrustChanged | E::FolderSwitched | E::Lost) => (P::Idle, Effect::None),
            // everything else changes nothing (an event of an earlier attempt, of another
            // agent, of an inline request)
            (p, _) => (p, Effect::None),
        };
        self.phase = next;
        effect
    }
}

/// The message on its way.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub agent: String,
    pub text: String,
    pub blocks: Vec<Value>,
    pub attachments: Vec<super::chat::Attachment>,
}

#[derive(Default)]
pub struct Outbox {
    pub machine: Machine,
    pub message: Option<Message>,
    /// A message to put back into the input box (the chat view takes it at its next paint
    /// or event; set here because the view may be busy).
    pub restore: Option<(String, Vec<super::chat::Attachment>)>,
    /// Messages restored / reconciled (tests, diagnostics).
    pub restored: u64,
    pub lost: u64,
}

impl Outbox {
    pub fn phase(&self) -> Phase {
        self.machine.phase
    }

    /// The message shown as "on its way" for `agent` (text, phase).
    pub fn pending_for(&self, agent: &str) -> Option<(&str, Phase)> {
        self.message.as_ref().filter(|m| m.agent == agent && self.machine.phase.holds_message()).map(|m| (m.text.as_str(), self.machine.phase))
    }
}

/// What a second Send says while a message is still on its way.
pub const BUSY: &str = "Your previous message is still being sent. This one stays in the message box.";

/// The attempt ended before the text left the input box (an immediate failure of Send):
/// nothing to restore.
pub fn abandon(wb: &mut Workbench) {
    if let Some(m) = wb.agent.send.message.take() {
        clear_transport(wb, &m.agent);
    }
    wb.agent.send.machine = Machine::default();
    wb.agent.chat_dirty = true;
}

/// May the user send a message to `agent` now? `Err`: why not, in plain words (the text
/// stays in the input box).
pub fn allowed(wb: &Workbench, agent: &str) -> Result<(), String> {
    if wb.agent.send.phase().holds_message() {
        return Err(BUSY.into());
    }
    let name = wb.agent.display_name(agent);
    let busy = wb.agent.conns.get(agent).is_some_and(|c| c.rt.as_ref().zip(c.session.as_ref()).is_some_and(|(rt, s)| rt.running_turn().is_some_and(|t| &t.session == s)));
    if busy {
        return Err(format!("{name} is still working on your previous message. Press Stop first, or send this one when it is done."));
    }
    Ok(())
}

/// The user sent `message`: it is taken (`false`: refused, another one is on its way).
pub fn begin(wb: &mut Workbench, message: Message, released: bool) -> bool {
    match wb.agent.send.machine.on(if released { Event::Released } else { Event::Submit }) {
        Effect::Take => {
            wb.agent.send.message = Some(message);
            wb.agent.chat_dirty = true;
            true
        }
        _ => false,
    }
}

/// Feed `ev` to the machine and carry out its effect. `notice`: what to tell the user when
/// the message comes back (`None`: the caller already said why).
pub fn on(wb: &mut Workbench, ev: Event, notice: Option<String>) -> Effect {
    let effect = wb.agent.send.machine.on(ev);
    match effect {
        Effect::Restore => {
            if let Some(m) = wb.agent.send.message.take() {
                clear_transport(wb, &m.agent);
                if let Some(n) = notice {
                    super::push_extra(wb, &m.agent, Extra::Notice(n));
                }
                wb.agent.send.restore = Some((m.text, m.attachments));
                wb.agent.send.restored += 1;
            }
        }
        Effect::Discard => {
            if let Some(m) = wb.agent.send.message.take() {
                clear_transport(wb, &m.agent);
            }
            wb.agent.send.restore = None;
        }
        Effect::Release => {
            // delivered: an unremembered decision made for this message is used up (it
            // covered the one start and this one message; the next start or message asks)
            if ev == Event::PromptSent
                && let Some(m) = &wb.agent.send.message
                && let Some(g) = wb.agent.gates.get(&m.agent)
            {
                g.revoke_once();
            }
            wb.agent.send.message = None
        }
        Effect::None | Effect::Take | Effect::Busy => {}
    }
    if !wb.agent.send.phase().holds_message() {
        wb.agent.send.message = None;
    }
    wb.agent.chat_dirty = true;
    effect
}

/// `ev` only when the message on its way belongs to `agent` (events of a connection).
pub fn on_agent(wb: &mut Workbench, agent: &str, ev: Event, notice: Option<String>) -> Effect {
    let mine = wb.agent.send.message.as_ref().is_some_and(|m| m.agent == agent);
    let turn = wb.agent.send.phase() == Phase::Streaming;
    if mine || turn { on(wb, ev, notice) } else { Effect::None }
}

/// The message no longer travels: every slot that carried it is emptied, the scan and
/// check it waited for are forgotten (their threads finish and are ignored), and the
/// once-only decision made for it is over (also for a process start it was not used for).
fn clear_transport(wb: &mut Workbench, agent: &str) {
    wb.agent.project.forget_attempt();
    if let Some(c) = wb.agent.conns.get_mut(agent) {
        c.queued = None;
    }
    wb.agent.scans.forget_prompt(agent);
    if let Some(g) = wb.agent.gates.get(agent) {
        g.revoke_once();
    }
}

/// What the app is doing for the message right now (the facts [`reconcile`] compares the
/// machine with).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// The configuration scan runs or its dialog is up.
    pub gate_busy: bool,
    /// The agent process is alive and not ready yet, or a session is being created.
    pub starting: bool,
    /// The prompt waits for its snapshot / check.
    pub prompt_waiting: bool,
    /// A chat turn runs.
    pub turn_running: bool,
}

impl Facts {
    /// Is anything working on a message in `phase`?
    pub fn supports(&self, phase: Phase) -> bool {
        match phase {
            Phase::Idle => true,
            // a refused start is checked again while the process lives: both count
            Phase::Gating => self.gate_busy,
            Phase::Starting => self.starting || self.gate_busy,
            Phase::Sending => self.prompt_waiting || self.gate_busy,
            Phase::Streaming => self.turn_running,
        }
    }
}

pub fn facts(wb: &Workbench) -> Facts {
    let agent = wb.agent.send.message.as_ref().map(|m| m.agent.clone());
    let conn = agent.as_ref().and_then(|a| wb.agent.conns.get(a));
    Facts {
        gate_busy: wb.agent.project.busy(),
        starting: conn.is_some_and(|c| c.exited.is_none() && (!c.ready || c.creating_session)) || wb.agent.scans.session_gate_busy(),
        prompt_waiting: wb.agent.scans.busy(),
        turn_running: wb.agent.any_running(),
    }
}

/// The safety net (every agent wake, every submit): a message nothing works on comes back.
pub fn reconcile(wb: &mut Workbench) {
    let phase = wb.agent.send.phase();
    if phase == Phase::Idle || facts(wb).supports(phase) {
        return;
    }
    if phase.holds_message() {
        log::warn!("chat send state: a message in phase {} had nothing working on it; restored to the input box", phase.name());
        wb.agent.send.lost += 1;
        on(wb, Event::Lost, Some("Your message was not sent. It is back in the message box.".into()));
    } else {
        on(wb, Event::Lost, None);
    }
}

pub fn dump(wb: &Workbench) -> Value {
    let s = &wb.agent.send;
    let f = facts(wb);
    json!({
        "phase": s.phase().name(),
        "message": s.message.as_ref().map(|m| m.text.clone()),
        "agent": s.message.as_ref().map(|m| m.agent.clone()),
        "restorePending": s.restore.as_ref().map(|r| r.0.clone()),
        "restored": s.restored,
        "lost": s.lost,
        "facts": { "gateBusy": f.gate_busy, "starting": f.starting, "promptWaiting": f.prompt_waiting, "turnRunning": f.turn_running },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(events: &[Event]) -> (Phase, Vec<Effect>) {
        let mut m = Machine::default();
        let fx = events.iter().map(|e| m.on(*e)).collect();
        (m.phase, fx)
    }

    /// The happy path, and the detour through a second question.
    #[test]
    fn idle_gating_starting_sending_streaming_idle() {
        use Event as E;
        let (p, fx) = run(&[E::Submit, E::GateWaits, E::GatePassed, E::SessionReady, E::PromptSent, E::TurnEnded]);
        assert_eq!(p, Phase::Idle);
        assert_eq!(fx, vec![Effect::Take, Effect::None, Effect::None, Effect::None, Effect::Release, Effect::None]);
        // a start refused by the gate mid-way: asked again, then on
        let (p, _) = run(&[E::Submit, E::GatePassed, E::ConfigChanged, E::GateWaits, E::GatePassed, E::SessionReady, E::ConfigChanged, E::GatePassed, E::SessionReady, E::PromptSent]);
        assert_eq!(p, Phase::Streaming);
        // a live agent with a session: gating passes straight to sending
        let (p, _) = run(&[E::Submit, E::GatePassed, E::SessionReady, E::PromptSent, E::TurnEnded, E::Submit, E::GatePassed, E::SessionReady, E::PromptSent, E::TurnEnded]);
        assert_eq!(p, Phase::Idle);
    }

    /// Every failure edge from every phase that holds a message ends in `idle` with the
    /// message back in the input box (a folder switch: dropped); nothing else is lost.
    #[test]
    fn every_failure_edge_returns_to_idle_with_the_message_restored() {
        use Event as E;
        let to = |p: Phase| -> Vec<Event> {
            match p {
                Phase::Idle => vec![],
                Phase::Gating => vec![E::Submit],
                Phase::Starting => vec![E::Submit, E::GatePassed],
                Phase::Sending => vec![E::Submit, E::GatePassed, E::SessionReady],
                Phase::Streaming => vec![E::Submit, E::GatePassed, E::SessionReady, E::PromptSent],
            }
        };
        let failures = [E::GateDeclined, E::GateFailed, E::StartFailed, E::PromptFailed, E::Cancel, E::Lost, E::TrustChanged];
        for p in [Phase::Gating, Phase::Starting, Phase::Sending] {
            for f in failures {
                let mut ev = to(p);
                ev.push(f);
                let (end, fx) = run(&ev);
                assert_eq!((end, *fx.last().unwrap()), (Phase::Idle, Effect::Restore), "{p:?} + {f:?}");
                // and Send works again at once
                ev.push(E::Submit);
                let (end, fx) = run(&ev);
                assert_eq!((end, *fx.last().unwrap()), (Phase::Gating, Effect::Take), "{p:?} + {f:?} + Submit");
            }
            let mut ev = to(p);
            ev.push(E::FolderSwitched);
            let (end, fx) = run(&ev);
            assert_eq!((end, *fx.last().unwrap()), (Phase::Idle, Effect::Discard), "{p:?}: never restored in another folder");
        }
        // the agent's exit: a start or a prompt in progress fails; a check before any
        // process is not affected
        for (p, want) in [(Phase::Starting, (Phase::Idle, Effect::Restore)), (Phase::Sending, (Phase::Idle, Effect::Restore)), (Phase::Gating, (Phase::Gating, Effect::None)), (Phase::Streaming, (Phase::Idle, Effect::None))] {
            let mut ev = to(p);
            ev.push(E::AgentExited);
            let (end, fx) = run(&ev);
            assert_eq!((end, *fx.last().unwrap()), want, "{p:?} + AgentExited");
        }
        // a turn that is over never restores anything (the message is in the transcript)
        for f in [E::TurnEnded, E::AgentExited, E::TrustChanged, E::FolderSwitched, E::Lost] {
            let mut ev = to(Phase::Streaming);
            ev.push(f);
            let (end, fx) = run(&ev);
            assert_eq!((end, *fx.last().unwrap()), (Phase::Idle, Effect::None), "streaming + {f:?}");
        }
    }

    /// The whole table, exhaustively: from every phase every event leads to a phase from
    /// which `idle` is reachable by events that always arrive (no stuck state), a second
    /// message is refused exactly while one is held, a message is held exactly in the three
    /// phases before `streaming`, and `busy` never changes the phase.
    #[test]
    fn the_table_is_total_and_has_no_stuck_state() {
        for &p in PHASES {
            for &e in EVENTS {
                let mut m = Machine { phase: p };
                let fx = m.on(e);
                let q = m.phase;
                // held <=> the three phases; effects agree with the phases
                match fx {
                    Effect::Take => assert!(!p.holds_message() && q.holds_message(), "{p:?} {e:?}"),
                    Effect::Busy => assert!(p.holds_message() && q == p && matches!(e, Event::Submit | Event::Released), "{p:?} {e:?}"),
                    Effect::Restore | Effect::Discard => assert!(p.holds_message() && q == Phase::Idle, "{p:?} {e:?}"),
                    Effect::Release => assert!(p.holds_message() && !q.holds_message(), "{p:?} {e:?}"),
                    Effect::None => assert!(p.holds_message() == q.holds_message() || (p == Phase::Streaming && q == Phase::Idle), "{p:?} {e:?}: a held message never vanishes silently"),
                }
                // a second message is refused exactly while one is held
                if matches!(e, Event::Submit) {
                    assert_eq!(fx == Effect::Busy, p.holds_message(), "{p:?}");
                }
                // from the new phase, Cancel (the user's Stop) or the turn's end always
                // reaches idle: Send is never dead
                let mut n = Machine { phase: q };
                n.on(Event::Cancel);
                n.on(Event::TurnEnded);
                assert_eq!(n.phase, Phase::Idle, "{p:?} {e:?} -> {q:?} is not stuck");
                // and the safety net alone does too
                let mut n = Machine { phase: q };
                n.on(Event::Lost);
                assert_eq!(n.phase, Phase::Idle, "{q:?} + Lost");
            }
        }
    }

    /// The safety net's condition: which facts keep which phase alive.
    #[test]
    fn a_phase_without_anything_working_on_it_is_not_supported() {
        let none = Facts::default();
        assert!(none.supports(Phase::Idle));
        for p in [Phase::Gating, Phase::Starting, Phase::Sending, Phase::Streaming] {
            assert!(!none.supports(p), "{p:?} with nothing in flight is a stuck state");
        }
        assert!(Facts { gate_busy: true, ..none }.supports(Phase::Gating));
        assert!(Facts { starting: true, ..none }.supports(Phase::Starting));
        assert!(Facts { gate_busy: true, ..none }.supports(Phase::Starting), "a refused start that is being asked about again");
        assert!(Facts { prompt_waiting: true, ..none }.supports(Phase::Sending));
        assert!(Facts { turn_running: true, ..none }.supports(Phase::Streaming));
        assert!(!Facts { turn_running: true, ..none }.supports(Phase::Sending), "a running turn is not a prompt waiting");
        assert!(!Facts { starting: true, ..none }.supports(Phase::Gating));
    }
}
