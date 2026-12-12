//! Subagents: an agent's tool call that starts another agent (Claude Code's `Agent` / `Task`,
//! Codex's sub-agent item), the calls and text of that agent, and its state.
//!
//! On the wire a bridge marks the launching tool call with `_meta.ferrum.subagent`
//! ([`SubagentInfo`]) and each tool call or message chunk of the subagent with
//! `_meta.claudeCode.parentToolUseId` (the launching call's id). The runtime keeps one
//! [`SubagentRun`] per launching call (`SessionState::subagents`).
//!
//! Everything here is the agent's report: capped, parsed leniently, never trusted.

use std::collections::VecDeque;

use serde_json::{Value, json};

use crate::activity::TurnId;

/// A subagent that works while its turn waits for it.
pub const RUNNING: &str = "Running";
/// A subagent that keeps working after its launching call returned.
pub const RUNNING_IN_BACKGROUND: &str = "Running in the background";
/// A subagent that was started in the background and whose end will not be reported.
pub const STARTED_IN_BACKGROUND: &str = "Started in the background";
pub const DONE: &str = "Done";
pub const FAILED: &str = "Failed";
pub const STOPPED: &str = "Stopped";

/// The request that stops ONE subagent: `{"sessionId", "taskId" | "toolCallId"}` -> `{}`
/// once the agent accepted it. The subagent's row changes only when the agent reports the
/// stop. An unknown or ended subagent: an error (`INVALID_REQUEST`); an agent without the
/// method answers METHOD_NOT_FOUND.
pub const STOP_METHOD: &str = "_ferrum/subagent/stop";

/// Steps (tool calls) kept per subagent; older ones are dropped and counted.
pub const MAX_STEPS: usize = 200;
/// Subagents kept per session; further ones are shown as plain rows.
pub const MAX_RUNS: usize = 256;
/// Bytes of a subagent's last text message that are kept.
pub const MAX_ANSWER: usize = 64 << 10;
/// Bytes of a subagent's prompt that are kept.
pub const MAX_PROMPT: usize = 8192;
/// Bytes of a description, a type name, a task id, a progress summary.
pub const MAX_SHORT: usize = 400;

fn cut(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn text(v: Option<&Value>, n: usize) -> Option<String> {
    v.and_then(Value::as_str).map(|s| cut(s, n))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SubagentState {
    #[default]
    Running,
    Done,
    Failed,
    Stopped,
}

impl SubagentState {
    pub fn as_str(self) -> &'static str {
        match self {
            SubagentState::Running => "running",
            SubagentState::Done => "done",
            SubagentState::Failed => "failed",
            SubagentState::Stopped => "stopped",
        }
    }

    /// `None` for a state this build does not know (the member is then treated as absent).
    pub fn parse(s: &str) -> Option<SubagentState> {
        Some(match s {
            "running" => SubagentState::Running,
            "done" => SubagentState::Done,
            "failed" => SubagentState::Failed,
            "stopped" => SubagentState::Stopped,
            _ => return None,
        })
    }

    pub fn is_ended(self) -> bool {
        self != SubagentState::Running
    }
}

/// The text of a subagent's state (sentence case).
pub fn label(state: SubagentState, background: bool, end_unknown: bool) -> &'static str {
    match state {
        SubagentState::Running if background && end_unknown => STARTED_IN_BACKGROUND,
        SubagentState::Running if background => RUNNING_IN_BACKGROUND,
        SubagentState::Running => RUNNING,
        SubagentState::Done => DONE,
        SubagentState::Failed => FAILED,
        SubagentState::Stopped => STOPPED,
    }
}

/// A length of time as text: `42s`, `1m 5s`, `1h 2m`.
pub fn duration_text(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m {}s", s / 60, s % 60),
        _ => format!("{}h {}m", s / 3600, (s % 3600) / 60),
    }
}

/// Milliseconds until the elapsed-time text of a running subagent next changes when it has run
/// `elapsed_ms`: the next second for its first minute, then the next minute.
pub fn next_text_change_ms(elapsed_ms: u64) -> u64 {
    let step = if elapsed_ms < 60_000 { 1000 } else { 60_000 };
    step - elapsed_ms % step
}

