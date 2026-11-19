//! Edit history surfaces built on `ferrum_text`'s op log: who an edit is attributed to
//! (`EditOrigin` -> `Author`), the undo tree's branches ("Undo: Show Branches"), the
//! "Developer: Inspect Edit Attribution" command, the dump-state view of the log, and a
//! test-only selective revert across documents.
//!
//! Attribution is read-only here: gutters, blame and unread tracking are not part of
//! it; they would follow VS Code's presentation.

use super::Workbench;
use crate::commands::Command;
use crate::docs::DocId;
use crate::docs::bus::EditOrigin;
use crate::quick_input::{self, QuickItem};
use ferrum_gfx::Cx;
use ferrum_text::oplog::{AttrSource, Author, EditContext, GroupId, RevertError, ToolKind};
use ferrum_text::{Buffer, UndoResult};
use serde_json::{Value, json};

/// The author of edits with `origin` when the caller set no explicit context.
pub fn author_of(origin: EditOrigin) -> Author {
    match origin {
        EditOrigin::User | EditOrigin::Command => Author::Human,
        EditOrigin::Lsp => Author::Tool(ToolKind::LspOther),
        EditOrigin::Search => Author::Tool(ToolKind::Search),
        EditOrigin::Scm => Author::Tool(ToolKind::Scm),
        EditOrigin::SaveHook => Author::Tool(ToolKind::SaveHook),
        EditOrigin::Reload => Author::Tool(ToolKind::Reload),
        EditOrigin::Virtual => Author::Tool(ToolKind::Virtual),
    }
}

/// `replica:counter` (hex replica), the form dump-state and the test command use.
pub fn group_str(g: GroupId) -> String {
    format!("{:x}:{}", g.replica.0, g.counter)
}

fn source_json(b: &Buffer, range: std::ops::Range<usize>, a: &AttrSource) -> Value {
    let text: String = b.slice(range.clone()).chars().take(40).collect();
    match a {
        AttrSource::Base => json!({ "start": range.start, "end": range.end, "text": text, "author": "base" }),
        AttrSource::Op { id, author, group, time_ms } => json!({
            "start": range.start, "end": range.end, "text": text, "author": author.to_string(),
            "group": group_str(*group), "op": format!("{:x}:{}", id.replica.0, id.seq), "timeMs": time_ms,
        }),
    }
}

/// Op-log statistics of one buffer (dump-state `/docs/N/oplog`).
pub fn log_stats_json(b: &Buffer) -> Value {
    let st = b.op_log_stats();
    let (segs, attr_heap) = b.attribution_stats();
    json!({
        "runs": st.runs, "units": st.units, "committed": st.committed, "pending": st.pending,
        "textBytes": st.text_bytes, "heapBytes": st.heap_bytes, "evictedRuns": st.evicted_runs,
        "authors": st.authors.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
        "attributionRuns": segs, "attributionHeapBytes": attr_heap,
        "undoNodes": b.undo_nodes().len(), "historyBytes": b.history_bytes(),
        "groups": b.groups().iter().take(50).map(|(g, a)| json!({ "group": group_str(*g), "author": a.to_string() })).collect::<Vec<_>>(),
    })
}

/// Attribution runs of a whole buffer (dump-state `/active/attribution`), capped.
pub fn attribution_json(b: &Buffer) -> Value {
    Value::Array(b.attribution_runs(0..b.len_bytes()).take(500).map(|(r, a)| source_json(b, r, &a)).collect())
}

/// A later edit that prevents reverting a group: (document title, byte range, author).
pub type GroupConflict = (String, std::ops::Range<usize>, String);

impl Workbench {
    /// Run `f` with every `apply_edits` attributed to `ctx` (a language-server rename
    /// across files shares one group; an agent run uses its own author and group).
    pub fn with_edit_context<R>(&mut self, ctx: EditContext, f: impl FnOnce(&mut Workbench) -> R) -> R {
        let prev = self.edit_ctx.replace(ctx);
        let r = f(self);
        self.edit_ctx = prev;
        r
    }

