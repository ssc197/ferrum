//! Inline diff view: a read-only editor tab titled `file (Working Tree)` whose text is the
//! working file with removed HEAD lines interleaved. Added rows get a green tint / bar,
//! removed rows a red one (see the extension in `scm/mod.rs`).

use super::{DiffRow, Shared};
use crate::docs::bus::EditOrigin;
use crate::workbench::{OpenOptions, Workbench};
use ferrum_gfx::Cx;
use ferrum_workspace::git::diff_hunks;
use crate::host::HostPath;

/// Merged text + per-row marks. Pure; unit tested.
pub fn build(head: &str, work: &str) -> (String, Vec<(u32, DiffRow)>) {
    let head = head.replace("\r\n", "\n");
    let work = work.replace("\r\n", "\n");
    let old: Vec<&str> = head.split_inclusive('\n').collect();
    let new: Vec<&str> = work.split_inclusive('\n').collect();
    let hunks = diff_hunks(&head, &work);
    let mut out = String::new();
    let mut marks = Vec::new();
    let mut row = 0u32;
    let mut push = |out: &mut String, line: &str, mark: Option<DiffRow>| {
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push('\n');
        }
        if let Some(m) = mark {
            marks.push((row, m));
        }
        row += 1;
    };
    let mut ni = 0usize;
    for h in &hunks {
        while ni < h.new_start.min(new.len()) {
            push(&mut out, new[ni], None);
            ni += 1;
        }
        for l in old.iter().skip(h.old_start).take(h.old_lines) {
            push(&mut out, l, Some(DiffRow::Removed));
        }
        for l in new.iter().skip(h.new_start).take(h.new_lines) {
            push(&mut out, l, Some(DiffRow::Added));
        }
        ni = h.new_start + h.new_lines;
    }
    while ni < new.len() {
        push(&mut out, new[ni], None);
        ni += 1;
    }
    (out, marks)
}

/// Create / refresh the diff document and open it in a (preview) tab. The document is
/// virtual (no file identity: LSP, search, session and reopen-closed skip it) and is
/// refreshed through the workbench edit path, so views keep valid selections.
/// `staged`: `work` is the index's text: the tab is `file (Index)` (VS Code's title for a
/// staged change), a document of its own beside the working-tree diff.
pub fn open_diff(wb: &mut Workbench, cx: &mut Cx, shared: &Shared, path: &HostPath, head: Option<String>, work: Option<String>, staged: bool) {
    let (text, marks) = build(head.as_deref().unwrap_or(""), work.as_deref().unwrap_or(""));
    let name = path.file_name().unwrap_or_default();
    let key = format!("diff:{}{}", if staged { "staged:" } else { "" }, crate::host::ui::trust_key(&wb.host, path));
    let id = wb.docs.open_virtual(&key, &format!("{name} ({})", if staged { "Index" } else { "Working Tree" }), "Diff view");
    // Language from the name only (a remote path is never looked up locally).
    let lang = wb.docs.registry.detect(Some(std::path::Path::new(&name)), None);
    shared.borrow_mut().diffs.insert(id, marks);
    if let Err(e) = wb.replace_text(id, &ferrum_text::Rope::from(text.as_str()), EditOrigin::Virtual) {
        log::warn!("diff view refresh: {e}");
    }
    wb.docs.mark_clean(id);
    if wb.docs.get(id).is_some_and(|d| d.language.id != lang.id) {
        wb.docs.set_language(id, lang);
    }
    wb.open_doc(cx, id, OpenOptions { preview: true, focus: false, ..Default::default() });
    // The first changed row is more useful than the top of the file.
    let first = shared.borrow().diffs.get(&id).and_then(|m| m.first().map(|(r, _)| *r));
    if let Some(r) = first
        && let Some(i) = wb.groups[wb.active_group].index_of_doc(id)
    {
        if let Some(v) = wb.groups[wb.active_group].tabs[i].view_mut() {
            v.goto_on_load = Some((r.saturating_sub(3) + 1, 1));
        }
        wb.apply_pending_view_state(id);
    }
}

/// A diff view of two texts under a title of the caller's ("a.txt (Routine run)"), keyed
/// by `key` (routine runs, Codex Cloud tasks). Uses the Source Control view's diff marks.
pub fn open_titled(wb: &mut Workbench, cx: &mut Cx, key: &str, title: &str, lang_name: &str, before: &str, after: &str) -> bool {
    let Some(shared) = crate::workbench::views::with_sidebar_of::<super::view::ScmView, _>(wb, super::SCM_VIEW_ID, |v, _| v.shared()) else { return false };
    let (text, marks) = build(before, after);
    let id = wb.docs.open_virtual(&format!("diff:{key}"), title, "Diff view");
    let lang = wb.docs.registry.detect(Some(std::path::Path::new(lang_name)), None);
    shared.borrow_mut().diffs.insert(id, marks);
    if let Err(e) = wb.replace_text(id, &ferrum_text::Rope::from(text.as_str()), EditOrigin::Virtual) {
        log::warn!("diff view: {e}");
    }
    wb.docs.mark_clean(id);
    if wb.docs.get(id).is_some_and(|d| d.language.id != lang.id) {
        wb.docs.set_language(id, lang);
    }
    wb.open_doc(cx, id, OpenOptions { preview: false, focus: false, ..Default::default() });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_removed_and_added_rows() {
        let (t, m) = build("a\nb\nc\n", "a\nB\nc\nd\n");
        assert_eq!(t, "a\nb\nB\nc\nd\n");
        assert_eq!(m, vec![(1, DiffRow::Removed), (2, DiffRow::Added), (4, DiffRow::Added)]);
    }

    #[test]
    fn untracked_is_all_added_and_deleted_all_removed() {
        let (t, m) = build("", "x\ny");
        assert_eq!(t, "x\ny\n");
        assert_eq!(m.len(), 2);
        let (_, m) = build("x\n", "");
        assert_eq!(m, vec![(0, DiffRow::Removed)]);
    }
}
