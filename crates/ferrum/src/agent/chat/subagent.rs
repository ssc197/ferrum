//! The chat's subagent rows: the row of a tool call that started a subagent (title, a still
//! dot coloured by state, the state with its elapsed time, a stop button while it runs), its
//! expanded sections (Task, Steps, Answer), and the list of running subagents above the
//! message box.
//!
//! The row's data is the runtime's [`SubagentRun`]; nothing is kept here but what the view
//! shows (which rows are open, which task texts are shown whole). The elapsed time changes with
//! the clock: the rows on screen report themselves so [`super::super::subagents::arm`] keeps one
//! timer for exactly as long as one is painted.

use std::time::Duration;

use ferrum_agent::runtime::SessionState;
use ferrum_agent::subagent::{SubagentRun, SubagentState};

use super::*;
use crate::agent::subagents::{self, Stop};

/// One thing in an expanded subagent row, with its height.
enum Item {
    Heading(&'static str),
    Task(String),
    More(bool),
    Note(String),
    Step(String),
    Answer,
    Gap,
}

/// A subagent row's layout, computed once per paint and used by the height pass and the paint.
pub(super) struct Plan {
    items: Vec<(Item, f32)>,
    answer: Option<MdLayout>,
    failed: bool,
    pub(super) h: f32,
}

impl Plan {
    pub(super) fn answer(&self) -> Option<&MdLayout> {
        self.answer.as_ref()
    }
}

/// Where a row's chat is: the connection, the session, whether it is live (a chat restored from
/// History has no records of Vault calls), and the transcript place of the row.
#[derive(Clone, Copy)]
pub(super) struct Where<'a> {
    pub conn: &'a str,
    pub session: &'a str,
    pub live: bool,
    pub at: usize,
}

/// The title of a subagent's row.
pub(super) fn title(run: &SubagentRun) -> String {
    let what = if !run.description.trim().is_empty() { run.description.as_str() } else { run.subagent_type.as_deref().unwrap_or("") };
    let what = crate::vault::cards::one_line(what.trim());
    if what.is_empty() { "Subagent".to_string() } else { format!("Subagent: {what}") }
}

/// The still dot's colour for a state: the running (working) colour, success, error, muted.
fn dot_color(th: &crate::theme::UiTheme, s: SubagentState) -> Color {
    match s {
        SubagentState::Running => th.state_warning,
        SubagentState::Done => th.state_success,
        SubagentState::Failed => th.error_icon,
        SubagentState::Stopped => th.desc_fg,
    }
}

/// The colour of the box around a subagent's row.
fn box_color(th: &crate::theme::UiTheme, s: SubagentState) -> Color {
    match s {
        SubagentState::Running => th.accent_mark,
        SubagentState::Failed => th.error_icon,
        SubagentState::Done | SubagentState::Stopped => th.panel_border,
    }
}

/// The state text's colour: the dot's, at text contrast.
fn state_fg(th: &crate::theme::UiTheme, s: SubagentState) -> Color {
    match s {
        SubagentState::Running => th.state_warning,
        SubagentState::Done => th.state_success,
        SubagentState::Failed => th.state_danger,
        SubagentState::Stopped => th.desc_fg,
    }
}

/// How many subagents of the session run (their end is expected), and those of them that have
/// a row in the transcript, in its order. A subagent started in the background whose end will
/// not be reported is not counted: nothing says it still runs.
pub(super) fn running_of(sess: &SessionState) -> (usize, Vec<String>) {
    let live = |r: &SubagentRun| r.state == SubagentState::Running && !(r.background && r.end_unknown);
    let n = sess.subagents.values().filter(|r| live(r)).count();
    let mut ids: Vec<String> = Vec::new();
    if n > 0 {
        for t in &sess.transcript {
            if let TranscriptItem::Tool(id) = t
                && sess.subagents.get(id).is_some_and(live)
                && !ids.contains(id)
            {
                ids.push(id.clone());
            }
        }
    }
    (n, ids)
}

/// The running line's text.
pub(super) fn running_text(n: usize) -> String {
    format!("{n} subagent{} running", if n == 1 { "" } else { "s" })
}

