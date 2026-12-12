//! Where a session keeps what its subagents do: a launching tool call (marked with
//! [`SubagentInfo`]) stays a transcript row and gets a [`SubagentRun`]; the tool calls of the
//! subagent are that run's steps (kept in `tool_calls`, not in the transcript); its text is
//! the run's answer. A call whose parent has no run (an unknown parent, a session at
//! [`MAX_RUNS`]) is a transcript row of its own, its title marked with [`FLAT_MARK`].

use super::*;
use crate::subagent::{MAX_RUNS, MAX_STEPS, SubagentRun, SubagentState};

/// What starts the title of a subagent's tool call that is shown as a row of its own.
pub const FLAT_MARK: &str = "\u{21b3} ";

fn item_bytes(item: &TranscriptItem) -> usize {
    match item {
        TranscriptItem::User(t) => t.len(),
        TranscriptItem::Agent { text, .. } | TranscriptItem::Thought { text, .. } => text.len(),
        TranscriptItem::Tool(id) => id.len() + 64,
    }
}

impl SessionState {
    /// The run that the calls and text of the subagent started by `parent` belong to: the
    /// parent's own, or, for a subagent that a subagent started, the outer one's.
    fn run_key(&self, parent: &str) -> Option<String> {
        if self.subagents.contains_key(parent) {
            return Some(parent.to_string());
        }
        let outer = self.tool_calls.get(parent)?.parent.as_ref()?;
        self.subagents.contains_key(outer).then(|| outer.clone())
    }

    /// Keep a tool call (`create`: a `tool_call`, which replaces what is known of the id;
    /// otherwise an update, which patches it) and place it: a step of its subagent's run, or
    /// a transcript row. `turn`: the running prompt turn (a new run remembers it).
    pub(super) fn store_tool_call(&mut self, f: ToolCallFields, create: bool, now: u64, turn: Option<TurnId>, max: usize) {
        let id = f.id.clone();
        let known = self.tool_calls.contains_key(&id);
        if !known {
            // a late update of a step that was dropped from its run is not a new row
            if !create
                && let Some(k) = f.parent.as_deref().and_then(|p| self.run_key(p))
                && self.subagents.get(&k).is_some_and(|r| r.dropped_steps > 0)
            {
                return;
            }
            if self.tool_calls.len() >= 10_000 {
                return;
            }
        }
        let marker = f.subagent.clone();
        let old_parent = self.tool_calls.get(&id).and_then(|t| t.parent.clone());
        match self.tool_calls.get_mut(&id) {
            Some(t) if !create => t.merge(f),
            Some(t) => {
                // a repeated `tool_call` replaces the call, but not what links it to a subagent
                let mut new = f;
                if new.parent.is_none() {
                    new.parent = t.parent.take();
                }
                if let Some(mut m) = t.subagent.take() {
                    if let Some(n) = new.subagent.take() {
                        m.merge(*n);
                    }
                    new.subagent = Some(m);
                }
                *t = new;
            }
            None => {
                self.tool_calls.insert(id.clone(), f);
            }
        }
        let parent = self.tool_calls.get(&id).and_then(|t| t.parent.clone());
        let run = parent.as_deref().and_then(|p| self.run_key(p));
        match (&run, parent.is_some()) {
            (Some(k), _) => {
                if known && old_parent.is_none() {
                    // the link arrived after the row: the row moves into the run
                    if let Some(i) = self.transcript.iter().position(|t| matches!(t, TranscriptItem::Tool(x) if *x == id)) {
                        let r = self.transcript.remove(i);
                        self.transcript_bytes = self.transcript_bytes.saturating_sub(item_bytes(&r));
                    }
                }
                let mut dropped = Vec::new();
                if let Some(r) = self.subagents.get_mut(k)
                    && !r.steps.contains(&id)
                {
                    r.steps.push_back(id.clone());
                    while r.steps.len() > MAX_STEPS {
                        if let Some(old) = r.steps.pop_front() {
                            dropped.push(old);
                        }
                        r.dropped_steps += 1;
                    }
                }
                for d in dropped {
                    self.tool_calls.remove(&d);
                }
            }
            (None, true) => {
                if let Some(t) = self.tool_calls.get_mut(&id)
                    && let Some(title) = t.title.as_mut()
                    && !title.starts_with(FLAT_MARK)
                {
                    title.insert_str(0, FLAT_MARK);
                }
                if !known {
                    push_transcript(self, TranscriptItem::Tool(id.clone()), max);
                }
            }
            (None, false) => {
                if !known {
                    push_transcript(self, TranscriptItem::Tool(id.clone()), max);
                }
            }
        }
        // a launching call that is a row of the transcript has a run: one is started for a
        // call seen now for the first time (a call already known without a run is a row the
        // transcript dropped, or one shown flat)
        if run.is_none()
            && let Some(m) = &marker
        {
            if !known && !self.subagents.contains_key(&id) && self.subagents.len() < MAX_RUNS && self.tool_calls.contains_key(&id) {
                let full = self.tool_calls.get(&id).and_then(|t| t.subagent.clone()).unwrap_or_default();
                let mut r = SubagentRun { started_ms: full.started_ms.unwrap_or(now), turn, ..Default::default() };
                r.apply(&full, now);
                self.subagents.insert(id.clone(), r);
            } else if let Some(r) = self.subagents.get_mut(&id) {
                r.apply(m, now);
            }
        }
    }

