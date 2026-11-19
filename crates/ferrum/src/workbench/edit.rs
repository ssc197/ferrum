//! The single edit path and the document event bus hooks.
//!
//! * [`Workbench::apply_edits`] — every buffer mutation that is not typing in the focused
//!   editor (LSP edits, Replace All, revert hunk, save hooks, reloads, virtual documents).
//!   Rejects stale versions with a typed [`EditError`], validates with `Buffer::try_edit`,
//!   un-previews every tab showing the document and publishes `Changed`.
//! * [`Workbench::notify_edit`] — typing / editor commands (`edit_active`, undo / redo)
//!   report the edits they already applied through the same notification path.
//! * [`Workbench::publish`] / [`Workbench::flush_doc_events`] — lifecycle events for every
//!   [`DocSubscriber`], delivered in order no matter who holds `extensions`.

use super::Workbench;
use crate::docs::DocId;
use crate::docs::bus::{DocChange, DocEvent, DocSubscriber, EditOrigin};
use crate::editor::ViewId;
use ferrum_text::TextEdit;
use ferrum_text::oplog::{EditContext, GroupId};
use std::ops::Range;
use std::rc::Rc;

/// Undo grouping of an [`Workbench::apply_edits`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoGroup {
    /// Its own undo step (break before and after).
    Separate,
    /// Merge into the current undo step (several calls forming one transaction).
    Join,
}

/// Why [`Workbench::apply_edits`] refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditError {
    NoDocument,
    NotLoaded,
    ReadOnly(String),
    /// The edits were computed for `expected` but the buffer is at `actual`.
    Stale { expected: u64, actual: u64 },
    Invalid(String),
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::NoDocument => write!(f, "document is not open"),
            EditError::NotLoaded => write!(f, "document is not loaded"),
            EditError::ReadOnly(r) => write!(f, "document is read-only ({r})"),
            EditError::Stale { expected, actual } => write!(f, "document changed (version {actual}, edits are for {expected})"),
            EditError::Invalid(e) => write!(f, "edits rejected: {e}"),
        }
    }
}

impl Workbench {
    /// Register a document event subscriber (LSP sync, git gutter, ...).
    pub fn subscribe(&mut self, s: Rc<dyn DocSubscriber>) {
        self.bus.subscribe(s);
    }

    /// Queue a lifecycle event and deliver everything deliverable now.
    pub fn publish(&mut self, ev: DocEvent) {
        self.bus.publish(ev);
        self.flush_doc_events();
    }

    /// Deliver queued events (busy subscribers keep theirs, in order). The workbench calls
    /// this after every input event, wake, timer and command. Also commits the ops of
    /// atomic snapshots nobody holds any more (see [`Workbench::snapshot_doc`]).
    pub fn flush_doc_events(&mut self) {
        self.bus.flush(&self.docs);
        if !self.atomics.is_empty() {
            self.reap_atomics();
        }
    }

    /// Commit the pending ops of snapshots that were dropped without `commit_doc` /
    /// `restore_doc` (a job abandoned when its servers stopped): ops are never held back
    /// longer than their snapshot lives.
    fn reap_atomics(&mut self) {
        let (dead, live): (Vec<_>, Vec<_>) = std::mem::take(&mut self.atomics).into_iter().partition(|(_, w, _)| w.strong_count() == 0);
        self.atomics = live;
        for (doc, _, cp) in dead {
            if let Some(d) = self.docs.get_mut(doc) {
                d.buffer.commit(&cp);
            }
        }
    }

    /// Apply `edits` (non-overlapping ranges in the document's current coordinates) to
    /// `doc`. `expected_version`: the `Buffer::version()` the edits were computed against;
    /// a mismatch is refused with [`EditError::Stale`] and nothing changes. Returns the
    /// applied sequential edits (empty if every edit was a no-op).
    pub fn apply_edits(
        &mut self,
        doc: DocId,
        edits: &[(Range<usize>, String)],
        origin: EditOrigin,
        expected_version: Option<u64>,
        undo: UndoGroup,
    ) -> Result<Vec<TextEdit>, EditError> {
        let d = self.docs.get_mut(doc).ok_or(EditError::NoDocument)?;
        if !d.is_ready() {
            return Err(EditError::NotLoaded);
        }
        let privileged = matches!(origin, EditOrigin::Reload | EditOrigin::Virtual);
        if let Some(r) = &d.read_only
            && !privileged
        {
            return Err(EditError::ReadOnly(r.clone()));
        }
        if let Some(v) = expected_version
            && v != d.buffer.version()
        {
            return Err(EditError::Stale { expected: v, actual: d.buffer.version() });
        }
        if edits.is_empty() {
            return Ok(Vec::new());
        }
        d.buffer.validate_edits(edits).map_err(|e| EditError::Invalid(format!("{e:?}")))?;
        if undo == UndoGroup::Separate {
            d.buffer.break_undo_group();
        }
        // Attribution: the caller's context (one group shared by a multi-file edit), else
        // the origin's author with a group of its own for this call.
        let ctx = self.edit_ctx.unwrap_or_else(|| EditContext::new(super::history::author_of(origin), GroupId::fresh()));
        let tes = d.buffer.with_context(ctx, |b| b.edit(edits));
        if undo == UndoGroup::Separate {
            d.buffer.break_undo_group();
        }
        self.notify_edit(doc, None, &tes, origin);
        Ok(tes)
    }

