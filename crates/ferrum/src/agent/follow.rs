//! Follow the agent, and presence decorations.
//!
//! **Side follow**: a dedicated "Agent" editor group (opened to the right on demand) shows
//! the smoothed follow target (`ferrum_agent::follow`). The guarantee: following only
//! ever touches the agent group's own tabs and views. It never changes
//! `wb.active_group`, `wb.focus`, or any view / selection / scroll of another group (the
//! code below indexes only `wb.groups[agent group]`; `tests/agent_follow.rs` compares the
//! user's group byte-for-byte across a long followed turn while typing in it). The moment
//! the user clicks, types or scrolls in the agent group following pauses and a bar shows
//! "Following paused — Resume".
//!
//! **Peek**: a small, non-focusable excerpt of the current target in the chat.
//!
//! **Presence**: gutter marks (lines read / written this turn), the agent's current range
//! highlighted, eye / pencil badges with counts on tabs and in the Explorer; dimmed when
//! the turn ended.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use ferrum_agent::activity::TurnId;
use ferrum_agent::follow::{Doing, FollowSmoother, FollowTarget};
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};
use serde_json::{Value, json};

use crate::docs::Document;
use crate::editor::ext::{EditorExtension, GutterDecoration, GutterLane, GutterMark, InlineDecoration, InlineStyle, LineDecoration, LineTag};
use crate::editor::{EditorView, ViewId};
use crate::host::HostPath;
use crate::tabs::{EditorGroup, Tab};
use crate::workbench::Workbench;
use crate::workbench::views::{FileDecoration, FileDecorationProvider};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Side,
    Peek,
}

/// A file excerpt for Peek mode.
#[derive(Clone, Debug, PartialEq)]
pub struct Peek {
    pub path: PathBuf,
    pub first_line: u32,
    pub lines: Vec<String>,
    /// Rows (0-based, absolute) the agent is at.
    pub target: Range<u32>,
    pub doing: Doing,
    pub note: Option<String>,
}

pub struct Follow {
    pub mode: Mode,
    pub mode_from_settings: Option<()>,
    pub paused: bool,
    smoother: FollowSmoother,
    turn: Option<TurnId>,
    pub shown: Option<FollowTarget>,
    /// Tabs the follower created (they identify the agent group).
    pub views: Vec<ViewId>,
    pub hops: u64,
    pub moves: u64,
    pub peek: Option<Peek>,
    pub resume_rect: Option<Rect>,
    pub no_room: bool,
    last_decor_ms: u64,
}

impl Default for Follow {
    fn default() -> Self {
        Follow {
            mode: Mode::Off,
            mode_from_settings: None,
            paused: false,
            smoother: FollowSmoother::default(),
            turn: None,
            shown: None,
            views: Vec::new(),
            hops: 0,
            moves: 0,
            peek: None,
            resume_rect: None,
            no_room: false,
            last_decor_ms: 0,
        }
    }
}

impl Follow {
    pub fn set_default(&mut self, d: super::settings::FollowDefault) {
        self.mode_from_settings = Some(());
        self.mode = match d {
            super::settings::FollowDefault::Off => Mode::Off,
            super::settings::FollowDefault::Side => Mode::Side,
            super::settings::FollowDefault::Peek => Mode::Peek,
        };
    }
    pub fn turn_started(&mut self, t: TurnId) {
        self.turn = Some(t);
        self.smoother = FollowSmoother::default();
        self.shown = None;
    }
    pub fn turn_ended(&mut self) {}
}

/// Per-file presence for the decorations (snapshot of `ferrum_agent::presence`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileDeco {
    pub reading_now: bool,
    pub writing_now: bool,
    pub reads: u32,
    pub claimed_reads: u32,
    pub edits: u32,
    pub read_lines: Vec<Range<u32>>,
    pub written_lines: Vec<Range<u32>>,
}