    /// Apply an undo-tree move of the active editor (undo, redo, branch switch, goto) and
    /// report it like undo / redo: selections restored, caret revealed, `Changed` published.
    pub fn history_move(&mut self, f: impl FnOnce(&mut Buffer) -> Option<UndoResult>) -> bool {
        let m = self.m;
        let res = (|| {
            let g = self.groups.get_mut(self.active_group)?;
            let v = g.active_view_mut()?;
            let d = self.docs.get_mut(v.doc)?;
            if !d.is_ready() || d.read_only.is_some() {
                return None;
            }
            let r = f(&mut d.buffer)?;
            match r.selections {
                Some(s) => v.sels = s,
                None => v.sels.map_through(&r.edits),
            }
            v.sels.clip(&d.buffer);
            v.reveal(d, &m, false);
            Some((v.doc, v.id, r.edits))
        })();
        match res {
            Some((doc, vid, edits)) => {
                self.notify_edit(doc, Some(vid), &edits, EditOrigin::User);
                true
            }
            None => false,
        }
    }

    /// Revert `group` in every open document that has edits of it, all or nothing:
    /// either every document is reverted or none is changed. Returns the documents
    /// reverted, or the conflicts (document title, byte range, author).
    pub fn revert_group_everywhere(&mut self, group: GroupId) -> Result<Vec<DocId>, Vec<GroupConflict>> {
        let docs: Vec<DocId> = self
            .docs
            .ids()
            .into_iter()
            .filter(|&id| self.docs.get(id).is_some_and(|d| d.is_ready() && d.read_only.is_none() && d.buffer.has_group(group)))
            .collect();
        let snaps: Vec<_> = docs.iter().filter_map(|&d| self.snapshot_doc(d)).collect();
        let mut done = Vec::new();
        let mut conflicts = Vec::new();
        for &id in &docs {
            let Some(d) = self.docs.get_mut(id) else { continue };
            let title = d.title();
            match d.buffer.revert_group(group) {
                Ok(edits) => {
                    if !edits.is_empty() {
                        self.notify_edit(id, None, &edits, EditOrigin::Command);
                    }
                    done.push(id);
                }
                Err(RevertError::Conflicts(c)) => {
                    conflicts.extend(c.into_iter().map(|c| (title.clone(), c.range, c.author.to_string())));
                }
                Err(e) => conflicts.push((title, 0..0, e.to_string())),
            }
        }
        if conflicts.is_empty() {
            for s in &snaps {
                self.commit_doc(s);
            }
            return Ok(done);
        }
        for s in snaps.iter().rev() {
            let _ = self.restore_doc(s, EditOrigin::Command);
        }
        Err(conflicts)
    }
}

fn show_branches(wb: &mut Workbench) {
    let Some(doc) = wb.active_doc_id() else { return };
    let Some(d) = wb.docs.get(doc) else { return };
    // Redo alternatives at the current node; at a leaf, the alternatives to it.
    let (branches, goto) = match d.buffer.undo_branches() {
        b if !b.is_empty() => (b, false),
        _ => (d.buffer.sibling_branches(), true),
    };
    if branches.is_empty() {
        wb.notify(crate::notify::Level::Info, "The undo history has no branches here.");
        return;
    }
    let items: Vec<QuickItem> = branches
        .iter()
        .enumerate()
        .map(|(i, br)| QuickItem {
            label: if br.preview.is_empty() { "(empty change)".into() } else { br.preview.clone() },
            description: format!(
                "{}{} · {} step{}",
                if br.marked { if goto { "current · " } else { "redo · " } } else { "" },
                br.author,
                br.redo_steps,
                if br.redo_steps == 1 { "" } else { "s" }
            ),
            id: if goto { format!("goto:{}", br.node.0) } else { format!("branch:{i}") },
            ..Default::default()
        })
        .collect();
    quick_input::open_pick(wb, "Select an undo branch", items, move |wb, _cx, it| {
        if let Some(i) = it.id.strip_prefix("branch:").and_then(|s| s.parse::<usize>().ok()) {
            wb.history_move(|b| b.switch_branch(i));
        } else if let Some(n) = it.id.strip_prefix("goto:").and_then(|s| s.parse::<u64>().ok()) {
            wb.history_move(|b| b.goto(ferrum_text::UndoNodeId(n)));
        }
    });
}

