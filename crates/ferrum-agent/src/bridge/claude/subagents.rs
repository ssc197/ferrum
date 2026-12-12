//! Subagents of a Claude Code session: the `Agent` / `Task` tool calls that start them, the
//! `system` task messages that report them, and what the client is told.
//!
//! A launching call is a tool call marked with `_meta.ferrum.subagent`
//! ([`crate::subagent::SubagentInfo`]); it runs until its end is known: its own result (a
//! subagent the turn waits for), or, for one in the background, the task's
//! `task_notification` or terminal `task_updated` patch, whichever comes first. The text of
//! a background launch's result is Claude Code's note to the model and is never forwarded.
//!
//! Every message here is read leniently: an absent or unknown member changes nothing, and a
//! CLI that sends none of the task messages gets the behaviour of a plain tool call.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};

use super::tools::{cap, one_line, strip_ansi};
use super::{ClaudeBridge, ClaudeOut, Ctl, Proc, Sess, code, control_line, rpc_error, str_of, update};
use crate::subagent::{MAX_PROMPT, MAX_SHORT, SubagentInfo, SubagentProgress, SubagentState};

/// Tasks (and launching calls) kept per session: ended ones are dropped first, oldest first.
pub const MAX_TASKS: usize = 256;
/// Messages being streamed at once per session (the main agent's and one per subagent).
pub const MAX_STREAMS: usize = 64;
/// Run ids remembered per task.
const MAX_RUNS_SEEN: usize = 8;

/// The clock subagent times are read from (milliseconds; a test sets its own).
#[derive(Clone)]
pub struct Clock(pub Arc<dyn Fn() -> u64 + Send + Sync>);

impl Default for Clock {
    fn default() -> Self {
        Clock(Arc::new(crate::util::now_ms))
    }
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clock")
    }
}

/// One task Claude Code reported (`task_started` ...), by its `task_id`.
#[derive(Debug)]
struct Task {
    /// The launching tool call.
    tool_use_id: Option<String>,
    description: String,
    subagent_type: String,
    prompt: String,
    background: bool,
    /// Claude Code said whether it runs in the background (`is_backgrounded` or a patch).
    background_said: bool,
    state: SubagentState,
    /// Its end is the bridge's own inference (its turn was stopped), not the CLI's report.
    inferred: bool,
    started_ms: u64,
    ended_ms: Option<u64>,
    /// Run ids seen for it, oldest first; the last is the run shown.
    runs: Vec<String>,
    progress: SubagentProgress,
    seq: u64,
}

/// One launching tool call, by its `tool_use` id.
#[derive(Debug)]
struct Launch {
    task_id: Option<String>,
    description: String,
    subagent_type: String,
    prompt: String,
    background: bool,
    /// The call's input asked for the background (`run_in_background: true`): a hint until
    /// Claude Code says how it runs.
    hinted: bool,
    /// Its own `tool_result` came.
    answered: bool,
    /// In the background with no end that will be reported (a remote launch).
    end_unknown: bool,
    state: SubagentState,
    /// Its end is the bridge's own inference (its turn was stopped), not the CLI's report.
    inferred: bool,
    started_ms: u64,
    ended_ms: Option<u64>,
    seq: u64,
}

/// A session's subagents.
#[derive(Debug, Default)]
pub(super) struct Subs {
    tasks: HashMap<String, Task>,
    launches: HashMap<String, Launch>,
    seq: u64,
}

/// Whose line a CLI message is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Owner {
    Main,
    /// A subagent whose launching call (its id) the bridge knows.
    Sub(String),
    /// A parent id that is no known launching call (a forked command): shown flat.
    Flat(String),
}

impl Owner {
    /// The key of its stream slot.
    pub(super) fn key(&self) -> &str {
        match self {
            Owner::Main => "",
            Owner::Sub(p) | Owner::Flat(p) => p,
        }
    }

    pub(super) fn sub(&self) -> Option<&str> {
        match self {
            Owner::Sub(p) => Some(p),
            _ => None,
        }
    }
}