#[derive(Clone, Debug, Default)]
pub struct Decor {
    pub files: HashMap<PathBuf, FileDeco>,
    /// The turn is running (else marks are dimmed).
    pub active: bool,
    /// Where the agent is (smoothed follow target).
    pub loc: Option<(PathBuf, Range<u32>, Doing)>,
    /// Rows of hunks nobody marked reviewed yet (current coordinates).
    pub unread: HashMap<PathBuf, Vec<Range<u32>>>,
    /// Inline chat: the selection being edited (byte range).
    pub inline_range: Option<(PathBuf, Range<usize>)>,
    /// `ferrum.agent.readMark` / `.writeMark` of the current theme ([`set_colors`]).
    pub read_mark: Color,
    pub write_mark: Color,
    /// The "is editing" line style: tint, left bar, tag colours.
    pub editing_bg: Color,
    pub editing_border: Color,
    pub tag_fg: Color,
    pub tag_bg: Color,
    /// The running agent's name (the tag reads "<name> is editing").
    pub agent_name: String,
}

/// Take the agent mark colours from the current theme (start-up and every theme change).
pub fn set_colors(wb: &Workbench) {
    let mut d = wb.agent.decor.borrow_mut();
    d.read_mark = wb.theme.agent_read_mark;
    d.write_mark = wb.theme.agent_write_mark;
    d.editing_bg = wb.theme.agent_editing_bg;
    d.editing_border = wb.theme.agent_editing_border;
    // accent tag text (#F0A27C in Forge) on `ferrum.tag.accentBackground`
    d.tag_fg = wb.theme.get("ferrum.tag.accentForeground", wb.theme.get("textLink.activeForeground", wb.theme.link_fg));
    d.tag_bg = wb.theme.tag_accent_bg;
}

/// The selected agent's current (running or last) chat turn.
fn current_turn(wb: &Workbench) -> Option<(String, TurnId, bool)> {
    let id = wb.agent.selected.clone();
    let rt = wb.agent.rt(&id)?;
    let t = rt.turns().iter().rev().find(|t| super::is_chat_turn(rt, t.id))?;
    Some((id, t.id, t.is_running()))
}

pub fn is_agent_group(wb: &Workbench, gi: usize) -> bool {
    let v = &wb.agent.follow.views;
    !v.is_empty() && wb.groups.get(gi).is_some_and(|g| g.tabs.iter().any(|t| v.contains(&t.id())))
}

pub fn agent_group(wb: &Workbench) -> Option<usize> {
    (0..wb.groups.len()).find(|&g| is_agent_group(wb, g))
}

/// Any key / click / scroll in the agent group: following pauses.
pub fn user_interacted(wb: &mut Workbench) {
    if wb.agent.follow.mode == Mode::Side && !wb.agent.follow.paused {
        wb.agent.follow.paused = true;
        wb.agent.chat_dirty = true;
    }
}

/// A press in group `gi`: the Resume button of the paused bar (consumed), else a pause.
pub fn group_press(wb: &mut Workbench, gi: usize, pos: Point, cx: &mut Cx) -> bool {
    if !is_agent_group(wb, gi) {
        return false;
    }
    if wb.agent.follow.paused && wb.agent.follow.resume_rect.is_some_and(|r| r.contains(pos)) {
        resume(wb, cx);
        return true;
    }
    user_interacted(wb);
    false
}

pub fn set_mode(wb: &mut Workbench, cx: &mut Cx, m: Mode) {
    wb.agent.follow.mode = m;
    wb.agent.follow.paused = false;
    wb.agent.follow.no_room = false;
    if m != Mode::Peek {
        wb.agent.follow.peek = None;
    }
    if let Some(t) = wb.agent.follow.smoother.current().cloned() {
        show(wb, cx, &t);
    }
    wb.agent.chat_dirty = true;
    cx.request_redraw();
}

pub fn toggle(wb: &mut Workbench, cx: &mut Cx) {
    let m = if wb.agent.follow.mode == Mode::Off { Mode::Side } else { Mode::Off };
    set_mode(wb, cx, m);
}

