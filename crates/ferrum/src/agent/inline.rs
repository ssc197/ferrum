//! Inline chat (Ctrl+I), VS Code style: a widget anchored at the selection (below it)
//! with an input; Enter sends; the agent answers in a warm, tool-less inline session
//! (`Purpose::InlineEdit`: every tool request refused) with the headless prompt / reply
//! helpers; the proposal is shown as an inline diff with Accept (Ctrl+Enter, or Enter on a
//! deliberately focused Accept), Discard (Escape), Regenerate and Open in Chat. Accept
//! applies the replacement through `wb.apply_edits` as minimal edits attributed to the
//! agent in a group of its own: one undo step, never written to disk. A document that
//! changed since the request (an edit anywhere in it) makes the proposal stale: Accept is
//! refused and Regenerate offered; an edit while waiting cancels the request. The widget
//! reports the measured latency.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use ferrum_agent::activity::TurnId;
use ferrum_agent::runtime::{Purpose, TranscriptItem};
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, Size, TextStyle};
use ferrum_text::oplog::{Author, EditContext, GroupId};
use serde_json::{Value, json};

use crate::docs::DocId;
use crate::docs::bus::EditOrigin;
use crate::editor::ext::EditorOverlay;
use crate::keymap::ContextKeys;
use crate::theme::UiTheme;
use crate::view_kit::TextArea;
use crate::workbench::{Metrics, UndoGroup, Workbench};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    Input,
    Accept,
    Discard,
    Regenerate,
    OpenChat,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Input,
    Waiting,
    Proposal,
    Stale,
    Error(String),
}

pub struct Ui {
    pub doc: DocId,
    pub anchor: usize,
    pub input: TextArea,
    pub phase: Phase,
    pub status: String,
    pub diff: Vec<(String, char)>,
    pub focus: Btn,
    pub focus_moved: bool,
    pub closed: bool,
    rects: Vec<(Rect, Btn)>,
    lang: &'static ferrum_syntax::Language,
}

#[derive(Default)]
pub struct InlineState {
    pub visible: bool,
    pub has_proposal: bool,
    pub ui: Option<Rc<RefCell<Ui>>>,
    pub conn: String,
    pub doc: Option<DocId>,
    pub selection: Range<usize>,
    pub version: u64,
    pub instruction: String,
    pub turn: Option<TurnId>,
    /// Waiting for the inline session (send when it is ready).
    pub pending: bool,
    pub sent_ms: u64,
    pub first_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub edits: Vec<(Range<usize>, String)>,
    pub accepted: u64,
    pub transcript_len: usize,
    pub latencies: Vec<(u64, u64)>,
}

fn set_phase(wb: &mut Workbench, p: Phase, status: &str) {
    if let Some(ui) = &wb.agent.inline.ui {
        let mut u = ui.borrow_mut();
        u.phase = p.clone();
        u.status = status.to_string();
        if p == Phase::Proposal {
            u.focus = Btn::Accept;
            u.focus_moved = false;
        }
    }
    wb.agent.inline.has_proposal = p == Phase::Proposal;
}

fn close(wb: &mut Workbench) {
    if let Some(ui) = wb.agent.inline.ui.take() {
        ui.borrow_mut().closed = true;
    }
    let conn = wb.agent.inline.conn.clone();
    if let Some(t) = wb.agent.inline.turn.take()
        && let Some(sid) = wb.agent.conns.get(&conn).and_then(|c| c.inline_session.clone())
        && wb.agent.rt(&conn).and_then(|rt| rt.turn(t)).is_some_and(|x| x.is_running())
    {
        super::with_rt(wb, &conn, |rt, _| rt.cancel(&sid));
    }
    let keep = (wb.agent.inline.accepted, std::mem::take(&mut wb.agent.inline.latencies));
    wb.agent.inline = InlineState { accepted: keep.0, latencies: keep.1, ..Default::default() };
    wb.overlays.retain(|o| !o.is_closed());
    wb.agent.decor.borrow_mut().inline_range = None;
}

