//! Completion: triggers (identifier typing with debounce, trigger characters,
//! ctrl+space), client-side re-filtering (`isIncomplete` re-requests), lazy resolve,
//! accept (`textEdit` insert/replace, `additionalTextEdits`, snippets, commit
//! characters, `command`), stale-response rejection and the suggest widget overlay.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::markdown::{self, Laid};
use super::state::{LspState, Pending, TIMER_COMPLETION};
use super::symbols;
use crate::docs::DocId;
use crate::editor::ext::EditorOverlay;
use crate::keymap::ContextKeys;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, Size, TextStyle};
use ferrum_lsp::completion::{RankedCompletion, completion_items, fuzzy_match, rank_completions};
use ferrum_lsp::lsp_types::{CompletionItem, CompletionResponse, CompletionTextEdit, InsertTextFormat, Position};
use ferrum_lsp::{RequestId, snippet};
use ferrum_text::{Selection, TextEdit};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Delay between typing an identifier character and asking the server.
pub const DEBOUNCE: Duration = Duration::from_millis(20);
pub const MAX_ROWS: usize = 12;

pub fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub struct Session {
    pub doc: DocId,
    pub epoch: u64,
    pub word_start: usize,
    pub req_caret: usize,
    pub req_pos: (u32, u32),
    pub req_version: i32,
    /// Every edit since the request stayed inside the word being completed.
    pub compatible: bool,
    pub pending: Option<RequestId>,
    /// Debounced (re)request: (deadline, trigger character).
    pub due: Option<(Instant, Option<String>)>,
    pub items: Vec<CompletionItem>,
    pub incomplete: bool,
    pub filtered: Vec<RankedCompletion>,
    pub prefix: String,
    pub selected: usize,
    pub top: usize,
    pub open: bool,
    pub resolved: Vec<bool>,
    pub resolving: Option<usize>,
    pub accept_pending: Option<(usize, Instant)>,
    /// Snippet choice list: replaces this range (no server involved).
    pub choice: Option<Range<usize>>,
    pub rect: Rect,
    pub list_rect: Rect,
    pub row_h: f32,
    pub docs_cache: Option<(usize, Laid)>,
}

impl Session {
    fn new(doc: DocId, epoch: u64, word_start: usize) -> Session {
        Session {
            doc,
            epoch,
            word_start,
            req_caret: word_start,
            req_pos: (0, 0),
            req_version: 0,
            compatible: true,
            pending: None,
            due: None,
            items: Vec::new(),
            incomplete: false,
            filtered: Vec::new(),
            prefix: String::new(),
            selected: 0,
            top: 0,
            open: false,
            resolved: Vec::new(),
            resolving: None,
            accept_pending: None,
            choice: None,
            rect: Rect::ZERO,
            list_rect: Rect::ZERO,
            row_h: 22.0,
            docs_cache: None,
        }
    }

    pub fn visible(&self) -> bool {
        self.open && !self.filtered.is_empty()
    }

    fn selected_item(&self) -> Option<(usize, &CompletionItem)> {
        let r = self.filtered.get(self.selected)?;
        Some((r.index, self.items.get(r.index)?))
    }

    fn move_sel(&mut self, delta: i32) {
        let n = self.filtered.len() as i32;
        if n == 0 {
            return;
        }
        let mut s = self.selected as i32 + delta;
        if delta.abs() == 1 {
            s = (s + n) % n;
        } else {
            s = s.clamp(0, n - 1);
        }
        self.selected = s as usize;
        if self.selected < self.top {
            self.top = self.selected;
        } else if self.selected >= self.top + MAX_ROWS {
            self.top = self.selected + 1 - MAX_ROWS;
        }
        self.docs_cache = None;
    }

    /// Re-rank for `prefix`; incremental when the prefix only grew.
    fn refilter(&mut self, prefix: &str) {
        let grew = prefix.starts_with(&self.prefix) && !self.prefix.is_empty() && !self.filtered.is_empty();
        self.filtered = if grew {
            let cands: Vec<usize> = self.filtered.iter().map(|r| r.index).collect();
            rank_subset(&self.items, &cands, prefix)
        } else {
            rank_completions(&self.items, prefix)
        };
        self.prefix = prefix.to_string();
        self.selected = self
            .filtered
            .iter()
            .position(|r| self.items[r.index].preselect == Some(true) && prefix.is_empty())
            .unwrap_or(0);
        self.top = 0;
        self.docs_cache = None;
    }
}