pub fn resume(wb: &mut Workbench, cx: &mut Cx) {
    wb.agent.follow.paused = false;
    if let Some(t) = wb.agent.follow.smoother.current().cloned() {
        show(wb, cx, &t);
    }
    wb.agent.chat_dirty = true;
    cx.request_redraw();
}

/// When the smoother wants to be asked again (ms, wall clock).
pub fn next_deadline(wb: &Workbench) -> Option<u64> {
    if wb.agent.follow.mode == Mode::Off && wb.agent.decor.borrow().files.is_empty() {
        return None;
    }
    wb.agent.follow.smoother.next_deadline()
}

/// Feed the smoother; move the follower when the target changed. Returns whether
/// something visible changed.
pub fn tick(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some((id, turn, _running)) = current_turn(wb) else { return false };
    if wb.agent.follow.turn != Some(turn) {
        wb.agent.follow.turn_started(turn);
    }
    let raw = {
        let Some(rt) = wb.agent.rt(&id) else { return false };
        ferrum_agent::follow::raw_target(rt.activity(), turn, &|p| rt.policy().may_show(rt.fs(), p))
    };
    let now = ferrum_agent::util::now_ms();
    let prev = wb.agent.follow.shown.clone();
    let cur = wb.agent.follow.smoother.update(raw, now).cloned();
    let changed = match (&prev, &cur) {
        (Some(a), Some(b)) => a.path != b.path || a.lines != b.lines || a.doing != b.doing,
        (None, Some(_)) => true,
        _ => false,
    };
    if !changed {
        return false;
    }
    wb.agent.follow.shown = cur.clone();
    let Some(t) = cur else { return false };
    if prev.as_ref().is_none_or(|p| p.path != t.path) {
        wb.agent.follow.hops += 1;
    } else {
        wb.agent.follow.moves += 1;
    }
    {
        let mut d = wb.agent.decor.borrow_mut();
        d.loc = Some((t.path.clone(), t.lines.clone().unwrap_or(0..1), t.doing));
    }
    show(wb, cx, &t);
    true
}

fn show(wb: &mut Workbench, cx: &mut Cx, t: &FollowTarget) {
    match wb.agent.follow.mode {
        Mode::Off => {}
        Mode::Peek => update_peek(wb, t),
        Mode::Side => {
            if !wb.agent.follow.paused {
                show_in_side_group(wb, cx, t);
            }
        }
    }
}

fn update_peek(wb: &mut Workbench, t: &FollowTarget) {
    let lines = t.lines.clone().unwrap_or(0..1);
    let first = lines.start.saturating_sub(2);
    let (rows, note) = match super::hostfs::doc_of(wb, &t.path).and_then(|i| wb.docs.get(i)).filter(|d| d.is_ready()) {
        Some(d) => {
            let b = &d.buffer;
            let max = b.max_row();
            let rows: Vec<String> = (first..(first + 8).min(max + 1)).map(|r| b.line(r).trim_end_matches('\n').chars().take(200).collect()).collect();
            (rows, None)
        }
        None => {
            if super::hostfs::info(wb, &t.path).is_some_and(|m| m.exists && !m.is_dir && m.len <= 16 << 20)
                && let Some(doc) = super::hostfs::open_background(wb, &t.path)
            {
                super::keep_doc(wb, doc, &t.path);
            }
            (Vec::new(), Some("loading…".to_string()))
        }
    };
    wb.agent.follow.peek = Some(Peek { path: t.path.clone(), first_line: first, lines: rows, target: lines, doing: t.doing, note });
    wb.agent.chat_dirty = true;
}