impl ChatView {
    /// The height of a step row: a tool row, and its details when it is open.
    fn step_height(&self, wb: &Workbench, sess: &SessionState, w: &Where, step: &str) -> f32 {
        let m = wb.m;
        let mut h = m.px(24.0);
        if self.expanded_tools.contains(step) {
            let rec = w.live.then(|| crate::vault::hub::claim(wb, w.conn, w.session, step, w.at)).flatten();
            h += expanded_count(rec.as_deref(), sess.tool_calls.get(step), &[]) as f32 * m.px(18.0) + m.px(20.0);
        }
        h
    }

    /// The layout of the row of subagent `id`: its heading row, then (open) Task, Steps and
    /// Answer. `w`: the width the row has.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn subagent_plan(&mut self, cx: &mut Cx, wb: &Workbench, sess: &SessionState, whr: &Where, id: &str, width: f32) -> Option<Plan> {
        let run = sess.subagents.get(id)?;
        let m = wb.m;
        let failed = matches!(wb.agent.subagent_stops.get(whr.conn, whr.session, id), Some(Stop::Failed)) && run.can_stop();
        let mut items: Vec<(Item, f32)> = Vec::new();
        let mut answer = None;
        if self.expanded_tools.contains(id) {
            let (head, line, note, gap) = (m.px(20.0), m.px(18.0), m.px(18.0), m.px(6.0));
            let task = crate::agent::subagents::task_lines(&run.prompt, self.expanded_tasks.contains(id));
            if !task.lines.is_empty() {
                items.push((Item::Heading("Task"), head));
                for l in task.lines {
                    items.push((Item::Task(l), line));
                }
                if task.more {
                    items.push((Item::More(self.expanded_tasks.contains(id)), m.px(20.0)));
                }
                items.push((Item::Gap, gap));
            }
            items.push((Item::Heading("Steps"), head));
            if run.dropped_steps > 0 {
                items.push((Item::Note(format!("{} earlier steps not shown", run.dropped_steps)), note));
            }
            if run.steps.is_empty() {
                items.push((Item::Note(if run.state == SubagentState::Running { "No steps yet" } else { "No steps" }.to_string()), note));
            }
            for s in &run.steps {
                let h = self.step_height(wb, sess, whr, s);
                items.push((Item::Step(s.clone()), h));
            }
            if !run.answer.trim().is_empty() {
                items.push((Item::Gap, gap));
                items.push((Item::Heading("Answer"), head));
                let l = self.md(cx, wb, (format!("sub:{id}"), 0), &run.answer, width - m.px(20.0) - m.px(12.0), wb.theme.editor_fg, false);
                items.push((Item::Answer, Self::md_height(&l, m.px(6.0), m.px(8.0))));
                answer = Some(l);
            }
        }
        let mut h = m.px(24.0) + if failed { m.px(18.0) } else { 0.0 };
        if !items.is_empty() {
            h += m.px(4.0) + items.iter().map(|i| i.1).sum::<f32>() + m.px(8.0);
        }
        Some(Plan { items, answer, failed, h })
    }

    /// The row of subagent `id` in `r` (its height is the plan's). `view`: the visible part of
    /// the transcript.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_subagent_row(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, r: Rect, view: Rect, sess: &SessionState, whr: &Where, id: &str, ri: usize, plan: &Plan) {
        let Some(run) = sess.subagents.get(id) else { return };
        let th = &wb.theme;
        let m = wb.m;
        let fs = m.px(12.0);
        let dump = wb.commands.test_mode;
        let now = ferrum_agent::util::now_ms();
        let open = self.expanded_tools.contains(id);
        let row = Rect::new(r.x, r.y, r.w, m.px(24.0));
        // the box around the whole row (its steps too when open): the theme's accent while the
        // subagent runs, with a faint tint; the error colour when it failed; a quiet line after
        let edge = box_color(th, run.state);
        if run.state == SubagentState::Running {
            scene.fill_rounded(r, m.px(6.0), edge.fade(0.06));
        }
        let k = self.push(row, Act::ToggleTool(id.to_string()));
        if self.is_hot(k) {
            scene.fill_rounded(row, m.px(6.0), th.list_hover_bg);
        }
        // (over the hover fill, so the line stays whole)
        scene.border(r, 1.0, m.px(6.0), edge);
        if self.is_focus(k) {
            scene.border(row, 1.0, m.px(6.0), th.focus_border);
        }
        icons::draw(scene, if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::new(row.x, row.y + m.px(4.0), m.px(16.0), m.px(16.0)), th.desc_fg);
        // a still dot (no animation), never a check mark
        let d = m.px(6.0).round().max(4.0);
        let dot = Rect::new((row.x + m.px(20.0) + m.px(7.0) - d * 0.5).round(), (row.y + row.h * 0.5 - d * 0.5).round(), d, d);
        scene.fill_rounded(dot, d * 0.5, dot_color(th, run.state));
        let tx = row.x + m.px(38.0);
        // the stop button, right of the state text
        let stop_r = Rect::new(row.right() - m.px(24.0), row.y + m.px(1.0), m.px(22.0), m.px(22.0));
        let stopping = run.can_stop().then(|| wb.agent.subagent_stops.get(whr.conn, whr.session, id));
        let right_edge = if stopping.is_some() { stop_r.x - m.px(6.0) } else { row.right() - m.px(6.0) };
        let state_text = run.state_text(now);
        let sl = shape(cx, &state_text, fs, state_fg(th, run.state));
        let title_text = title(run);
        let room = (right_edge - tx - m.px(8.0)).max(m.px(40.0));
        let tl = fit(cx, &title_text, fs, th.fg, (room - sl.width()).max(m.px(40.0)));
        scene.push_clip(Rect::new(tx, row.y, (row.right() - tx).max(0.0), row.h));
        scene.draw_text_line(&tl, Point::new(tx, row.y), row.h);
        scene.draw_text_line(&sl, Point::new((right_edge - sl.width()).max(tx + tl.width() + m.px(8.0)), row.y), row.h);
        scene.pop_clip();
        // the row is painted: while its elapsed time counts, it is on screen for the timer
        if run.is_counting() && row.bottom() >= view.y && row.y <= view.bottom() {
            self.counting_seen.push(run.started_ms);
        }
        let mut stop_dump = Value::Null;
        if let Some(st) = stopping {
            let pending = matches!(st, Some(Stop::Pending(_)));
            if pending {
                // asked, not answered: disabled (no action)
                let q = m.px(8.0);
                scene.fill_rounded(Rect::new((stop_r.x + (stop_r.w - q) * 0.5).round(), (stop_r.y + (stop_r.h - q) * 0.5).round(), q, q), m.px(1.5), th.icon_subtle.fade(0.4));
                // a click on it is not a click on the row under it
                self.covers.push((self.acts.len(), stop_r));
            } else {
                self.icon_act(scene, wb, stop_r, Act::StopSubagent(id.to_string()), false, |s, rr, c| {
                    let q = m.px(8.0);
                    s.fill_rounded(Rect::new((rr.x + (rr.w - q) * 0.5).round(), (rr.y + (rr.h - q) * 0.5).round(), q, q), m.px(1.5), c);
                });
            }
            stop_dump = json!({"rect": [stop_r.x, stop_r.y, stop_r.w, stop_r.h], "enabled": !pending, "tooltip": subagents::STOP_TIP});
        }
        let mut y = row.bottom();
        if plan.failed {
            let l = fit(cx, subagents::COULD_NOT_STOP, m.ui_small, th.error_fg, r.w - m.px(30.0));
            scene.draw_text_line(&l, Point::new(tx, y), m.px(18.0));
            y += m.px(18.0);
        }
        let mut texts: Vec<Value> = Vec::new();
        let mut task_shown = 0usize;
        let mut more_rect = Value::Null;
        let mut steps_shown = 0usize;
        if !plan.items.is_empty() {
            let top = y + m.px(4.0);
            scene.fill_rect(Rect::new(r.x + m.px(8.0), top, 2.0, (r.bottom() - top - m.px(4.0)).max(0.0)), th.widget_border);
            let cx0 = r.x + m.px(20.0);
            let cw = r.w - m.px(20.0);
            let mut yy = top;
            for (item, h) in &plan.items {
                let on = yy + h >= view.y && yy <= view.bottom();
                match item {
                    Item::Heading(t) if on => {
                        let l = shape_bold(cx, t, m.ui_small, th.desc_fg);
                        scene.draw_text_line(&l, Point::new(cx0, yy), *h);
                        texts.push(json!(t));
                    }
                    Item::Task(t) if on => {
                        let l = fit(cx, t, m.ui_small + 1.0, th.fg, cw - m.px(8.0));
                        scene.draw_text_line(&l, Point::new(cx0 + m.px(4.0), yy), *h);
                        task_shown += 1;
                    }
                    Item::More(shown_all) if on => {
                        let label = if *shown_all { "Show less" } else { "Show more" };
                        let w = self.link(scene, cx, wb, Point::new(cx0 + m.px(4.0), yy), label, Act::ToggleTask(id.to_string()));
                        more_rect = json!([cx0 + m.px(4.0), yy, w, m.px(20.0)]);
                        texts.push(json!(label));
                    }
                    Item::Note(t) if on => {
                        let l = fit(cx, t, m.ui_small + 1.0, th.desc_fg, cw - m.px(8.0));
                        scene.draw_text_line(&l, Point::new(cx0 + m.px(4.0), yy), *h);
                        texts.push(json!(t));
                    }
                    Item::Step(step) => {
                        steps_shown += 1;
                        if on {
                            let tc = sess.tool_calls.get(step).cloned().unwrap_or_default();
                            let rec = whr.live.then(|| crate::vault::hub::claim(wb, whr.conn, whr.session, step, whr.at)).flatten();
                            let ind = m.px(12.0);
                            self.paint_tool_row(wb, scene, cx, Rect::new(cx0 + ind, yy, cw - ind, *h), step, Some(&tc), rec.as_deref(), &[]);
                        }
                    }
                    Item::Answer if on => {
                        if let Some(l) = plan.answer() {
                            let (gap, pad) = (m.px(6.0), m.px(8.0));
                            self.md_row(scene, wb, ri, l, cx0 + m.px(4.0), yy, cw - m.px(12.0), gap, pad, view, r.right());
                        }
                    }
                    _ => {}
                }
                yy += h;
            }
        }
        if dump {
            let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
            self.painted.subagents.push(json!({
                "id": id,
                "title": title_text,
                "state": run.state.as_str(),
                "box": {"rect": rj(r), "color": box_color(th, run.state).to_hex()},
                "stateText": state_text,
                "elapsedText": run.elapsed_ms(now).map(ferrum_agent::subagent::duration_text),
                "counting": run.is_counting(),
                "dot": {"rect": rj(dot), "state": run.state.as_str()},
                "row": rj(row),
                "expanded": open,
                "sections": texts.iter().filter(|t| matches!(t.as_str(), Some("Task" | "Steps" | "Answer"))).collect::<Vec<_>>(),
                "texts": texts,
                "steps": run.steps.len(),
                "stepsShown": steps_shown,
                "taskLines": task_shown,
                "showMore": more_rect,
                "answer": plan.answer().map(|_| run.answer.chars().take(2000).collect::<String>()),
                "droppedSteps": run.dropped_steps,
                "stop": stop_dump,
                "stopError": plan.failed.then_some(subagents::COULD_NOT_STOP),
            }));
        }
    }

    /// The list of running subagents above the message box, when any subagent of the chat runs:
    /// one row each (name, latest step, minutes, stop), at most [`LIST_ROWS`], then how many
    /// more. A click on a row shows that subagent in the chat. Returns the bottom of what is
    /// left above it.
    pub(super) fn paint_running_list(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, bottom: f32) -> f32 {
        let Some((conn, rt, sid)) = wb.agent.current() else { return bottom };
        let Some(sess) = rt.session(sid) else { return bottom };
        let (n, ids) = running_of(sess);
        if n == 0 {
            return bottom;
        }
        let th = &wb.theme;
        let m = wb.m;
        let now = ferrum_agent::util::now_ms();
        let rh = m.px(24.0);
        let pad = m.px(4.0);
        // a low chat keeps its text: one row there
        let most = if bottom - rect.y < m.px(360.0) { 1 } else { LIST_ROWS };
        let shown: Vec<&String> = ids.iter().take(most).collect();
        let more = n - shown.len();
        let lines = shown.len() + usize::from(more > 0);
        let h = lines as f32 * rh + pad * 2.0;
        let panel = Rect::new(rect.x + m.px(16.0), bottom - h, rect.w - m.px(32.0), h);
        scene.fill_rounded(panel, m.px(8.0), th.surface_raised);
        scene.border(panel, 1.0, m.px(8.0), th.popup_border);
        let fs = m.px(12.0);
        let tx = panel.x + m.px(26.0);
        let stop_x = panel.right() - m.px(28.0);
        let mut rows: Vec<Value> = Vec::new();
        // the steps start in one column: after the longest name, at most 45 % of the width
        let name_most = ((stop_x - tx) * 0.45).max(m.px(40.0));
        let names: Vec<_> = shown.iter().filter_map(|id| sess.subagents.get(*id)).map(|r| fit_bold(cx, &name(r), fs, th.fg, name_most)).collect();
        let step_x = tx + names.iter().map(|l| l.width()).fold(0.0, f32::max) + m.px(14.0);
        for (i, id) in shown.iter().enumerate() {
            let Some(run) = sess.subagents.get(*id) else { continue };
            let row = Rect::new(panel.x + pad, panel.y + pad + i as f32 * rh, panel.w - pad * 2.0, rh);
            let k = self.push(row, Act::GoToSubagent((*id).clone()));
            if self.is_hot(k) {
                scene.fill_rounded(row, m.px(6.0), th.list_hover_bg);
            }
            if self.is_focus(k) {
                scene.border(row, 1.0, m.px(6.0), th.focus_border);
            }
            let d = m.px(7.0).round().max(4.0);
            scene.fill_rounded(Rect::new((panel.x + m.px(14.0) - d * 0.5).round(), (row.y + (row.h - d) * 0.5).round(), d, d), d * 0.5, dot_color(th, run.state));
            scene.draw_text_line(&names[i], Point::new(tx, row.y), row.h);
            // the stop button shows on the row the pointer or the keyboard is on; the first click
            // turns it into "Stop?", the second one stops
            let asked = run.can_stop() && self.stop_is_asked(wb, id);
            let label = asked.then(|| shape(cx, "Stop?", fs, th.state_danger));
            let stop_w = label.as_ref().map_or(m.px(22.0), |l| l.width() + m.px(16.0));
            let stop_x = stop_x + m.px(22.0) - stop_w;
            let time = minutes_text(now.saturating_sub(run.started_ms));
            let tl = shape(cx, &time, fs, th.state_warning);
            let time_x = stop_x - m.px(8.0) - tl.width();
            scene.draw_text_line(&tl, Point::new(time_x, row.y), row.h);
            let step = latest_step(sess, run);
            let room = time_x - m.px(12.0) - step_x;
            if room > m.px(30.0) {
                let l = fit(cx, &step, fs, th.state_info, room);
                scene.draw_text_line(&l, Point::new(step_x, row.y), row.h);
            }
            self.counting_minutes.push(run.started_ms);
            let mut stop_dump = Value::Null;
            if run.can_stop() {
                let mut seen = true;
                let r = Rect::new(stop_x, row.y + m.px(1.0), stop_w, m.px(22.0));
                let square = |s: &mut Scene, rr: Rect, c: Color| {
                    let q = m.px(9.0);
                    s.fill_rounded(Rect::new((rr.x + (rr.w - q) * 0.5).round(), (rr.y + (rr.h - q) * 0.5).round(), q, q), m.px(1.5), c);
                };
                let pending = matches!(wb.agent.subagent_stops.get(&conn.id, sid, id), Some(Stop::Pending(_)));
                if pending {
                    square(scene, r, th.state_danger.fade(0.4));
                    // a click on it is not a click on the row under it
                    self.covers.push((self.acts.len(), r));
                } else if let Some(l) = &label {
                    let i = self.push(r, Act::StopRunning((*id).clone()));
                    scene.border(r, if self.is_focus(i) { 2.0 } else { 1.0 }, m.px(6.0), th.state_danger);
                    scene.draw_text_line(l, Point::new(r.x + m.px(8.0), r.y), r.h);
                } else {
                    // (its act is there also when it is not shown: Tab reaches it)
                    seen = self.is_hot(k) || self.is_hot(self.acts.len());
                    self.icon_act(scene, wb, r, Act::StopRunning((*id).clone()), false, |s, rr, _| {
                        if seen {
                            square(s, rr, th.state_danger)
                        }
                    });
                }
                stop_dump = json!({"rect": [r.x, r.y, r.w, r.h], "enabled": !pending, "shown": seen, "asked": asked});
            }
            if wb.commands.test_mode {
                rows.push(json!({"id": id, "name": name(run), "step": step, "time": time, "rect": [row.x, row.y, row.w, row.h], "stop": stop_dump}));
            }
        }
        if more > 0 {
            let l = fit(cx, &more_text(more, shown.is_empty()), fs, th.fg, panel.w - m.px(34.0));
            scene.draw_text_line(&l, Point::new(tx, panel.y + pad + shown.len() as f32 * rh), rh);
        }
        if wb.commands.test_mode {
            let first = rows.first().map_or(json!([panel.x, panel.y, panel.w, panel.h]), |r| r["rect"].clone());
            self.painted.subagent_line = Some(json!({"text": running_text(n), "count": n, "rect": first, "rows": rows, "more": more}));
        }
        panel.y - m.px(6.0)
    }

    /// Whether the list's stop button of subagent `id` waits for its second click.
    pub(super) fn stop_is_asked(&self, wb: &Workbench, id: &str) -> bool {
        self.stop_asked.as_ref().is_some_and(|(a, at)| a == id && wb.clock.now().saturating_sub(*at) < STOP_ASKED)
    }

    /// A click on the list's stop button of `id`: true when it is the second one, which stops it.
    /// One that follows at once (a double click, a key held down) only asks again.
    pub(super) fn stop_click(&mut self, wb: &mut Workbench, id: &str) -> bool {
        let now = wb.clock.now();
        let asked = self.stop_is_asked(wb, id);
        if asked && self.stop_asked.as_ref().is_some_and(|(_, at)| now.saturating_sub(*at) >= STOP_AT_ONCE) {
            self.stop_asked = None;
            return true;
        }
        self.stop_asked = Some((id.to_string(), now));
        wb.agent.chat_dirty = true;
        false
    }
}

