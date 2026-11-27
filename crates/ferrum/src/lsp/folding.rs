//! `textDocument/foldingRange` for `editor.foldingStrategy: auto` (the workbench falls
//! back to indentation when the server has no folding provider or the request fails).

use super::state::Pending;
use crate::docs::DocId;
use crate::workbench::Workbench;
use crate::workbench::folding::Source;
use ferrum_lsp::Requests;
use serde_json::Value;

/// Ask the server of `doc` for its fold ranges at buffer `version`. False when the
/// document has no synced server.
pub fn request(wb: &mut Workbench, doc: DocId, version: u64) -> bool {
    let uri = {
        let s = wb.lsp.0.borrow();
        let Some(t) = s.docs.get(&doc) else { return false };
        t.uri.clone()
    };
    super::request(wb, doc, Pending::FoldingRange { doc, buf: version }, |c| c.folding_range(&uri)).is_some()
}

pub fn on_response(wb: &mut Workbench, doc: DocId, buf: u64, result: &Value) {
    let Some(d) = wb.docs.get(doc) else { return };
    let lines = d.buffer.len_lines() as u32;
    if d.buffer.version() != buf {
        // The text changed meanwhile: whoever needs ranges asks again.
        if let Some(e) = wb.folding.docs.get_mut(&doc) {
            e.requested = None;
        }
        return;
    }
    if result.is_null() {
        wb.fold_lsp_failed(doc);
        return;
    }
    let (ranges, limited) = crate::editor::fold::lsp_ranges(result, lines, wb.editor.folding_max_regions);
    wb.set_fold_ranges(doc, buf, ranges, limited, Source::Lsp);
}