/// Show `t` in the agent group (created at the right when missing). Touches ONLY that
/// group: never `wb.active_group`, `wb.focus`, or another group's views.
fn show_in_side_group(wb: &mut Workbench, _cx: &mut Cx, t: &FollowTarget) {
    // a folder (or, on a remote host, a path it has not reported yet) is not shown
    if !super::hostfs::info(wb, &t.path).is_some_and(|i| !i.is_dir) {
        return;
    }
    let gi = match agent_group(wb) {
        Some(g) => g,
        None => {
            if wb.groups.len() >= 3 {
                wb.agent.follow.no_room = true;
                wb.agent.chat_dirty = true;
                return;
            }
            wb.groups.push(EditorGroup::new());
            wb.group_weights.push(1.0);
            wb.groups.len() - 1
        }
    };
    let doc = match super::hostfs::doc_of(wb, &t.path) {
        Some(d) => d,
        None => {
            let Some(d) = super::hostfs::open_background(wb, &t.path) else { return };
            super::hostfs::watch_file(wb, &t.path);
            d
        }
    };
    let line = t.lines.as_ref().map_or(1, |l| l.start + 1);
    let existing = wb.groups[gi].index_of_doc(doc);
    let idx = match existing {
        Some(i) => {
            wb.groups[gi].activate(i);
            i
        }
        None => {
            let vid = wb.alloc_view_id();
            let view = EditorView::new(vid, doc);
            if let Some(d) = wb.docs.get_mut(doc) {
                d.views += 1;
            }
            wb.agent.follow.views.push(vid);
            if wb.agent.follow.views.len() > 64 {
                wb.agent.follow.views.drain(..32);
                // keep the ones still showing
                let live: Vec<ViewId> = wb.groups[gi].tabs.iter().map(|t| t.id()).collect();
                wb.agent.follow.views.extend(live);
            }
            let docs = &wb.docs;
            let replaceable = |tb: &Tab| tb.preview && !tb.doc().and_then(|d| docs.get(d)).is_some_and(|d| d.is_dirty() && d.views <= 1);
            let (i, replaced) = wb.groups[gi].add(Tab::new(view, true), replaceable);
            if let Some(old) = replaced.and_then(Tab::into_view) {
                wb.release_view(old);
            }
            i
        }
    };
    let m = wb.m;
    if let Some(v) = wb.groups[gi].tabs.get_mut(idx).and_then(|t| t.view_mut()) {
        match wb.docs.get(doc).filter(|d| d.is_ready()) {
            Some(d) => {
                let off = d.buffer.line_start((line - 1).min(d.buffer.max_row()));
                v.sels.set_single(ferrum_text::Selection::cursor(off));
                v.reveal(d, &m, true);
            }
            None => v.goto_on_load = Some((line, 1)),
        }
    }
}

/// Recompute the presence snapshot (at most every 150 ms). Returns whether something on
/// screen changed (a file shown in a tab, or the Explorer while it is visible).
pub fn refresh_decor(wb: &mut Workbench) -> bool {
    let now = ferrum_agent::util::now_ms();
    if now.saturating_sub(wb.agent.follow.last_decor_ms) < 150 {
        wb.agent.decor_dirty = true;
        wb.agent.want_work_timer = true;
        return false;
    }
    wb.agent.follow.last_decor_ms = now;
    let before = wb.agent.decor.borrow().clone();
    refresh_decor_now(wb);
    let after = wb.agent.decor.borrow();
    if before.active != after.active || before.loc != after.loc || before.unread != after.unread || before.inline_range != after.inline_range {
        return true;
    }
    let shown: Vec<PathBuf> = wb.groups.iter().flat_map(|g| g.tabs.iter()).filter_map(|t| t.doc().and_then(|d| wb.docs.get(d)).and_then(super::hostfs::doc_path)).collect();
    let changed = |p: &PathBuf| before.files.get(p) != after.files.get(p);
    if shown.iter().any(changed) {
        return true;
    }
    // The Explorer shows badges for listed files.
    wb.sidebar.visible && after.files.keys().chain(before.files.keys()).any(|p| changed(p) && super::hostfs::host_path(wb, p).is_some_and(|hp| wb.workspace.as_ref().is_some_and(|w| w.tree.row_index(&hp).is_some())))
}