    /// Edits already applied to `doc`'s buffer (by view `view`, whose selections are left
    /// alone): syntax, other views' selections, find state, un-preview, `Changed`, autosave.
    pub fn notify_edit(&mut self, doc_id: DocId, view: Option<ViewId>, edits: &[TextEdit], origin: EditOrigin) {
        if edits.is_empty() {
            return;
        }
        self.docs.after_edit(doc_id, edits);
        let Some(doc) = self.docs.get(doc_id) else { return };
        let unpreview = !matches!(origin, EditOrigin::Reload | EditOrigin::Virtual);
        for g in &mut self.groups {
            for t in &mut g.tabs {
                if t.view.doc != doc_id {
                    continue;
                }
                if Some(t.view.id) != view {
                    t.view.sels.map_through(edits);
                    t.view.sels.clip(&doc.buffer);
                }
                t.view.find.invalidate();
                t.view.bracket_cache = None;
                if unpreview {
                    t.preview = false;
                }
            }
        }
        let version = doc.buffer.version();
        self.publish(DocEvent::Changed(Rc::new(DocChange { doc: doc_id, edits: edits.to_vec(), version, origin })));
        if self.editor.auto_save == "afterDelay" && !matches!(origin, EditOrigin::Reload | EditOrigin::Virtual) {
            self.autosave_pending = true;
        }
    }

    /// Replace the text of `doc` with `new_text` through the edit path (minimal diff).
    pub fn replace_text(&mut self, doc: DocId, new_text: &ferrum_text::Rope, origin: EditOrigin) -> Result<Vec<TextEdit>, EditError> {
        let reps = {
            let d = self.docs.get(doc).ok_or(EditError::NoDocument)?;
            crate::docs::diff::replacements(d.buffer.rope(), new_text)
        };
        self.apply_edits(doc, &reps, origin, None, UndoGroup::Separate)
    }
}

/// The complete state of one document and every view of it ([`Workbench::snapshot_doc`]):
/// buffer checkpoint (text, undo / redo position, saved state) plus each view's
/// selections, scroll and preview flag.
pub struct DocSnapshot {
    pub doc: DocId,
    cp: ferrum_text::Checkpoint,
    /// Liveness of the snapshot for the workbench's registry of open atomic edits.
    guard: Rc<()>,
    views: Vec<(ViewId, ferrum_text::SelectionSet, ferrum_gfx::ui::SmoothScroll, f32, bool)>,
}

impl DocSnapshot {
    /// The text at the snapshot.
    pub fn rope(&self) -> &ferrum_text::Rope {
        self.cp.rope()
    }
}

impl Workbench {
    /// Remember everything about `doc` that an all-or-nothing edit must be able to restore,
    /// and hold the document's new ops back from the op log's committed history until
    /// [`Workbench::commit_doc`] (or [`Workbench::restore_doc`], which drops them; a
    /// snapshot dropped without either is committed at the next event flush).
    pub fn snapshot_doc(&mut self, doc: DocId) -> Option<DocSnapshot> {
        let views = self
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter())
            .filter(|t| t.view.doc == doc)
            .map(|t| (t.view.id, t.view.sels.clone(), t.view.scroll, t.view.scroll_x, t.preview))
            .collect();
        let d = self.docs.get_mut(doc)?;
        let cp = d.buffer.begin_atomic();
        let guard = Rc::new(());
        self.atomics.push((doc, Rc::downgrade(&guard), cp.clone()));
        Some(DocSnapshot { doc, cp, guard, views })
    }

    /// The all-or-nothing edit `snap` belongs to succeeded: its ops become committed.
    pub fn commit_doc(&mut self, snap: &DocSnapshot) {
        self.atomics.retain(|(_, w, _)| !std::ptr::eq(w.as_ptr(), Rc::as_ptr(&snap.guard)));
        if let Some(d) = self.docs.get_mut(snap.doc) {
            d.buffer.commit(&snap.cp);
        }
    }

    /// Return `snap.doc` to the snapshot exactly: text, dirty state, undo / redo stacks
    /// (the edits since are dropped from history), every view's selections / scroll /
    /// preview flag. Observers get one `Changed` (origin `origin`) with a newer version, so
    /// mirrors (LSP, syntax, git gutter) stay coherent. Never schedules an autosave.
    pub fn restore_doc(&mut self, snap: &DocSnapshot, origin: EditOrigin) -> Result<(), ferrum_text::RestoreError> {
        let Some(d) = self.docs.get_mut(snap.doc) else { return Err(ferrum_text::RestoreError::OtherBuffer) };
        let edits = d.buffer.restore(&snap.cp)?;
        self.atomics.retain(|(_, w, _)| !std::ptr::eq(w.as_ptr(), Rc::as_ptr(&snap.guard)));
        let autosave = self.autosave_pending;
        self.notify_edit(snap.doc, None, &edits, origin);
        self.autosave_pending = autosave;
        for g in &mut self.groups {
            for t in &mut g.tabs {
                if let Some((_, sels, scroll, sx, preview)) = snap.views.iter().find(|v| v.0 == t.view.id) {
                    t.view.sels = sels.clone();
                    t.view.scroll = *scroll;
                    t.view.scroll_x = *sx;
                    t.preview = *preview;
                }
            }
        }
        Ok(())
    }
}