/// Ctrl+I: open the widget at the selection (or the current line).
pub fn start(wb: &mut Workbench, cx: &mut Cx) {
    close(wb);
    let Some((d, v)) = wb.active_doc_view() else { return };
    if d.read_only.is_some() || !d.is_ready() {
        return;
    }
    let doc = d.id;
    let b = &d.buffer;
    let r = v.sels.primary().range();
    let sel = if r.is_empty() {
        let row = b.row_of(r.start);
        let end = if row >= b.max_row() { b.len_bytes() } else { b.line_start(row + 1) };
        b.line_start(row)..end
    } else {
        // whole lines, as VS Code's inline chat does
        let a = b.line_start(b.row_of(r.start));
        let last = b.row_of(r.end.saturating_sub(1).max(r.start));
        let e = if last >= b.max_row() { b.len_bytes() } else { b.line_start(last + 1) };
        a..e
    };
    let lang = d.language;
    let version = b.version();
    let mut input = TextArea::new();
    input.max_lines = 4;
    input.set_focused(true);
    let name = wb.agent.display_name(&inline_agent(wb));
    input.placeholder = format!("Ask {name} to edit the selected code (Enter to send, Escape to close)");
    // Below the selection's last line (no view zones: a widget above would cover the
    // code before it, and the title bar near the top of a file).
    let anchor = b.line_start(b.row_of(sel.end.saturating_sub(1).max(sel.start)));
    let ui = Rc::new(RefCell::new(Ui { doc, anchor, input, phase: Phase::Input, status: String::new(), diff: Vec::new(), focus: Btn::Input, focus_moved: false, closed: false, rects: Vec::new(), lang }));
    let path = super::hostfs::doc_path(d);
    wb.agent.inline = InlineState { visible: true, ui: Some(ui.clone()), doc: Some(doc), selection: sel.clone(), version, accepted: wb.agent.inline.accepted, ..Default::default() };
    if let Some(p) = path {
        wb.agent.decor.borrow_mut().inline_range = Some((p, sel));
    }
    wb.show_overlay(Box::new(InlineOverlay { ui }));
    // Nothing starts here (no detection, no agent, no session): a single keystroke must not
    // run an agent. The first Enter (`send`) starts it.
    cx.request_redraw();
}

fn inline_agent(wb: &Workbench) -> String {
    wb.agent.settings.inline_agent.clone().filter(|a| wb.agent.entry(a).is_some()).unwrap_or_else(|| wb.agent.selected.clone())
}

fn ensure_session(wb: &mut Workbench, id: &str) {
    let Some(c) = wb.agent.conns.get(id) else { return };
    if c.inline_session.is_some() || c.creating_inline || !c.ready {
        return;
    }
    if super::root(wb).is_none() {
        return;
    }
    // (the Claude Code adapter: after a project-configuration check, see `guard::new_session`)
    if super::guard::new_session(wb, id, Purpose::InlineEdit).is_ok()
        && let Some(c) = wb.agent.conns.get_mut(id)
    {
        c.creating_inline = true;
    }
}

/// Send the instruction (Enter in the widget).
pub fn send(wb: &mut Workbench) {
    let Some(ui) = wb.agent.inline.ui.clone() else { return };
    let text = ui.borrow().input.text().trim().to_string();
    if text.is_empty() {
        return;
    }
    let id = inline_agent(wb);
    wb.agent.inline.conn = id.clone();
    wb.agent.inline.instruction = text;
    if let Some(why) = super::unavailable_reason(wb) {
        set_phase(wb, Phase::Error(why.clone()), &why);
        return;
    }
    if let Err(e) = super::start(wb, &id) {
        if e.starts_with(super::guard::GATE_PENDING) {
            wb.agent.inline.pending = true;
            set_phase(wb, Phase::Waiting, &e);
        } else if matches!(wb.agent.avail.get(&id), None | Some(super::Avail::Detecting) | Some(super::Avail::Unknown)) {
            wb.agent.inline.pending = true;
            set_phase(wb, Phase::Waiting, "Starting the agent\u{2026}");
        } else {
            set_phase(wb, Phase::Error(e.clone()), &e);
        }
        return;
    }
    wb.agent.inline.sent_ms = ferrum_agent::util::now_ms();
    wb.agent.inline.first_ms = None;
    wb.agent.inline.total_ms = None;
    let sid = wb.agent.conns.get(&id).and_then(|c| c.inline_session.clone());
    match sid {
        Some(s) => send_now(wb, &id, &s),
        None => {
            wb.agent.inline.pending = true;
            ensure_session(wb, &id);
            set_phase(wb, Phase::Waiting, "Starting the agent\u{2026}");
        }
    }
}

