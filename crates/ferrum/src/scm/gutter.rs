//! Editor commands on git changes: next / previous change, revert selected ranges.

use super::{Shared, jobs};
use crate::docs::Document;
use crate::docs::bus::EditOrigin;
use crate::workbench::UndoGroup;
use crate::notify::Level;
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_workspace::git::{self, Hunk, HunkKind};

/// Hunks of `doc` that are valid for its current text. Uses the cached result when it is
/// current, else recomputes from the cached HEAD text (small files only).
fn fresh_hunks(shared: &Shared, doc: &Document) -> Option<(Vec<Hunk>, std::sync::Arc<String>)> {
    let sh = shared.borrow();
    let g = sh.docs.get(&doc.id)?;
    let head = g.head.clone()?;
    if g.version == doc.buffer.version() {
        return Some((g.hunks.clone(), head));
    }
    if doc.buffer.len_bytes() > jobs::GUTTER_MAX_BYTES {
        return None;
    }
    Some((git::diff_hunks(&head, &doc.buffer.text()), head))
}

pub fn goto_change(wb: &mut Workbench, cx: &mut Cx, shared: &Shared, next: bool) {
    let Some((doc, view)) = wb.active_doc_view() else { return };
    let row = doc.buffer.row_of(view.sels.primary().head) as usize;
    let Some((hunks, _)) = fresh_hunks(shared, doc) else {
        wb.notify(Level::Info, "No changes against HEAD in this file.");
        return;
    };
    if hunks.is_empty() {
        return;
    }
    let start = |h: &Hunk| h.new_start;
    let target = if next {
        hunks.iter().find(|h| start(h) > row).or(hunks.first())
    } else {
        hunks.iter().rev().find(|h| start(h) < row).or(hunks.last())
    };
    if let Some(h) = target {
        wb.goto_line_col(h.new_start as u32 + 1, 1);
    }
    cx.request_redraw();
}

/// Revert the hunks touching any selection (or the caret line) to their HEAD text.
pub fn revert_selected(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) {
    let Some((doc, view)) = wb.active_doc_view() else { return };
    if doc.read_only.is_some() {
        return;
    }
    let Some((hunks, head)) = fresh_hunks(shared, doc) else {
        wb.notify(Level::Info, "No changes against HEAD in this file.");
        return;
    };
    let b = &doc.buffer;
    let ranges: Vec<(usize, usize)> = view
        .sels
        .iter()
        .map(|s| {
            let (a, mut z) = (b.row_of(s.start()) as usize, b.row_of(s.end()) as usize);
            // A selection ending at column 0 of a line does not include that line.
            if !s.is_empty() && z > a && b.line_start(z as u32) == s.end() {
                z -= 1;
            }
            (a, z)
        })
        .collect();
    let touches = |h: &Hunk| {
        ranges.iter().any(|&(a, z)| match h.kind {
            HunkKind::Deleted => h.new_start >= a && h.new_start <= z + 1 && (h.new_start <= z || a == z),
            _ => h.new_start <= z && h.new_start + h.new_lines > a,
        })
    };
    let chosen: Vec<Hunk> = hunks.into_iter().filter(touches).collect();
    if chosen.is_empty() {
        return;
    }
    let old_lines: Vec<&str> = head.split_inclusive('\n').collect();
    let (doc_id, version) = (doc.id, doc.buffer.version());
    let len = b.len_bytes();
    let ls = |r: usize| if r > b.max_row() as usize { len } else { b.line_start(r as u32) };
    let ends_nl = len == 0 || b.char_before(len) == Some('\n');
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for h in &chosen {
        let (s, e) = (ls(h.new_start), ls(h.new_start + h.new_lines));
        let mut text: String = old_lines[h.old_start.min(old_lines.len())..(h.old_start + h.old_lines).min(old_lines.len())].concat();
        if e < len && !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if s == len && !ends_nl && !text.is_empty() {
            text.insert(0, '\n');
        }
        edits.push((s..e, text));
    }
    // Through the edit path, against the version the hunks were computed for.
    match wb.apply_edits(doc_id, &edits, EditOrigin::Scm, Some(version), UndoGroup::Separate) {
        Ok(_) => cx.request_redraw(),
        Err(e) => wb.notify(Level::Info, &format!("Could not revert: {e}")),
    }
}