/// `rank_completions` restricted to `cands` (same ordering rules).
fn rank_subset(items: &[CompletionItem], cands: &[usize], prefix: &str) -> Vec<RankedCompletion> {
    let mut out: Vec<(RankedCompletion, bool)> = cands
        .iter()
        .filter_map(|&index| {
            let it = &items[index];
            let filter = it.filter_text.as_deref().unwrap_or(&it.label);
            let m = fuzzy_match(prefix, filter)?;
            let positions = if it.filter_text.is_none() {
                m.positions
            } else {
                fuzzy_match(prefix, &it.label).map(|x| x.positions).unwrap_or_default()
            };
            Some((RankedCompletion { index, score: m.score, match_positions: positions }, it.preselect == Some(true)))
        })
        .collect();
    out.sort_by(|(a, pa), (b, pb)| {
        let (ia, ib) = (&items[a.index], &items[b.index]);
        pb.cmp(pa)
            .then(b.score.cmp(&a.score))
            .then_with(|| ia.sort_text.as_deref().unwrap_or(&ia.label).cmp(ib.sort_text.as_deref().unwrap_or(&ib.label)))
            .then_with(|| ia.label.cmp(&ib.label))
            .then(a.index.cmp(&b.index))
    });
    out.into_iter().map(|(r, _)| r).collect()
}

fn word_start(buf: &ferrum_text::Buffer, caret: usize) -> usize {
    let row = buf.row_of(caret);
    let ls = buf.line_start(row);
    let text = buf.slice(ls..caret);
    let mut start = caret;
    for (i, ch) in text.char_indices().rev() {
        if is_ident(ch) {
            start = ls + i;
        } else {
            break;
        }
    }
    start
}

fn trigger_chars(s: &LspState, doc: DocId) -> Vec<String> {
    s.caps_for_doc(doc)
        .and_then(|c| c.completion_provider.as_ref().and_then(|p| p.trigger_characters.clone()))
        .unwrap_or_default()
}

fn has_provider(s: &LspState, doc: DocId) -> bool {
    s.caps_for_doc(doc).is_some_and(|c| c.completion_provider.is_some())
}

pub fn on_change(s: &mut LspState, doc: DocId, edits: &[TextEdit]) {
    let Some(c) = s.completion.as_mut() else { return };
    if c.doc != doc {
        return;
    }
    if let Some(r) = &c.choice {
        c.choice = Some(super::sync::map_range(r, edits));
        return;
    }
    for e in edits {
        if e.start_byte < c.word_start || e.new_text.contains('\n') {
            c.compatible = false;
        }
    }
    c.word_start = ferrum_text::map_offset(c.word_start, edits, ferrum_text::Bias::Left);
    c.req_caret = ferrum_text::map_offset(c.req_caret, edits, ferrum_text::Bias::Right);
}

fn close(s: &mut LspState) {
    if let Some(c) = s.completion.take()
        && let Some(id) = c.pending
    {
        s.pending.remove(&id);
    }
}

pub fn close_widget(wb: &mut Workbench) {
    close(&mut wb.lsp.0.borrow_mut());
}

/// Keystroke hook: re-filter / close the list, schedule triggers.
pub fn after_input(wb: &mut Workbench, cx: &mut Cx, changed: bool, typed: Option<&str>) {
    let Some((doc, caret, nsel)) = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head, v.sels.len())) else {
        close_widget(wb);
        return;
    };
    let rc = super::rc(wb);
    let mut s = rc.borrow_mut();
    let Some(d) = wb.docs.get(doc) else { return };
    let buf = &d.buffer;
    let mut need_resolve = false;
    if let Some(c) = s.completion.as_mut() {
        if c.doc != doc {
            close(&mut s);
        } else if let Some(r) = c.choice.clone() {
            if caret < r.start || caret > r.end {
                close(&mut s);
            } else if changed {
                // Choices filter only once the user types over the placeholder.
                let p = buf.slice(r.start..caret).into_owned();
                if p != c.prefix {
                    c.refilter(&p);
                }
            }
        } else {
            let ws = word_start(buf, caret);
            let same_row = buf.row_of(caret) == buf.row_of(c.word_start.min(buf.len_bytes()));
            if caret < c.word_start || !same_row || ws != c.word_start || nsel > 1 && !c.open {
                // Typing a trigger character restarts below.
                close(&mut s);
            } else {
                let prefix = buf.slice(ws..caret).into_owned();
                if prefix != c.prefix && !c.items.is_empty() {
                    c.refilter(&prefix);
                    need_resolve = c.visible();
                    if c.incomplete && changed {
                        c.due = Some((Instant::now() + DEBOUNCE, None));
                        wb.timers.request(cx, DEBOUNCE, TIMER_COMPLETION);
                    }
                } else if prefix != c.prefix {
                    c.prefix = prefix;
                }
            }
        }
    }
    if changed
        && s.completion.is_none()
        && let Some(t) = typed
        && has_provider(&s, doc)
    {
        let last = t.chars().last().unwrap_or(' ');
        let trig = trigger_chars(&s, doc);
        let quick = wb.settings.value("editor.quickSuggestions").as_bool() != Some(false);
        let epoch = s.next_epoch();
        // Auto-closing pairs insert two characters: the typed one comes first.
        let is_trig = |x: &String| t.starts_with(x.as_str()) || t.ends_with(x.as_str());
        if trig.iter().any(is_trig) {
            let mut c = Session::new(doc, epoch, caret);
            let ch = trig.iter().find(|x| is_trig(x)).cloned();
            c.due = Some((Instant::now(), ch));
            s.completion = Some(c);
            drop(s);
            request_now(wb);
            return;
        } else if is_ident(last) && quick {
            let mut c = Session::new(doc, epoch, word_start(buf, caret));
            c.prefix = buf.slice(c.word_start..caret).into_owned();
            c.due = Some((Instant::now() + DEBOUNCE, None));
            s.completion = Some(c);
            wb.timers.request(cx, DEBOUNCE, TIMER_COMPLETION);
        }
    }
    drop(s);
    if need_resolve {
        resolve_selected(wb);
    }
}