fn acp_status(s: SubagentState) -> Option<&'static str> {
    match s {
        SubagentState::Running => None,
        SubagentState::Done => Some("completed"),
        SubagentState::Failed | SubagentState::Stopped => Some("failed"),
    }
}

fn run_id(v: &Value) -> Option<String> {
    match v.get("run_id") {
        Some(Value::String(s)) if !s.is_empty() => Some(cap(s, 100)),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn is_launch_tool(name: &str) -> bool {
    matches!(name, "Agent" | "Task")
}

impl Subs {
    /// Is anything of the session still running whose end the CLI will report?
    /// A task with no known launching call counts only in the background: a foreground one
    /// (a forked command) ends with its turn, and nothing else may report its end.
    pub(super) fn any_running(&self) -> bool {
        self.tasks.values().any(|t| !t.state.is_ended() && t.background) || self.launches.values().any(|l| !l.state.is_ended() && !l.end_unknown)
    }

    /// Does a subagent run that its turn waits for (not one in the background, nor one asked
    /// to be)?
    fn foreground_running(&self) -> bool {
        self.launches.values().any(|l| !l.state.is_ended() && !l.background && !l.hinted && !l.end_unknown)
    }

    pub(super) fn is_launch(&self, id: &str) -> bool {
        self.launches.contains_key(id)
    }

    /// Whose message `v` is: `agent_id` when it names a known task, else `parent_tool_use_id`.
    pub(super) fn owner(&self, v: &Value) -> Owner {
        if let Some(l) = str_of(v, "agent_id").and_then(|a| self.launch_of_task(a)) {
            return Owner::Sub(l);
        }
        match str_of(v, "parent_tool_use_id").filter(|p| !p.is_empty()) {
            Some(p) if self.launches.contains_key(p) => Owner::Sub(p.to_string()),
            Some(p) => Owner::Flat(cap(p, 256)),
            None => Owner::Main,
        }
    }

    /// The launching call of task `task_id`, when both are known.
    pub(super) fn launch_of_task(&self, task_id: &str) -> Option<String> {
        self.tasks.get(task_id).and_then(|t| t.tool_use_id.clone()).filter(|l| self.launches.contains_key(l))
    }

    /// Make room for one more entry: the oldest ended one goes. False: all are running.
    fn room<T>(map: &mut HashMap<String, T>, ended: impl Fn(&T) -> bool, seq: impl Fn(&T) -> u64) -> bool {
        if map.len() < MAX_TASKS {
            return true;
        }
        let Some(k) = map.iter().filter(|(_, v)| ended(v)).min_by_key(|(_, v)| seq(v)).map(|(k, _)| k.clone()) else { return false };
        map.remove(&k);
        true
    }

    /// The marker of launching call `id` (`full`: with its description, type and prompt).
    fn marker(&self, id: &str, full: bool) -> Option<Value> {
        let l = self.launches.get(id)?;
        let t = l.task_id.as_ref().and_then(|t| self.tasks.get(t));
        // the launching call's own words first (they are its title), the task's otherwise
        let text = |mine: &str, theirs: Option<&str>| Some(if mine.is_empty() { theirs.unwrap_or("") } else { mine }.to_string()).filter(|x| full && !x.is_empty());
        let info = SubagentInfo {
            state: Some(l.state),
            background: Some(l.background || l.hinted),
            end_unknown: Some(l.end_unknown),
            started_ms: Some(l.started_ms),
            ended_ms: l.ended_ms,
            inferred_end: Some(l.inferred).filter(|i| *i && l.state.is_ended()),
            stoppable: None,
            task_id: l.task_id.clone(),
            subagent_type: text(&l.subagent_type, t.map(|t| t.subagent_type.as_str())),
            description: text(&l.description, t.map(|t| t.description.as_str())),
            prompt: text(&l.prompt, t.map(|t| t.prompt.as_str())),
            progress: t.map(|t| t.progress.clone()).filter(|p| *p != SubagentProgress::default()),
        };
        Some(info.to_json())
    }

    /// A `tool_call_update` that carries the marker of launching call `id` (and its status
    /// once it ended).
    fn marker_update(&self, sid: &str, id: &str, full: bool) -> Option<ClaudeOut> {
        let m = self.marker(id, full)?;
        let l = self.launches.get(id)?;
        let mut u = json!({ "sessionUpdate": "tool_call_update", "toolCallId": id, "_meta": { "ferrum": { "subagent": m } } });
        if let Some(st) = acp_status(l.state) {
            u["status"] = json!(st);
        }
        Some(update(sid, u))
    }

    /// End launching call `id` (and its task) unless it already ended (`inferred`: the
    /// bridge's own inference, not a report of the CLI). A reported end replaces an inferred
    /// one; otherwise the first end stays. True when it ended now.
    fn end_launch(&mut self, id: &str, state: SubagentState, now: u64, inferred: bool) -> bool {
        let Some(l) = self.launches.get_mut(id) else { return false };
        let replaces = |ended: bool, was_inferred: bool| !ended || (was_inferred && !inferred);
        if !replaces(l.state.is_ended(), l.inferred) {
            return false;
        }
        l.state = state;
        l.inferred = inferred;
        l.ended_ms = Some(now);
        if let Some(t) = l.task_id.as_ref().and_then(|t| self.tasks.get_mut(t))
            && replaces(t.state.is_ended(), t.inferred)
            && t.tool_use_id.as_deref() == Some(id)
        {
            t.state = state;
            t.inferred = inferred;
            t.ended_ms = Some(now);
        }
        true
    }

    /// Everything still running is stopped (`foreground_only`: what a stopped turn takes with
    /// it); the launching calls that changed.
    /// A stopped turn takes no launch that is (or was asked to be) in the background, nor one
    /// with no result yet whose task still runs and was not said to be in the foreground (its
    /// result may yet say it is in the background); the stop of a turn is inferred, so the
    /// CLI's later end replaces it.
    fn stop_running(&mut self, now: u64, foreground_only: bool) -> Vec<String> {
        let tasks = &self.tasks;
        let task_runs = |l: &Launch| l.task_id.as_ref().and_then(|t| tasks.get(t)).is_some_and(|t| !t.state.is_ended() && !t.background_said);
        let spared = |l: &Launch| l.background || l.hinted || (!l.answered && task_runs(l));
        let mut ids: Vec<(u64, String)> = self.launches.iter().filter(|(_, l)| !l.state.is_ended() && !(foreground_only && spared(l))).map(|(k, l)| (l.seq, k.clone())).collect();
        ids.sort();
        let ids: Vec<String> = ids.into_iter().map(|x| x.1).collect();
        for id in &ids {
            self.end_launch(id, SubagentState::Stopped, now, foreground_only);
        }
        if !foreground_only {
            for t in self.tasks.values_mut().filter(|t| !t.state.is_ended()) {
                t.state = SubagentState::Stopped;
                t.ended_ms = Some(now);
            }
        }
        ids
    }

    #[cfg(test)]
    fn counts(&self) -> (usize, usize, usize) {
        let bytes = self.tasks.values().map(|t| t.description.len() + t.subagent_type.len() + t.prompt.len() + t.progress.summary.len() + t.progress.last_tool.len()).sum::<usize>()
            + self.launches.values().map(|l| l.description.len() + l.subagent_type.len() + l.prompt.len()).sum::<usize>();
        (self.tasks.len(), self.launches.len(), bytes)
    }
}

/// What a launching call's own result means.
enum ResultMeans {
    /// The subagent is over (a subagent the turn waited for), or nothing says otherwise.
    End,
    /// It was started in the background: the call is not finished and its text is not shown.
    Background { remote: bool },
}

impl ClaudeBridge {
    fn now_ms(&self) -> u64 {
        (self.cfg.clock.0)()
    }

    /// A tool use named `Agent` / `Task` is announced: it is a launching call. The marker to
    /// send with it (`None`: the table is full of running ones; the call is a plain one).
    pub(super) fn launch_announced(&mut self, sid: &str, id: &str, name: &str, input: &Value) -> Option<Value> {
        if !is_launch_tool(name) {
            return None;
        }
        let now = self.now_ms();
        let subs = &mut self.sessions.get_mut(sid)?.subs;
        if !subs.launches.contains_key(id) {
            if !Subs::room(&mut subs.launches, |l| l.state.is_ended(), |l| l.seq) {
                return None;
            }
            subs.seq += 1;
            // a task that named this call before the call itself arrived
            let task = subs.tasks.iter().find(|(_, t)| t.tool_use_id.as_deref() == Some(id)).map(|(k, t)| (k.clone(), t.background, t.state, t.ended_ms));
            let text = |k: &str, n: usize| str_of(input, k).map(|x| cap(x, n)).unwrap_or_default();
            let mut l = Launch {
                task_id: None,
                description: one_line(&text("description", MAX_SHORT), MAX_SHORT),
                subagent_type: one_line(&text("subagent_type", MAX_SHORT), MAX_SHORT),
                prompt: text("prompt", MAX_PROMPT),
                background: false,
                hinted: input.get("run_in_background").and_then(Value::as_bool) == Some(true),
                answered: false,
                end_unknown: false,
                state: SubagentState::Running,
                inferred: false,
                started_ms: now,
                ended_ms: None,
                seq: subs.seq,
            };
            if let Some((tid, bg, state, ended)) = task {
                l.task_id = Some(tid);
                l.background = bg;
                l.state = state;
                l.ended_ms = ended;
            }
            subs.launches.insert(id.to_string(), l);
        }
        subs.marker(id, true)
    }

    /// The `tool_result` of launching call `id`: the update to send for it. `base` is the
    /// update of a plain tool result (status, content, raw output).
    pub(super) fn launch_result(&mut self, sid: &str, id: &str, is_error: bool, structured: Option<&Value>, mut base: Value) -> Value {
        let now = self.now_ms();
        let Some(s) = self.sessions.get_mut(sid) else { return base };
        let cancelling = s.turn.as_ref().is_some_and(|t| t.cancelling);
        let subs = &mut s.subs;
        let Some(l) = subs.launches.get_mut(id) else { return base };
        l.answered = true;
        // the agent's id of the structured result is the task's id
        if l.task_id.is_none()
            && let Some(a) = structured.and_then(|st| str_of(st, "agentId")).filter(|a| !a.is_empty())
        {
            l.task_id = Some(cap(a, MAX_SHORT));
        }
        let task_background = l.task_id.as_ref().and_then(|t| subs.tasks.get(t)).filter(|t| t.tool_use_id.as_deref() == Some(id)).map(|t| t.background && !t.state.is_ended());
        let l = subs.launches.get_mut(id).expect("checked");
        let means = match structured.and_then(|st| str_of(st, "status")) {
            _ if is_error => ResultMeans::End,
            Some("async_launched") => ResultMeans::Background { remote: false },
            Some("remote_launched") => ResultMeans::Background { remote: true },
            Some(_) => ResultMeans::End,
            // no structured status: a task known to be in the background is not over
            None if task_background == Some(true) || (l.background && !l.state.is_ended()) => ResultMeans::Background { remote: false },
            None => ResultMeans::End,
        };
        match means {
            ResultMeans::Background { remote } => {
                l.background = true;
                l.end_unknown = remote;
                let state = l.state;
                // nothing of the result is shown: its text is Claude Code's note to the model
                let mut u = json!({ "sessionUpdate": "tool_call_update", "toolCallId": id });
                u["status"] = json!(match acp_status(state) {
                    Some(st) => st,
                    None if remote => "completed",
                    None => "in_progress",
                });
                u["_meta"] = json!({ "ferrum": { "subagent": subs.marker(id, false) } });
                u
            }
            ResultMeans::End => {
                let state = if is_error && cancelling {
                    SubagentState::Stopped
                } else if is_error {
                    SubagentState::Failed
                } else {
                    SubagentState::Done
                };
                subs.end_launch(id, state, now, false);
                // the first end stays: the status shown follows it
                if let Some(st) = subs.launches.get(id).and_then(|l| acp_status(l.state)) {
                    base["status"] = json!(st);
                }
                base["_meta"] = json!({ "ferrum": { "subagent": subs.marker(id, false) } });
                s.forget_streams(id);
                base
            }
        }
    }

    /// A `system` task message (`task_started`, `task_progress`, `task_updated`,
    /// `task_notification`, `background_tasks_changed`).
    pub(super) fn cli_task(&mut self, sid: &str, subtype: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let now = self.now_ms();
        let Some(s) = self.sessions.get_mut(sid) else { return };
        let subs = &mut s.subs;
        if subtype == "background_tasks_changed" {
            // the tasks now in the background; a task that left the list is not ended by it
            // (its own end message says how it ended)
            let listed: Vec<String> = v
                .get("tasks")
                .and_then(Value::as_array)
                .map(|a| a.iter().take(MAX_TASKS).filter(|t| str_of(t, "task_type").is_none_or(|k| k == "local_agent")).filter_map(|t| str_of(t, "task_id").map(str::to_string)).collect())
                .unwrap_or_default();
            for tid in listed {
                let Some(t) = subs.tasks.get_mut(&tid).filter(|t| !t.state.is_ended() && !t.background) else { continue };
                t.background = true;
                let Some(lid) = subs.launch_of_task(&tid) else { continue };
                if let Some(l) = subs.launches.get_mut(&lid) {
                    l.background = true;
                }
                out.extend(subs.marker_update(sid, &lid, false));
            }
            return;
        }
        let Some(tid) = str_of(v, "task_id").filter(|t| !t.is_empty() && t.len() <= MAX_SHORT).map(str::to_string) else {
            self.counters.ignored_system += 1;
            return;
        };
        let run = run_id(v);
        // a frame of a run older than the one shown for the task
        if let (Some(r), Some(t)) = (&run, subs.tasks.get(&tid))
            && t.runs.last() != Some(r)
            && t.runs.contains(r)
        {
            self.counters.ignored_system += 1;
            return;
        }
        match subtype {
            "task_started" => {
                // only an agent on this machine is a subagent: a background shell command, a
                // workflow or a remote task is none
                if str_of(v, "task_type").is_some_and(|k| k != "local_agent") {
                    self.counters.ignored_system += 1;
                    return;
                }
                let tool_use = str_of(v, "tool_use_id").filter(|t| !t.is_empty()).map(|t| cap(t, 256));
                let text = |k: &str, n: usize| str_of(v, k).map(|x| cap(x, n));
                let background = v.get("is_backgrounded").and_then(Value::as_bool);
                let known = subs.tasks.contains_key(&tid);
                if !known && !Subs::room(&mut subs.tasks, |t| t.state.is_ended(), |t| t.seq) {
                    self.counters.ignored_system += 1;
                    return;
                }
                subs.seq += 1;
                let seq = subs.seq;
                let t = subs.tasks.entry(tid.clone()).or_insert_with(|| Task {
                    tool_use_id: None,
                    description: String::new(),
                    subagent_type: String::new(),
                    prompt: String::new(),
                    background: false,
                    background_said: false,
                    state: SubagentState::Running,
                    inferred: false,
                    started_ms: now,
                    ended_ms: None,
                    runs: Vec::new(),
                    progress: SubagentProgress::default(),
                    seq,
                });
                // the same agent started again (another run, or under another launching call)
                let new_run = run.as_ref().is_some_and(|r| !t.runs.contains(r)) && !t.runs.is_empty();
                let new_call = known && tool_use.is_some() && t.tool_use_id.is_some() && tool_use != t.tool_use_id;
                if new_run || new_call {
                    t.state = SubagentState::Running;
                    t.started_ms = now;
                    t.ended_ms = None;
                    t.background = false;
                    t.background_said = false;
                    t.inferred = false;
                    t.progress = SubagentProgress::default();
                }
                if let Some(r) = run
                    && !t.runs.contains(&r)
                {
                    if t.runs.len() >= MAX_RUNS_SEEN {
                        t.runs.remove(0);
                    }
                    t.runs.push(r);
                }
                let earlier = t.tool_use_id.clone();
                if tool_use.is_some() {
                    t.tool_use_id = tool_use;
                }
                if let Some(d) = text("description", MAX_SHORT) {
                    t.description = one_line(&strip_ansi(&d), MAX_SHORT);
                }
                if let Some(d) = text("subagent_type", MAX_SHORT) {
                    t.subagent_type = one_line(&strip_ansi(&d), MAX_SHORT);
                }
                if let Some(p) = text("prompt", MAX_PROMPT) {
                    t.prompt = p;
                }
                if let Some(b) = background {
                    t.background = b;
                    t.background_said = true;
                }
                let (bg, lid) = (t.background, t.tool_use_id.clone());
                // the run under the earlier launching call is over (nothing more is reported
                // for it): that call does not stay running
                if (new_run || new_call)
                    && let Some(e) = earlier.filter(|e| Some(e) != lid.as_ref())
                    && subs.end_launch(&e, SubagentState::Done, now, false)
                {
                    out.extend(subs.marker_update(sid, &e, false));
                }
                if let Some(lid) = lid
                    && let Some(l) = subs.launches.get_mut(&lid)
                {
                    l.task_id = Some(tid);
                    l.background |= bg;
                    out.extend(subs.marker_update(sid, &lid, true));
                }
            }
            "task_progress" => {
                let Some(t) = subs.tasks.get_mut(&tid) else {
                    self.counters.ignored_system += 1;
                    return;
                };
                let mut p = t.progress.clone();
                if let Some(n) = v.get("usage").and_then(|u| u.get("tool_uses")).and_then(Value::as_u64) {
                    p.tool_uses = n;
                }
                if let Some(n) = str_of(v, "last_tool_name") {
                    p.last_tool = one_line(&strip_ansi(n), 100);
                }
                if let Some(x) = str_of(v, "summary") {
                    p.summary = one_line(&strip_ansi(x), MAX_SHORT);
                }
                if p == t.progress || t.state.is_ended() {
                    return;
                }
                t.progress = p;
                if let Some(lid) = subs.launch_of_task(&tid) {
                    out.extend(subs.marker_update(sid, &lid, false));
                }
            }
            "task_updated" | "task_notification" => {
                let (status, patch_bg) = if subtype == "task_updated" {
                    let p = v.get("patch");
                    (p.and_then(|p| str_of(p, "status")), p.and_then(|p| p.get("is_backgrounded")).and_then(Value::as_bool))
                } else {
                    (str_of(v, "status"), None)
                };
                let end = match (subtype, status) {
                    (_, Some("completed")) => Some(SubagentState::Done),
                    (_, Some("failed")) => Some(SubagentState::Failed),
                    ("task_updated", Some("killed")) | ("task_notification", Some("stopped")) => Some(SubagentState::Stopped),
                    _ => None,
                };
                // the launching call: the task's, or (a task nobody announced) the one the
                // notification itself names
                let lid = match subs.tasks.get(&tid) {
                    Some(_) => subs.launch_of_task(&tid),
                    None => {
                        let named = str_of(v, "tool_use_id").filter(|t| subs.launches.contains_key(*t)).map(str::to_string);
                        let by_agent = || subs.launches.iter().find(|(_, l)| l.task_id.as_deref() == Some(tid.as_str())).map(|(k, _)| k.clone());
                        let Some(lid) = named.or_else(by_agent) else {
                            self.counters.ignored_system += 1;
                            return;
                        };
                        Some(lid)
                    }
                };
                let mut changed = false;
                if let Some(t) = subs.tasks.get_mut(&tid) {
                    if let Some(b) = patch_bg
                        && !t.state.is_ended()
                        && t.background != b
                    {
                        t.background = b;
                        t.background_said = true;
                        changed = true;
                    }
                    if let Some(x) = str_of(v, "summary").filter(|_| subtype == "task_notification" && !t.state.is_ended()) {
                        t.progress.summary = one_line(&strip_ansi(x), MAX_SHORT);
                    }
                    if let Some(e) = end {
                        if t.state.is_ended() && !t.inferred {
                            // a second end message for the task
                            return;
                        }
                        // (a background task's end starts a cycle of the CLI's own)
                        s.cycle_running |= t.background;
                        t.state = e;
                        t.inferred = false;
                        t.ended_ms = Some(now);
                    }
                }
                let Some(lid) = lid else { return };
                if let Some(l) = subs.launches.get_mut(&lid)
                    && let Some(b) = patch_bg
                    && !l.state.is_ended()
                    && (l.background != b || (l.hinted && !b))
                {
                    l.background = b;
                    l.hinted &= b;
                    changed = true;
                }
                if let Some(e) = end {
                    if subs.launches.get(&lid).is_some_and(|l| l.background || l.hinted) {
                        s.cycle_running = true;
                    }
                    changed |= subs.end_launch(&lid, e, now, false);
                    s.forget_streams(&lid);
                }
                if changed {
                    out.extend(s.subs.marker_update(sid, &lid, false));
                }
            }
            _ => self.counters.ignored_system += 1,
        }
    }

    /// `system/session_state_changed`: Claude Code says whether it runs. Idle ends an open
    /// turn whose end the CLI may otherwise never report (its prompt was taken into a cycle
    /// the CLI started by itself), as its result would: with that cycle's result when one
    /// came, else as a plain end. Only once the CLI was seen running for the turn (or that
    /// result came), so an idle report of what ran before the prompt ends nothing, and never
    /// while a subagent the turn waits for runs. With no turn open it only says no cycle runs.
    pub(super) fn cli_session_state(&mut self, sid: &str, v: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(s) = self.sessions.get_mut(sid) else { return };
        match str_of(v, "state") {
            Some("running") => {
                if let Some(t) = s.turn.as_mut() {
                    t.saw_running = true;
                }
            }
            Some("idle") => {
                let Some(t) = s.turn.as_ref() else {
                    s.cycle_running = false;
                    return;
                };
                if !(t.saw_running || t.skipped_cycle.is_some()) || s.subs.foreground_running() {
                    return;
                }
                let r = t.skipped_cycle.clone().unwrap_or_else(|| json!({ "type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn" }));
                self.cli_result(sid, &r, out);
                self.ask_context_usage(sid, out);
            }
            _ => self.counters.ignored_system += 1,
        }
    }

    /// The session's process is gone, or the session is: nothing of it runs any more.
    pub(super) fn subagents_gone(&self, s: &mut Sess, out: &mut Vec<ClaudeOut>) {
        let now = self.now_ms();
        for id in s.subs.stop_running(now, false) {
            out.extend(s.subs.marker_update(&s.id, &id, false));
        }
        s.stream_msg.clear();
    }

    /// The turn was stopped: the subagents it waited for are stopped with it.
    pub(super) fn foreground_stopped(&mut self, sid: &str, out: &mut Vec<ClaudeOut>) {
        let now = self.now_ms();
        let Some(s) = self.sessions.get_mut(sid) else { return };
        for id in s.subs.stop_running(now, true) {
            out.extend(s.subs.marker_update(sid, &id, false));
        }
    }

    /// [`crate::subagent::STOP_METHOD`]: ask Claude Code to stop one task
    /// (`{"subtype":"stop_task","task_id"}`). The row changes when the CLI reports the stop.
    pub(super) fn session_stop_subagent(&mut self, id: Value, p: &Value, out: &mut Vec<ClaudeOut>) {
        let Some(sid) = self.sess_param(p) else { return out.push(rpc_error(&id, code::RESOURCE_NOT_FOUND, "unknown session")) };
        let ctl = self.ctl_id();
        let Some(s) = self.sessions.get_mut(&sid) else { return };
        let subs = &s.subs;
        let by_call = || str_of(p, "toolCallId").and_then(|c| subs.launches.get(c)).and_then(|l| l.task_id.clone());
        let Some(tid) = str_of(p, "taskId").filter(|t| !t.is_empty() && t.len() <= MAX_SHORT).map(str::to_string).or_else(by_call) else {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, "this chat has no such subagent"));
        };
        let launch = subs.launches.values().find(|l| l.task_id.as_deref() == Some(tid.as_str()));
        let running = match (subs.tasks.get(&tid), launch) {
            (Some(t), _) => !t.state.is_ended(),
            (None, Some(l)) => !l.state.is_ended(),
            (None, None) => return out.push(rpc_error(&id, code::INVALID_REQUEST, "this chat has no such subagent")),
        };
        if !running {
            return out.push(rpc_error(&id, code::INVALID_REQUEST, "this subagent has already ended"));
        }
        let Some(child) = s.child.filter(|_| s.proc == Proc::Ready) else {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, "Claude Code is not running for this chat right now."));
        };
        if s.controls.len() >= 16 {
            return out.push(rpc_error(&id, code::INTERNAL_ERROR, "Claude Code has not answered the previous requests yet."));
        }
        s.controls.insert(ctl.clone(), Ctl::StopTask { req: id });
        out.push(ClaudeOut::ToChild { child, line: control_line(&ctl, json!({ "subtype": "stop_task", "task_id": tid })) });
    }

    #[cfg(test)]
    pub(super) fn subagent_counts(&self, sid: &str) -> (usize, usize, usize) {
        self.sessions.get(sid).map(|s| s.subs.counts()).unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn stream_slots(&self, sid: &str) -> usize {
        self.sessions.get(sid).map_or(0, |s| s.stream_msg.len())
    }
}