fn inspect_attribution(wb: &mut Workbench) {
    let Some((d, v)) = wb.active_doc_view() else { return };
    let b = &d.buffer;
    let at = v.sels.primary().head;
    let line = match b.attribution_at(at).or_else(|| at.checked_sub(1).and_then(|p| b.attribution_at(b.clip_offset(p)))) {
        None => format!("Edit attribution: {} has no text at offset {at}", d.title()),
        Some(AttrSource::Base) => format!("Edit attribution: {}:{at}: initial file contents", d.title()),
        Some(AttrSource::Op { id, author, group, time_ms }) => format!(
            "Edit attribution: {}:{at}: {author}, group {}, op {:x}:{}, at {time_ms} ms",
            d.title(),
            group_str(group),
            id.replica.0,
            id.seq
        ),
    };
    crate::applog::append(&line);
    // Show the Output panel without moving focus away from the editor.
    if let Some(i) = wb.panel.index_of(crate::output::ID) {
        wb.panel.active = i;
        wb.panel.visible = true;
    }
}

/// Register the history commands (palette: "Undo: Show Branches", "Developer: Inspect Edit
/// Attribution"; test mode only: `workbench.test.revertGroup`).
pub fn register(wb: &mut Workbench) {
    wb.commands.register(Command::new("undo.showBranches", "Show Branches", |wb, _cx, _a| show_branches(wb)).category("Undo"));
    wb.commands.register(
        Command::new("editor.action.inspectEditAttribution", "Inspect Edit Attribution", |wb, _cx, _a| inspect_attribution(wb))
            .category("Developer"),
    );
    // `{"author": "tool:lsp.rename"}`: revert the most recent group of that author (or
    // `{"group": "<replica hex>:<counter>"}`) in every open document; the outcome is dumped
    // as `/lastRevert`.
    wb.commands.register(
        Command::new("workbench.test.revertGroup", "Revert Group (test)", |wb: &mut Workbench, _cx: &mut Cx, a: &Value| {
            let group = match (a.get("group").and_then(Value::as_str), a.get("author").and_then(Value::as_str)) {
                (Some(g), _) => wb
                    .docs
                    .ids()
                    .into_iter()
                    .filter_map(|id| wb.docs.get(id))
                    .flat_map(|d| d.buffer.groups())
                    .find(|(gr, _)| group_str(*gr) == g)
                    .map(|(gr, _)| gr),
                (None, Some(au)) => wb
                    .docs
                    .ids()
                    .into_iter()
                    .filter_map(|id| wb.docs.get(id))
                    .flat_map(|d| d.buffer.groups())
                    .filter(|(_, a)| a.to_string() == au)
                    .max_by_key(|(g, _)| g.counter)
                    .map(|(g, _)| g),
                _ => None,
            };
            let Some(group) = group else {
                wb.last_revert = json!({ "ok": false, "error": "no such group" });
                return;
            };
            wb.last_revert = match wb.revert_group_everywhere(group) {
                Ok(docs) => json!({ "ok": true, "group": group_str(group), "docs": docs.len() }),
                Err(c) => json!({
                    "ok": false, "group": group_str(group),
                    "conflicts": c.iter().map(|(t, r, a)| json!({ "doc": t, "start": r.start, "end": r.end, "author": a })).collect::<Vec<_>>(),
                }),
            };
        })
        .test_only(),
    );
}
