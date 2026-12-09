//! The Routines sections of the Agent Customizations view: ROUTINES (local routines and
//! routines submitted to Codex Cloud), CODEX CLOUD TASKS and CLAUDE CODE (CLAUDE.AI). Rows
//! follow the view's idiom: a state glyph, the name, what it is, the state at the right,
//! inline actions on hover, details and links under the selected row, everything in the
//! context menu.

use ferrum_agent::routines::store::{RunRecord, RunStatus};
use ferrum_agent::routines::{Routine, Where, Zone, plan};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};
use serde_json::{Value, json};

use super::Routines;
use crate::icons::{self, Icon};
use crate::menu::MenuEntry;
use crate::view_kit;
use crate::workbench::Workbench;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RSec {
    Routines,
    CodexCloud,
    ClaudeAi,
}

impl RSec {
    pub const ALL: [RSec; 3] = [RSec::Routines, RSec::CodexCloud, RSec::ClaudeAi];
    pub fn title(self) -> &'static str {
        match self {
            RSec::Routines => "Routines",
            RSec::CodexCloud => "Codex cloud tasks",
            RSec::ClaudeAi => "Claude Code (claude.ai)",
        }
    }
    /// The header's actions: (glyph, command, tooltip).
    fn actions(self) -> &'static [(Act, &'static str, &'static str)] {
        match self {
            RSec::Routines => &[(Act::Add, "routines.new", "New Routine..."), (Act::More, SECTION_MENU, "More Actions...")],
            RSec::CodexCloud => &[(Act::Add, "codexCloud.newTask", "New Cloud Task..."), (Act::Refresh, "codexCloud.refresh", "Refresh")],
            RSec::ClaudeAi => &[(Act::Refresh, "claudeRoutines.refresh", "Refresh (asks Claude Code, uses a few tokens)")],
        }
    }
}

/// The ROUTINES header's "..." (a menu, not a command run).
pub const SECTION_MENU: &str = "routines.sectionMenu";