fn send_now(wb: &mut Workbench, id: &str, sid: &str) {
    let Some(doc) = wb.agent.inline.doc else { return };
    let Some(d) = wb.docs.get(doc) else { return };
    let text = d.buffer.text();
    let sel = wb.agent.inline.selection.clone();
    if sel.end > text.len() {
        set_phase(wb, Phase::Stale, "The selection is gone: close and select again.");
        return;
    }
    wb.agent.inline.version = d.buffer.version();
    let path = super::hostfs::doc_path(d).map(|p| p.display().to_string()).unwrap_or_else(|| d.title());
    let req = ferrum_agent::inline_edit::InlineRequest { path: &path, language: d.language.id, text: &text, selection: sel, instruction: &wb.agent.inline.instruction };
    let prompt = match ferrum_agent::inline_edit::build_prompt(&req) {
        Ok(p) => p,
        Err(e) => {
            set_phase(wb, Phase::Error(e.clone()), &e);
            return;
        }
    };
    wb.agent.inline.transcript_len = wb.agent.rt(id).and_then(|rt| rt.session(sid)).map(|s| s.transcript.len()).unwrap_or(0);
    match super::with_rt(wb, id, |rt, _| rt.prompt(sid, &prompt)) {
        Some(Ok(t)) => {
            wb.agent.inline.turn = Some(t);
            wb.agent.inline.pending = false;
            set_phase(wb, Phase::Waiting, "Waiting for the agent\u{2026}");
        }
        Some(Err(e)) => set_phase(wb, Phase::Error(e.clone()), &e),
        None => {}
    }
}

pub fn session_ready(wb: &mut Workbench, conn: &str, session: &str) {
    if let Some(c) = wb.agent.conns.get_mut(conn) {
        c.inline_session = Some(session.to_string());
        c.creating_inline = false;
    }
    // A fast model where the agent offers one (configured per agent, else a heuristic).
    let pick = wb.agent.rt(conn).and_then(|rt| rt.session(session)).and_then(|s| {
        let o = s.config_options.iter().find(|o| o.id == "model" || o.category.as_deref() == Some("model"))?;
        let v = o.values.iter().find(|(v, n)| ["haiku", "fast", "mini", "luna"].iter().any(|k| v.to_lowercase().contains(k) || n.to_lowercase().contains(k)))?;
        Some((o.id.clone(), v.0.clone()))
    });
    if let Some((oid, v)) = pick {
        super::with_rt(wb, conn, |rt, _| rt.set_config_option(session, &oid, &v));
    }
    if wb.agent.inline.pending && wb.agent.inline.conn == conn {
        send_now(wb, conn, session);
    }
}

pub fn failed(wb: &mut Workbench, conn: &str, why: &str) {
    if wb.agent.inline.ui.is_some() && (wb.agent.inline.conn == conn || wb.agent.inline.pending) {
        wb.agent.inline.pending = false;
        set_phase(wb, Phase::Error(why.into()), why);
    }
}