/// ctrl+space.
pub fn trigger(wb: &mut Workbench) {
    let Some((doc, caret)) = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head)) else { return };
    let rc = super::rc(wb);
    {
        let mut s = rc.borrow_mut();
        if !s.docs.contains_key(&doc) || !has_provider(&s, doc) {
            drop(s);
            super::no_provider(wb, "completion");
            return;
        }
        if s.completion.as_ref().is_some_and(|c| c.visible()) {
            return;
        }
        close(&mut s);
        let Some(d) = wb.docs.get(doc) else { return };
        let ws = word_start(&d.buffer, caret);
        let epoch = s.next_epoch();
        let mut c = Session::new(doc, epoch, ws);
        c.prefix = d.buffer.slice(ws..caret).into_owned();
        c.due = Some((Instant::now(), None));
        s.completion = Some(c);
    }
    request_now(wb);
}

fn request_now(wb: &mut Workbench) {
    let Some((doc, caret)) = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head)) else { return };
    let rc = super::rc(wb);
    let mut s = rc.borrow_mut();
    let Some(t) = s.docs.get(&doc) else { return };
    let (uri, version) = (t.uri.clone(), t.version);
    let Some(d) = wb.docs.get(doc) else { return };
    let (l, ch) = d.buffer.offset_to_lsp(caret);
    let Some(c) = s.completion.as_mut() else { return };
    if c.doc != doc {
        return;
    }
    let trig = c.due.take().and_then(|(_, t)| t);
    let kind = if trig.is_some() { 2 } else if c.incomplete { 3 } else { 1 };
    let (epoch, ws) = (c.epoch, c.word_start);
    c.req_caret = caret;
    c.req_pos = (l, ch);
    c.req_version = version;
    c.compatible = true;
    let Some(client) = s.client_for_doc(doc) else { return };
    let id = client.completion_with_context(&uri, Position::new(l, ch), Some(kind), trig.as_deref());
    s.pending.insert(id, Pending::Completion { doc, version, word_start: ws, caret, epoch });
    if let Some(c) = s.completion.as_mut() {
        c.pending = Some(id);
    }
}

pub fn run_due(wb: &mut Workbench, cx: &mut Cx, now: Instant) -> bool {
    let (due, accept) = {
        let s = wb.lsp.0.borrow();
        match &s.completion {
            Some(c) => (c.due.as_ref().is_some_and(|(t, _)| *t <= now), c.accept_pending.filter(|(_, t)| *t <= now).map(|(i, _)| i)),
            None => (false, None),
        }
    };
    if due {
        request_now(wb);
    }
    if let Some(i) = accept {
        accept_index(wb, cx, i, true);
    }
    due || accept.is_some()
}