    /// Text of the subagent started by `parent`: its message text is its run's answer, its
    /// thinking is not kept. False when no run takes it (the caller shows it as before).
    pub(super) fn subagent_text(&mut self, parent: &str, thought: bool, message_id: Option<&str>, text: &str) -> bool {
        let Some(k) = self.run_key(parent) else { return false };
        // only the run's own subagent answers for it; an inner subagent's answer is the
        // result of its launching step
        if !thought
            && k == parent
            && let Some(r) = self.subagents.get_mut(&k)
        {
            r.push_answer(message_id, text);
        }
        true
    }

    /// The transcript dropped the row of tool call `id`: a run it had goes with its steps.
    pub(super) fn row_dropped(&mut self, id: &str) {
        if let Some(r) = self.subagents.remove(id) {
            for s in r.steps {
                self.tool_calls.remove(&s);
            }
        }
    }

    /// The agent is gone: nothing of it runs any more. True when a run changed.
    pub(super) fn stop_subagents(&mut self, now: u64) -> bool {
        let mut any = false;
        for (id, r) in self.subagents.iter_mut().filter(|(_, r)| !r.state.is_ended()) {
            r.state = SubagentState::Stopped;
            r.ended_ms = Some(now);
            if let Some(i) = self.tool_calls.get_mut(id).and_then(|t| t.subagent.as_mut()) {
                i.state = Some(SubagentState::Stopped);
                i.ended_ms = Some(now);
            }
            any = true;
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagent::{MAX_ANSWER, SubagentState};

    const MAX: usize = 1 << 20;

    fn call(v: Value) -> ToolCallFields {
        ToolCallFields::parse(&v).unwrap()
    }

    fn launch(id: &str) -> ToolCallFields {
        call(json!({"toolCallId": id, "title": "Subagent: look", "kind": "think", "status": "pending",
            "_meta": {"ferrum": {"subagent": {"state": "running", "background": false, "description": "look", "prompt": "find it", "subagentType": "Explore", "startedMs": 40}}}}))
    }

    fn child(id: &str, parent: &str) -> ToolCallFields {
        call(json!({"toolCallId": id, "title": format!("Read {id}"), "kind": "read", "status": "pending", "_meta": {"claudeCode": {"parentToolUseId": parent}}}))
    }

    fn rows(s: &SessionState) -> Vec<String> {
        s.transcript.iter().filter_map(|t| if let TranscriptItem::Tool(id) = t { Some(id.clone()) } else { None }).collect()
    }

    #[test]
    fn a_subagents_calls_are_steps_of_its_run_and_its_text_is_the_answer() {
        let mut s = SessionState::default();
        s.store_tool_call(launch("task1"), true, 100, Some(TurnId(3)), MAX);
        assert_eq!(rows(&s), ["task1"], "the launching call is a row");
        let r = &s.subagents["task1"];
        assert_eq!((r.state, r.background, r.started_ms, r.ended_ms, r.turn), (SubagentState::Running, false, 40, None, Some(TurnId(3))));
        assert_eq!((r.description.as_str(), r.prompt.as_str(), r.subagent_type.as_deref()), ("look", "find it", Some("Explore")));
        s.store_tool_call(child("c1", "task1"), true, 101, Some(TurnId(3)), MAX);
        s.store_tool_call(child("c2", "task1"), true, 102, Some(TurnId(3)), MAX);
        s.store_tool_call(call(json!({"toolCallId": "c1", "status": "completed"})), false, 103, Some(TurnId(3)), MAX);
        assert_eq!(rows(&s), ["task1"], "its calls are not rows");
        assert_eq!(s.subagents["task1"].steps, ["c1", "c2"]);
        assert_eq!(s.tool_calls["c1"].status, Some(crate::protocol::ToolStatus::Completed));
        assert_eq!(s.tool_calls["c1"].title.as_deref(), Some("Read c1"), "no flat mark on a step");
        assert_eq!(s.tool_calls["c1"].parent.as_deref(), Some("task1"));
        assert!(s.subagent_text("task1", false, Some("m1"), "first "));
        assert!(s.subagent_text("task1", false, Some("m1"), "message"));
        assert_eq!(s.subagents["task1"].answer, "first message");
        assert!(s.subagent_text("task1", true, Some("m2"), "thinking"), "thinking is taken and not kept");
        assert_eq!(s.subagents["task1"].answer, "first message");
        assert!(s.subagent_text("task1", false, Some("m3"), "final"));
        assert_eq!(s.subagents["task1"].answer, "final", "a new message replaces the answer");
        assert!(s.subagent_text("task1", false, Some("m3"), &"x".repeat(MAX_ANSWER * 2)));
        assert_eq!(s.subagents["task1"].answer.len(), MAX_ANSWER);
        assert!(s.transcript.iter().all(|t| matches!(t, TranscriptItem::Tool(_))), "no subagent text in the transcript");
        // the end: from the marker, once
        s.store_tool_call(call(json!({"toolCallId": "task1", "status": "completed", "_meta": {"ferrum": {"subagent": {"state": "done", "endedMs": 90}}}})), false, 200, None, MAX);
        s.store_tool_call(call(json!({"toolCallId": "task1", "_meta": {"ferrum": {"subagent": {"state": "failed", "endedMs": 95}}}})), false, 201, None, MAX);
        let r = &s.subagents["task1"];
        assert_eq!((r.state, r.ended_ms, r.label()), (SubagentState::Done, Some(90), crate::subagent::DONE));
    }

    #[test]
    fn a_marker_without_times_uses_the_clock() {
        let mut s = SessionState::default();
        s.store_tool_call(call(json!({"toolCallId": "sub", "title": "Sub-agent", "status": "in_progress", "_meta": {"ferrum": {"subagent": {"state": "running"}}}})), true, 500, None, MAX);
        assert_eq!(s.subagents["sub"].started_ms, 500);
        s.store_tool_call(call(json!({"toolCallId": "sub", "status": "failed", "_meta": {"ferrum": {"subagent": {"state": "failed"}}}})), false, 650, None, MAX);
        assert_eq!((s.subagents["sub"].state, s.subagents["sub"].ended_ms), (SubagentState::Failed, Some(650)));
    }

    #[test]
    fn an_unknown_parent_or_a_full_table_gives_flat_rows() {
        let mut s = SessionState::default();
        s.store_tool_call(child("f1", "forked-command-9"), true, 1, None, MAX);
        assert_eq!(rows(&s), ["f1"]);
        assert_eq!(s.tool_calls["f1"].title.as_deref(), Some("\u{21b3} Read f1"));
        assert!(!s.subagent_text("forked-command-9", false, Some("m"), "text"), "the caller shows it as before");
        assert!(s.subagents.is_empty());
        // a title that already carries the mark is not marked twice
        let mut marked = child("f2", "forked-command-9");
        marked.title = Some("\u{21b3} Read f2".into());
        s.store_tool_call(marked, true, 2, None, MAX);
        assert_eq!(s.tool_calls["f2"].title.as_deref(), Some("\u{21b3} Read f2"));
        for i in 0..MAX_RUNS + 1 {
            s.store_tool_call(launch(&format!("task{i}")), true, 3, None, MAX);
        }
        assert_eq!(s.subagents.len(), MAX_RUNS);
        let over = format!("task{MAX_RUNS}");
        assert!(!s.subagents.contains_key(&over));
        assert!(rows(&s).contains(&over), "the launching call is still a row");
        s.store_tool_call(child("o1", &over), true, 4, None, MAX);
        assert!(rows(&s).contains(&"o1".to_string()));
        assert_eq!(s.tool_calls["o1"].title.as_deref(), Some("\u{21b3} Read o1"));
        assert!(!s.subagent_text(&over, false, None, "text"));
    }

    #[test]
    fn steps_are_bounded_and_dropped_ones_are_counted() {
        let mut s = SessionState::default();
        s.store_tool_call(launch("task1"), true, 1, None, MAX);
        for i in 0..MAX_STEPS + 5 {
            s.store_tool_call(child(&format!("c{i}"), "task1"), true, 2, None, MAX);
        }
        let r = &s.subagents["task1"];
        assert_eq!((r.steps.len(), r.dropped_steps), (MAX_STEPS, 5));
        assert_eq!(r.steps.front().map(String::as_str), Some("c5"));
        assert!(!s.tool_calls.contains_key("c0") && s.tool_calls.contains_key("c5"));
        assert_eq!(s.tool_calls.len(), MAX_STEPS + 1);
        // a late result of a dropped step makes no row and no step
        s.store_tool_call(call(json!({"toolCallId": "c0", "status": "completed", "_meta": {"claudeCode": {"parentToolUseId": "task1"}}})), false, 3, None, MAX);
        assert!(!s.tool_calls.contains_key("c0"));
        assert_eq!(rows(&s), ["task1"]);
        assert_eq!(s.subagents["task1"].steps.len(), MAX_STEPS);
    }

    #[test]
    fn a_subagent_started_by_a_subagent_is_part_of_the_outer_run() {
        let mut s = SessionState::default();
        s.store_tool_call(launch("outer"), true, 1, None, MAX);
        let mut inner = launch("inner");
        inner.parent = Some("outer".into());
        s.store_tool_call(inner, true, 2, None, MAX);
        s.store_tool_call(child("deep", "inner"), true, 3, None, MAX);
        assert_eq!(rows(&s), ["outer"]);
        assert_eq!(s.subagents.len(), 1, "one level: the inner launch is a step");
        assert_eq!(s.subagents["outer"].steps, ["inner", "deep"]);
        assert_eq!(s.tool_calls["deep"].parent.as_deref(), Some("inner"), "the real parent");
        assert!(s.tool_calls["inner"].subagent.is_some(), "the inner launch keeps its marker");
        assert!(s.subagent_text("outer", false, Some("m1"), "outer says"));
        assert!(s.subagent_text("inner", false, Some("m2"), "inner says"));
        assert_eq!(s.subagents["outer"].answer, "outer says", "the inner subagent's text is not the outer answer");
    }

    #[test]
    fn a_parent_link_added_later_moves_the_row_into_the_steps() {
        let mut s = SessionState::default();
        s.store_tool_call(launch("task1"), true, 1, None, MAX);
        s.store_tool_call(call(json!({"toolCallId": "e1", "title": "Edit a", "kind": "edit", "status": "pending"})), true, 2, None, MAX);
        assert_eq!(rows(&s), ["task1", "e1"]);
        let before = s.transcript_bytes;
        s.store_tool_call(call(json!({"toolCallId": "e1", "_meta": {"claudeCode": {"parentToolUseId": "task1"}}})), false, 3, None, MAX);
        assert_eq!(rows(&s), ["task1"]);
        assert_eq!(s.subagents["task1"].steps, ["e1"]);
        assert_eq!(s.transcript_bytes, before - ("e1".len() + 64));
        assert_eq!(s.tool_calls["e1"].title.as_deref(), Some("Edit a"));
        // repeated: nothing changes
        s.store_tool_call(call(json!({"toolCallId": "e1", "status": "completed", "_meta": {"claudeCode": {"parentToolUseId": "task1"}}})), false, 4, None, MAX);
        assert_eq!(s.subagents["task1"].steps, ["e1"]);
        // a repeated `tool_call` keeps the link and the marker
        s.store_tool_call(call(json!({"toolCallId": "e1", "title": "Edit a again", "kind": "edit"})), true, 5, None, MAX);
        assert_eq!(s.tool_calls["e1"].parent.as_deref(), Some("task1"));
        s.store_tool_call(call(json!({"toolCallId": "task1", "title": "Subagent: look", "kind": "think"})), true, 6, None, MAX);
        assert!(s.tool_calls["task1"].subagent.is_some());
        assert_eq!(rows(&s), ["task1"]);
    }

    #[test]
    fn trimming_the_launching_row_drops_its_run_and_its_steps() {
        let mut s = SessionState::default();
        let max = 400;
        s.store_tool_call(launch("task1"), true, 1, None, max);
        s.store_tool_call(child("c1", "task1"), true, 2, None, max);
        s.store_tool_call(child("c2", "task1"), true, 2, None, max);
        assert!(s.subagents.contains_key("task1"));
        push_transcript(&mut s, TranscriptItem::User("u".repeat(500)), max);
        assert_eq!(rows(&s), Vec::<String>::new());
        assert!(s.subagents.is_empty());
        assert!(!s.tool_calls.contains_key("c1") && !s.tool_calls.contains_key("c2"));
        // what arrives for it afterwards is flat
        s.store_tool_call(child("c3", "task1"), true, 3, None, 1 << 20);
        assert_eq!(rows(&s), ["c3"]);
    }

    /// A later update of a launching call whose row was trimmed starts no run of its own: the
    /// calls of its subagent stay rows of the chat, never steps under a row that is gone.
    #[test]
    fn an_update_of_a_trimmed_launch_starts_no_hidden_run() {
        let mut s = SessionState::default();
        let max = 400;
        s.store_tool_call(launch("task1"), true, 1, None, max);
        push_transcript(&mut s, TranscriptItem::User("u".repeat(500)), max);
        assert!(s.subagents.is_empty());
        s.store_tool_call(call(json!({"toolCallId": "task1", "status": "in_progress", "_meta": {"ferrum": {"subagent": {"state": "running", "background": true}}}})), false, 2, None, 1 << 20);
        assert!(s.subagents.is_empty(), "no run for a row that is gone");
        s.store_tool_call(child("c1", "task1"), true, 3, None, 1 << 20);
        assert_eq!(rows(&s), ["c1"]);
        assert_eq!(s.tool_calls["c1"].title.as_deref(), Some("\u{21b3} Read c1"));
        assert!(!s.subagent_text("task1", false, Some("m"), "text"), "its text is shown as before");
    }

    #[test]
    fn an_agent_that_is_gone_leaves_no_running_subagent() {
        let mut s = SessionState::default();
        s.store_tool_call(launch("a"), true, 1, None, MAX);
        s.store_tool_call(launch("b"), true, 1, None, MAX);
        s.store_tool_call(call(json!({"toolCallId": "b", "_meta": {"ferrum": {"subagent": {"state": "done", "endedMs": 5}}}})), false, 6, None, MAX);
        assert!(s.stop_subagents(70));
        assert_eq!((s.subagents["a"].state, s.subagents["a"].ended_ms), (SubagentState::Stopped, Some(70)));
        assert_eq!(s.tool_calls["a"].subagent.as_ref().unwrap().state, Some(SubagentState::Stopped));
        assert_eq!((s.subagents["b"].state, s.subagents["b"].ended_ms), (SubagentState::Done, Some(5)));
        assert!(!s.stop_subagents(80));
    }
}