/// What a running subagent last reported about its work.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentProgress {
    pub tool_uses: u64,
    pub last_tool: String,
    pub summary: String,
}

/// `_meta.ferrum.subagent` of a tool call: the call starts a subagent. Every member is
/// optional on the wire; an absent one leaves what an earlier message said (see
/// [`SubagentInfo::merge`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentInfo {
    pub state: Option<SubagentState>,
    /// It keeps working after its launching call returned (it does not hold its turn open).
    pub background: Option<bool>,
    /// A background subagent whose end the agent will not report.
    pub end_unknown: Option<bool>,
    /// The bridge's clock when it started / ended (milliseconds).
    pub started_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    /// The end is the bridge's inference (its turn was stopped), not the agent's report: a
    /// later reported end replaces it.
    pub inferred_end: Option<bool>,
    /// False: the agent cannot stop this subagent alone ([`STOP_METHOD`] is not offered).
    pub stoppable: Option<bool>,
    /// The agent's id for it (what [`STOP_METHOD`] names).
    pub task_id: Option<String>,
    pub subagent_type: Option<String>,
    pub description: Option<String>,
    pub prompt: Option<String>,
    pub progress: Option<SubagentProgress>,
}

impl SubagentInfo {
    /// Parse the `subagent` object (`None`: not an object, so the call is not marked).
    pub fn parse(v: &Value) -> Option<SubagentInfo> {
        let o = v.as_object()?;
        let get = |k: &str| o.get(k);
        let progress = get("progress").and_then(Value::as_object).map(|p| SubagentProgress {
            tool_uses: p.get("toolUses").and_then(Value::as_u64).unwrap_or(0),
            last_tool: text(p.get("lastTool"), MAX_SHORT).unwrap_or_default(),
            summary: text(p.get("summary"), MAX_SHORT).unwrap_or_default(),
        });
        Some(SubagentInfo {
            state: get("state").and_then(Value::as_str).and_then(SubagentState::parse),
            background: get("background").and_then(Value::as_bool),
            end_unknown: get("endUnknown").and_then(Value::as_bool),
            started_ms: get("startedMs").and_then(Value::as_u64),
            ended_ms: get("endedMs").and_then(Value::as_u64),
            inferred_end: get("inferredEnd").and_then(Value::as_bool),
            stoppable: get("stoppable").and_then(Value::as_bool),
            task_id: text(get("taskId"), MAX_SHORT),
            subagent_type: text(get("subagentType"), MAX_SHORT),
            description: text(get("description"), MAX_SHORT),
            prompt: text(get("prompt"), MAX_PROMPT),
            progress,
        })
    }

    /// The `subagent` object (absent members are left out).
    pub fn to_json(&self) -> Value {
        let mut v = json!({});
        if let Some(s) = self.state {
            v["state"] = json!(s.as_str());
        }
        if let Some(b) = self.background {
            v["background"] = json!(b);
        }
        if let Some(b) = self.end_unknown {
            v["endUnknown"] = json!(b);
        }
        if let Some(n) = self.started_ms {
            v["startedMs"] = json!(n);
        }
        if let Some(n) = self.ended_ms {
            v["endedMs"] = json!(n);
        }
        if let Some(b) = self.inferred_end {
            v["inferredEnd"] = json!(b);
        }
        if let Some(b) = self.stoppable {
            v["stoppable"] = json!(b);
        }
        for (k, s) in [("taskId", &self.task_id), ("subagentType", &self.subagent_type), ("description", &self.description), ("prompt", &self.prompt)] {
            if let Some(s) = s {
                v[k] = json!(s);
            }
        }
        if let Some(p) = &self.progress {
            v["progress"] = json!({ "toolUses": p.tool_uses, "lastTool": p.last_tool, "summary": p.summary });
        }
        v
    }

    /// Apply a later message's members onto this one (present members replace).
    pub fn merge(&mut self, u: SubagentInfo) {
        macro_rules! take {
            ($($f:ident),*) => { $( if u.$f.is_some() { self.$f = u.$f; } )* };
        }
        take!(state, background, end_unknown, started_ms, ended_ms, inferred_end, stoppable, task_id, subagent_type, description, prompt, progress);
    }