pub fn on_response(wb: &mut Workbench, cx: &mut Cx, p: Pending, result: Value) {
    let rc = super::rc(wb);
    match p {
        Pending::Completion { doc, version, epoch, .. } => {
            let mut s = rc.borrow_mut();
            let cur_version = s.docs.get(&doc).map(|t| t.version);
            let Some(c) = s.completion.as_mut() else { return };
            if c.epoch != epoch || c.doc != doc {
                return;
            }
            c.pending = None;
            if cur_version != Some(version) && !c.compatible {
                s.log_line(format!("completion: stale response for version {version} ignored"));
                if s.completion.as_ref().is_some_and(|c| c.items.is_empty()) {
                    s.completion = None;
                }
                return;
            }
            let resp: Option<CompletionResponse> = serde_json::from_value(result).ok().flatten();
            let (items, incomplete) = resp.map(completion_items).unwrap_or_default();
            let Some(d) = wb.docs.get(doc) else { return };
            let caret = wb.active_view().map(|v| v.sels.primary().head).unwrap_or(0);
            let Some(c) = s.completion.as_mut() else { return };
            let prefix = if caret >= c.word_start { d.buffer.slice(c.word_start..caret).into_owned() } else { String::new() };
            c.resolved = vec![false; items.len()];
            c.items = items;
            c.incomplete = incomplete;
            c.prefix = String::new();
            c.refilter(&prefix);
            c.open = true;
            let show = c.visible();
            if c.items.is_empty() {
                s.completion = None;
                return;
            }
            drop(s);
            if show {
                wb.show_overlay(Box::new(CompletionOverlay { lsp: rc.clone(), epoch }));
                resolve_selected(wb);
            }
            cx.request_redraw();
        }
        Pending::CompletionResolve { epoch, index } => {
            let late = rc.borrow_mut().late_resolve.take_if(|l| l.epoch == epoch);
            if let Some(l) = late {
                // Accepted before the resolve landed: the auto-import edits are positions in
                // the pre-accept text. Map them through the accept and apply them only if
                // nothing else changed since (otherwise drop them).
                if let Ok(item) = serde_json::from_value::<CompletionItem>(result)
                    && let Some(extra) = item.additional_text_edits.filter(|e| !e.is_empty())
                {
                    let before = ferrum_text::Buffer::from_str(&l.before.to_string());
                    let mapped: Vec<(Range<usize>, String)> = extra
                        .iter()
                        .map(|e| {
                            let a = before.lsp_to_offset(e.range.start.line, e.range.start.character);
                            let z = before.lsp_to_offset(e.range.end.line, e.range.end.character);
                            let (a, z) = (a.min(z), a.max(z));
                            let na = ferrum_text::map_offset(a, &l.accept, ferrum_text::Bias::Left);
                            let nz = ferrum_text::map_offset(z, &l.accept, ferrum_text::Bias::Left).max(na);
                            (na..nz, e.new_text.clone())
                        })
                        .collect();
                    if let Err(e) = wb.with_edit_context(completion_ctx(), |wb| {
                        wb.apply_edits(l.doc, &mapped, crate::docs::bus::EditOrigin::Lsp, Some(l.after), crate::workbench::UndoGroup::Separate)
                    }) {
                        rc.borrow_mut().log_line(format!("completion: late additionalTextEdits dropped ({e})"));
                    }
                }
                return;
            }
            let accept = {
                let mut s = rc.borrow_mut();
                let Some(c) = s.completion.as_mut() else { return };
                if c.epoch != epoch {
                    return;
                }
                if let Ok(item) = serde_json::from_value::<CompletionItem>(result)
                    && let Some(old) = c.items.get_mut(index)
                {
                    if item.documentation.is_some() {
                        old.documentation = item.documentation;
                    }
                    if item.detail.is_some() {
                        old.detail = item.detail;
                    }
                    if item.additional_text_edits.is_some() {
                        old.additional_text_edits = item.additional_text_edits;
                    }
                    if item.command.is_some() {
                        old.command = item.command;
                    }
                    if item.text_edit.is_some() {
                        old.text_edit = item.text_edit;
                    }
                }
                if let Some(r) = c.resolved.get_mut(index) {
                    *r = true;
                }
                c.resolving = None;
                c.docs_cache = None;
                c.accept_pending.filter(|(i, _)| *i == index).map(|(i, _)| i)
            };
            if let Some(i) = accept {
                accept_index(wb, cx, i, true);
            }
            cx.request_redraw();
        }
        _ => {}
    }
}

fn resolve_selected(wb: &mut Workbench) {
    let rc = super::rc(wb);
    let mut s = rc.borrow_mut();
    let Some(c) = s.completion.as_ref() else { return };
    let Some((idx, item)) = c.selected_item() else { return };
    if c.choice.is_some() || c.resolved.get(idx).copied().unwrap_or(true) || c.resolving == Some(idx) {
        return;
    }
    let doc = c.doc;
    let epoch = c.epoch;
    let supports = s
        .caps_for_doc(doc)
        .and_then(|cp| cp.completion_provider.as_ref().and_then(|p| p.resolve_provider))
        .unwrap_or(false);
    if !supports {
        return;
    }
    let item = item.clone();
    let Some(client) = s.client_for_doc(doc) else { return };
    let id = client.completion_resolve(&item);
    s.pending.insert(id, Pending::CompletionResolve { epoch, index: idx });
    if let Some(c) = s.completion.as_mut() {
        c.resolving = Some(idx);
    }
}

/// Re-indent continuation lines of inserted text to the current line's indentation.
fn adjust_indent(text: &str, indent: &str) -> String {
    if indent.is_empty() || !text.contains('\n') {
        return text.to_string();
    }
    text.replace('\n', &format!("\n{indent}"))
}