/// How long the list's stop button waits for its second click.
pub(super) const STOP_ASKED: Duration = Duration::from_secs(3);
/// A second click sooner than this belongs to the first.
const STOP_AT_ONCE: Duration = Duration::from_millis(400);

/// Most subagents the list above the message box names.
const LIST_ROWS: usize = 3;

/// The list's last line: how many run beside the ones it names (`alone`: it names none, they
/// have no row in the chat).
fn more_text(more: usize, alone: bool) -> String {
    if alone { running_text(more) } else { format!("and {more} more running") }
}

/// A subagent's name in the list.
fn name(run: &SubagentRun) -> String {
    let t = title(run);
    t.strip_prefix("Subagent: ").map_or(t.clone(), str::to_string)
}

/// What a running subagent does now: its own summary, else its latest tool call.
fn latest_step(sess: &SessionState, run: &SubagentRun) -> String {
    let said = run.progress.as_ref().map(|p| p.summary.trim()).filter(|s| !s.is_empty());
    let call = run.steps.back().and_then(|id| sess.tool_calls.get(id)).and_then(|t| t.title.as_deref()).map(str::trim).filter(|s| !s.is_empty());
    let tool = run.progress.as_ref().map(|p| p.last_tool.trim()).filter(|s| !s.is_empty());
    // a command of several lines as one
    let t = said.or(call).or(tool).unwrap_or("Starting\u{2026}").split(['\n', '\r', '\t']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ");
    crate::vault::cards::one_line(&t)
}

/// The list's time, in minutes: it changes once a minute, so a quiet chat stays quiet.
fn minutes_text(ms: u64) -> String {
    match ms / 60_000 {
        0 => "< 1 min".to_string(),
        n @ 1..=59 => format!("{n} min"),
        n => format!("{} h {} min", n / 60, n % 60),
    }
}

/// [`fit`] in bold.
fn fit_bold(cx: &mut Cx, t: &str, size: f32, c: Color, w: f32) -> std::sync::Arc<ShapedLine> {
    let mut l = shape_bold(cx, t, size, c);
    let mut n = t.chars().count();
    while l.width() > w && n > 1 {
        n = ((n as f32 * w / l.width()) as usize).clamp(1, n - 1);
        l = shape_bold(cx, &format!("{}\u{2026}", t.chars().take(n).collect::<String>().trim_end()), size, c);
    }
    l
}

#[cfg(test)]
mod list_tests {
    #[test]
    fn the_lists_time_is_in_minutes() {
        let t = super::minutes_text;
        assert_eq!((t(59_999), t(60_000), t(3_599_999), t(3_720_000)), ("< 1 min".into(), "1 min".into(), "59 min".into(), "1 h 2 min".into()));
    }
}