    pub fn cost(&self) -> usize {
        64 + [&self.task_id, &self.subagent_type, &self.description, &self.prompt].iter().map(|s| s.as_ref().map_or(0, String::len)).sum::<usize>()
            + self.progress.as_ref().map_or(0, |p| p.last_tool.len() + p.summary.len())
    }
}

/// One subagent of a session, keyed by its launching tool call's id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentRun {
    /// Ids of its tool calls (`SessionState::tool_calls`), oldest first; at most [`MAX_STEPS`].
    pub steps: VecDeque<String>,
    /// Steps dropped from the front of `steps` (their tool calls are gone).
    pub dropped_steps: u64,
    /// Its last text message (at most [`MAX_ANSWER`] bytes). Its thinking is not kept.
    pub answer: String,
    /// The message `answer` holds (text of another message replaces it).
    pub(crate) answer_message: Option<String>,
    pub state: SubagentState,
    /// Its end was inferred (its turn was stopped): the agent's own later end replaces it.
    pub inferred_end: bool,
    /// The agent cannot stop it alone (an agent without [`STOP_METHOD`]).
    pub stop_unavailable: bool,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub background: bool,
    pub end_unknown: bool,
    pub task_id: Option<String>,
    pub subagent_type: Option<String>,
    pub description: String,
    pub prompt: String,
    /// The prompt turn that started it.
    pub turn: Option<TurnId>,
    pub progress: Option<SubagentProgress>,
}

impl SubagentRun {
    /// It runs and its agent can stop it alone ([`STOP_METHOD`]).
    pub fn can_stop(&self) -> bool {
        !self.state.is_ended() && !self.stop_unavailable
    }