/// Accept the `filtered[sel]` item (`force`: do not wait for a pending resolve).
pub fn accept_index(wb: &mut Workbench, cx: &mut Cx, sel: usize, force: bool) {
    let rc = super::rc(wb);
    let out_late: Option<(u64, DocId)>;
    let (doc, item, ws, req_pos, req_caret, choice) = {
        let mut s = rc.borrow_mut();
        let Some(c) = s.completion.as_mut() else { return };
        let Some(r) = c.filtered.get(sel) else { return };
        let index = r.index;
        let _ = force;
        // A resolve still in flight: accept now, apply its additionalTextEdits when it lands.
        let late = (c.resolving == Some(index)).then_some((c.epoch, c.doc));
        let out = (c.doc, c.items[index].clone(), c.word_start, c.req_pos, c.req_caret, c.choice.clone());
        let resolve_id = s.pending.iter().find(|(_, p)| matches!(p, Pending::CompletionResolve { epoch, index: i } if Some(*epoch) == late.map(|l| l.0) && *i == index)).map(|(id, _)| *id);
        if let Some(c) = s.completion.take()
            && let Some(id) = c.pending
        {
            s.pending.remove(&id);
        }
        let late = late.filter(|_| resolve_id.is_some());
        out_late = late;
        out
    };
    if wb.active_doc_id() != Some(doc) {
        return;
    }
    let Some(caret) = wb.active_view().map(|v| v.sels.primary().head) else { return };
    let Some(d) = wb.docs.get(doc) else { return };
    let buf = &d.buffer;
    // Snippet choice: replace the placeholder text.
    if let Some(r) = choice {
        let edit = vec![(r.clone(), item.label.clone())];
        apply_edit(wb, doc, edit, r.start + item.label.len(), None);
        return;
    }
    let (start_pos, end_pos, mut text) = match &item.text_edit {
        Some(CompletionTextEdit::Edit(te)) => (Some(te.range.start), Some(te.range.end), te.new_text.clone()),
        Some(CompletionTextEdit::InsertAndReplace(ir)) => (Some(ir.insert.start), Some(ir.insert.end), ir.new_text.clone()),
        None => (None, None, item.insert_text.clone().unwrap_or_else(|| item.label.clone())),
    };
    let a = start_pos.map(|p| buf.lsp_to_offset(p.line, p.character)).unwrap_or(ws);
    let b = match end_pos {
        Some(p) if (p.line, p.character) == req_pos => caret,
        Some(p) => {
            let e = buf.lsp_to_offset(p.line, p.character);
            if e >= req_caret { e + caret.saturating_sub(req_caret) } else { e }
        }
        None => caret,
    }
    .max(a)
    .min(buf.len_bytes());
    let row = buf.row_of(a);
    let indent = buf.indent_of_line(row);
    text = adjust_indent(&text, &indent);
    let is_snippet = item.insert_text_format == Some(InsertTextFormat::SNIPPET);
    let snip = if is_snippet {
        let vars = snippet::SnippetVars {
            file_path: d.path().map(|p| p.to_path_buf()),
            current_line: Some(buf.line(row).into_owned()),
            current_word: Some(buf.slice(a..b).into_owned()),
            line_index: Some(row),
            selected_text: Some(String::new()),
            ..Default::default()
        };
        let sn = snippet::parse_snippet(&text, &vars);
        text = sn.text.clone();
        Some(sn)
    } else {
        None
    };
    let mut edits: Vec<(Range<usize>, String)> = vec![(a..b, text.clone())];
    let mut delta_before: isize = 0;
    for e in item.additional_text_edits.iter().flatten() {
        let x = buf.lsp_to_offset(e.range.start.line, e.range.start.character);
        let y = buf.lsp_to_offset(e.range.end.line, e.range.end.character);
        let (x, y) = (x.min(y), x.max(y));
        if y <= a {
            delta_before += e.new_text.replace("\r\n", "\n").len() as isize - (y - x) as isize;
        }
        edits.push((x..y, e.new_text.clone()));
    }
    if buf.validate_edits(&edits).is_err() {
        edits.truncate(1);
        delta_before = 0;
    }
    let start_new = (a as isize + delta_before).max(0) as usize;
    let caret_new = start_new + text.len();
    let before = buf.rope().clone();
    let applied = apply_edit(wb, doc, edits, caret_new, None);
    if let (Some((epoch, d)), Some(accept)) = (out_late, applied) {
        let after = wb.docs.get(d).map(|x| x.buffer.version()).unwrap_or(0);
        rc.borrow_mut().late_resolve = Some(super::state::LateResolve { epoch, doc: d, after, before, accept });
    }
    if let Some(sn) = snip {
        super::snippet::start(wb, cx, doc, start_new, &sn);
    }
    if let Some(cmd) = item.command {
        super::edits::execute_command(wb, cx, doc, &cmd);
    }
}

/// Completion edits (the accepted item and its additional edits) are the language server's.
fn completion_ctx() -> ferrum_text::oplog::EditContext {
    ferrum_text::oplog::EditContext::new(
        ferrum_text::oplog::Author::Tool(ferrum_text::oplog::ToolKind::LspCompletion),
        ferrum_text::oplog::GroupId::fresh(),
    )
}

/// Apply `edits` to `doc` as one undo step (through the workbench edit path) and put the
/// caret at `caret` (new coords).
fn apply_edit(wb: &mut Workbench, doc: DocId, edits: Vec<(Range<usize>, String)>, caret: usize, _sel: Option<Selection>) -> Option<Vec<ferrum_text::TextEdit>> {
    let tes = match wb.with_edit_context(completion_ctx(), |wb| {
        wb.apply_edits(doc, &edits, crate::docs::bus::EditOrigin::Lsp, None, crate::workbench::UndoGroup::Separate)
    }) {
        Ok(t) => t,
        Err(e) => {
            log::warn!("completion edit rejected: {e}");
            return None;
        }
    };
    let m = wb.m;
    if let Some(g) = wb.groups.get_mut(wb.active_group)
        && let Some(v) = g.active_view_mut()
        && v.doc == doc
        && let Some(d) = wb.docs.get(doc)
    {
        let caret = d.buffer.clip_offset(caret.min(d.buffer.len_bytes()));
        v.sels.set_single(Selection::cursor(caret));
        v.reveal(d, &m, false);
    }
    Some(tes)
}