/// Streamed messages remembered per subagent (the main agent's use the bridge's own bound).
const MAX_SUB_STREAMED: usize = 256;

impl Sess {
    /// Output of the main agent with no prompt turn open: a cycle Claude Code started by
    /// itself runs.
    pub(super) fn note_cycle(&mut self, owner: &Owner) {
        if *owner == Owner::Main && self.turn.is_none() {
            self.cycle_running = true;
        }
    }

    /// Text of message `mid` (`kind`: text or thinking) of `owner` was streamed. The main
    /// agent's and each subagent's are kept apart, each bounded, so one filling up never turns
    /// off the other's dedupe.
    pub(super) fn note_streamed(&mut self, owner: &str, mid: &str, kind: &str) {
        let key = format!("{mid}:{kind}");
        if owner.is_empty() {
            if self.streamed.len() < super::MAX_STREAMED_KEYS {
                self.streamed.insert(key);
            }
            return;
        }
        if !self.sub_streamed.contains_key(owner) && self.sub_streamed.len() >= MAX_STREAMS {
            // bounded: the other subagents' sets go (at worst a message of theirs shows twice)
            self.sub_streamed.clear();
        }
        let set = self.sub_streamed.entry(owner.to_string()).or_default();
        if set.len() >= MAX_SUB_STREAMED {
            // the oldest messages are long complete: start over with this one
            set.clear();
        }
        set.insert(key);
    }