/// The ROUTINES section's "..." menu.
pub fn section_menu() -> Vec<MenuEntry> {
    vec![
        MenuEntry::item("Show Codex Cloud Tasks", "routines.showCodexCloud"),
        MenuEntry::item("Show Claude Code Routines", "routines.showClaudeRoutines"),
        MenuEntry::Separator,
        MenuEntry::item("Refresh Routines", "routines.refresh"),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Add,
    Refresh,
    Run,
    Pause,
    Resume,
    Edit,
    More,
    Diff,
    Apply,
}

/// One row of the sections.
#[derive(Clone, Debug)]
pub enum RRow {
    Header(RSec, usize),
    Routine(String),
    Cloud(usize),
    Claude(usize),
    /// A line under a selected row / an empty section.
    Note(String, Tone),
    /// A clickable line: (label, command, args).
    Link(String, String, Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Dim,
    Warn,
    Error,
    Good,
}

/// What a click on a routines hit does.
#[derive(Clone, Debug, PartialEq)]
pub enum RHit {
    Header(RSec),
    HeaderAct(&'static str),
    /// A row (its selection key).
    Row(String),
    Act(String, Act),
    Link(String, Value),
}

impl RRow {
    /// The selection key of a selectable row.
    pub fn key(&self) -> Option<String> {
        match self {
            RRow::Routine(id) => Some(format!("routine:{id}")),
            RRow::Cloud(i) => Some(format!("cloud:{i}")),
            RRow::Claude(i) => Some(format!("claudeai:{i}")),
            _ => None,
        }
    }
}

/// The state shown at the right of a routine's row.
#[derive(Clone, Debug, PartialEq)]
pub enum RState {
    Pending(Option<i64>),
    Running(i64),
    Completed { at: i64, ms: Option<i64> },
    Failed { at: i64, reason: String },
    Paused,
    Missed(i64),
    Waiting,
    Skipped(i64),
    Problem(String),
}

fn dur(ms: i64) -> String {
    let s = ms / 1000;
    if s < 60 { format!("{s}s") } else if s < 3600 { format!("{}m {}s", s / 60, s % 60) } else { format!("{}h {}m", s / 3600, s / 60 % 60) }
}

impl RState {
    pub fn label(&self, z: &Zone) -> String {
        let t = |ms: i64| z.to_local(ms / 1000).short();
        match self {
            RState::Pending(Some(at)) => format!("Pending \u{00b7} {}", z.to_local(*at).short()),
            RState::Pending(None) => "No future runs".into(),
            RState::Running(since) => format!("Running since {}", z.to_local(since / 1000).short()),
            RState::Completed { at, ms } => format!("Completed {}{}", t(*at), ms.map(|m| format!(" \u{00b7} {}", dur(m))).unwrap_or_default()),
            RState::Failed { at, .. } => format!("Failed {}", t(*at)),
            RState::Paused => "Paused".into(),
            RState::Missed(at) => format!("Missed {}", z.to_local(*at).short()),
            RState::Waiting => "Waiting for approval".into(),
            RState::Skipped(at) => format!("Skipped {}", z.to_local(*at).short()),
            RState::Problem(_) => "Cannot run".into(),
        }
    }
    fn tone(&self) -> Tone {
        match self {
            RState::Failed { .. } | RState::Problem(_) => Tone::Error,
            RState::Missed(_) | RState::Waiting | RState::Skipped(_) => Tone::Warn,
            RState::Completed { .. } => Tone::Good,
            RState::Paused | RState::Pending(None) => Tone::Dim,
            _ => Tone::Plain,
        }
    }
}

pub fn state_of(s: &Routines, r: &Routine, now: i64) -> RState {
    let runs = s.runs.get(&r.id).map(Vec::as_slice).unwrap_or(&[]);
    if let Some(x) = s.running.get(&r.id) {
        return RState::Running(x.started_ms);
    }
    if s.os_running.contains(&r.id) {
        return RState::Running(runs.iter().rev().find(|x| x.status == RunStatus::Running).map_or(now * 1000, |x| x.started_ms));
    }
    if !r.enabled {
        return RState::Paused;
    }
    if let Some(p) = r.problem() {
        return RState::Problem(p);
    }
    match runs.last() {
        Some(x) if x.status == RunStatus::NeedsApproval => RState::Waiting,
        Some(x) if x.status == RunStatus::Failed => RState::Failed { at: x.ended_ms.unwrap_or(x.started_ms), reason: x.reason.clone().unwrap_or_default() },
        Some(x) if x.status == RunStatus::Missed => RState::Missed(x.due.unwrap_or(x.started_ms / 1000)),
        Some(x) if x.status == RunStatus::Skipped => RState::Skipped(x.due.unwrap_or(x.started_ms / 1000)),
        Some(x) if x.status == RunStatus::Completed => RState::Completed { at: x.ended_ms.unwrap_or(x.started_ms), ms: x.duration_ms() },
        _ => RState::Pending(plan::next_time(r, plan::handled(runs), &s.zone)),
    }
}

pub fn run_title(wb: &Workbench, x: &RunRecord) -> String {
    let z = &wb.agent.custom.routines.zone;
    let status = match x.status {
        RunStatus::Running => "Running",
        RunStatus::Completed => "Completed",
        RunStatus::Failed => "Failed",
        RunStatus::Missed => "Missed",
        RunStatus::Skipped => "Skipped",
        RunStatus::NeedsApproval => "Not started (approval)",
    };
    format!("{status} \u{00b7} {}", z.to_local(x.due.filter(|_| matches!(x.status, RunStatus::Missed | RunStatus::Skipped)).unwrap_or(x.started_ms / 1000)).short())
}

pub fn run_detail(x: &RunRecord) -> String {
    let mut v = Vec::new();
    if let Some(ms) = x.duration_ms().filter(|_| matches!(x.status, RunStatus::Completed | RunStatus::Failed)) {
        v.push(dur(ms));
    }
    v.push(match x.trigger {
        ferrum_agent::routines::store::Trigger::Manual => "Run Now".to_string(),
        ferrum_agent::routines::store::Trigger::Os => "OS scheduler".into(),
        ferrum_agent::routines::store::Trigger::CatchUp => "run if missed".into(),
        ferrum_agent::routines::store::Trigger::Schedule => "scheduled".into(),
    });
    if !x.files.is_empty() {
        v.push(format!("{} file{} changed", x.files.len(), if x.files.len() == 1 { "" } else { "s" }));
    }
    if !x.denied.is_empty() {
        v.push(format!("{} denied", x.denied.len()));
    }
    if let Some((i, o)) = x.usage {
        v.push(format!("{} tokens", i + o));
    }
    if let Some(t) = &x.cloud_task {
        v.push(format!("Codex Cloud task {t}"));
    }
    if x.missed_count > 1 {
        v.push(format!("{} times", x.missed_count));
    }
    v.join(" \u{00b7} ")
}

pub fn run_summary(wb: &Workbench, x: &RunRecord) -> String {
    let mut s = format!("{} ({})", run_title(wb, x), run_detail(x));
    if let Some(r) = &x.reason {
        s.push_str(&format!("\n{r}"));
    }
    for d in &x.denied {
        s.push_str(&format!("\n- {d}"));
    }
    s
}

fn folder_name(f: &str) -> String {
    std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.to_string())
}

/// The description after a routine's name.
fn describe(r: &Routine) -> String {
    let host = r.host.as_ref().map(|h| format!(" ({h})")).unwrap_or_default();
    format!("{} \u{00b7} {}{host} \u{00b7} {}", r.agent_label(), folder_name(&r.folder), r.schedule.describe())
}

fn wrap(t: &str, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in t.lines() {
        let mut line = String::new();
        for w in para.split(' ') {
            if !line.is_empty() && line.chars().count() + 1 + w.chars().count() > n {
                out.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(w);
        }
        out.push(line);
    }
    out
}

fn note(out: &mut Vec<RRow>, t: &str, tone: Tone, n: usize) {
    for l in wrap(t, n) {
        out.push(RRow::Note(l, tone));
    }
}

fn link(out: &mut Vec<RRow>, label: &str, cmd: &str, args: Value) {
    out.push(RRow::Link(label.to_string(), cmd.to_string(), args));
}

/// The rows of the three sections.
pub fn rows(wb: &Workbench, collapsed: &[RSec], selected: Option<&str>, wrap_n: usize) -> Vec<RRow> {
    let s = &wb.agent.custom.routines;
    let now = super::now_s();
    let mut out = Vec::new();
    // ---- ROUTINES
    out.push(RRow::Header(RSec::Routines, s.list.len()));
    if !collapsed.contains(&RSec::Routines) {
        if let Some(e) = &s.error {
            note(&mut out, e, Tone::Error, wrap_n);
        }
        if s.list.is_empty() {
            out.push(RRow::Note("No routines. Create one with + (prompts that run on a schedule).".into(), Tone::Dim));
        }
        for r in &s.list {
            out.push(RRow::Routine(r.id.clone()));
            if selected != Some(&format!("routine:{}", r.id)) {
                continue;
            }
            let runs = s.runs.get(&r.id).map(Vec::as_slice).unwrap_or(&[]);
            let st = state_of(s, r, now);
            note(&mut out, &st.label(&s.zone), match st.tone() {
                Tone::Dim => Tone::Plain,
                t => t,
            }, wrap_n);
            note(&mut out, &format!("{} \u{00b7} {}", r.schedule.describe(), if r.enabled { r.schedule.preview(plan::handled(runs).map_or(now, |h| h.max(now)), &s.zone, 3) } else { "Paused: nothing runs.".into() }), Tone::Dim, wrap_n);
            note(&mut out, &format!("Prompt: {}", r.prompt.lines().next().unwrap_or("")), Tone::Dim, wrap_n);
            note(&mut out, &format!("Folder: {}{}", r.folder, r.host.as_ref().map(|h| format!(" ({h})")).unwrap_or_default()), Tone::Dim, wrap_n);
            if let Where::CodexCloud { env, .. } = &r.place {
                note(&mut out, &format!("Submits a Codex Cloud task (environment {env}) at each time."), Tone::Dim, wrap_n);
            }
            if r.when_closed {
                match s.os.get(&r.id) {
                    Some(Err(e)) => note(&mut out, &format!("Also runs when Ferrum is closed: not registered ({e})"), Tone::Error, wrap_n),
                    Some(Ok(w)) if !w.is_empty() => note(&mut out, &format!("Also runs when Ferrum is closed ({w})"), Tone::Plain, wrap_n),
                    _ => note(&mut out, "Also runs when Ferrum is closed", Tone::Plain, wrap_n),
                }
            }
            if r.run_if_missed {
                note(&mut out, "Run if missed: once, when Ferrum notices a missed time.", Tone::Dim, wrap_n);
            }
            match &st {
                RState::Failed { reason, .. } => note(&mut out, reason, Tone::Error, wrap_n),
                RState::Problem(p) => note(&mut out, p, Tone::Error, wrap_n),
                RState::Waiting => note(&mut out, &format!("{}: it did not start. Ferrum asks for this folder's agent configuration before every unattended start too.", ferrum_agent::routines::run::NEEDS_APPROVAL), Tone::Warn, wrap_n),
                _ => {}
            }
            if let Some(last) = runs.iter().rev().find(|x| x.status != RunStatus::Running) {
                note(&mut out, &format!("Last: {} ({})", run_title(wb, last), run_detail(last)), Tone::Dim, wrap_n);
                if matches!(last.status, RunStatus::Missed | RunStatus::Skipped)
                    && let Some(why) = &last.reason
                {
                    note(&mut out, why, Tone::Warn, wrap_n);
                }
                for d in last.denied.iter().take(3) {
                    note(&mut out, &format!("\u{2022} {d}"), Tone::Warn, wrap_n);
                }
            }
            let a = json!({"id": r.id});
            if matches!(st, RState::Waiting) {
                link(&mut out, "Review Configuration...", "routines.approve", a.clone());
            }
            link(&mut out, "Show Runs", "routines.showRuns", a.clone());
            if let Some(last) = runs.iter().rev().find(|x| x.status != RunStatus::Running && !matches!(x.status, RunStatus::Missed | RunStatus::Skipped)) {
                let ra = json!({"id": r.id, "run": last.id});
                link(&mut out, "Open Transcript", "routines.openTranscript", ra.clone());
                if !last.files.is_empty() {
                    link(&mut out, &format!("Review Changes ({} file{})", last.files.len(), if last.files.len() == 1 { "" } else { "s" }), "routines.reviewRun", ra);
                }
            }
            link(&mut out, "Change Time...", "routines.changeTime", a);
        }
    }
    // ---- CODEX CLOUD TASKS: only when enabled and there is something of Codex Cloud
    let c = &s.cloud;
    let codex = super::cloud_ui::codex_visible(wb);
    if codex {
        out.push(RRow::Header(RSec::CodexCloud, c.tasks.as_ref().and_then(|t| t.as_ref().ok()).map_or(0, Vec::len)));
    }
    if codex && !collapsed.contains(&RSec::CodexCloud) {
        if let Some(b) = &c.busy {
            out.push(RRow::Note(format!("{b}..."), Tone::Dim));
        }
        match &c.tasks {
            None => out.push(RRow::Note("Refresh to list your Codex Cloud tasks (codex cloud list; no tokens).".into(), Tone::Dim)),
            Some(Err(e)) => note(&mut out, e, Tone::Error, wrap_n),
            Some(Ok(t)) if t.is_empty() => out.push(RRow::Note("No Codex Cloud tasks.".into(), Tone::Dim)),
            Some(Ok(t)) => {
                for (i, task) in t.iter().enumerate() {
                    out.push(RRow::Cloud(i));
                    if selected == Some(&format!("cloud:{i}")) {
                        note(&mut out, &format!("Task {}{}", task.id, task.updated.as_ref().map(|u| format!(" \u{00b7} updated {u}")).unwrap_or_default()), Tone::Dim, wrap_n);
                        if let Some(st) = c.status.get(&task.id) {
                            note(&mut out, st, Tone::Plain, wrap_n);
                        }
                        let a = json!({"task": task.id});
                        link(&mut out, "Show Diff", "codexCloud.diff", a.clone());
                        link(&mut out, "Apply...", "codexCloud.apply", a.clone());
                        link(&mut out, "Show Status", "codexCloud.status", a);
                    }
                }
            }
        }
        if let Some(raw) = &c.raw {
            note(&mut out, "codex cloud list did not answer with the JSON Ferrum reads; its output:", Tone::Warn, wrap_n);
            for l in raw.lines().take(20) {
                out.push(RRow::Note(l.to_string(), Tone::Dim));
            }
        }
    }
    // ---- CLAUDE CODE (CLAUDE.AI): only when enabled and the last refresh returned routines;
    // enabled but never refreshed: one row offering the refresh (it costs tokens)
    let cl = &c.claude;
    let vis = super::cloud_ui::claude_vis(wb);
    if vis == super::cloud_ui::ClaudeVis::Compact {
        if c.claude_busy {
            out.push(RRow::Note("Asking Claude Code for your routines...".into(), Tone::Dim));
        } else {
            link(&mut out, "Claude Code routines: Refresh (uses a few tokens)", "claudeRoutines.refresh", json!({}));
        }
        if let Some(e) = &c.claude_error {
            note(&mut out, e, Tone::Error, wrap_n);
        }
    }
    let shown = vis == super::cloud_ui::ClaudeVis::Shown;
    if shown {
        let n = cl.as_ref().and_then(|l| l.routines.as_ref().ok()).map_or(c.claude_count.unwrap_or(0), Vec::len);
        out.push(RRow::Header(RSec::ClaudeAi, n));
    }
    if shown && !collapsed.contains(&RSec::ClaudeAi) {
        if c.claude_busy {
            out.push(RRow::Note("Asking Claude Code for your routines...".into(), Tone::Dim));
        }
        match cl {
            None => note(&mut out, &format!("{} routine{} at the last refresh. Claude Code has no command that lists them, so Refresh asks Claude Code (one short request in Plan mode; it uses a few tokens). Ferrum never sees your claude.ai sign-in.", c.claude_count.unwrap_or(0), if c.claude_count == Some(1) { "" } else { "s" }), Tone::Dim, wrap_n),
            Some(l) => match &l.routines {
                Ok(v) if v.is_empty() => out.push(RRow::Note("Claude Code reports no routines.".into(), Tone::Dim)),
                Ok(v) => {
                    for (i, x) in v.iter().enumerate() {
                        out.push(RRow::Claude(i));
                        if selected == Some(&format!("claudeai:{i}")) {
                            note(&mut out, &format!("Next run: {} \u{00b7} last: {}", x.next_run.as_deref().unwrap_or("unknown"), x.last_status.as_deref().unwrap_or("unknown")), Tone::Dim, wrap_n);
                            link(&mut out, "Ask Claude Code to change...", "claudeRoutines.askChange", json!({"name": x.name}));
                        }
                    }
                    note(&mut out, "As Claude Code reported it (read-only).", Tone::Dim, wrap_n);
                }
                Err(raw) => {
                    note(&mut out, "Claude Code's answer was not the list Ferrum asked for. Its text, read-only:", Tone::Warn, wrap_n);
                    for l in raw.lines().take(30) {
                        note(&mut out, l, Tone::Dim, wrap_n);
                    }
                }
            },
        }
        if let Some(cost) = cl.as_ref().and_then(|l| l.cost_usd) {
            out.push(RRow::Note(format!("That refresh cost about ${cost:.3}."), Tone::Dim));
        }
        if let Some(e) = &c.claude_error {
            note(&mut out, e, Tone::Error, wrap_n);
        }
        link(&mut out, "Refresh (asks Claude Code, uses a few tokens)", "claudeRoutines.refresh", json!({}));
        link(&mut out, "Open claude.ai", "claudeRoutines.openSite", json!({}));
        link(&mut out, "Ask Claude Code to change...", "claudeRoutines.askChange", json!({}));
    }
    out
}

fn tone_color(wb: &Workbench, t: Tone) -> Color {
    let th = &wb.theme;
    match t {
        Tone::Plain => th.fg,
        Tone::Dim => th.desc_fg,
        Tone::Warn => th.warning_icon,
        Tone::Error => th.error_fg,
        Tone::Good => th.state_success,
    }
}

/// The tooltip of a Routines button (`None`: a header or a row).
pub fn tip_of(h: &RHit) -> Option<String> {
    Some(match h {
        RHit::HeaderAct(cmd) => RSec::ALL.iter().flat_map(|s| s.actions().iter()).find(|a| a.1 == *cmd)?.2.to_string(),
        RHit::Act(_, act) => match act {
            Act::Add => "New Routine...",
            Act::Refresh => "Refresh",
            Act::Run => "Run Now",
            Act::Pause => "Pause",
            Act::Resume => "Resume",
            Act::Edit => "Edit...",
            Act::More => "More Actions...",
            Act::Diff => "Show Diff",
            Act::Apply => "Apply",
        }
        .to_string(),
        RHit::Header(_) | RHit::Row(_) | RHit::Link(..) => return None,
    })
}

fn glyph(sc: &mut Scene, act: Act, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 14.0).clamp(1.0, 2.0);
    match act {
        Act::Add => icons::draw(sc, Icon::Add, r, c),
        Act::Refresh => icons::draw(sc, Icon::Refresh, r, c),
        Act::Run | Act::Resume => {
            sc.line(p(-0.2, -0.3), p(-0.2, 0.3), lw, c);
            sc.line(p(-0.2, -0.3), p(0.3, 0.0), lw, c);
            sc.line(p(-0.2, 0.3), p(0.3, 0.0), lw, c);
        }
        Act::Pause => {
            sc.line(p(-0.14, -0.28), p(-0.14, 0.28), lw * 1.4, c);
            sc.line(p(0.14, -0.28), p(0.14, 0.28), lw * 1.4, c);
        }
        Act::Edit => {
            sc.line(p(-0.28, 0.28), p(0.2, -0.2), lw * 1.6, c);
            sc.line(p(0.2, -0.2), p(0.3, -0.3), lw, c);
        }
        Act::More => {
            for x in [-0.24, 0.0, 0.24] {
                let o = p(x, 0.0);
                sc.fill_rounded(Rect::new(o.x - lw, o.y - lw, lw * 2.0, lw * 2.0), lw, c);
            }
        }
        Act::Diff => {
            sc.line(p(-0.25, -0.12), p(0.25, -0.12), lw, c);
            sc.line(p(0.0, -0.36), p(0.0, 0.12), lw, c);
            sc.line(p(-0.25, 0.3), p(0.25, 0.3), lw, c);
        }
        Act::Apply => {
            sc.line(p(-0.3, 0.0), p(-0.08, 0.24), lw * 1.3, c);
            sc.line(p(-0.08, 0.24), p(0.32, -0.24), lw * 1.3, c);
        }
    }
}

fn dot(scene: &mut Scene, r: Rect, c: Color, filled: bool) {
    let d = r.w.min(r.h) * 0.5;
    let cr = Rect::new(r.x + (r.w - d) * 0.5, r.y + (r.h - d) * 0.5, d, d);
    if filled {
        scene.fill_rounded(cr, d * 0.5, c);
    } else {
        scene.border(cr, 1.2, d * 0.5, c);
    }
}

#[allow(clippy::too_many_arguments)]
fn text(scene: &mut Scene, cx: &mut Cx, t: &str, size: f32, col: Color, at: Point, max_w: f32, h: f32) -> f32 {
    // too long for the room: an ellipsis, never a hard clip
    let l = view_kit::ellipsize(cx, t, FontId::UI, size, max_w.max(0.0), col);
    let w = l.width().min(max_w.max(0.0));
    scene.push_clip(Rect::new(at.x, at.y, max_w.max(0.0), h));
    scene.draw_text_line(&l, at, h);
    scene.pop_clip();
    w
}

fn row_actions(s: &Routines, row: &RRow) -> Vec<Act> {
    match row {
        RRow::Routine(id) => {
            let on = s.list.iter().find(|r| &r.id == id).is_some_and(|r| r.enabled);
            vec![Act::Run, if on { Act::Pause } else { Act::Resume }, Act::Edit, Act::More]
        }
        RRow::Cloud(_) => vec![Act::Diff, Act::Apply, Act::More],
        _ => Vec::new(),
    }
}

/// Paint one row; returns its hit rectangles.
#[allow(clippy::too_many_arguments)]
pub fn paint_row(wb: &Workbench, scene: &mut Scene, cx: &mut Cx, row: &RRow, rr: Rect, hover: Option<&RHit>, selected: bool, focused: bool, collapsed: bool) -> Vec<(Rect, RHit)> {
    let m = wb.m;
    let th = wb.theme.clone();
    let s = &wb.agent.custom.routines;
    let row_h = rr.h;
    let yy = rr.y;
    let btn = m.px(20.0);
    let by = yy + (row_h - btn) * 0.5;
    let mut hits = Vec::new();
    match row {
        RRow::Header(sec, count) => {
            scene.fill_rect(rr, th.section_header_bg);
            let hovered = matches!(hover, Some(RHit::Header(x)) if x == sec) || matches!(hover, Some(RHit::HeaderAct(c)) if sec.actions().iter().any(|a| a.1 == *c));
            let isz = m.px(16.0);
            icons::draw(scene, if collapsed { Icon::ChevronRight } else { Icon::ChevronDown }, Rect::new(rr.x + m.px(2.0), yy + (row_h - isz) * 0.5, isz, isz), th.section_header_fg);
            let title = sec.title();
            let l = cx.text().shape(title, crate::workbench::UI_SEMIBOLD, m.ui_small, th.section_header_fg);
            scene.draw_text_line(&l, Point::new(rr.x + m.px(20.0), yy), row_h);
            hits.push((rr, RHit::Header(*sec)));
            let bw = if *count > 0 { view_kit::paint_badge(scene, cx, &th, &m, rr.right() - m.px(8.0), yy + row_h * 0.5, *count) } else { 0.0 };
            if hovered {
                let mut right = rr.right() - m.px(8.0) - bw - m.px(4.0);
                for (act, cmd, _) in sec.actions().iter().rev() {
                    let b = Rect::new(right - btn, by, btn, btn);
                    view_kit::icon_button(scene, &th, b, matches!(hover, Some(RHit::HeaderAct(c)) if c == cmd), |sc, r, c| glyph(sc, *act, r, c));
                    hits.push((b, RHit::HeaderAct(cmd)));
                    right -= btn + m.px(2.0);
                }
            }
        }
        RRow::Note(t, tone) => {
            text(scene, cx, t, m.ui_small, tone_color(wb, *tone), Point::new(rr.x + m.px(42.0), yy), rr.w - m.px(48.0), row_h);
        }
        RRow::Link(label, cmd, args) => {
            let col = th.link_fg;
            let w = text(scene, cx, label, m.ui_small, col, Point::new(rr.x + m.px(42.0), yy), rr.w - m.px(48.0), row_h);
            let r = Rect::new(rr.x + m.px(40.0), yy, w + m.px(4.0), row_h);
            if matches!(hover, Some(RHit::Link(c, a)) if c == cmd && a == args) {
                scene.fill_rect(Rect::new(r.x + m.px(2.0), yy + row_h - m.px(4.0), w, 1.0), col);
            }
            hits.push((r, RHit::Link(cmd.clone(), args.clone())));
        }
        RRow::Routine(_) | RRow::Cloud(_) | RRow::Claude(_) => {
            let key = row.key().unwrap_or_default();
            let hovered = matches!(hover, Some(RHit::Row(k)) | Some(RHit::Act(k, _)) if *k == key);
            if selected {
                scene.fill_rect(rr, if focused { th.list_active_bg } else { th.list_inactive_bg });
                if focused {
                    scene.stroke_rect(rr, 1.0, th.list_focus_outline);
                }
            } else if hovered {
                scene.fill_rect(rr, th.list_hover_bg);
            }
            hits.push((rr, RHit::Row(key.clone())));
            let (name, desc, state, tone, filled) = match row {
                RRow::Routine(id) => {
                    let Some(r) = s.list.iter().find(|r| &r.id == id) else { return hits };
                    let st = state_of(s, r, super::now_s());
                    let tone = st.tone();
                    (r.name.clone(), describe(r), st.label(&s.zone), tone, r.enabled)
                }
                RRow::Cloud(i) => {
                    let Some(t) = s.cloud.tasks.as_ref().and_then(|t| t.as_ref().ok()).and_then(|t| t.get(*i)) else { return hits };
                    let stats = t.stats.map(|(f, a, d)| format!(" \u{00b7} +{a} \u{2212}{d} ({f} file{})", if f == 1 { "" } else { "s" })).unwrap_or_default();
                    let tone = match t.status.as_str() {
                        "ready" | "completed" | "applied" => Tone::Good,
                        "error" | "failed" => Tone::Error,
                        _ => Tone::Plain,
                    };
                    (if t.title.is_empty() { t.id.clone() } else { t.title.clone() }, format!("{}{stats}", t.environment.clone().unwrap_or_default()), t.status.clone(), tone, true)
                }
                RRow::Claude(i) => {
                    let Some(x) = s.cloud.claude.as_ref().and_then(|l| l.routines.as_ref().ok()).and_then(|v| v.get(*i)) else { return hits };
                    (x.name.clone(), x.schedule.clone(), x.last_status.clone().unwrap_or_default(), Tone::Dim, true)
                }
                _ => unreachable!(),
            };
            let col = tone_color(wb, tone);
            dot(scene, Rect::new(rr.x + m.px(20.0), yy, m.px(14.0), row_h), col, filled);
            let mut right = rr.right() - m.px(4.0);
            if hovered || selected {
                for act in row_actions(s, row).into_iter().rev() {
                    let b = Rect::new(right - btn, by, btn, btn);
                    view_kit::icon_button(scene, &th, b, matches!(hover, Some(RHit::Act(k, a)) if *k == key && *a == act), |sc, r, c| glyph(sc, act, r, c));
                    hits.push((b, RHit::Act(key.clone(), act)));
                    right -= btn + m.px(2.0);
                }
            }
            // the state gives way to the actions (the selected row's details say it)
            if !state.is_empty() && !(hovered || selected) {
                let tw = cx.text().shape(&state, FontId::UI, m.ui_small, col).width();
                let tx = (right - tw - m.px(4.0)).max(rr.x + m.px(140.0));
                text(scene, cx, &state, m.ui_small, col, Point::new(tx, yy), right - tx, row_h);
                right = tx - m.px(8.0);
            }
            let x = rr.x + m.px(40.0);
            let fg = if selected && focused { th.list_active_fg } else { th.sidebar_fg };
            let nw = text(scene, cx, &name, m.ui, fg, Point::new(x, yy), right - x, row_h);
            if !desc.is_empty() && x + nw + m.px(8.0) < right {
                text(scene, cx, &desc, m.ui_small, th.desc_fg, Point::new(x + nw + m.px(8.0), yy), right - x - nw - m.px(8.0), row_h);
            }
        }
    }
    hits
}

/// The context menu of a row.
pub fn context_menu(wb: &Workbench, key: &str) -> Vec<MenuEntry> {
    let s = &wb.agent.custom.routines;
    let mut v = Vec::new();
    if let Some(id) = key.strip_prefix("routine:") {
        let Some(r) = s.list.iter().find(|r| r.id == id) else { return v };
        let a = json!({"id": id});
        let e = |l: &str, c: &str| MenuEntry::with_args(l, c, a.clone());
        v.push(e("Run Now", "routines.runNow"));
        v.push(if r.enabled { e("Pause", "routines.pause") } else { e("Resume", "routines.resume") });
        v.push(MenuEntry::Separator);
        v.push(e("Edit...", "routines.edit"));
        v.push(e("Change Time...", "routines.changeTime"));
        v.push(e("Duplicate", "routines.duplicate"));
        v.push(MenuEntry::Separator);
        v.push(e("Show Runs", "routines.showRuns"));
        if matches!(state_of(s, r, super::now_s()), RState::Waiting) {
            v.push(e("Review Configuration...", "routines.approve"));
        }
        v.push(MenuEntry::Separator);
        v.push(e("Delete...", "routines.delete"));
    } else if let Some(i) = key.strip_prefix("cloud:").and_then(|i| i.parse::<usize>().ok()) {
        let Some(t) = s.cloud.tasks.as_ref().and_then(|t| t.as_ref().ok()).and_then(|t| t.get(i)) else { return v };
        let a = json!({"task": t.id});
        v.push(MenuEntry::with_args("Show Diff", "codexCloud.diff", a.clone()));
        v.push(MenuEntry::with_args("Apply...", "codexCloud.apply", a.clone()));
        v.push(MenuEntry::with_args("Show Status", "codexCloud.status", a.clone()));
        if t.url.is_some() {
            v.push(MenuEntry::with_args("Open in Browser", "codexCloud.open", a.clone()));
        }
        v.push(MenuEntry::Separator);
        v.push(MenuEntry::item("Refresh", "codexCloud.refresh"));
        v.push(MenuEntry::item("New Cloud Task...", "codexCloud.newTask"));
    } else if let Some(i) = key.strip_prefix("claudeai:").and_then(|i| i.parse::<usize>().ok()) {
        let name = s.cloud.claude.as_ref().and_then(|l| l.routines.as_ref().ok()).and_then(|v| v.get(i)).map(|x| x.name.clone()).unwrap_or_default();
        v.push(MenuEntry::with_args("Ask Claude Code to change...", "claudeRoutines.askChange", json!({"name": name})));
        v.push(MenuEntry::item("Refresh (uses a few tokens)", "claudeRoutines.refresh"));
        v.push(MenuEntry::item("Open claude.ai", "claudeRoutines.openSite"));
    }
    v
}

/// A click on a routines hit (`clicks`: 2 = double click).
pub fn click(wb: &mut Workbench, cx: &mut Cx, h: &RHit, pos: Point, clicks: u32, selected: &mut Option<String>, collapsed: &mut Vec<RSec>) {
    match h {
        RHit::Header(sec) => {
            if let Some(i) = collapsed.iter().position(|x| x == sec) {
                collapsed.remove(i);
            } else {
                collapsed.push(*sec);
            }
        }
        RHit::HeaderAct(cmd) if *cmd == SECTION_MENU => {
            wb.open_context_menu(pos, section_menu());
        }
        RHit::HeaderAct(cmd) => {
            wb.run_command(cx, cmd, &json!({}));
        }
        RHit::Row(k) => {
            if clicks >= 2 {
                if let Some(id) = k.strip_prefix("routine:") {
                    wb.run_command(cx, "routines.edit", &json!({"id": id}));
                }
                *selected = Some(k.clone());
            } else {
                *selected = if selected.as_deref() == Some(k) { None } else { Some(k.clone()) };
            }
        }
        RHit::Act(k, act) => {
            *selected = Some(k.clone());
            let routine = k.strip_prefix("routine:").map(|id| json!({"id": id}));
            let task = k.strip_prefix("cloud:").and_then(|i| i.parse::<usize>().ok()).and_then(|i| wb.agent.custom.routines.cloud.tasks.as_ref().and_then(|t| t.as_ref().ok()).and_then(|t| t.get(i)).map(|t| json!({"task": t.id})));
            match (act, routine, task) {
                (Act::More, _, _) => {
                    let menu = context_menu(wb, k);
                    wb.open_context_menu(pos, menu);
                }
                (Act::Run, Some(a), _) => {
                    wb.run_command(cx, "routines.runNow", &a);
                }
                (Act::Pause, Some(a), _) => {
                    wb.run_command(cx, "routines.pause", &a);
                }
                (Act::Resume, Some(a), _) => {
                    wb.run_command(cx, "routines.resume", &a);
                }
                (Act::Edit, Some(a), _) => {
                    wb.run_command(cx, "routines.edit", &a);
                }
                (Act::Diff, _, Some(a)) => {
                    wb.run_command(cx, "codexCloud.diff", &a);
                }
                (Act::Apply, _, Some(a)) => {
                    wb.run_command(cx, "codexCloud.apply", &a);
                }
                _ => {}
            }
        }
        RHit::Link(cmd, args) => {
            wb.run_command(cx, cmd, args);
        }
    }
}