/// Open a choice list for a snippet placeholder.
pub fn show_choices(wb: &mut Workbench, doc: DocId, range: Range<usize>, choices: &[String]) {
    let rc = super::rc(wb);
    let epoch = {
        let mut s = rc.borrow_mut();
        close(&mut s);
        let epoch = s.next_epoch();
        let mut c = Session::new(doc, epoch, range.start);
        c.items = choices
            .iter()
            .map(|t| CompletionItem { label: t.clone(), kind: Some(ferrum_lsp::lsp_types::CompletionItemKind::VALUE), ..Default::default() })
            .collect();
        c.resolved = vec![true; c.items.len()];
        c.filtered = (0..c.items.len()).map(|i| RankedCompletion { index: i, score: 0, match_positions: vec![] }).collect();
        c.choice = Some(range);
        c.open = true;
        c.prefix = String::from("\u{0}");
        s.completion = Some(c);
        epoch
    };
    wb.show_overlay(Box::new(CompletionOverlay { lsp: rc, epoch }));
}

pub fn dump(s: &LspState) -> Value {
    match &s.completion {
        None => Value::Null,
        Some(c) => json!({
            "visible": c.visible(),
            "pending": c.pending.is_some() || c.due.is_some(),
            "prefix": c.prefix,
            "incomplete": c.incomplete,
            "items": c.filtered.iter().take(30).map(|r| c.items[r.index].label.clone()).collect::<Vec<_>>(),
            "count": c.filtered.len(),
            "selected": c.selected_item().map(|(_, i)| i.label.clone()),
        }),
    }
}

// ---------------------------------------------------------------------------- mouse

pub fn mouse_event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let rc = super::rc(wb);
    let (rect, list, row_h, top, n) = {
        let s = rc.borrow();
        let Some(c) = s.completion.as_ref().filter(|c| c.visible()) else { return false };
        (c.rect, c.list_rect, c.row_h, c.top, c.filtered.len())
    };
    match ev {
        Event::MouseDown { button: MouseButton::Left, pos, .. } if rect.contains(*pos) => {
            if list.contains(*pos) {
                let i = top + ((pos.y - list.y - 1.0) / row_h).floor().max(0.0) as usize;
                if i < n {
                    if let Some(c) = rc.borrow_mut().completion.as_mut() {
                        c.selected = i;
                    }
                    accept_index(wb, cx, i, false);
                }
            }
            cx.request_redraw();
            true
        }
        Event::MouseDown { .. } => {
            close_widget(wb);
            false
        }
        Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
            if let Some(c) = rc.borrow_mut().completion.as_mut() {
                let rows = ((delta.y.abs() / row_h).round() as usize).max(1);
                c.top = if delta.y > 0.0 { (c.top + rows).min(n.saturating_sub(MAX_ROWS)) } else { c.top.saturating_sub(rows) };
            }
            cx.request_redraw();
            true
        }
        Event::MouseMove { pos, .. } if rect.contains(*pos) => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------- overlay

pub struct CompletionOverlay {
    pub lsp: Rc<RefCell<LspState>>,
    pub epoch: u64,
}

fn suggest_colors(th: &UiTheme) -> (Color, Color, Color, Color, Color) {
    let bg = th.get("editorSuggestWidget.background", th.widget_bg);
    let border = th.get("editorSuggestWidget.border", th.widget_border);
    let fg = th.get("editorSuggestWidget.foreground", th.editor_fg);
    let sel = th.get("editorSuggestWidget.selectedBackground", th.list_active_bg);
    let hl = th.get("editorSuggestWidget.highlightForeground", th.list_highlight_fg);
    (bg, border, fg, sel, hl)
}

fn detail_of(it: &CompletionItem) -> String {
    let mut s = String::new();
    if let Some(ld) = &it.label_details {
        if let Some(d) = &ld.description {
            s = d.clone();
        } else if let Some(d) = &ld.detail {
            s = d.trim().to_string();
        }
    }
    if s.is_empty()
        && let Some(d) = &it.detail
    {
        s = d.lines().next().unwrap_or("").to_string();
    }
    s
}

impl CompletionOverlay {
    fn list_width(&self, c: &Session, cx: &mut Cx, m: &Metrics) -> f32 {
        let mut w: f32 = m.px(300.0);
        for r in c.filtered.iter().skip(c.top).take(MAX_ROWS) {
            let it = &c.items[r.index];
            let lw = cx.text().shape(&it.label, FontId::MONO, m.editor_font, Color::WHITE).width();
            let dw = cx.text().shape(&detail_of(it), FontId::UI, m.ui_small, Color::WHITE).width().min(m.px(220.0));
            w = w.max(lw + dw + m.px(60.0));
        }
        w.min(m.px(560.0))
    }

