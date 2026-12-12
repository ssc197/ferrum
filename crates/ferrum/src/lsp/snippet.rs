//! Snippet sessions: tabstops / placeholders / choices from an accepted completion.
//! Mirrors are selected together as multiple cursors, so typing edits them in sync.
//! tab / shift+tab move between stops, esc (or leaving the placeholders) ends it.

use super::state::LspState;
use crate::docs::{DocId, Document};
use crate::editor::ext::{InlineDecoration, InlineStyle};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_lsp::snippet::Snippet;
use ferrum_text::{Selection, SelectionSet, TextEdit};
use serde_json::{Value, json};
use std::ops::Range;

#[derive(Clone, Debug)]
pub struct Stop {
    pub index: u32,
    pub ranges: Vec<Range<usize>>,
    pub choices: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct SnippetSession {
    pub doc: DocId,
    pub stops: Vec<Stop>,
    pub active: usize,
}

impl SnippetSession {
    pub fn has_next(&self) -> bool {
        self.active + 1 < self.stops.len()
    }
    pub fn has_prev(&self) -> bool {
        self.active > 0
    }
}

/// Begin a session for `sn` inserted at byte `base` of `doc`.
pub fn start(wb: &mut Workbench, _cx: &mut Cx, doc: DocId, base: usize, sn: &Snippet) {
    let stops: Vec<Stop> = sn
        .tabstops
        .iter()
        .map(|t| Stop {
            index: t.index,
            ranges: t.ranges.iter().map(|r| base + r.start..base + r.end).collect(),
            choices: t.choices.clone(),
        })
        .collect();
    if stops.is_empty() {
        return;
    }
    if stops.len() == 1 && stops[0].index == 0 {
        let off = stops[0].ranges.first().map(|r| r.start).unwrap_or(base);
        wb.with_active(|v, _, _| v.sels.set_single(Selection::cursor(off)));
        return;
    }
    wb.lsp.0.borrow_mut().snippet = Some(SnippetSession { doc, stops, active: 0 });
    select(wb, 0);
}

fn select(wb: &mut Workbench, i: usize) {
    let (doc, stop, last) = {
        let mut s = wb.lsp.0.borrow_mut();
        let Some(sn) = s.snippet.as_mut() else { return };
        let Some(stop) = sn.stops.get(i).cloned() else { return };
        sn.active = i;
        (sn.doc, stop, i + 1 == sn.stops.len())
    };
    if wb.active_doc_id() != Some(doc) {
        leave(wb);
        return;
    }
    let sels: Vec<Selection> = stop.ranges.iter().map(|r| Selection::new(r.start, r.end)).collect();
    if sels.is_empty() {
        return;
    }
    wb.with_active(|v, d, m| {
        v.sels = SelectionSet::from_vec(sels, 0);
        v.sels.clip(&d.buffer);
        v.reveal(d, m, false);
    });
    if last && stop.index == 0 {
        leave(wb);
        return;
    }
    if !stop.choices.is_empty()
        && let Some(r) = stop.ranges.first()
    {
        super::completion::show_choices(wb, doc, r.clone(), &stop.choices);
    }
}

pub fn next(wb: &mut Workbench) {
    let i = wb.lsp.0.borrow().snippet.as_ref().map(|s| s.active + 1);
    if let Some(i) = i {
        super::completion::close_widget(wb);
        select(wb, i);
    }
}

pub fn prev(wb: &mut Workbench) {
    let i = wb.lsp.0.borrow().snippet.as_ref().and_then(|s| s.active.checked_sub(1));
    if let Some(i) = i {
        super::completion::close_widget(wb);
        select(wb, i);
    }
}

pub fn leave(wb: &mut Workbench) {
    wb.lsp.0.borrow_mut().snippet = None;
}

pub fn on_change(s: &mut LspState, doc: DocId, edits: &[TextEdit]) {
    let Some(sn) = s.snippet.as_mut() else { return };
    if sn.doc != doc {
        return;
    }
    for st in sn.stops.iter_mut() {
        for r in st.ranges.iter_mut() {
            *r = super::sync::map_range(r, edits);
        }
    }
}

/// End the session once the caret leaves every placeholder.
pub fn after_input(wb: &mut Workbench) {
    let active = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head));
    let mut s = wb.lsp.0.borrow_mut();
    let Some(sn) = s.snippet.as_ref() else { return };
    let inside = match active {
        Some((d, head)) if d == sn.doc => sn.stops.iter().any(|st| st.ranges.iter().any(|r| r.start <= head && head <= r.end)),
        _ => false,
    };
    if !inside {
        s.snippet = None;
    }
}

pub fn inline(s: &LspState, doc: &Document, range: &Range<usize>, out: &mut Vec<InlineDecoration>) {
    let Some(sn) = s.snippet.as_ref() else { return };
    if sn.doc != doc.id {
        return;
    }
    for (i, st) in sn.stops.iter().enumerate() {
        if st.index == 0 || i == sn.active {
            continue;
        }
        for r in &st.ranges {
            if r.end < range.start || r.start > range.end {
                continue;
            }
            if r.is_empty() {
                let e = doc.buffer.clip_offset_forward(r.start + 1).min(doc.buffer.len_bytes());
                if e > r.start {
                    out.push(InlineDecoration { range: r.start..e, style: InlineStyle::Border(s.colors.snippet_bg.with_alpha(0.9)) });
                }
            } else {
                out.push(InlineDecoration { range: r.clone(), style: InlineStyle::Background(s.colors.snippet_bg) });
            }
        }
    }
}

pub fn dump(s: &LspState) -> Value {
    match &s.snippet {
        None => Value::Null,
        Some(sn) => json!({
            "active": sn.active,
            "stops": sn.stops.iter().map(|st| json!({"index": st.index, "ranges": st.ranges.iter().map(|r| [r.start, r.end]).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        }),
    }
}