fn refresh_decor_now(wb: &mut Workbench) {
    let Some((id, turn, running)) = current_turn(wb) else { return };
    let Some(rt) = wb.agent.rt(&id) else { return };
    let pres = ferrum_agent::presence::presence(rt.activity(), turn);
    let name = wb.agent.display_name(&id);
    let mut d = wb.agent.decor.borrow_mut();
    d.active = running;
    d.agent_name = name;
    d.files.clear();
    for (p, f) in pres {
        let ranges = |m: &ferrum_agent::presence::LineMap| -> Vec<Range<u32>> { m.ranges.clone() };
        d.files.insert(
            p,
            FileDeco {
                reading_now: f.reading_now && running,
                writing_now: f.writing_now && running,
                reads: f.reads,
                claimed_reads: f.claimed_reads,
                edits: f.edits + f.claimed_edits,
                read_lines: ranges(&f.read_lines).into_iter().chain(ranges(&f.claimed_read_lines)).take(256).collect(),
                written_lines: ranges(&f.written_lines).into_iter().take(256).collect(),
            },
        );
    }
    if !running {
        d.loc = None;
    }
}

/// Editor decorations from the shared presence snapshot.
pub struct AgentDecorations {
    decor: Rc<RefCell<Decor>>,
}

impl AgentDecorations {
    pub fn new(decor: Rc<RefCell<Decor>>) -> Self {
        AgentDecorations { decor }
    }
}

impl EditorExtension for AgentDecorations {
    fn id(&self) -> &'static str {
        "agent.presence"
    }

    fn gutter(&self, doc: &Document, rows: Range<u32>, out: &mut Vec<GutterDecoration>) {
        let d = self.decor.borrow();
        let Some(p) = super::hostfs::doc_path(doc) else { return };
        let p = p.as_path();
        if let Some(u) = d.unread.get(p) {
            for r in u {
                for row in r.start.max(rows.start)..r.end.min(rows.end) {
                    out.push(GutterDecoration { row, lane: GutterLane::Change, mark: GutterMark::Dot(d.read_mark) });
                }
            }
        }
        let Some(f) = d.files.get(p) else { return };
        let fade = if d.active { 0.9 } else { 0.45 };
        for r in &f.read_lines {
            for row in r.start.max(rows.start)..r.end.min(rows.end) {
                out.push(GutterDecoration { row, lane: GutterLane::Glyph, mark: GutterMark::Dot(d.read_mark.fade(fade * 0.7)) });
            }
        }
        for r in &f.written_lines {
            for row in r.start.max(rows.start)..r.end.min(rows.end) {
                out.push(GutterDecoration { row, lane: GutterLane::Glyph, mark: GutterMark::Bar(d.write_mark.fade(fade)) });
            }
        }
    }

    fn inline(&self, doc: &Document, range: Range<usize>, out: &mut Vec<InlineDecoration>) {
        let d = self.decor.borrow();
        let doc_path = super::hostfs::doc_path(doc);
        if let Some((p, r)) = &d.inline_range
            && doc_path.as_deref() == Some(p.as_path())
            && r.start < range.end
            && r.end > range.start
        {
            out.push(InlineDecoration { range: r.start..r.end.min(doc.buffer.len_bytes()), style: InlineStyle::Background(d.read_mark.with_alpha(0.10)) });
        }
        let Some((p, lines, doing)) = &d.loc else { return };
        if doc_path.as_deref() != Some(p.as_path()) {
            return;
        }
        let b = &doc.buffer;
        let max = b.max_row();
        if lines.start > max {
            return;
        }
        let a = b.line_start(lines.start);
        let e = b.line_end(lines.end.saturating_sub(1).clamp(lines.start, max));
        if e < range.start || a > range.end {
            return;
        }
        // the lines being written are decorated whole (`lines`); reading keeps its tint
        if *doing == Doing::Writing {
            return;
        }
        out.push(InlineDecoration { range: a..e.max(a + 1).min(b.len_bytes()), style: InlineStyle::Background(d.read_mark.with_alpha(0.13)) });
    }

    /// The lines the running agent is writing: tint, left bar, and "<Agent> is editing"
    /// after the first of them. Static: no pulse, no timer.
    fn lines(&self, doc: &Document, rows: Range<u32>, out: &mut Vec<LineDecoration>) {
        let d = self.decor.borrow();
        let Some((p, lines, Doing::Writing)) = &d.loc else { return };
        if !d.active || super::hostfs::doc_path(doc).as_deref() != Some(p.as_path()) {
            return;
        }
        let max = doc.buffer.max_row();
        let (first, end) = (lines.start.min(max), lines.end.max(lines.start + 1).min(max + 1));
        for row in first.max(rows.start)..end.min(rows.end) {
            let tag = (row == first).then(|| LineTag { text: format!("{} is editing", d.agent_name), fg: d.tag_fg, bg: d.tag_bg });
            out.push(LineDecoration { row, background: d.editing_bg, bar: d.editing_border, tag });
        }
    }
}