    fn docs_layout(&self, c: &mut Session, cx: &mut Cx, th: &UiTheme, m: &Metrics) -> Option<Laid> {
        let (idx, it) = c.selected_item()?;
        if let Some((i, l)) = &c.docs_cache
            && *i == idx
        {
            return Some(l.clone());
        }
        let mut blocks = Vec::new();
        if let Some(d) = &it.detail
            && !d.trim().is_empty()
        {
            blocks.push(markdown::Block::Code { lang: String::new(), text: d.trim().to_string() });
        }
        if let Some(doc) = &it.documentation {
            let r = ferrum_lsp::markup::documentation_text(doc);
            if !r.is_empty() {
                if !blocks.is_empty() {
                    blocks.push(markdown::Block::Rule);
                }
                blocks.extend(if r.is_markdown { markdown::parse(&r.value) } else { markdown::plain(&r.value) });
            }
        }
        if blocks.is_empty() {
            return None;
        }
        let fg = th.get("editorHoverWidget.foreground", th.editor_fg);
        let st = markdown::Style { th, m, fg, default_lang: Some("rust") };
        let laid = markdown::layout(cx, &blocks, &st, m.px(340.0));
        c.docs_cache = Some((idx, laid.clone()));
        Some(laid)
    }
}

impl EditorOverlay for CompletionOverlay {
    fn doc(&self) -> DocId {
        self.lsp.try_borrow().ok().and_then(|s| s.completion.as_ref().map(|c| c.doc)).unwrap_or(DocId::MAX)
    }
    fn anchor(&self) -> usize {
        self.lsp.try_borrow().ok().and_then(|s| s.completion.as_ref().map(|c| c.word_start)).unwrap_or(0)
    }
    fn is_closed(&self) -> bool {
        self.lsp.try_borrow().map(|s| !s.completion.as_ref().is_some_and(|c| c.epoch == self.epoch)).unwrap_or(false)
    }
    fn context_keys(&self, keys: &mut ContextKeys) {
        if let Ok(s) = self.lsp.try_borrow() {
            keys.set("suggestWidgetVisible", s.completion.as_ref().is_some_and(|c| c.visible()));
        }
    }