    /// Was text of message `mid` of `owner` streamed?
    pub(super) fn was_streamed(&self, owner: &str, mid: &str, kind: &str) -> bool {
        let key = format!("{mid}:{kind}");
        if owner.is_empty() {
            return self.streamed.contains(&key);
        }
        self.sub_streamed.get(owner).is_some_and(|s| s.contains(&key))
    }

    /// The message `owner` streams now.
    pub(super) fn stream_start(&mut self, owner: &str, mid: Option<String>) {
        if !self.stream_msg.contains_key(owner) && self.stream_msg.len() >= MAX_STREAMS {
            // bounded: the other agents' slots go (their next message starts them again)
            let main = self.stream_msg.remove("");
            self.stream_msg.clear();
            if let Some(m) = main {
                self.stream_msg.insert(String::new(), m);
            }
        }
        match mid {
            Some(m) => {
                self.stream_msg.insert(owner.to_string(), m);
            }
            None => {
                self.stream_msg.remove(owner);
            }
        }
    }

    /// The subagent started by `launch` is over: its stream bookkeeping goes.
    pub(super) fn forget_streams(&mut self, launch: &str) {
        self.stream_msg.remove(launch);
        self.sub_streamed.remove(launch);
    }

    /// A turn of the main agent is over: its stream bookkeeping goes, and that of every
    /// owner that is not a running subagent.
    pub(super) fn turn_streams_done(&mut self) {
        let subs = &self.subs;
        let running = |owner: &str| subs.launches.get(owner).is_some_and(|l| !l.state.is_ended());
        self.stream_msg.retain(|k, _| running(k));
        self.streamed.clear();
        self.sub_streamed.retain(|k, _| running(k));
    }
}