/// Explorer badges: R<n> reading / E<n> edited this turn (dimmed after the turn).
pub struct AgentFileDecorations {
    decor: Rc<RefCell<Decor>>,
}

impl AgentFileDecorations {
    pub fn new(decor: Rc<RefCell<Decor>>) -> Self {
        AgentFileDecorations { decor }
    }
}

impl FileDecorationProvider for AgentFileDecorations {
    fn decoration(&self, path: &HostPath) -> Option<FileDecoration> {
        let d = self.decor.borrow();
        let f = d.files.get(&super::hostfs::agent_path(path))?;
        let (badge, color) = if f.edits > 0 {
            (format!("E{}", f.edits), d.write_mark)
        } else if f.reads + f.claimed_reads > 0 {
            (format!("R{}", f.reads + f.claimed_reads), d.read_mark)
        } else {
            return None;
        };
        Some(FileDecoration { color: Some(if d.active { color } else { color.fade(0.6) }), badge: Some(badge), faded: false })
    }
}

/// Eye glyph (reading).
pub fn draw_eye(scene: &mut Scene, r: Rect, c: Color) {
    let (cx, cy, s) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 12.0).max(1.0);
    scene.line(p(-0.45, 0.0), p(-0.15, -0.22), lw, c);
    scene.line(p(-0.15, -0.22), p(0.15, -0.22), lw, c);
    scene.line(p(0.15, -0.22), p(0.45, 0.0), lw, c);
    scene.line(p(-0.45, 0.0), p(-0.15, 0.22), lw, c);
    scene.line(p(-0.15, 0.22), p(0.15, 0.22), lw, c);
    scene.line(p(0.15, 0.22), p(0.45, 0.0), lw, c);
    let rr = 0.11 * s;
    scene.fill_rounded(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), rr, c);
}

/// Pencil glyph (writing).
pub fn draw_pencil(scene: &mut Scene, r: Rect, c: Color) {
    let (cx, cy, s) = (r.x + r.w * 0.5, r.y + r.h * 0.5, r.w.min(r.h));
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 12.0).max(1.0);
    scene.line(p(-0.3, 0.3), p(0.25, -0.25), lw * 2.2, c);
    scene.line(p(-0.38, 0.38), p(-0.3, 0.3), lw, c);
}

