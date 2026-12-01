//! The single edit path and the document event bus hooks.
//!
//! * [`Workbench::apply_edits`] — every buffer mutation that is not typing in the focused
//!   editor (LSP edits, Replace All, revert hunk, save hooks, reloads, virtual documents).
//!   Rejects stale versions with a typed [`EditError`], validates with `Buffer::try_edit`,
//!   reduces the edits to what really changes (`docs::diff::minimize`), un-previews every
//!   tab showing the document and publishes `Changed`.
//! * [`Workbench::notify_edit`] — typing / editor commands (`edit_active`, undo / redo)
//!   report the edits they already applied through the same notification path.
//! * [`Workbench::publish`] / [`Workbench::flush_doc_events`] — lifecycle events for every
//!   [`DocSubscriber`], delivered in order no matter who holds `extensions`.

use crate::tabs::{Tab, TabContent};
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
    /// `restore_doc` (a job abandoned when its servers stopped), and of any hold older than
    /// [`HOLD_CAP`]: holds are opened only for a synchronous apply phase, so one still open
    /// at an event flush is a bug — it must never hold back journaling or the undo budget
    /// of the user's own typing. A reaped live snapshot can still be restored (from its
    /// plain checkpoint, with compensating ops).
    fn reap_atomics(&mut self) {
        let now = std::time::Instant::now();
        let (dead, live): (Vec<_>, Vec<_>) = std::mem::take(&mut self.atomics)
            .into_iter()
            .partition(|a| a.guard.strong_count() == 0 || now.duration_since(a.opened) > HOLD_CAP);
        self.atomics = live;
        for a in dead {
            if let Some(g) = a.guard.upgrade() {
                log::warn!("edit hold on document {} open for {:?}: committed", a.doc, now.duration_since(a.opened));
                g.set(true);
            }
            if let Some(d) = self.docs.get_mut(a.doc) {
                d.buffer.commit(&a.cp);
            }
        }
    }

    /// Open atomic holds (dump-state `/history/openHolds`; zero between events).
    pub fn open_holds(&self) -> usize {
        self.atomics.len()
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
        // Every source but direct typing (formatters, code actions, rename, completion,
        // applyEdit, Replace, revert hunk, reload, save hooks) is reduced to the text that
        // really changes: a whole-document replacement must not delete and re-insert the
        // unchanged text (attribution, revertability, log / undo growth). Same result text.
        let minimal;
        let edits = if origin == EditOrigin::User {
            edits
        } else {
            minimal = crate::docs::diff::minimize(d.buffer.rope(), edits);
            if minimal.is_empty() {
                return Ok(Vec::new());
            }
            &minimal[..]
        };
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
        crate::collab::presence::edited(self, doc_id, edits, origin);
        self.journal.note_edit_from(doc_id, origin);
        self.fold_ranges_edited(doc_id, edits);
        let Some(doc) = self.docs.get(doc_id) else { return };
        let unpreview = !matches!(origin, EditOrigin::Reload | EditOrigin::Virtual | EditOrigin::Remote);
        for g in &mut self.groups {
            for t in &mut g.tabs {
                let Tab { content: TabContent::Editor(tv), preview } = t else { continue };
                if tv.doc != doc_id {
                    continue;
                }
                if Some(tv.id) != view {
                    if origin == EditOrigin::Remote {
                        tv.sels.map_through_remote(edits);
                    } else {
                        tv.sels.map_through(edits);
                    }
                    tv.sels.clip(&doc.buffer);
                }
                tv.on_edits(&doc.buffer, edits);
                tv.find.invalidate();
                tv.bracket_cache = None;
                if unpreview {
                    *preview = false;
                }
            }
        }
        let version = doc.buffer.version();
        // A document flagged "changed on disk" whose unsaved changes are gone
        // (the user undid them) is a clean document with a pending external change: it is
        // read again and shows the file (VS Code). One flag test per edit.
        let reread = (doc.conflict && !doc.is_dirty() && !matches!(origin, EditOrigin::Reload | EditOrigin::Virtual | EditOrigin::Remote)).then(|| doc.host_path()).flatten();
        self.publish(DocEvent::Changed(Rc::new(DocChange { doc: doc_id, edits: edits.to_vec(), version, origin })));
        if self.editor.auto_save == "afterDelay" && !matches!(origin, EditOrigin::Reload | EditOrigin::Virtual) {
            self.autosave_pending = true;
        }
        if let Some(p) = reread {
            self.docs.check_external_host(&p);
        }
    }

    /// The buffer of `doc` moved to a new version without a visible change (a revert that
    /// deleted and re-inserted identical text, a silent restore): observers get a
    /// `Changed` with no edits — mirrors note the version (the LSP sends no `didChange`),
    /// nothing is re-parsed, no autosave is scheduled.
    pub fn notify_version(&mut self, doc_id: DocId, origin: EditOrigin) {
        let Some(doc) = self.docs.get(doc_id) else { return };
        let version = doc.buffer.version();
        self.publish(DocEvent::Changed(Rc::new(DocChange { doc: doc_id, edits: Vec::new(), version, origin })));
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

/// Longest an atomic hold may stay open (see `reap_atomics`).
pub const HOLD_CAP: std::time::Duration = std::time::Duration::from_secs(2);

/// One open atomic hold in the workbench's registry.
pub struct OpenHold {
    pub doc: DocId,
    /// The snapshot's flag (true once committed); dead = the snapshot was dropped.
    guard: std::rc::Weak<std::cell::Cell<bool>>,
    cp: ferrum_text::Checkpoint,
    opened: std::time::Instant,
}

/// The complete state of one document and every view of it ([`Workbench::snapshot_doc`]):
/// buffer checkpoint (text, undo / redo position, saved state) plus each view's
/// selections, scroll and preview flag.
pub struct DocSnapshot {
    pub doc: DocId,
    /// The atomic checkpoint (ops since stay pending while its hold is open).
    cp: ferrum_text::Checkpoint,
    /// The same state as a plain checkpoint: a restore after the hold was committed
    /// appends compensating ops instead of dropping pending ones.
    plain: ferrum_text::Checkpoint,
    /// Liveness of the snapshot for the registry; true once its hold was committed.
    guard: Rc<std::cell::Cell<bool>>,
    views: Vec<(ViewId, ferrum_text::SelectionSet, ferrum_gfx::ui::SmoothScroll, f32, bool)>,
}

impl DocSnapshot {
    /// The text at the snapshot.
    pub fn rope(&self) -> &ferrum_text::Rope {
        self.cp.rope()
    }

    /// The hold was committed (`commit_doc`, or reaped): its ops are history.
    pub fn committed(&self) -> bool {
        self.guard.get()
    }
}

impl Workbench {
    /// Remember everything about `doc` that an all-or-nothing edit must be able to restore,
    /// and hold the document's new ops back from the op log's committed history until
    /// [`Workbench::commit_doc`] (or [`Workbench::restore_doc`], which drops them). Open a
    /// snapshot only for a synchronous validate → apply → commit-or-restore phase, never
    /// across a wait: a hold still open at an event flush after [`HOLD_CAP`] (or whose
    /// snapshot was dropped) is committed.
    pub fn snapshot_doc(&mut self, doc: DocId) -> Option<DocSnapshot> {
        let views = self
            .groups
            .iter()
            .flat_map(|g| g.tabs.iter())
            .filter_map(|t| t.view().filter(|v| v.doc == doc).map(|v| (v.id, v.sels.clone(), v.scroll, v.scroll_x, t.preview)))
            .collect();
        let d = self.docs.get_mut(doc)?;
        let cp = d.buffer.begin_atomic();
        let plain = d.buffer.checkpoint();
        let guard = Rc::new(std::cell::Cell::new(false));
        self.atomics.push(OpenHold { doc, guard: Rc::downgrade(&guard), cp: cp.clone(), opened: std::time::Instant::now() });
        Some(DocSnapshot { doc, cp, plain, guard, views })
    }

    fn unregister(&mut self, snap: &DocSnapshot) {
        self.atomics.retain(|a| !std::ptr::eq(a.guard.as_ptr(), Rc::as_ptr(&snap.guard)));
    }

    /// The all-or-nothing edit `snap` belongs to succeeded: its ops become committed. The
    /// snapshot stays usable for a later [`Workbench::restore_doc`] (compensating ops).
    pub fn commit_doc(&mut self, snap: &DocSnapshot) {
        if snap.guard.replace(true) {
            return;
        }
        self.unregister(snap);
        if let Some(d) = self.docs.get_mut(snap.doc) {
            d.buffer.commit(&snap.cp);
        }
    }

    /// [`Workbench::restore_doc`] for edits nobody was told about yet: the buffer returns
    /// to the snapshot and nothing is published (follow with
    /// [`Workbench::notify_version`]: the text is what observers already have).
    pub(crate) fn restore_doc_quietly(&mut self, snap: &DocSnapshot) -> Result<(), ferrum_text::RestoreError> {
        let Some(d) = self.docs.get_mut(snap.doc) else { return Err(ferrum_text::RestoreError::OtherBuffer) };
        if snap.guard.get() { d.buffer.restore(&snap.plain)? } else { d.buffer.restore(&snap.cp)? };
        snap.guard.set(true);
        self.unregister(snap);
        Ok(())
    }

    /// Return `snap.doc` to the snapshot exactly: text, dirty state, undo / redo stacks
    /// (the edits since are dropped from history), every view's selections / scroll /
    /// preview flag. While the hold is open the ops since are dropped from the log; once it
    /// was committed they are compensated by `Rollback` ops. Observers get one `Changed`
    /// (origin `origin`) with a newer version, so mirrors (LSP, syntax, git gutter) stay
    /// coherent. Never schedules an autosave. On an error (`HistoryChanged`: the undo
    /// budget evicted what the snapshot needs) nothing changed; the caller must surface it.
    pub fn restore_doc(&mut self, snap: &DocSnapshot, origin: EditOrigin) -> Result<(), ferrum_text::RestoreError> {
        let Some(d) = self.docs.get_mut(snap.doc) else { return Err(ferrum_text::RestoreError::OtherBuffer) };
        let edits = if snap.guard.get() { d.buffer.restore(&snap.plain)? } else { d.buffer.restore(&snap.cp)? };
        snap.guard.set(true);
        self.unregister(snap);
        let autosave = self.autosave_pending;
        self.notify_edit(snap.doc, None, &edits, origin);
        self.autosave_pending = autosave;
        for g in &mut self.groups {
            for t in &mut g.tabs {
                let Tab { content: TabContent::Editor(tv), preview: tp } = t else { continue };
                if let Some((_, sels, scroll, sx, preview)) = snap.views.iter().find(|v| v.0 == tv.id) {
                    tv.sels = sels.clone();
                    tv.scroll = *scroll;
                    tv.scroll_x = *sx;
                    *tp = *preview;
                }
            }
        }
        Ok(())
    }
}