/// Called on every agent wake: first-token time, cancel on edit.
pub fn poll(wb: &mut Workbench, _cx: &mut Cx) {
    if wb.agent.inline.ui.is_none() {
        return;
    }
    // After the first Enter only: detection finished, start the agent and its session.
    let id = inline_agent(wb);
    if wb.agent.inline.pending
        && !wb.agent.conns.contains_key(&id)
        && matches!(wb.agent.avail.get(&id), Some(super::Avail::Ready { .. }))
        && let Err(e) = super::start(wb, &id)
        && !e.starts_with(super::guard::GATE_PENDING)
    {
        set_phase(wb, Phase::Error(e.clone()), &e);
    }
    if wb.agent.inline.pending && !super::guard::checking(wb, &id) && wb.agent.conns.get(&id).is_some_and(|c| c.ready && c.inline_session.is_none() && !c.creating_inline) {
        ensure_session(wb, &id);
    }
    let st = &wb.agent.inline;
    let Some(doc) = st.doc else { return };
    let cur = wb.docs.get(doc).map(|d| d.buffer.version());
    let phase = st.ui.as_ref().map(|u| u.borrow().phase.clone());
    if cur != Some(st.version) {
        match phase {
            Some(Phase::Waiting) => {
                let conn = st.conn.clone();
                if let Some(sid) = wb.agent.conns.get(&conn).and_then(|c| c.inline_session.clone()) {
                    super::with_rt(wb, &conn, |rt, _| rt.cancel(&sid));
                }
                wb.agent.inline.turn = None;
                set_phase(wb, Phase::Stale, "The document changed: the request was cancelled. Regenerate to try again.");
            }
            Some(Phase::Proposal) => set_phase(wb, Phase::Stale, "The document changed since the proposal: Regenerate."),
            _ => {}
        }
        return;
    }
    if phase == Some(Phase::Waiting) && wb.agent.inline.first_ms.is_none() {
        let conn = wb.agent.inline.conn.clone();
        let from = wb.agent.inline.transcript_len;
        let got = wb.agent.conns.get(&conn).and_then(|c| c.inline_session.clone()).and_then(|s| wb.agent.rt(&conn).and_then(|rt| rt.session(&s)).map(|s| s.transcript.iter().skip(from).any(|t| matches!(t, TranscriptItem::Agent { text, .. } if !text.is_empty()))));
        if got == Some(true) {
            let now = ferrum_agent::util::now_ms();
            wb.agent.inline.first_ms = Some(now.saturating_sub(wb.agent.inline.sent_ms));
            set_phase(wb, Phase::Waiting, &format!("Receiving\u{2026} (first text after {:.2} s)", now.saturating_sub(wb.agent.inline.sent_ms) as f64 / 1000.0));
        }
    }
}

