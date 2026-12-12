//! Document sync (a `DocSubscriber` on the workbench event bus): incremental `didChange`
//! from the `TextEdit`s, `didSave`, `didClose`, close/reopen on rename; plus the editor
//! extension (decorations, wake hook).

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::state::{ChangeInfo, LspState};
use crate::docs::bus::{DocChange, DocEvent, DocSubscriber, EditOrigin};
use crate::docs::{DocId, DocStore, Document};
use crate::editor::ext::{EditorExtension, GutterDecoration, InlineDecoration, OverviewMark};
use crate::keymap::ContextKeys;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_lsp::client::range_change;
use ferrum_lsp::lsp_types::{Position, Range};
use ferrum_text::{Bias, TextEdit, map_offset};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

pub struct LspExtension {
    pub lsp: Rc<RefCell<LspState>>,
}

/// Map a byte range through sequential edits (grows with insertions at its end).
pub fn map_range(r: &std::ops::Range<usize>, edits: &[TextEdit]) -> std::ops::Range<usize> {
    let a = map_offset(r.start, edits, Bias::Left);
    let b = map_offset(r.end, edits, Bias::Right).max(a);
    a..b
}

pub fn on_change(s: &mut LspState, doc: &Document, ch: &DocChange) {
    let edits = &ch.edits[..];
    let Some(t) = s.docs.get_mut(&doc.id) else {
        s.reconcile_needed = true;
        return;
    };
    if ch.version <= t.synced {
        // Already contained in the text the server got with didOpen (late delivery).
        return;
    }
    t.synced = ch.version;
    if edits.is_empty() {
        // A new buffer version with the same text (`Workbench::notify_version`): the
        // server's copy already matches it; no didChange.
        return;
    }
    t.version += 1;
    let changes: Vec<_> = edits
        .iter()
        .map(|e| {
            range_change(
                Range::new(
                    Position::new(e.start_lsp.0, e.start_lsp.1),
                    Position::new(e.old_end_lsp.0, e.old_end_lsp.1),
                ),
                e.new_text.clone(),
            )
        })
        .collect();
    let (uri, version) = (t.uri.clone(), t.version);
    for d in t.diags.iter_mut() {
        let a = map_offset(d.range.start, edits, Bias::Left);
        let b = map_offset(d.range.end, edits, Bias::Left).max(a);
        d.range = a..b;
    }
    if let Some(m) = s.manager.as_ref() {
        m.did_change(&uri, version, changes, || doc.buffer.text());
    }
    // Typing info for completion / signature help triggers (only the user types).
    let all_insert = edits.iter().all(|e| e.start_byte == e.old_end_byte);
    let same_text = edits.windows(2).all(|w| w[0].new_text == w[1].new_text);
    let typed = match edits.last() {
        Some(e) if ch.origin == EditOrigin::User && all_insert && same_text && !e.new_text.is_empty() && e.new_text.len() <= 8 => {
            Some(e.new_text.clone())
        }
        _ => None,
    };
    s.change = ChangeInfo { doc: Some(doc.id), other: typed.is_none(), typed };
    super::completion::on_change(s, doc.id, edits);
    super::snippet::on_change(s, doc.id, edits);
    if let Some((d, r)) = &s.link
        && *d == doc.id
    {
        let _ = r;
        s.link = None;
    }
    s.problems_version += 1;
}

/// The bus subscriber keeping every server's copy of every open document in sync.
pub struct LspSync {
    pub lsp: Rc<RefCell<LspState>>,
}

fn on_saved(s: &LspState, doc: &Document) {
    let Some(t) = s.docs.get(&doc.id) else { return };
    if let Some(m) = s.manager.as_ref() {
        let text = doc.buffer.text();
        m.did_save(&t.uri, Some(&text));
        // Saves count as watched-file changes for servers that registered globs.
        let full = t.path.display();
        let rel = t.path.relative_to(&t.server.root).unwrap_or_else(|| full.clone());
        let hit = s.watchers.iter().any(|((k, _), globs)| *k == t.server && globs.iter().any(|g| super::glob_match(g, &rel) || super::glob_match(g, &full)));
        if hit && let Some(c) = m.client(&t.server) {
            c.did_change_watched_files(&[(t.uri.clone(), 2)]);
        }
    }
}

/// didClose a document (closed, or renamed: reconcile reopens it under the new URI).
fn close_doc(s: &mut LspState, doc: DocId) {
    s.skipped.remove(&doc);
    if let Some(t) = s.docs.remove(&doc)
        && let Some(m) = s.manager.as_mut()
    {
        m.did_close(&t.uri);
    }
    if s.completion.as_ref().is_some_and(|c| c.doc == doc) {
        s.completion = None;
    }
    if s.snippet.as_ref().is_some_and(|c| c.doc == doc) {
        s.snippet = None;
    }
    if s.rename.as_ref().is_some_and(|r| r.doc == doc) {
        s.rename = None;
    }
    s.reconcile_needed = true;
}

impl DocSubscriber for LspSync {
    fn id(&self) -> &'static str {
        "lsp"
    }

    fn on_event(&self, docs: &DocStore, ev: &DocEvent) -> bool {
        let t0 = Instant::now();
        // Busy (borrowed up the stack): keep the event, it is retried in order.
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return false };
        match ev {
            DocEvent::Opened(_) => s.reconcile_needed = true,
            DocEvent::Changed(ch) => {
                if let Some(doc) = docs.get(ch.doc) {
                    on_change(&mut s, doc, ch);
                }
            }
            DocEvent::Saved(id) => {
                if let Some(doc) = docs.get(*id) {
                    on_saved(&s, doc);
                }
            }
            DocEvent::Closed { doc, .. } | DocEvent::Renamed { doc, .. } => close_doc(&mut s, *doc),
            DocEvent::Deleted { .. } => {}
        }
        s.perf.current += t0.elapsed();
        true
    }
}

impl EditorExtension for LspExtension {
    fn id(&self) -> &'static str {
        "lsp"
    }

    fn gutter(&self, doc: &Document, rows: std::ops::Range<u32>, out: &mut Vec<GutterDecoration>) {
        if let Ok(s) = self.lsp.try_borrow() {
            super::diagnostics::gutter(&s, doc, rows, out);
        }
    }

    fn inline(&self, doc: &Document, range: std::ops::Range<usize>, out: &mut Vec<InlineDecoration>) {
        if let Ok(s) = self.lsp.try_borrow() {
            super::diagnostics::inline(&s, doc, range, out);
        }
    }

    fn overview(&self, doc: &Document, out: &mut Vec<OverviewMark>) {
        if let Ok(s) = self.lsp.try_borrow() {
            super::diagnostics::overview(&s, doc, out);
        }
    }

    fn on_wake(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        super::wake(wb, cx)
    }

    fn context_keys(&self, keys: &mut ContextKeys) {
        let Ok(s) = self.lsp.try_borrow() else { return };
        keys.set("suggestWidgetVisible", s.completion.as_ref().is_some_and(|c| c.visible()));
        if let Some(sn) = &s.snippet {
            keys.set("inSnippetMode", true);
            keys.set("hasNextTabstop", sn.has_next());
            keys.set("hasPrevTabstop", sn.has_prev());
        }
        keys.set("parameterHintsVisible", s.signature.is_some());
        keys.set("renameInputVisible", s.rename.is_some());
        keys.set("editorHoverVisible", s.hover.is_some());
    }
}