    fn size(&self, cx: &mut Cx, th: &UiTheme, m: &Metrics) -> Size {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return Size::ZERO };
        let Some(c) = s.completion.as_mut() else { return Size::ZERO };
        if !c.visible() {
            return Size::ZERO;
        }
        c.row_h = (m.editor_line_h).max(m.px(22.0));
        let rows = c.filtered.len().min(MAX_ROWS);
        let list_w = self.list_width(c, cx, m);
        let list_h = rows as f32 * c.row_h + 2.0;
        let docs = self.docs_layout(c, cx, th, m);
        let (dw, dh) = match &docs {
            Some(l) => (l.width + m.px(20.0), (l.height + m.px(16.0)).min(m.px(420.0))),
            None => (0.0, 0.0),
        };
        Size::new(list_w + if dw > 0.0 { dw + m.px(2.0) } else { 0.0 }, list_h.max(dh))
    }

    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, th: &UiTheme, m: &Metrics) {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return };
        let dark = th.dark;
        let Some(c) = s.completion.as_mut() else { return };
        if !c.visible() || rect.w <= 0.0 {
            c.rect = Rect::ZERO;
            return;
        }
        let (bg, border, fg, sel_bg, hl) = suggest_colors(th);
        let rows = c.filtered.len().min(MAX_ROWS);
        let list_w = self.list_width(c, cx, m);
        let list = Rect::new(rect.x, rect.y, list_w, rows as f32 * c.row_h + 2.0);
        c.rect = rect;
        c.list_rect = list;
        crate::view_kit::popup_box(scene, th, m, list, m.px(markdown::WIDGET_RADIUS), bg, border, 1);
        scene.push_clip(list.inset(1.0));
        let icon_s = m.px(16.0);
        for (k, r) in c.filtered.iter().enumerate().skip(c.top).take(MAX_ROWS) {
            let it = &c.items[r.index];
            let y = list.y + 1.0 + (k - c.top) as f32 * c.row_h;
            let row = Rect::new(list.x + 1.0, y, list.w - 2.0, c.row_h);
            let selected = k == c.selected;
            if selected {
                scene.fill_rounded(row.inset_xy(m.px(3.0), 0.0), m.px(6.0), sel_bg);
            }
            let glyph = symbols::completion_glyph(it.kind.map(kind_num).unwrap_or(1));
            let gc = symbols::glyph_color(glyph, dark, fg);
            symbols::draw_symbol(scene, glyph, Rect::new(row.x + m.px(6.0), y + (c.row_h - icon_s) * 0.5, icon_s, icon_s), gc);
            // Label with fuzzy-match highlights (char indices -> byte ranges).
            let label = &it.label;
            let deprecated = it.deprecated == Some(true)
                || it.tags.as_ref().is_some_and(|t| t.contains(&ferrum_lsp::lsp_types::CompletionItemTag::DEPRECATED));
            let base = TextStyle { strikethrough: deprecated, ..TextStyle::color(if selected { th.get("editorSuggestWidget.selectedForeground", fg) } else { fg }) };
            let mut runs: Vec<(Range<usize>, TextStyle)> = Vec::new();
            let mut pos = 0usize;
            for (ci, (bi, ch)) in label.char_indices().enumerate() {
                if r.match_positions.contains(&ci) {
                    if bi > pos {
                        runs.push((pos..bi, base));
                    }
                    runs.push((bi..bi + ch.len_utf8(), TextStyle { color: hl, bold: true, ..base }));
                    pos = bi + ch.len_utf8();
                }
            }
            if pos < label.len() {
                runs.push((pos..label.len(), base));
            }
            let ll = cx.text().shape_line(label, FontId::MONO, m.editor_font, &runs);
            let lx = row.x + m.px(28.0);
            scene.draw_text_line(&ll, Point::new(lx, y), c.row_h);
            // label details (signature tail) right after the label, detail right-aligned
            let mut used = lx + ll.width();
            if let Some(ld) = it.label_details.as_ref().and_then(|d| d.detail.as_ref()) {
                let dl = cx.text().shape(ld, FontId::MONO, m.editor_font, th.desc_fg);
                scene.draw_text_line(&dl, Point::new(used, y), c.row_h);
                used += dl.width();
            }
            let det = detail_of(it);
            if !det.is_empty() {
                let dl = cx.text().shape(&det, FontId::UI, m.ui_small, th.desc_fg);
                let right = row.right() - m.px(8.0);
                let avail = right - used - m.px(16.0);
                if avail > m.px(24.0) {
                    let x = (right - dl.width()).max(used + m.px(16.0));
                    scene.push_clip(Rect::new(used + m.px(16.0), y, avail, c.row_h));
                    scene.draw_text_line(&dl, Point::new(x, y), c.row_h);
                    scene.pop_clip();
                }
            }
        }
        scene.pop_clip();
        // Scrollbar.
        let n = c.filtered.len();
        if n > MAX_ROWS {
            let track_h = list.h - 2.0;
            let th_h = (track_h * MAX_ROWS as f32 / n as f32).max(m.px(16.0));
            let ty = list.y + 1.0 + (track_h - th_h) * c.top as f32 / (n - MAX_ROWS) as f32;
            scene.fill_rounded(Rect::new(list.right() - m.px(6.0), ty, m.px(4.0), th_h), m.px(2.0), th.slider);
        }
        // Details panel.
        if let Some(laid) = self.docs_layout(c, cx, th, m) {
            let dw = laid.width + m.px(20.0);
            let dh = (laid.height + m.px(16.0)).min(m.px(420.0)).max(list.h.min(laid.height + m.px(16.0)));
            let dr = Rect::new(list.right() + m.px(2.0), rect.y, dw, dh);
            markdown::frame(scene, dr, th);
            markdown::paint(scene, &laid, Point::new(dr.x + m.px(10.0), dr.y + m.px(8.0)), 0.0, dr.inset(1.0));
        }
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        let visible = self.lsp.borrow().completion.as_ref().is_some_and(|c| c.visible() && c.epoch == self.epoch);
        let (key, mods, text) = match ev {
            Event::KeyDown { key, mods, text, .. } => (Some(*key), *mods, text.clone()),
            Event::TextInput(t) => (None, ferrum_gfx::Modifiers::NONE, Some(t.clone())),
            _ => return false,
        };
        if !visible {
            if key == Some(Key::Escape) {
                close_widget(wb);
            }
            return false;
        }
        let plain = !mods.ctrl && !mods.alt && !mods.meta;
        match key {
            Some(Key::Down) if plain && !mods.shift => self.mv(wb, 1),
            Some(Key::Up) if plain && !mods.shift => self.mv(wb, -1),
            Some(Key::PageDown) if plain => self.mv(wb, MAX_ROWS as i32 - 1),
            Some(Key::PageUp) if plain => self.mv(wb, -(MAX_ROWS as i32 - 1)),
            Some(Key::Enter) | Some(Key::Tab) if plain && !mods.shift => {
                let sel = self.lsp.borrow().completion.as_ref().map(|c| c.selected).unwrap_or(0);
                accept_index(wb, cx, sel, false);
                true
            }
            Some(Key::Escape) => {
                close_widget(wb);
                true
            }
            _ => {
                // Commit characters accept the item, then the character is typed.
                if let Some(t) = text.filter(|t| t.chars().count() == 1) {
                    let commit = {
                        let s = self.lsp.borrow();
                        s.completion.as_ref().and_then(|c| c.selected_item().map(|(_, it)| (c.selected, it.commit_characters.clone())))
                    };
                    if let Some((sel, Some(chars))) = commit
                        && chars.contains(&t)
                    {
                        accept_index(wb, cx, sel, true);
                    }
                }
                false
            }
        }
    }
}

impl CompletionOverlay {
    fn mv(&mut self, wb: &mut Workbench, d: i32) -> bool {
        if let Some(c) = self.lsp.borrow_mut().completion.as_mut() {
            c.move_sel(d);
        }
        resolve_selected(wb);
        true
    }
}

fn kind_num(k: ferrum_lsp::lsp_types::CompletionItemKind) -> u32 {
    serde_json::to_value(k).ok().and_then(|v| v.as_u64()).unwrap_or(1) as u32
}