pub fn turn_ended(wb: &mut Workbench, conn: &str, session: &str, turn: TurnId, error: Option<String>) {
    if wb.agent.inline.turn != Some(turn) || wb.agent.inline.conn != conn {
        return;
    }
    wb.agent.inline.turn = None;
    let now = ferrum_agent::util::now_ms();
    let total = now.saturating_sub(wb.agent.inline.sent_ms);
    wb.agent.inline.total_ms = Some(total);
    if let Some(e) = error {
        set_phase(wb, Phase::Error(e.clone()), &e);
        return;
    }
    let from = wb.agent.inline.transcript_len;
    let reply: String = wb
        .agent
        .rt(conn)
        .and_then(|rt| rt.session(session))
        .map(|s| {
            s.transcript
                .iter()
                .skip(from)
                .filter_map(|t| match t {
                    TranscriptItem::Agent { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let Some(rep) = ferrum_agent::inline_edit::extract_replacement(&reply) else {
        set_phase(wb, Phase::Error("no code block".into()), "The agent did not answer with a code block: nothing to apply. Regenerate or rephrase.");
        return;
    };
    let Some(doc) = wb.agent.inline.doc else { return };
    let Some(d) = wb.docs.get(doc) else { return };
    let text = d.buffer.text();
    let sel = wb.agent.inline.selection.clone();
    if d.buffer.version() != wb.agent.inline.version || sel.end > text.len() {
        set_phase(wb, Phase::Stale, "The document changed since the request: Regenerate.");
        return;
    }
    let edits = ferrum_agent::inline_edit::proposal(&text, sel.clone(), &rep);
    let mut new_sel = text[sel.clone()].to_string();
    {
        let rel: Vec<(Range<usize>, String)> = edits.iter().map(|(r, t)| (r.start - sel.start..r.end - sel.start, t.clone())).collect();
        new_sel = ferrum_agent::diff::apply(&new_sel, &rel);
    }
    let diff = super::chat::diff_lines(&text[sel.clone()], &new_sel, 50);
    wb.agent.inline.edits = edits;
    let first = wb.agent.inline.first_ms.unwrap_or(total);
    wb.agent.inline.latencies.push((first, total));
    if let Some(ui) = &wb.agent.inline.ui {
        ui.borrow_mut().diff = diff;
    }
    let msg = if wb.agent.inline.edits.is_empty() {
        format!("No change proposed ({:.2} s).", total as f64 / 1000.0)
    } else {
        format!("Proposal in {:.2} s (first text after {:.2} s). Ctrl+Enter accepts, Escape discards.", total as f64 / 1000.0, first as f64 / 1000.0)
    };
    set_phase(wb, Phase::Proposal, &msg);
}

/// Accept: one undo step, attributed to the agent, in the editor only.
pub fn accept(wb: &mut Workbench, cx: &mut Cx) {
    let Some(doc) = wb.agent.inline.doc else { return };
    if !wb.agent.inline.has_proposal {
        return;
    }
    let version = wb.agent.inline.version;
    if wb.docs.get(doc).map(|d| d.buffer.version()) != Some(version) {
        set_phase(wb, Phase::Stale, "The document changed since the proposal: Regenerate.");
        return;
    }
    let agent = wb.agent.conns.get(&wb.agent.inline.conn).map(|c| c.agent).unwrap_or(ferrum_text::oplog::AgentId(0));
    let edits = std::mem::take(&mut wb.agent.inline.edits);
    let autosave = wb.autosave_pending;
    let r = wb.with_edit_context(EditContext::new(Author::Agent(agent), GroupId::fresh()), |wb| wb.apply_edits(doc, &edits, EditOrigin::Command, Some(version), UndoGroup::Separate));
    wb.autosave_pending = autosave;
    match r {
        Ok(_) => {
            wb.agent.inline.accepted += 1;
            close(wb);
        }
        Err(e) => set_phase(wb, Phase::Error(format!("{e:?}")), &format!("Could not apply: {e:?}")),
    }
    cx.request_redraw();
}

pub fn discard(wb: &mut Workbench, cx: &mut Cx) {
    close(wb);
    cx.request_redraw();
}

pub fn regenerate(wb: &mut Workbench, _cx: &mut Cx) {
    if let Some(doc) = wb.agent.inline.doc
        && let Some(d) = wb.docs.get(doc)
    {
        let len = d.buffer.len_bytes();
        let s = wb.agent.inline.selection.clone();
        wb.agent.inline.selection = s.start.min(len)..s.end.min(len);
        wb.agent.inline.version = d.buffer.version();
    }
    send(wb);
}

fn open_in_chat(wb: &mut Workbench, cx: &mut Cx) {
    let instr = wb.agent.inline.ui.as_ref().map(|u| u.borrow().input.text().to_string()).unwrap_or_default();
    close(wb);
    super::chat::attach_selection(wb, cx);
    crate::workbench::views::with_aux_of::<super::chat::ChatView, _>(wb, super::VIEW_ID, |v, _| v.set_input(&instr));
}

fn activate(wb: &mut Workbench, cx: &mut Cx, b: Btn) {
    match b {
        Btn::Input => send(wb),
        Btn::Accept => accept(wb, cx),
        Btn::Discard => discard(wb, cx),
        Btn::Regenerate => regenerate(wb, cx),
        Btn::OpenChat => open_in_chat(wb, cx),
    }
}

pub fn dump(wb: &Workbench) -> Value {
    let s = &wb.agent.inline;
    let ui = s.ui.as_ref().map(|u| u.borrow());
    json!({
        "visible": s.visible,
        "phase": ui.as_ref().map(|u| format!("{:?}", u.phase)),
        "status": ui.as_ref().map(|u| u.status.clone()),
        "focus": ui.as_ref().map(|u| format!("{:?}", u.focus)),
        "diff": ui.as_ref().map(|u| u.diff.iter().map(|d| d.0.clone()).collect::<Vec<_>>()),
        "hasProposal": s.has_proposal,
        "accepted": s.accepted,
        "latencies": s.latencies,
    })
}

// ---------------------------------------------------------------- the widget

pub struct InlineOverlay {
    ui: Rc<RefCell<Ui>>,
}

fn buttons(phase: &Phase) -> Vec<(Btn, &'static str)> {
    match phase {
        Phase::Proposal => vec![(Btn::Accept, "Accept"), (Btn::Discard, "Discard"), (Btn::Regenerate, "Regenerate"), (Btn::OpenChat, "Open in Chat")],
        Phase::Stale | Phase::Error(_) => vec![(Btn::Regenerate, "Regenerate"), (Btn::Discard, "Close"), (Btn::OpenChat, "Open in Chat")],
        Phase::Waiting => vec![(Btn::Discard, "Cancel")],
        Phase::Input => vec![],
    }
}

impl EditorOverlay for InlineOverlay {
    fn doc(&self) -> DocId {
        self.ui.borrow().doc
    }
    fn anchor(&self) -> usize {
        self.ui.borrow().anchor
    }
    fn prefer_above(&self) -> bool {
        false
    }
    fn is_closed(&self) -> bool {
        self.ui.borrow().closed
    }
    fn context_keys(&self, keys: &mut ContextKeys) {
        keys.set("inlineChatVisible", true);
    }

    fn size(&self, _cx: &mut Cx, _th: &UiTheme, m: &Metrics) -> Size {
        let u = self.ui.borrow();
        let lh = m.px(17.0);
        let diff = if matches!(u.phase, Phase::Proposal) { u.diff.len().min(14) as f32 * lh + m.px(8.0) } else { 0.0 };
        let btn = if buttons(&u.phase).is_empty() { 0.0 } else { m.px(30.0) };
        Size::new(m.px(620.0), m.px(16.0) + u.input.height((m.ui * 1.45).round(), 0.0) + m.px(8.0) + m.px(20.0) + diff + btn)
    }

    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, th: &UiTheme, m: &Metrics) {
        let mut u = self.ui.borrow_mut();
        u.rects.clear();
        crate::lsp::markdown::frame(scene, rect, th);
        scene.fill_rect(Rect::new(rect.x, rect.y, 2.0, rect.h), th.focus_border);
        let lh = (m.ui * 1.45).round();
        let pad = m.px(8.0);
        let ih = u.input.height(lh, 0.0) + m.px(8.0);
        let ir = Rect::new(rect.x + pad, rect.y + pad, rect.w - pad * 2.0, ih);
        let mut st = crate::view_kit::input_style(th, m);
        if u.focus != Btn::Input {
            st.focus_border = st.border;
        }
        u.input.style = st;
        let focused = u.focus == Btn::Input && u.phase == Phase::Input;
        let inp = focused || u.focus == Btn::Input;
        u.input.set_focused(inp);
        u.input.paint(scene, cx, ir, lh);
        u.rects.push((ir, Btn::Input));
        let mut y = ir.bottom() + m.px(2.0);
        let status = u.status.clone();
        let sc = match u.phase {
            Phase::Error(_) | Phase::Stale => th.warning_icon,
            _ => th.desc_fg,
        };
        let sl = cx.text().shape(&status, FontId::UI, m.ui_small, sc);
        scene.draw_text_line(&sl, Point::new(rect.x + pad, y), m.px(18.0));
        y += m.px(20.0);
        if u.phase == Phase::Proposal {
            let dlh = m.px(17.0);
            let code = (m.editor_font - 1.5).max(8.0);
            let dr = Rect::new(rect.x + pad, y, rect.w - pad * 2.0, u.diff.len().min(14) as f32 * dlh + m.px(4.0));
            scene.fill_rounded(dr, m.px(8.0), th.editor_bg);
            let mut yy = dr.y + m.px(2.0);
            scene.push_clip(dr);
            let lang = u.lang;
            for (t, k) in u.diff.iter().take(14) {
                let bg = if *k == '+' { th.git_added.fade(0.22) } else { th.git_deleted.fade(0.22) };
                scene.fill_rect(Rect::new(dr.x, yy, dr.w, dlh), bg);
                let body = t.get(2..).unwrap_or("");
                let runs = crate::lsp::markdown::highlight(body, Some(lang), th, th.editor_fg).into_iter().next().unwrap_or_default();
                let mut r2: Vec<(Range<usize>, TextStyle)> = vec![(0..2, TextStyle::color(th.desc_fg))];
                r2.extend(runs.into_iter().map(|(r, s)| (r.start + 2..r.end + 2, s)));
                if r2.last().map(|x| x.0.end).unwrap_or(0) != t.len() {
                    r2 = vec![(0..t.len(), TextStyle::color(th.editor_fg))];
                }
                let l = cx.text().shape_line(t, FontId::MONO, code, &r2);
                scene.draw_text_line(&l, Point::new(dr.x + m.px(6.0), yy), dlh);
                yy += dlh;
            }
            scene.pop_clip();
            y = dr.bottom() + m.px(4.0);
        }
        let mut x = rect.x + pad;
        for (b, label) in buttons(&u.phase) {
            let primary = b == Btn::Accept;
            let l = cx.text().shape(label, FontId::UI, m.ui, if primary { th.button_fg } else { th.button_secondary_fg });
            let r = Rect::new(x, y, l.width() + m.px(16.0), m.px(24.0));
            scene.fill_rounded(r, m.px(8.0), if primary { th.button_bg } else { th.button_secondary_bg });
            if u.focus == b {
                scene.border(r.inset(-1.0), 1.0, m.px(9.0), th.focus_border);
            }
            scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y), r.h);
            u.rects.push((r, b));
            x = r.right() + m.px(6.0);
        }
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        let phase = self.ui.borrow().phase.clone();
        match ev {
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                let hit = self.ui.borrow().rects.iter().find(|(r, _)| r.contains(*pos)).map(|x| x.1);
                match hit {
                    Some(Btn::Input) => {
                        let mut u = self.ui.borrow_mut();
                        u.focus = Btn::Input;
                        u.input.event(ev, cx);
                        true
                    }
                    Some(b) => {
                        activate(wb, cx, b);
                        true
                    }
                    None => false,
                }
            }
            Event::KeyDown { key, mods, .. } => {
                let focus = self.ui.borrow().focus;
                match key {
                    Key::Escape => {
                        discard(wb, cx);
                        true
                    }
                    Key::Enter if mods.ctrl => {
                        if phase == Phase::Proposal {
                            accept(wb, cx);
                        }
                        true
                    }
                    Key::Enter if focus == Btn::Input && !mods.shift => {
                        send(wb);
                        cx.request_redraw();
                        true
                    }
                    Key::Enter if focus != Btn::Input => {
                        // Enter takes Accept only after the user deliberately moved focus onto it.
                        let moved = self.ui.borrow().focus_moved;
                        if focus != Btn::Accept || moved {
                            activate(wb, cx, focus);
                        }
                        true
                    }
                    Key::Tab => {
                        let mut u = self.ui.borrow_mut();
                        let mut order = vec![Btn::Input];
                        order.extend(buttons(&u.phase).into_iter().map(|b| b.0));
                        let i = order.iter().position(|b| *b == u.focus).unwrap_or(0);
                        let n = order.len();
                        u.focus = order[if mods.shift { (i + n - 1) % n } else { (i + 1) % n }];
                        u.focus_moved = true;
                        cx.request_redraw();
                        true
                    }
                    _ if focus == Btn::Input => {
                        let mut u = self.ui.borrow_mut();
                        u.input.set_focused(true);
                        u.input.event(ev, cx).handled
                    }
                    _ => false,
                }
            }
            Event::TextInput(_) if self.ui.borrow().focus == Btn::Input => {
                let mut u = self.ui.borrow_mut();
                u.input.set_focused(true);
                u.input.event(ev, cx);
                true
            }
            _ => false,
        }
    }
}