/// Tab badges (eye / pencil + count) and the agent group's follow bar.
pub fn paint_group_chrome(wb: &mut Workbench, gi: usize, scene: &mut Scene, cx: &mut Cx) {
    let m = wb.m;
    let th = wb.theme.clone();
    let decor = wb.agent.decor.clone();
    let d = decor.borrow();
    if !d.files.is_empty() {
        for (i, t) in wb.groups[gi].tabs.iter().enumerate() {
            let Some(path) = t.doc().and_then(|d| wb.docs.get(d)).and_then(super::hostfs::doc_path) else { continue };
            let Some(f) = d.files.get(&path) else { continue };
            let Some(r) = wb.groups[gi].tab_rect(i) else { continue };
            let (writing, n) = if f.edits > 0 || f.writing_now { (true, f.edits) } else { (false, f.reads + f.claimed_reads) };
            if n == 0 && !f.reading_now && !f.writing_now {
                continue;
            }
            let c = if writing { th.agent_write_mark } else { th.agent_read_mark };
            let c = if d.active { c } else { c.fade(0.55) };
            // A colored bar along the tab's bottom edge (VS Code decorates tabs by color),
            // a short one per read / write up to five.
            let segs = n.clamp(1, 5) as f32;
            let w = (r.w - m.px(8.0)) * (segs / 5.0);
            scene.fill_rect(Rect::new(r.x + m.px(4.0), r.bottom() - m.px(3.0), w, m.px(2.0)), c);
        }
    }
    drop(d);
    if is_agent_group(wb, gi) && wb.agent.follow.mode == Mode::Side {
        let body = wb.groups[gi].body;
        let h = m.px(24.0);
        let paused = wb.agent.follow.paused;
        let name = wb.agent.display_name(&wb.agent.selected);
        scene.push_layer();
        let text = if paused {
            "Following paused".to_string()
        } else {
            let doing = wb.agent.follow.shown.as_ref().map(|t| match t.doing {
                Doing::Reading => "reading",
                Doing::Writing => "editing",
                Doing::Searching => "searching",
                Doing::Running => "running a command in",
                Doing::Other => "at",
            });
            format!("Following {name}{}", doing.map(|d| format!(" \u{2014} {d}")).unwrap_or_default())
        };
        // Forge: a raised bar with the popup outline; Resume is a
        // secondary button (the editor's one accent is its caret)
        let fs = m.px(12.0);
        let l = cx.text().shape(&text, FontId::UI, fs, th.text_strong);
        let resume_w = if paused { cx.text().shape("Resume", FontId::UI, fs, th.button_secondary_fg).width() + m.px(26.0) } else { 0.0 };
        let bw = (l.width() + m.px(20.0) + resume_w).min(body.w - m.px(24.0));
        let bar = Rect::new(body.right() - bw - m.px(20.0), body.y + m.px(6.0), bw, h + m.px(4.0));
        scene.shadow(bar.translate(Point::new(0.0, m.px(4.0))).inset(m.px(2.0)), m.px(12.0), th.shadow);
        scene.fill_rounded(bar, m.px(8.0), th.surface_raised);
        scene.border(bar, 1.0, m.px(8.0), th.popup_border);
        scene.draw_text_line(&l, Point::new(bar.x + m.px(10.0), bar.y), bar.h);
        wb.agent.follow.resume_rect = None;
        if paused {
            let rl = cx.text().shape("Resume", FontId::UI, fs, th.button_secondary_fg);
            let rr = Rect::new(bar.x + m.px(20.0) + l.width(), bar.y + m.px(3.0), rl.width() + m.px(16.0), bar.h - m.px(6.0));
            scene.fill_rounded(rr, m.px(6.0), th.button_secondary_bg);
            scene.draw_text_line(&rl, Point::new(rr.x + m.px(8.0), rr.y), rr.h);
            wb.agent.follow.resume_rect = Some(rr);
        }
        scene.pop_layer();
    }
}

pub fn dump(wb: &Workbench) -> Value {
    let f = &wb.agent.follow;
    let d = wb.agent.decor.borrow();
    json!({
        "mode": format!("{:?}", f.mode),
        "paused": f.paused,
        "hops": f.hops,
        "moves": f.moves,
        "agentGroup": agent_group(wb),
        "noRoom": f.no_room,
        "shown": f.shown.as_ref().map(|t| json!({"path": t.path.display().to_string(), "line": t.lines.as_ref().map(|l| l.start + 1), "doing": format!("{:?}", t.doing)})),
        "peek": f.peek.as_ref().map(|p| json!({"path": p.path.display().to_string(), "lines": p.lines.len(), "note": p.note})),
        "decorFiles": d.files.iter().map(|(p, x)| (p.display().to_string(), json!({"reads": x.reads, "claimedReads": x.claimed_reads, "edits": x.edits, "readLines": x.read_lines.len(), "writtenLines": x.written_lines.len()}))).collect::<serde_json::Map<String, Value>>(),
        "decorActive": d.active,
        "loc": d.loc.as_ref().map(|l| json!([l.0.display().to_string(), l.1.start, l.1.end])),
    })
}