    /// The text of its state ([`label`]).
    pub fn label(&self) -> &'static str {
        label(self.state, self.background, self.end_unknown)
    }

    /// How long it has run at `now` (the runtime's clock, milliseconds), while its elapsed
    /// time is shown: a running one that reports its end, or an ended one that reported when.
    /// Not for a stopped one, or one started in the background whose end is not reported.
    pub fn elapsed_ms(&self, now: u64) -> Option<u64> {
        match self.state {
            SubagentState::Running if self.background && self.end_unknown => None,
            SubagentState::Running => Some(now.saturating_sub(self.started_ms)),
            SubagentState::Done | SubagentState::Failed => self.ended_ms.map(|e| e.saturating_sub(self.started_ms)),
            SubagentState::Stopped => None,
        }
    }

    /// The state with its time: `Running · 42s`, `Done · 1m 5s`, `Stopped`.
    pub fn state_text(&self, now: u64) -> String {
        match self.elapsed_ms(now) {
            Some(ms) => format!("{} \u{b7} {}", self.label(), duration_text(ms)),
            None => self.label().to_string(),
        }
    }

    /// Its elapsed time is still counting (the row's text changes with the clock).
    pub fn is_counting(&self) -> bool {
        self.state == SubagentState::Running && self.elapsed_ms(0).is_some()
    }

    /// Take what a launching call's marker says (`now`: the runtime's clock, used when the
    /// marker carries no time).
    pub(crate) fn apply(&mut self, info: &SubagentInfo, now: u64) {
        if let Some(b) = info.background {
            self.background = b;
        }
        if let Some(b) = info.end_unknown {
            self.end_unknown = b;
        }
        if let Some(t) = info.started_ms {
            self.started_ms = t;
        }
        if let Some(t) = &info.task_id {
            self.task_id = Some(t.clone());
        }
        if let Some(t) = &info.subagent_type {
            self.subagent_type = Some(t.clone());
        }
        if let Some(t) = &info.description {
            self.description = t.clone();
        }
        if let Some(t) = &info.prompt {
            self.prompt = t.clone();
        }
        if let Some(p) = &info.progress {
            self.progress = Some(p.clone());
        }
        if let Some(b) = info.stoppable {
            self.stop_unavailable = !b;
        }
        // the first reported end is the end: a later message never revives or relabels it;
        // only an end the bridge inferred gives way to a reported one
        let inferred = info.inferred_end == Some(true);
        if let Some(s) = info.state
            && (!self.state.is_ended() || (self.inferred_end && s.is_ended() && !inferred))
        {
            self.state = s;
            if s.is_ended() {
                self.ended_ms = Some(info.ended_ms.unwrap_or(now));
                self.inferred_end = inferred;
            }
        }
    }

    /// Text of the subagent's message `message_id`: appended to the answer when it holds that
    /// message, replacing it otherwise.
    pub(crate) fn push_answer(&mut self, message_id: Option<&str>, text: &str) {
        if self.answer_message.as_deref() != message_id {
            self.answer.clear();
            self.answer_message = message_id.map(str::to_string);
        }
        let room = MAX_ANSWER.saturating_sub(self.answer.len());
        self.answer.push_str(&cut(text, room));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_marker_is_parsed_leniently_and_round_trips() {
        let v = json!({"state":"running","background":true,"endUnknown":false,"startedMs":5,"taskId":"t1","subagentType":"Explore","description":"look","prompt":"p",
            "progress":{"toolUses":3,"lastTool":"Grep","summary":"reading"},"unknown":[1]});
        let i = SubagentInfo::parse(&v).unwrap();
        assert_eq!(i.state, Some(SubagentState::Running));
        assert_eq!((i.background, i.end_unknown, i.started_ms, i.ended_ms), (Some(true), Some(false), Some(5), None));
        assert_eq!(i.progress.as_ref().unwrap().tool_uses, 3);
        assert_eq!(SubagentInfo::parse(&i.to_json()).unwrap(), i);
        // nothing known in it: still a marker, every member absent
        assert_eq!(SubagentInfo::parse(&json!({"state":"paused","background":"yes","startedMs":-1})).unwrap(), SubagentInfo::default());
        assert_eq!(SubagentInfo::parse(&json!("running")), None);
        assert_eq!(SubagentInfo::parse(&json!(null)), None);
        // long texts are cut at a character boundary
        let long = SubagentInfo::parse(&json!({"prompt": "é".repeat(MAX_PROMPT), "description": "d".repeat(MAX_SHORT * 2)})).unwrap();
        assert!(long.prompt.unwrap().len() <= MAX_PROMPT && long.description.unwrap().len() == MAX_SHORT);
    }

    #[test]
    fn a_later_marker_patches_and_the_first_end_stays() {
        let mut i = SubagentInfo::parse(&json!({"state":"running","description":"look","taskId":"t1"})).unwrap();
        i.merge(SubagentInfo::parse(&json!({"background":true})).unwrap());
        assert_eq!((i.state, i.background, i.description.as_deref()), (Some(SubagentState::Running), Some(true), Some("look")));
        let mut r = SubagentRun::default();
        r.apply(&i, 10);
        assert_eq!((r.state, r.background, r.started_ms, r.ended_ms), (SubagentState::Running, true, 0, None));
        assert_eq!(r.label(), RUNNING_IN_BACKGROUND);
        r.apply(&SubagentInfo { state: Some(SubagentState::Stopped), ..Default::default() }, 20);
        assert_eq!((r.state, r.ended_ms, r.label()), (SubagentState::Stopped, Some(20), STOPPED));
        r.apply(&SubagentInfo { state: Some(SubagentState::Done), ended_ms: Some(30), ..Default::default() }, 30);
        assert_eq!((r.state, r.ended_ms), (SubagentState::Stopped, Some(20)), "a later end is ignored");
    }

    /// An end the bridge inferred gives way to the agent's reported end; a reported one stays.
    #[test]
    fn a_reported_end_replaces_an_inferred_one_only() {
        let mut r = SubagentRun::default();
        r.apply(&SubagentInfo::parse(&json!({"state":"running"})).unwrap(), 1);
        r.apply(&SubagentInfo::parse(&json!({"state":"stopped","inferredEnd":true,"endedMs":5})).unwrap(), 5);
        assert_eq!((r.state, r.inferred_end), (SubagentState::Stopped, true));
        r.apply(&SubagentInfo::parse(&json!({"state":"stopped","inferredEnd":true,"progress":{"toolUses":1}})).unwrap(), 6);
        assert_eq!((r.state, r.ended_ms), (SubagentState::Stopped, Some(5)), "a repeated inference changes nothing");
        r.apply(&SubagentInfo::parse(&json!({"state":"done","endedMs":9})).unwrap(), 9);
        assert_eq!((r.state, r.ended_ms, r.inferred_end), (SubagentState::Done, Some(9), false));
        r.apply(&SubagentInfo::parse(&json!({"state":"failed","endedMs":12})).unwrap(), 12);
        assert_eq!((r.state, r.ended_ms), (SubagentState::Done, Some(9)), "the first reported end stays");
    }

    /// A run of an agent that cannot stop one subagent alone offers no stop.
    #[test]
    fn a_run_is_stoppable_unless_its_agent_says_not() {
        let mut r = SubagentRun::default();
        assert!(r.can_stop());
        r.apply(&SubagentInfo::parse(&json!({"state":"running","stoppable":false})).unwrap(), 1);
        assert!(!r.can_stop());
        let mut r = SubagentRun::default();
        r.apply(&SubagentInfo::parse(&json!({"state":"done"})).unwrap(), 1);
        assert!(!r.can_stop(), "an ended one");
    }

    #[test]
    fn every_state_has_its_text() {
        assert_eq!(label(SubagentState::Running, false, false), "Running");
        assert_eq!(label(SubagentState::Running, true, false), "Running in the background");
        assert_eq!(label(SubagentState::Running, true, true), "Started in the background");
        assert_eq!(label(SubagentState::Done, true, true), "Done");
        assert_eq!(label(SubagentState::Failed, false, false), "Failed");
        assert_eq!(label(SubagentState::Stopped, true, false), "Stopped");
        for s in [SubagentState::Running, SubagentState::Done, SubagentState::Failed, SubagentState::Stopped] {
            assert_eq!(SubagentState::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn durations_and_state_texts_read_as_the_row_shows_them() {
        assert_eq!([0, 999, 42_000, 59_999, 60_000, 65_000, 3_599_000, 3_720_000].map(duration_text), ["0s", "0s", "42s", "59s", "1m 0s", "1m 5s", "59m 59s", "1h 2m"]);
        let mut r = SubagentRun { started_ms: 1000, ..Default::default() };
        assert_eq!(r.state_text(43_000), "Running \u{b7} 42s");
        assert!(r.is_counting());
        r.background = true;
        assert_eq!(r.state_text(66_000), "Running in the background \u{b7} 1m 5s");
        r.end_unknown = true;
        assert_eq!((r.state_text(66_000).as_str(), r.is_counting()), ("Started in the background", false));
        r.end_unknown = false;
        r.apply(&SubagentInfo { state: Some(SubagentState::Done), ended_ms: Some(66_000), ..Default::default() }, 70_000);
        assert_eq!((r.state_text(99_000).as_str(), r.is_counting()), ("Done \u{b7} 1m 5s", false));
        let failed = SubagentRun { state: SubagentState::Failed, started_ms: 0, ended_ms: Some(12_000), ..Default::default() };
        assert_eq!(failed.state_text(0), "Failed \u{b7} 12s");
        let stopped = SubagentRun { state: SubagentState::Stopped, ended_ms: Some(5), ..Default::default() };
        assert_eq!(stopped.state_text(0), "Stopped");
        // an end whose time is unknown shows no time
        assert_eq!(SubagentRun { state: SubagentState::Done, ..Default::default() }.state_text(0), "Done");
    }

    #[test]
    fn the_text_changes_each_second_for_a_minute_then_each_minute() {
        assert_eq!([0, 1, 999, 1000, 59_500, 59_999].map(next_text_change_ms), [1000, 999, 1, 1000, 500, 1]);
        assert_eq!([60_000, 61_000, 119_999, 125_000].map(next_text_change_ms), [60_000, 59_000, 1, 55_000]);
    }

    #[test]
    fn the_answer_is_the_last_message_and_is_capped() {
        let mut r = SubagentRun::default();
        r.push_answer(Some("m1"), "one ");
        r.push_answer(Some("m1"), "two");
        assert_eq!(r.answer, "one two");
        r.push_answer(Some("m2"), "next");
        assert_eq!(r.answer, "next", "another message replaces it");
        r.push_answer(Some("m2"), &"é".repeat(MAX_ANSWER));
        assert!(r.answer.len() <= MAX_ANSWER && r.answer.starts_with("next"));
    }
}
