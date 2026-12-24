//! The Review surface (the agent-change review layer;
//! deterministic, no model calls): a second view of the Secondary Side Bar
//! container ("REVIEW", next to "CHAT"), because in VS Code the changes of a chat editing
//! session are reviewed in the chat's own container (changed-files list with Keep / Undo,
//! hunks in the editor), not in Source Control, which shows the repository's state.
//!
//! For a turn (the last one by default, any earlier one of the session from the turn
//! picker): the files it changed ORDERED BY RISK with the reasons; provable
//! formatting-only / rename-only / moved-code changes collapsed into one line each; per
//! hunk an inline diff with Mark Reviewed (explicit; a later edit of a hunk changes its
//! content key, so it is unread again), the evidence block worded as facts and non-facts
//! as `ferrum_agent::review` provides them, the agent's own summary shown as a CLAIM;
//! Keep, Revert This Turn (the op log's cross-file group revert; refused with the
//! conflicting later edits listed when it cannot be undone alone; the side effects a revert
//! does not undo are always listed), revert one file (its group alone) or one hunk (a
//! version-checked replacement of the hunk), and Replay (scrub through the turn's steps;
//! each step's document state from `Buffer::version_at`, "not available" when evicted).
//! Unread state lives for the window's session (`ReviewState` keys are stable FNV
//! content keys); nothing of it survives a restart.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ferrum_agent::activity::TurnId;
use ferrum_agent::review::{self as rv, Class, FileChange, HunkKey, Revertable, TurnReview};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, TextStyle};
use ferrum_text::oplog::{Author, EditContext, GroupId};
use serde_json::{Value, json};

use crate::docs::bus::EditOrigin;
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::notify::{Level, ToastAction};
use crate::workbench::views::SidebarView;
use crate::workbench::{UndoGroup, Workbench};

pub const REVIEW_ID: &str = "workbench.view.agentReview";

/// Under the summary line, never folded.
const OUTSIDE_TEXT: &str = "Changes outside this folder are not shown. Revert does not undo what commands did.";

/// The review's first line, and whether it warns: whether anything was tested, how many risks
/// were found, how many changes are not the agent's edits (None: still looking), how much a
/// revert cannot undo, and whether the list may be incomplete.
fn summary(c: &Computed, others: Option<usize>, incomplete: bool) -> (String, bool) {
    let warnings: std::collections::BTreeSet<&str> = c.review.files.iter().flat_map(|f| &f.facts).filter(|x| x.weight > 0 && !matches!(x.risk, rv::Risk::NoneDetected { .. }) && !x.reason.contains("no test, build or type check")).map(|x| x.reason.as_str()).collect();
    let results: Vec<(Option<bool>, bool)> = c.evidence.iter().map(|e| (e.passed, e.claimed)).collect();
    summary_line(&results, c.unverified, warnings.len(), others, c.side_effects.len(), incomplete)
}

/// [`summary`] of its counts; `results`: each check's (passed, only the agent's word);
/// `unverified`: files changed after the last check, or with none.
fn summary_line(results: &[(Option<bool>, bool)], unverified: bool, warnings: usize, others: Option<usize>, not_undone: usize, incomplete: bool) -> (String, bool) {
    let tests = if results.is_empty() {
        "Not tested"
    } else if unverified {
        // whatever the checks said, it was of other text
        "Not tested since the last change"
    } else if results.iter().any(|r| r.0 == Some(false)) {
        "A check failed"
    } else if results.iter().any(|r| r.0.is_none()) {
        "Check result unknown"
    } else if results.iter().any(|r| r.1) {
        "Checks passed (agent's word)"
    } else {
        "Checks passed"
    };
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut parts = vec![tests.to_string()];
    if warnings > 0 {
        parts.push(count(warnings, "warning", "warnings"));
    }
    match others {
        None => parts.push("still looking for other changes".into()),
        Some(0) => {}
        Some(n) => parts.push(count(n, "other change", "other changes")),
    }
    if not_undone > 0 {
        parts.push(format!("Revert cannot undo {}", count(not_undone, "thing", "things")));
    }
    if incomplete {
        parts.push("list may be incomplete".into());
    }
    let warn = tests != "Checks passed" || parts.len() > 1;
    (parts.join(" \u{b7} "), warn)
}

#[cfg(test)]
mod summary_tests {
    use super::summary_line;

    #[test]
    fn the_summary_says_what_was_checked_and_what_needs_a_look() {
        assert_eq!(summary_line(&[], false, 0, Some(0), 0, false), ("Not tested".to_string(), true));
        // tests passed, then the agent edited again: not "passed", and it warns
        assert_eq!(summary_line(&[(Some(true), false)], true, 0, Some(0), 0, false), ("Not tested since the last change".to_string(), true));
        assert_eq!(summary_line(&[(Some(false), false)], true, 0, Some(0), 0, false).0, "Not tested since the last change");
        assert_eq!(summary_line(&[], true, 0, Some(0), 0, false).0, "Not tested");
        assert_eq!(summary_line(&[(Some(true), false)], false, 0, Some(0), 0, false), ("Checks passed".to_string(), false));
        assert_eq!(summary_line(&[(Some(true), true)], false, 0, Some(0), 0, false).0, "Checks passed (agent's word)");
        assert_eq!(summary_line(&[(Some(true), false), (None, false)], false, 0, Some(0), 0, false).0, "Check result unknown");
        assert_eq!(summary_line(&[(Some(false), false), (None, false)], false, 0, Some(0), 0, false).0, "A check failed");
        assert_eq!(summary_line(&[], false, 1, None, 0, false).0, "Not tested \u{b7} 1 warning \u{b7} still looking for other changes");
        assert_eq!(summary_line(&[(Some(true), false)], false, 2, Some(1), 2, true), ("Checks passed \u{b7} 2 warnings \u{b7} 1 other change \u{b7} Revert cannot undo 2 things \u{b7} list may be incomplete".to_string(), true));
    }
}

/// Review data of one turn, recomputed when a document of the turn changed.
#[derive(Clone)]
pub struct Computed {
    pub conn: String,
    pub turn: TurnId,
    pub group: GroupId,
    pub review: Arc<TurnReview>,
    pub evidence: Vec<rv::Evidence>,
    pub side_effects: Vec<String>,
    /// The turn's audit says nothing checked the last change.
    pub unverified: bool,
    pub revert: Vec<(PathBuf, Revertable)>,
    pub missing: Vec<(PathBuf, String)>,
    pub claim: Option<String>,
    sig: u64,
}

#[derive(Default)]
pub struct ReviewState {
    pub selected_turn: Option<TurnId>,
    generation: u64,
    pub state: rv::ReviewState,
    pub cache: Option<Computed>,
    pub last_action: Option<String>,
    pub replay_step: Option<usize>,
    /// Files the reverted turn created (still on disk): offered for deletion.
    pub created: Vec<PathBuf>,
    /// The user's review decisions in this window: (path, "kept (marked reviewed)" /
    /// "reverted" / "one hunk reverted"); the handoff's Facts list them.
    pub decisions: Vec<(String, String)>,
    /// The same by (the turn's edit group, path): a turn's card in the chat says its own.
    by_turn: BTreeMap<(GroupId, PathBuf), String>,
    /// Changes from elsewhere under review (a routine's run, a Codex Cloud task):
    /// `crate::routines::review_ext`.
    pub external: Option<crate::routines::review_ext::External>,
    /// Bumped when a grammar arrived for a file of the review: the hunks' syntax colours,
    /// computed without it, are computed again.
    pub colours: u64,
}

impl ReviewState {
    fn decided_of(&mut self, c: &Computed, path: &Path, what: &str) {
        self.by_turn.insert((c.group, path.to_path_buf()), what.to_string());
        self.decided(path, what);
    }
    pub fn decided_in_turn(&self, group: GroupId, path: &Path) -> Option<&str> {
        self.by_turn.get(&(group, path.to_path_buf())).map(String::as_str)
    }
    pub fn decided(&mut self, path: &Path, what: &str) {
        let p = path.to_string_lossy().into_owned();
        self.decisions.retain(|(x, _)| *x != p);
        self.decisions.push((p, what.to_string()));
        if self.decisions.len() > 500 {
            self.decisions.remove(0);
        }
    }
}

impl ReviewState {
    pub fn invalidate(&mut self) {
        self.generation += 1;
        self.cache = None;
    }
}

struct Lookup<'a>(&'a Workbench);
impl ferrum_agent::replay::DocLookup for Lookup<'_> {
    fn buffer(&self, path: &Path) -> Option<&ferrum_text::Buffer> {
        super::hostfs::doc_of(self.0, path).and_then(|i| self.0.docs.get(i)).map(|d| &d.buffer)
    }
}

/// A Review whose "before" snapshot is the folder's last complete one, not one taken for it (a
/// folder whose file system does not report changes): a turn's, and a terminal chat's run's.
pub(crate) const APPROX_TEXT: &str = "This folder does not report file changes (a WSL or network folder opened from Windows), so Ferrum did not wait before your message. Changes made between turns may be listed too. Reopen the folder in WSL for exact, fast results.";

/// The turn under review: (conn, turn).
fn target(wb: &Workbench) -> Option<(String, TurnId)> {
    let id = wb.agent.selected.clone();
    let rt = wb.agent.rt(&id)?;
    let sid = wb.agent.conns.get(&id)?.session.clone();
    let turns: Vec<_> = rt.turns().iter().filter(|t| super::is_chat_turn(rt, t.id) && sid.as_ref().is_none_or(|s| *s == t.session)).collect();
    let t = match wb.agent.review.selected_turn {
        Some(t) => turns.iter().find(|x| x.id == t).copied(),
        None => turns.iter().rev().find(|t| !t.files.is_empty()).copied().or(turns.last().copied()),
    }?;
    Some((id, t.id))
}

pub(crate) fn rel_of(root: Option<&Path>, p: &Path) -> String {
    match root.and_then(|r| p.strip_prefix(r).ok()) {
        Some(r) => r.to_string_lossy().replace('\\', "/"),
        None => p.display().to_string(),
    }
}

/// Compute (or reuse) the review of the target turn.
pub fn compute(wb: &mut Workbench) -> Option<Computed> {
    let (conn, turn) = target(wb)?;
    let root = super::hostfs::root_display(wb);
    let (files, group) = {
        let rt = wb.agent.rt(&conn)?;
        let t = rt.turn(turn)?;
        (t.files.clone(), t.group)
    };
    let mut sig: u64 = turn.0 ^ (wb.agent.review.generation << 32);
    for p in files.keys() {
        if let Some(d) = super::hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i)) {
            sig = sig.wrapping_mul(31).wrapping_add(d.buffer.version());
        }
    }
    if let Some(c) = &wb.agent.review.cache
        && c.sig == sig
        && c.turn == turn
        && c.conn == conn
    {
        return Some(c.clone());
    }
    let mut changes = Vec::new();
    let mut missing = Vec::new();
    for (p, tf) in &files {
        let rel = rel_of(root.as_deref(), p);
        match super::hostfs::doc_of(wb, p).and_then(|i| wb.docs.get(i)) {
            Some(d) => match FileChange::from_buffer(p.clone(), rel, &d.buffer, tf, group) {
                Some(mut fc) => {
                    fc.outside_workspace = root.as_ref().is_some_and(|r| !super::hostfs::within(wb, p, r));
                    if d.deleted_on_disk {
                        fc.after = None;
                    }
                    changes.push(fc);
                }
                None => missing.push((p.clone(), "the text before this turn is no longer in memory (undo history evicted)".to_string())),
            },
            None => missing.push((p.clone(), "the document was closed; its history is gone".to_string())),
        }
    }
    let (audit, side_effects, evidence, claim) = {
        let rt = wb.agent.rt(&conn)?;
        let audit = wb.agent.audits.get(&(conn.clone(), turn)).map(|a| a.flags.clone()).unwrap_or_default();
        let se = rv::side_effects(rt.activity(), turn);
        let ev = rv::evidence(rt.activity(), turn);
        // The agent's own summary: its last message of the turn (a claim).
        let claim = rt.turn(turn).and_then(|t| rt.session(&t.session)).and_then(|s| {
            let mut user_seen = 0usize;
            let n_user = rt.turns().iter().filter(|x| x.session == s.id && x.id <= turn).count();
            let mut last = None;
            for it in &s.transcript {
                match it {
                    ferrum_agent::runtime::TranscriptItem::User(_) => user_seen += 1,
                    ferrum_agent::runtime::TranscriptItem::Agent { text, .. } if user_seen == n_user => last = Some(text.clone()),
                    _ => {}
                }
            }
            last
        });
        (audit, se, ev, claim)
    };
    let unverified = audit.iter().any(|f| matches!(f.flag, ferrum_agent::audit::Flag::NoVerification { .. }));
    let input = rv::ReviewInput { files: changes, sensitive: wb.agent.settings.sensitive(), audit, side_effects: side_effects.clone() };
    let review = rv::review(&input);
    let mut revert = Vec::new();
    for p in files.keys() {
        if let Some(id) = super::hostfs::doc_of(wb, p)
            && let Some(d) = wb.docs.get_mut(id)
        {
            revert.push((p.clone(), rv::can_revert(&mut d.buffer, group)));
        }
    }
    let c = Computed { conn, turn, group, review: Arc::new(review), evidence, side_effects, unverified, revert, missing, claim, sig };
    wb.agent.review.cache = Some(c.clone());
    // unread markers for the editor gutter
    {
        let mut d = wb.agent.decor.borrow_mut();
        d.unread.clear();
        for f in &c.review.files {
            let rows: Vec<std::ops::Range<u32>> = f.hunks.iter().filter(|h| !h.class.collapsible() && !wb.agent.review.state.is_reviewed(h)).map(|h| h.new_lines.start as u32..(h.new_lines.end.max(h.new_lines.start + 1)) as u32).collect();
            if !rows.is_empty() {
                d.unread.insert(f.path.clone(), rows);
            }
        }
    }
    Some(c)
}

/// The grammars of `group` arrived (loaded by any thread, or installed: components). A review
/// computed while the group was not loaded classified its files as plain text and is remembered as
/// such: when the turn under review holds a file of the group, it is computed again, with
/// [`compute`]. Only the selected chat's turn has a computed review (another chat's is computed
/// when it is shown).
pub fn grammar_arrived(wb: &mut Workbench, group: ferrum_syntax::GrammarGroup) {
    let Some(c) = &wb.agent.review.cache else { return };
    let holds = c.review.files.iter().any(|f| wb.docs.registry.by_path(&f.path).and_then(|l| l.group()) == Some(group));
    if !holds {
        return;
    }
    log::debug!("review: {} arrived; computed again", group.id());
    wb.agent.review.invalidate();
    wb.agent.review.colours += 1;
    let _ = compute(wb);
}

pub fn open_last(wb: &mut Workbench, cx: &mut Cx) {
    // a terminal chat on screen: opening Review compares the folder with its snapshot
    if let Some(id) = super::termchat::shown(wb).map(|c| c.id.clone()) {
        super::termchat::review::refresh(wb, &id);
    }
    wb.agent.review.selected_turn = None;
    show(wb, cx);
}

pub fn show(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(i) = wb.aux.index_of(REVIEW_ID) {
        wb.aux.active = i;
    }
    wb.aux.visible = true;
    wb.focus_aux(cx);
    wb.agent.review.invalidate();
    cx.request_redraw();
}

fn arg_turn(wb: &mut Workbench, a: &Value) {
    if let Some(t) = a.get("turn").and_then(Value::as_u64) {
        wb.agent.review.selected_turn = Some(TurnId(t));
    }
}

/// Keep: accept the turn's changes (marks every hunk reviewed).
pub fn keep_turn_cmd(wb: &mut Workbench, _cx: &mut Cx, a: &Value) {
    // a terminal chat on screen has no turns: nothing of a hidden chat's
    if super::termchat::shown(wb).is_some() {
        return;
    }
    arg_turn(wb, a);
    let Some(c) = compute(wb) else { return };
    for f in &c.review.files {
        for h in &f.hunks {
            wb.agent.review.state.mark_reviewed(h.key);
        }
        wb.agent.review.decided_of(&c, &f.path, "kept");
    }
    // a file whose earlier text is gone holds the agent's change, unless it was undone before
    let mut n = c.review.files.len();
    for (p, _) in &c.missing {
        if !wb.agent.review.decided_in_turn(c.group, p).is_some_and(|w| w.starts_with("reverted")) {
            wb.agent.review.decided_of(&c, p, "kept");
            n += 1;
        }
    }
    wb.agent.review.last_action = Some(format!("Kept the changes of turn {} ({n} file{}).", c.turn.0, if n == 1 { "" } else { "s" }));
    wb.agent.review.invalidate();
    wb.agent.decor_dirty = true;
}

/// Files the turn created that still exist (a revert empties their buffer; deleting them is
/// offered instead).
fn created_files(wb: &Workbench, conn: &str, turn: TurnId) -> Vec<PathBuf> {
    let Some(rt) = wb.agent.rt(conn) else { return vec![] };
    let mut out: Vec<PathBuf> = rt.turn(turn).map(|t| t.files.iter().filter(|(_, f)| f.created).map(|(p, _)| p.clone()).collect()).unwrap_or_default();
    for e in rt.activity().turn_entries(turn) {
        if let ferrum_agent::activity::Kind::Create { path } = &e.kind
            && e.provenance != ferrum_agent::activity::Provenance::Claimed
            && !out.contains(path)
        {
            out.push(path.clone());
        }
    }
    // still there, as the folder's host says (a remote path not reported yet stays listed)
    out.retain(|p| super::hostfs::info(wb, p).is_none_or(|i| i.is_file));
    out
}

/// Revert This Turn: all files or nothing (the op log's cross-file group revert). Reverted
/// documents that had no tab (preloaded for the agent) are opened in one, so the unsaved
/// revert is visible; files the turn created are offered for deletion (a revert would only
/// empty them).
pub fn revert_turn_cmd(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    // a terminal chat on screen has no turns: nothing of a hidden chat's
    if super::termchat::shown(wb).is_some() {
        return;
    }
    arg_turn(wb, a);
    let Some(c) = compute(wb) else { return };
    let not_undone = if c.side_effects.is_empty() { String::new() } else { format!(" Not undone: {}.", c.side_effects.join("; ")) };
    match wb.revert_group_everywhere(c.group) {
        Ok(docs) if crate::agent_mode::is_agent(wb) => {
            // Agent Mode: no tab can show an unsaved revert, so the reverted files are saved
            // at once
            save_reverted(wb, cx, &docs);
            for f in &c.review.files {
                wb.agent.review.decided_of(&c, &f.path, "reverted (whole turn)");
            }
            let created = created_files(wb, &c.conn, c.turn);
            let msg = format!(
                "Restored {} file{} on disk to what they were before turn {}. Commands that ran are not undone.{not_undone}",
                docs.len(),
                if docs.len() == 1 { "" } else { "s" },
                c.turn.0
            );
            if !created.is_empty() {
                let actions = vec![ToastAction::new("Delete Files the Agent Created\u{2026}", "agent.deleteCreatedFiles", Value::Null)];
                wb.toasts.push_keyed("agent.revert", Level::Info, &msg, actions, true);
            }
            wb.agent.review.created = created;
            wb.agent.review.last_action = Some(msg);
        }
        Ok(docs) => {
            for id in &docs {
                if wb.docs.get(*id).is_some_and(|d| d.views == 0) {
                    let focus = wb.focus;
                    wb.open_doc(cx, *id, crate::workbench::OpenOptions { preview: false, focus: false, ..Default::default() });
                    wb.focus = focus;
                    wb.agent.kept.remove(id);
                }
            }
            for f in &c.review.files {
                wb.agent.review.decided_of(&c, &f.path, "reverted (whole turn)");
            }
            let created = created_files(wb, &c.conn, c.turn);
            let msg = format!(
                "Reverted turn {} in {} file{}. The files on disk keep the agent's version until you save (they are open in tabs).{not_undone}",
                c.turn.0,
                docs.len(),
                if docs.len() == 1 { "" } else { "s" }
            );
            let mut actions = vec![ToastAction::new("Save All", "workbench.action.files.saveAll", Value::Null)];
            if !created.is_empty() {
                actions.push(ToastAction::new("Delete Files the Agent Created\u{2026}", "agent.deleteCreatedFiles", Value::Null));
            }
            wb.toasts.push_keyed("agent.revert", Level::Info, &msg, actions, !created.is_empty());
            wb.agent.review.created = created;
            wb.agent.review.last_action = Some(msg);
        }
        Err(conflicts) => {
            let list: Vec<String> = conflicts.iter().take(8).map(|(t, r, who)| format!("{t} bytes {}..{} ({who})", r.start, r.end)).collect();
            let msg = format!("Turn {} cannot be reverted alone: later edits depend on it: {}. Nothing was changed.{not_undone}", c.turn.0, list.join(", "));
            wb.notify(Level::Warning, &msg);
            wb.agent.review.last_action = Some(msg);
        }
    }
    wb.agent.review.invalidate();
    wb.agent.decor_dirty = true;
}

/// Agent: Delete Files the Agent Created (after Revert This Turn): a dialog lists them;
/// Cancel is the default, deleting is irreversible.
pub fn delete_created_cmd(wb: &mut Workbench, _cx: &mut Cx, _a: &Value) {
    let files: Vec<PathBuf> = wb.agent.review.created.iter().filter(|p| super::hostfs::info(wb, p).is_none_or(|i| i.is_file)).cloned().collect();
    if files.is_empty() {
        return;
    }
    let names: Vec<String> = files.iter().map(|p| crate::pathfmt::path(p)).collect();
    // Through the explorer's own delete (a background file operation): to the trash, or
    // permanently only when the trash is turned off (`files.enableTrash`), and then the
    // dialog says so.
    let trash = wb.settings.get_bool("files.enableTrash");
    let how = if trash { "Deleting moves them to the trash (you can restore them from there)." } else { "Trash is turned off (files.enableTrash): deleting removes them from disk permanently." };
    let detail = format!("{}\nThe agent created these files during the reverted turn. {how}", crate::pathfmt::path_list(&names, 10));
    let m = crate::modal::Modal::new(
        &format!("Delete {} file{} the agent created?", files.len(), if files.len() == 1 { "" } else { "s" }),
        &detail,
        &[if trash { "Move to Trash" } else { "Delete Permanently" }, "Cancel"],
        1,
        move |wb, _cx, choice| {
            if choice != 0 {
                return;
            }
            let mut failed = Vec::new();
            for p in &files {
                if let Some(id) = super::hostfs::doc_of(wb, p)
                    && wb.docs.get(id).is_some_and(|d| d.views == 0)
                {
                    wb.drop_doc(id);
                }
                // the explorer's own delete, on the folder's host (a remote folder: the
                // server moves it to the distribution's trash)
                let Some(hp) = super::hostfs::host_path(wb, p) else {
                    failed.push(format!("{}: not a path of this folder's host", crate::pathfmt::path(p)));
                    continue;
                };
                match wb.workspace.as_mut() {
                    Some(ws) if trash => {
                        ws.tree.delete(&hp);
                    }
                    Some(ws) => {
                        ws.tree.delete_permanently(&hp);
                    }
                    None => failed.push(format!("{}: no folder is open", crate::pathfmt::path(p))),
                }
            }
            wb.agent.review.created.clear();
            wb.toasts.dismiss_key("agent.revert");
            if !failed.is_empty() {
                wb.notify(Level::Warning, &format!("Some files could not be deleted: {}", failed.join("; ")));
            }
            wb.agent.review.invalidate();
        },
    );
    // Cancel stays the default either way; a permanent delete also needs the deliberate move.
    wb.show_modal(if trash { m } else { m.irreversible(0) });
}

/// Agent Mode: save the documents a revert changed through the save pipeline (Save All's
/// kind: a conflicted one is skipped with the existing message; no format on save, as no
/// language server exists in Agent Mode). `SavedByFerrum` records each save, so the next
/// turn's Review attributes it "saved by you".
fn save_reverted(wb: &mut Workbench, cx: &mut Cx, docs: &[crate::docs::DocId]) {
    for id in docs {
        if wb.docs.get(*id).is_some_and(|d| d.is_dirty()) {
            wb.save_doc(cx, *id, crate::docs::lane::SaveKind::SaveAll);
        }
    }
}

/// Revert one file: the turn's group in that document only (Agent Mode: saved at once).
pub fn revert_file(wb: &mut Workbench, cx: &mut Cx, path: &Path) {
    let Some(c) = compute(wb) else { return };
    let Some(id) = super::hostfs::doc_of(wb, path) else { return };
    let r = {
        let Some(d) = wb.docs.get_mut(id) else { return };
        match d.buffer.check_revert_group(c.group) {
            Ok(()) => {
                d.buffer.break_undo_group();
                let r = d.buffer.with_context(EditContext::new(Author::Human, GroupId::fresh()), |b| b.revert_group(c.group));
                d.buffer.break_undo_group();
                r.map_err(|e| e.to_string())
            }
            Err(e) => Err(format!("{e}")),
        }
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match r {
        Ok(edits) => {
            wb.notify_edit(id, None, &edits, EditOrigin::Command);
            wb.agent.review.decided_of(&c, path, "reverted");
            if crate::agent_mode::is_agent(wb) {
                save_reverted(wb, cx, &[id]);
                wb.agent.review.last_action = Some(format!("Restored {name} on disk to what it was before this turn."));
            } else {
                wb.agent.review.last_action = Some(format!("Reverted the turn's changes to {name} (the disk keeps them until you save)."));
            }
        }
        Err(e) => wb.agent.review.last_action = Some(format!("{name} cannot be reverted alone: {e}. Nothing was changed.")),
    }
    wb.agent.review.invalidate();
}

/// Revert one hunk: replace its new lines with its old text (refused when the document
/// changed since the review was computed). Agent Mode: that file is saved at once.
pub fn revert_hunk(wb: &mut Workbench, cx: &mut Cx, path: &Path, key: HunkKey) {
    let Some(c) = compute(wb) else { return };
    let Some(f) = c.review.files.iter().find(|f| f.path == path) else { return };
    let Some(h) = f.hunks.iter().find(|h| h.key == key) else { return };
    let Some(id) = super::hostfs::doc_of(wb, path) else { return };
    let Some(d) = wb.docs.get(id) else { return };
    let b = &d.buffer;
    let max = b.max_row() as usize + 1;
    let start = if h.new_lines.start >= max { b.len_bytes() } else { b.line_start(h.new_lines.start as u32) };
    let end = if h.new_lines.end >= max { b.len_bytes() } else { b.line_start(h.new_lines.end as u32) };
    let version = b.version();
    let r = wb.apply_edits(id, &[(start..end, h.old_text.clone())], EditOrigin::Command, Some(version), UndoGroup::Separate);
    if r.is_ok() {
        wb.agent.review.decided_of(&c, path, "one hunk reverted");
    }
    let agent_mode = crate::agent_mode::is_agent(wb);
    if r.is_ok() && agent_mode {
        save_reverted(wb, cx, &[id]);
    }
    wb.agent.review.last_action = Some(match r {
        Ok(_) if agent_mode => "Restored one hunk on disk to what it was before this turn.".into(),
        Ok(_) => "Reverted one hunk (the disk keeps it until you save).".into(),
        Err(e) => format!("The hunk could not be reverted: {e:?}"),
    });
    wb.agent.review.invalidate();
}

/// `agent.revertFile {"path"}`: Revert File on the turn under review.
pub fn revert_file_cmd(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    // a terminal chat on screen has no turns: nothing of a hidden chat's
    if super::termchat::shown(wb).is_some() {
        return;
    }
    arg_turn(wb, a);
    if let Some(p) = a.get("path").and_then(Value::as_str) {
        revert_file(wb, cx, Path::new(p));
    }
}

/// `agent.revertHunk {"path", "hunk": n}`: Revert Hunk on the n-th hunk of that file in the
/// turn under review.
pub fn revert_hunk_cmd(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    // as `revert_file_cmd`
    if super::termchat::shown(wb).is_some() {
        return;
    }
    arg_turn(wb, a);
    let Some(p) = a.get("path").and_then(Value::as_str).map(PathBuf::from) else { return };
    let n = a.get("hunk").and_then(Value::as_u64).unwrap_or(0) as usize;
    let Some(c) = compute(wb) else { return };
    let Some(key) = c.review.files.iter().find(|f| f.path == p).and_then(|f| f.hunks.get(n)).map(|h| h.key) else { return };
    revert_hunk(wb, cx, &p, key);
}

/// Replay: `{"step": k}` (or `{"delta": ±1}`), opens the document state at that step.
pub fn replay_cmd(wb: &mut Workbench, cx: &mut Cx, a: &Value) {
    // no replay of a hidden chat's turn while a terminal chat is on screen
    if super::termchat::shown(wb).is_some() {
        return;
    }
    arg_turn(wb, a);
    let Some(c) = compute(wb) else { return };
    let (n, step_text, doc_text, path, k) = {
        let Some(rt) = wb.agent.rt(&c.conn) else { return };
        let Some(t) = rt.turn(c.turn) else { return };
        let rp = ferrum_agent::replay::Replay::new(rt.activity(), c.turn, &t.files);
        let n = rp.len();
        if n == 0 {
            return;
        }
        let cur = wb.agent.review.replay_step.unwrap_or(n - 1);
        let k = match (a.get("step").and_then(Value::as_u64), a.get("delta").and_then(Value::as_i64)) {
            (Some(s), _) => (s as usize).min(n - 1),
            (_, Some(d)) => (cur as i64 + d).clamp(0, n as i64 - 1) as usize,
            _ => cur,
        };
        let e = rp.entry(k);
        let step_text = e.and_then(|e| super::chat::entry_text(wb, &c.conn, e)).unwrap_or_else(|| "(turn boundary)".into());
        let path = e.and_then(|e| e.kind.path().cloned()).filter(|p| t.files.contains_key(p)).or_else(|| t.files.keys().next().cloned());
        let doc_text = path.as_ref().map(|p| rp.text_at(k, p, &Lookup(wb)));
        (n, step_text, doc_text, path, k)
    };
    let (n, step_text, doc_text, path, k) = (n, step_text, doc_text, path, k);
    wb.agent.review.replay_step = Some(k);
    let (Some(path), Some(at)) = (path, doc_text) else {
        wb.agent.review.last_action = Some(format!("Step {}/{n}: {step_text}", k + 1));
        return;
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match at {
        ferrum_agent::replay::DocAt::Text(t) => {
            let key = format!("agent-replay:{}", path.display());
            let id = wb.docs.open_virtual(&key, &format!("{name} (Turn {} \u{2014} step {}/{n})", c.turn.0, k + 1), "Replay of an agent turn");
            if let Some(d) = wb.docs.get_mut(id) {
                d.virtual_name = Some(format!("{name} (Turn {} \u{2014} step {}/{n})", c.turn.0, k + 1));
            }
            let lang = wb.docs.registry.detect(Some(&path), None);
            let _ = wb.replace_text(id, &ferrum_text::Rope::from(t.as_str()), EditOrigin::Virtual);
            wb.docs.mark_clean(id);
            if wb.docs.get(id).is_some_and(|d| d.language.id != lang.id) {
                wb.docs.set_language(id, lang);
            }
            let focus = wb.focus;
            wb.open_doc(cx, id, crate::workbench::OpenOptions { preview: true, focus: false, ..Default::default() });
            wb.focus = focus;
            wb.agent.review.last_action = Some(format!("Step {}/{n}: {step_text}", k + 1));
        }
        ferrum_agent::replay::DocAt::NotAvailable(why) => {
            wb.agent.review.last_action = Some(format!("Step {}/{n}: {step_text} \u{2014} {name} at this step is not available: {why}", k + 1));
        }
    }
}

pub fn mark(wb: &mut Workbench, key: HunkKey, reviewed: bool) {
    if reviewed {
        wb.agent.review.state.mark_reviewed(key);
    } else {
        wb.agent.review.state.unmark(key);
    }
    wb.agent.review.invalidate();
    wb.agent.decor_dirty = true;
}

/// The Review lines of the turn's unattributed changes (dangerous ones first).
pub fn unannounced_lines(wb: &Workbench) -> Option<(Vec<(String, bool)>, bool)> {
    let (conn, turn) = target(wb)?;
    let root = super::hostfs::root_display(wb);
    let (v, truncated) = super::guard::unannounced(wb, &conn, turn)?;
    let lines = v
        .iter()
        .filter(|u| u.saved.is_none())
        .map(|u| {
            let rel = crate::pathfmt::escape(&rel_of(root.as_deref(), &u.path));
            match u.dangerous {
                Some(why) => (format!("\u{26a0} {rel} {} \u{2014} DANGEROUS: {why}", u.change), true),
                None => (format!("{rel} {} \u{2014} not reported by the agent", u.change), false),
            }
        })
        .collect();
    Some((lines, truncated))
}

/// What Ferrum's own save pipeline wrote during the turn (attributed with certainty: shown
/// apart from the unannounced changes, collapsed into one line).
pub fn saved_lines(wb: &Workbench) -> Option<Vec<String>> {
    let (conn, turn) = target(wb)?;
    let root = super::hostfs::root_display(wb);
    let (v, _) = super::guard::unannounced(wb, &conn, turn)?;
    Some(
        v.iter()
            .filter_map(|u| {
                let how = u.saved?;
                let rel = crate::pathfmt::escape(&rel_of(root.as_deref(), &u.path));
                Some(format!("{rel} \u{2014} {how}{}", if u.dangerous.is_some() { " (a control file)" } else { "" }))
            })
            .collect(),
    )
}

pub fn dump(wb: &Workbench) -> Value {
    let r = &wb.agent.review;
    let c = r.cache.as_ref();
    json!({
        "external": r.external.as_ref().map(|x| json!({"origin": x.origin, "files": x.review.files.iter().map(|f| f.rel.clone()).collect::<Vec<_>>()})),
        "unannounced": unannounced_lines(wb).map(|(l, _)| l.into_iter().map(|x| x.0).collect::<Vec<_>>()),
        "savedInFerrum": saved_lines(wb),
        "generation": r.generation,
        "turn": c.map(|c| c.turn.0),
        "files": c.map(|c| c.review.order.iter().filter_map(|&i| c.review.files.get(i)).map(|f| json!({
            "rel": f.rel, "score": f.score, "class": format!("{:?}", f.file_class).split([' ', '{']).next().unwrap_or("").to_string(),
            "reasons": f.facts.iter().map(|x| x.reason.clone()).collect::<Vec<_>>(),
            "hunks": f.hunks.len(),
            "unread": f.hunks.iter().filter(|h| !h.class.collapsible() && !r.state.is_reviewed(h)).count(),
            "collapsed": f.hunks.iter().filter(|h| h.class.collapsible()).count(),
            "keys": f.hunks.iter().map(|h| h.key.0.to_string()).collect::<Vec<_>>(),
        })).collect::<Vec<_>>()),
        "unread": c.map(|c| r.state.unread(&c.review)),
        "evidence": c.map(|c| c.evidence.iter().map(|e| json!({"text": e.text, "passed": e.passed, "claimed": e.claimed})).collect::<Vec<_>>()),
        "sideEffects": c.map(|c| c.side_effects.clone()),
        "revertable": c.map(|c| c.revert.iter().map(|(p, v)| json!([p.display().to_string(), format!("{v:?}").split(['(', ' ']).next().unwrap_or("").to_string()])).collect::<Vec<_>>()),
        "missing": c.map(|c| c.missing.iter().map(|m| m.1.clone()).collect::<Vec<_>>()),
        "claim": c.and_then(|c| c.claim.clone()),
        "lastAction": r.last_action,
        "created": r.created.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "replayStep": r.replay_step,
    })
}

// ---------------------------------------------------------------- the view

#[derive(Clone, Debug, PartialEq)]
enum Act {
    TabChat,
    /// The header's History button: the chat list picker.
    History,
    PickTurn,
    /// A terminal chat's list: compare the folder again.
    Refresh,
    /// A terminal chat's row: its changes in the repository.
    OpenChanges(PathBuf),
    Keep,
    Revert,
    ReplayPrev,
    ReplayNext,
    ToggleFile(PathBuf),
    OpenFile(PathBuf, u32),
    RevertFile(PathBuf),
    Mark(HunkKey, bool),
    RevertHunk(PathBuf, HunkKey),
    ExpandCollapsed(PathBuf),
    /// Show or hide the checks behind the summary line.
    Details,
    /// Back from external changes to the chat's turns.
    ExtBack,
    ExtDiff(String),
    ExtRevert(String),
}

/// Syntax colours of one hunk side: per line, the style runs.
type HunkColours = std::rc::Rc<Vec<Vec<(std::ops::Range<usize>, TextStyle)>>>;

#[derive(Default)]
pub struct ReviewView {
    acts: Vec<(Rect, Act)>,
    hover: Option<usize>,
    focus: Option<usize>,
    /// The labels of the header tabs painted with the keyboard focus ring.
    ring: Vec<&'static str>,
    focused: bool,
    scroll: f32,
    content_h: f32,
    expanded: BTreeMap<PathBuf, bool>,
    /// What the last paint of a terminal chat's list drew (dump-state).
    term_dump: Option<Value>,
    show_collapsed: BTreeMap<PathBuf, bool>,
    /// The checks behind the summary line are shown.
    show_checks: bool,
    rect: Rect,
    /// Painted in Agent Mode's side pane: no header tabs, no
    /// Replay, the pane's hunk painter with syntax colours.
    pub pane: bool,
    /// The file to scroll to (and expand) on the next paint.
    reveal: Option<PathBuf>,
    /// Syntax colours per hunk side (hunk key, new side), computed within the chat frame's
    /// layout budget; a hunk not highlighted yet is painted plain and repainted once.
    hl: std::collections::HashMap<(u64, bool), HunkColours>,
    /// `ReviewState::colours` the colours were computed at (a grammar that arrived since clears them).
    hl_colours: u64,
    /// The last paint: hunks painted, of them highlighted, waiting for colours.
    pub painted_hunks: usize,
    pub painted_highlighted: usize,
    pub painted_pending: usize,
}

impl ReviewView {
    pub fn new() -> Self {
        Self::default()
    }
    /// The pane's review: `file` is scrolled to and expanded on the next paint.
    pub fn reveal(&mut self, file: Option<PathBuf>) {
        if let Some(f) = &file {
            self.expanded.insert(f.clone(), true);
        } else {
            self.scroll = 0.0;
        }
        self.reveal = file;
        self.focus = None;
    }
    pub fn set_focused(&mut self, f: bool) {
        self.focused = f;
    }
    fn push(&mut self, r: Rect, a: Act) -> usize {
        self.acts.push((r, a));
        self.acts.len() - 1
    }
    fn hot(&self, i: usize) -> bool {
        self.hover == Some(i) || (self.focused && self.focus == Some(i))
    }
    #[allow(clippy::too_many_arguments)]
    fn button(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, x: f32, y: f32, label: &str, a: Act, primary: bool) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        // the side pane holds no Ember element
        let primary = primary && !self.pane;
        let l = cx.text().shape(label, FontId::UI, m.ui, if primary { th.button_fg } else { th.button_secondary_fg });
        let r = Rect::new(x, y, l.width() + m.px(16.0), m.px(24.0));
        let i = self.push(r, a);
        let bg = if primary { if self.hot(i) { th.button_hover_bg } else { th.button_bg } } else if self.hot(i) { th.list_hover_bg.lerp(th.fg, 0.1) } else { th.button_secondary_bg };
        scene.fill_rounded(r, 2.0, bg);
        if self.focused && self.focus == Some(i) {
            scene.border(r.inset(-1.0), 1.0, 3.0, th.focus_border);
        }
        scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y), r.h);
        r.right() + m.px(6.0)
    }
}

/// The CHAT / REVIEW tabs of the container title row; returns nothing (registers acts).
/// The chat container's header: the panel header row plus 4 px (44
/// px at the comfortable density), above the view's content rect `content`.
pub fn header_rect(m: &crate::workbench::Metrics, content: Rect) -> Rect {
    Rect::new(content.x, content.y - m.panel_header_h, content.w, m.panel_header_h + m.px(4.0))
}

/// The view's content under [`header_rect`].
pub fn below_header(m: &crate::workbench::Metrics, content: Rect) -> Rect {
    let d = m.px(4.0);
    Rect::new(content.x, content.y + d, content.w, (content.h - d).max(0.0))
}

/// Where the header's text tabs are: Chat, Review (with the count of files to review),
/// History (a button that opens the chat list); 16 px apart from 16 px in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tab {
    Chat = 0,
    Review = 1,
    History = 2,
}

pub struct HeaderTabs {
    pub chat: Rect,
    pub review: Rect,
    pub history: Rect,
    pub count: usize,
}

/// Files the review would show (the last turn that changed files): the Review tab's pill.
pub fn review_count(wb: &Workbench) -> usize {
    // a terminal chat on screen: the rows of its last comparison with the folder
    if let Some(c) = super::termchat::shown(wb) {
        return super::termchat::review::count(wb, &c.id);
    }
    let Some((conn, turn)) = target(wb) else { return 0 };
    wb.agent.rt(&conn).and_then(|rt| rt.turn(turn)).map_or(0, |t| t.files.len())
}

fn tab_font(on: bool) -> FontId {
    if on { crate::workbench::UI_SEMIBOLD } else { FontId::UI }
}

pub fn header_tabs(wb: &Workbench, cx: &mut Cx, header: Rect) -> HeaderTabs {
    let m = wb.m;
    let th = &wb.theme;
    let count = review_count(wb);
    let mut x = header.x + m.px(16.0);
    let mut out = [Rect::ZERO; 3];
    for (i, label) in ["Agent", "Review", "History"].iter().enumerate() {
        // widths with the semibold face, so a tab does not move when it becomes active
        let mut w = cx.text().shape(label, tab_font(true), m.ui, th.fg).width();
        if i == 1 && count > 0 {
            w += m.px(6.0) + cx.text().shape(&count.to_string(), FontId::UI_MEDIUM, m.px(11.0), th.fg).width() + m.px(12.0);
        }
        out[i] = Rect::new(x, header.y, w.ceil(), header.h - 1.0);
        x += w.ceil() + m.px(16.0);
    }
    HeaderTabs { chat: out[0], review: out[1], history: out[2], count }
}

/// Paint the header: the tabs (active `ui.strong` ivory with a 2 px ivory underline on the
/// header's bottom line, inactive `panelTitle.inactiveForeground`), the Review pill, the
/// 1 px divider. `active`: the underlined tab. `hot` / `focus`: Chat, Review, History.
#[allow(clippy::too_many_arguments)]
pub fn paint_header(wb: &Workbench, scene: &mut Scene, cx: &mut Cx, header: Rect, tabs: &HeaderTabs, active: Tab, hot: [bool; 3], focus: [bool; 3]) {
    let th = &wb.theme;
    let m = wb.m;
    scene.fill_rect(Rect::new(header.x, header.bottom() - 1.0, header.w, 1.0), th.panel_divider);
    for (i, (label, r)) in [("Agent", tabs.chat), ("Review", tabs.review), ("History", tabs.history)].into_iter().enumerate() {
        let on = i == active as usize;
        let fg = if on { th.panel_title_active_fg } else if hot[i] { th.fg } else { th.panel_title_inactive_fg };
        let l = cx.text().shape(label, tab_font(on), m.ui, fg);
        scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
        if i == 1 && tabs.count > 0 {
            let n = cx.text().shape(&tabs.count.to_string(), FontId::UI_MEDIUM, m.px(11.0), th.badge_fg);
            let ph = m.px(16.0);
            let pr = Rect::new(r.x + l.width() + m.px(6.0), (r.y + (r.h - ph) * 0.5).round(), n.width() + m.px(12.0), ph);
            scene.fill_rounded(pr, m.px(8.0), th.badge_bg);
            scene.draw_text_line(&n, Point::new(pr.x + m.px(6.0), pr.y), pr.h);
        }
        if on {
            scene.fill_rounded(Rect::new(r.x, header.bottom() - m.px(2.0), r.w, m.px(2.0)), m.px(1.0), th.panel_title_active_border);
        }
        if focus[i] {
            crate::view_kit::focus_ring(scene, th, &m, Rect::new(r.x - m.px(4.0), r.y + m.px(9.0), r.w + m.px(8.0), r.h - m.px(18.0)), m.px(4.0));
        }
    }
}

impl SidebarView for ReviewView {
    fn id(&self) -> &'static str {
        REVIEW_ID
    }
    fn title(&self) -> String {
        "Review".into()
    }
    fn icon(&self) -> Icon {
        Icon::SourceControl
    }
    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
    }
    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("agentReviewFocus", focused);
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        self.acts.clear();
        self.rect = rect;
        let th = wb.theme.clone();
        let m = wb.m;
        // the pane paints its own header: no tabs there
        let rect = if self.pane {
            rect
        } else {
            let header = header_rect(&m, rect);
            let rect = below_header(&m, rect);
            let tabs = header_tabs(wb, cx, header);
            let kc = self.push(tabs.chat, Act::TabChat);
            let kh = self.push(tabs.history, Act::History);
            let hot = [self.hover == Some(kc), false, self.hover == Some(kh)];
            let foc = [self.focused && self.focus == Some(kc), false, self.focused && self.focus == Some(kh)];
            paint_header(wb, scene, cx, header, &tabs, Tab::Review, hot, foc);
            self.ring = [(foc[0], "Agent"), (foc[2], "History")].into_iter().filter(|(f, _)| *f).map(|(_, l)| l).collect();
            rect
        };
        self.rect = rect;
        self.painted_hunks = 0;
        self.painted_highlighted = 0;
        self.painted_pending = 0;
        let mut reveal_y: Option<f32> = None;
        let deadline = ferrum_platform::process::thread_cpu_ns().map(|t| t + super::chat::CHAT_LAYOUT_BUDGET_NS);
        let pad = m.px(12.0);
        let w = rect.w - pad * 2.0;
        scene.push_clip(rect);
        let mut y = rect.y + m.px(8.0) - self.scroll;
        let x = rect.x + pad;
        let text = |cx: &mut Cx, t: &str, c: Color, size: f32| cx.text().shape(t, FontId::UI, size, c);
        if let Some(ext) = wb.agent.review.external.clone() {
            self.paint_external(wb, scene, cx, &ext, x, y, w);
            scene.pop_clip();
            return;
        }
        self.term_dump = None;
        // a terminal chat on screen: its list is the folder's changes since it started
        if let Some(id) = super::termchat::shown(wb).map(|c| c.id.clone()) {
            self.paint_terminal(wb, scene, cx, &id, rect, x, y, w);
            scene.pop_clip();
            return;
        }
        let Some(c) = compute(wb) else {
            let l = text(cx, "Nothing to review yet. An agent's changes show here after its turn.", th.desc_fg, m.ui);
            scene.draw_text_line(&l, Point::new(x, y), m.px(22.0));
            scene.pop_clip();
            return;
        };
        let name = wb.agent.display_name(&c.conn);
        // header: turn picker
        let hl = text(cx, &format!("Turn {} \u{25be}", c.turn.0), th.fg, m.ui + 1.0);
        let hr = Rect::new(x, y, hl.width() + m.px(8.0), m.px(24.0));
        let k = self.push(hr, Act::PickTurn);
        if self.hot(k) {
            scene.fill_rounded(hr, 3.0, th.list_hover_bg);
        }
        scene.draw_text_line(&hl, Point::new(hr.x + m.px(4.0), hr.y), hr.h);
        let unread = wb.agent.review.state.unread(&c.review);
        let sum = text(cx, &format!("{} file{} changed \u{00b7} {unread} unread", c.review.files.len(), if c.review.files.len() == 1 { "" } else { "s" }), th.desc_fg, m.ui_small + 1.0);
        scene.draw_text_line(&sum, Point::new(hr.right() + m.px(8.0), y), m.px(24.0));
        y += m.px(30.0);
        // actions
        let mut bx = x;
        bx = self.button(scene, cx, wb, bx, y, "Keep", Act::Keep, true);
        bx = self.button(scene, cx, wb, bx, y, "Revert This Turn", Act::Revert, false);
        // Replay needs an editor: not in Agent Mode's pane
        if !self.pane {
            bx = self.button(scene, cx, wb, bx, y, "\u{25c0}", Act::ReplayPrev, false);
            let _ = self.button(scene, cx, wb, bx, y, "Replay \u{25b6}", Act::ReplayNext, false);
        }
        y += m.px(32.0);
        if let Some(a) = wb.agent.review.last_action.clone() {
            let st = crate::lsp::markdown::Style { th: &th, m: &m, fg: th.fg, default_lang: None };
            let l = crate::lsp::markdown::layout(cx, &crate::lsp::markdown::plain(&a), &st, w);
            crate::lsp::markdown::paint(scene, &l, Point::new(x, y), 0.0, rect);
            y += l.height + m.px(8.0);
        }
        // Facts and claims
        let para = |cx: &mut Cx, scene: &mut Scene, y: &mut f32, t: &str, fg: Color, bold: bool| {
            let st = crate::lsp::markdown::Style { th: &th, m: &m, fg, default_lang: None };
            let mut b = crate::lsp::markdown::plain(t);
            if bold && let Some(crate::lsp::markdown::Block::Para(sp)) = b.first_mut() {
                for s in sp.iter_mut() {
                    s.bold = true;
                }
            }
            let l = crate::lsp::markdown::layout(cx, &b, &st, w);
            crate::lsp::markdown::paint(scene, &l, Point::new(x, *y), 0.0, rect);
            *y += l.height + m.px(3.0);
        };
        // One line first: what was checked and what needs a look. The checks behind it are a
        // click away; a dangerous change and what a revert cannot do are never folded.
        let unannounced = unannounced_lines(wb);
        let approx = target(wb).is_some_and(|k| wb.agent.scans.approx.contains(&k));
        let incomplete = approx || unannounced.as_ref().is_some_and(|(_, truncated)| *truncated) || !c.missing.is_empty();
        let (line, warn) = summary(&c, unannounced.as_ref().map(|(l, _)| l.len()), incomplete);
        para(cx, scene, &mut y, &line, if warn { th.warning_icon } else { th.fg }, true);
        // the whole sentence behind "Not tested"
        if let Some(f) = wb.agent.audits.get(&(c.conn.clone(), c.turn)).and_then(|a| a.flags.iter().find(|f| matches!(f.flag, ferrum_agent::audit::Flag::NoVerification { .. }))) {
            let claimed = if f.claimed { " (from the agent's reports)" } else { "" };
            para(cx, scene, &mut y, &format!("This turn {}{claimed}.", super::chat::flag_text(wb, &f.flag)), th.desc_fg, false);
        }
        if let Some((lines, _)) = &unannounced {
            for (l, _) in lines.iter().filter(|(_, danger)| *danger).take(40) {
                para(cx, scene, &mut y, &format!("\u{2022} {l}"), th.error_fg, false);
            }
        }
        if !c.side_effects.is_empty() {
            para(cx, scene, &mut y, "Revert will not undo:", th.fg, true);
            for s in &c.side_effects {
                para(cx, scene, &mut y, &format!("\u{2022} {s}"), th.desc_fg, false);
            }
        }
        para(cx, scene, &mut y, OUTSIDE_TEXT, th.desc_fg, false);
        {
            let row = Rect::new(x - m.px(4.0), y, w + m.px(8.0), m.px(22.0));
            let k = self.push(row, Act::Details);
            if self.hot(k) {
                scene.fill_rect(row, th.list_hover_bg);
            }
            if self.focused && self.focus == Some(k) {
                scene.border(row, 1.0, 0.0, th.focus_border);
            }
            icons::draw(scene, if self.show_checks { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::new(row.x + m.px(2.0), row.y + m.px(3.0), m.px(16.0), m.px(16.0)), th.icon_fg);
            let l = text(cx, "Details", th.fg, m.ui);
            scene.draw_text_line(&l, Point::new(row.x + m.px(20.0), row.y), row.h);
            y += m.px(24.0);
        }
        if self.show_checks {
            // Everything that changed in the folder during the turn without being attributed to
            // the agent (also never-open files, deletes, .git): control files first.
            match unannounced {
                None => para(cx, scene, &mut y, "Looking for changes the agent did not report\u{2026}", th.desc_fg, false),
                Some((lines, truncated)) => {
                    if !lines.is_empty() {
                        para(cx, scene, &mut y, &format!("Changed during the turn, not matched to {name} ({})", lines.len()), th.fg, true);
                        for (l, danger) in lines.iter().take(40) {
                            para(cx, scene, &mut y, &format!("\u{2022} {l}"), if *danger { th.error_fg } else { th.warning_icon }, false);
                        }
                        if lines.len() > 40 {
                            para(cx, scene, &mut y, &format!("\u{2026} and {} more", lines.len() - 40), th.desc_fg, false);
                        }
                    }
                    if let Some(saved) = saved_lines(wb).filter(|s| !s.is_empty()) {
                        // attributed with certainty: one collapsed line, never "unannounced"
                        let names: Vec<String> = saved.iter().map(|l| l.split(" \u{2014} ").next().unwrap_or("").to_string()).collect();
                        let shown = if names.len() > 6 { format!("{} and {} more", names[..6].join(", "), names.len() - 6) } else { names.join(", ") };
                        para(cx, scene, &mut y, &format!("Saved in Ferrum during the turn ({}): {shown}", saved.len()), th.desc_fg, false);
                    }
                    if approx {
                        para(cx, scene, &mut y, APPROX_TEXT, th.warning_icon, false);
                    }
                    if truncated {
                        para(cx, scene, &mut y, "Too many files here to compare them all. Some changes are not listed (changes to Git and agent control files are).", th.warning_icon, false);
                    }
                }
            }
            para(cx, scene, &mut y, "What Ferrum checked", th.fg, true);
            if c.evidence.is_empty() {
                para(cx, scene, &mut y, "\u{2022} No test, build or check command ran in this turn.", th.warning_icon, false);
            }
            for e in &c.evidence {
                let res = match e.passed {
                    Some(true) => "passed",
                    Some(false) => "failed",
                    None => "result unknown",
                };
                para(cx, scene, &mut y, &format!("\u{2022} `{}` {res}{}", e.text, if e.claimed { " (the agent's word)" } else { "" }), th.fg, false);
            }
            let mut seen = std::collections::BTreeSet::new();
            for f in &c.review.files {
                for fact in &f.facts {
                    if matches!(fact.risk, rv::Risk::NoneDetected { .. } | rv::Risk::TestsChanged | rv::Risk::NewDependency { .. } | rv::Risk::CallSite { .. }) && seen.insert(fact.reason.clone()) {
                        para(cx, scene, &mut y, &format!("\u{2022} {}", fact.reason), th.fg, false);
                    }
                }
            }
            for (p, why) in &c.missing {
                para(cx, scene, &mut y, &format!("\u{2022} {}: {why}", p.display()), th.warning_icon, false);
            }
            if let Some(cl) = &c.claim {
                para(cx, scene, &mut y, &format!("{name} says (not checked):"), th.desc_fg, true);
                let short: String = ferrum_agent::policy::reveal_text(&cl.chars().take(600).collect::<String>());
                para(cx, scene, &mut y, &format!("\u{201c}{}\u{201d}", short.trim()), th.desc_fg, false);
            }
        }
        y += m.px(6.0);
        // Files by risk
        let code = (m.editor_font - 1.5).max(8.0);
        let lh = m.px(17.0);
        for &fi in &c.review.order {
            let Some(f) = c.review.files.get(fi) else { continue };
            let open = *self.expanded.get(&f.path).unwrap_or(&(fi == c.review.order[0]));
            if self.reveal.as_ref() == Some(&f.path) {
                reveal_y = Some(y + self.scroll - rect.y);
            }
            let row = Rect::new(x - m.px(4.0), y, w + m.px(8.0), m.px(24.0));
            let k = self.push(row, Act::ToggleFile(f.path.clone()));
            if self.hot(k) {
                scene.fill_rect(row, th.list_hover_bg);
            }
            if self.focused && self.focus == Some(k) {
                scene.border(row, 1.0, 0.0, th.focus_border);
            }
            icons::draw(scene, if open { Icon::ChevronDown } else { Icon::ChevronRight }, Rect::new(row.x + m.px(2.0), row.y + m.px(4.0), m.px(16.0), m.px(16.0)), th.icon_fg);
            let unread_f = f.hunks.iter().filter(|h| !h.class.collapsible() && !wb.agent.review.state.is_reviewed(h)).count();
            let label = format!("{}  {}", f.rel, if unread_f > 0 { format!("{unread_f} unread") } else { "reviewed".into() });
            let l = text(cx, &label, th.fg, m.ui);
            scene.draw_text_line(&l, Point::new(row.x + m.px(20.0), row.y), row.h);
            let _ = f.score;
            y += m.px(24.0);
            // reasons
            for fact in f.facts.iter().filter(|x| x.weight > 0 && !matches!(x.risk, rv::Risk::NoneDetected { .. })).take(3) {
                let mut t = format!("\u{2691} {}", fact.reason);
                let mut l = text(cx, &t, th.warning_icon, m.ui_small);
                while l.width() > w - m.px(20.0) && t.chars().count() > 8 {
                    let n = t.chars().count() * 9 / 10;
                    t = t.chars().take(n).collect::<String>() + "\u{2026}";
                    l = text(cx, &t, th.warning_icon, m.ui_small);
                }
                scene.draw_text_line(&l, Point::new(x + m.px(20.0), y), m.px(18.0));
                y += m.px(18.0);
            }
            if f.file_class.collapsible() {
                let l = text(cx, &format!("Proven {} only \u{2014} folded", class_name(&f.file_class).trim_end_matches(" only")), th.desc_fg, m.ui_small);
                scene.draw_text_line(&l, Point::new(x + m.px(20.0), y), m.px(18.0));
                y += m.px(18.0);
            }
            if !open {
                continue;
            }
            let mut bx = x + m.px(20.0);
            bx = self.button(scene, cx, wb, bx, y, "Open", Act::OpenFile(f.path.clone(), f.hunks.first().map_or(1, |h| h.new_lines.start as u32 + 1)), false);
            let _ = self.button(scene, cx, wb, bx, y, "Revert File", Act::RevertFile(f.path.clone()), false);
            y += m.px(30.0);
            let collapsed: Vec<&rv::Hunk> = f.hunks.iter().filter(|h| h.class.collapsible()).collect();
            if !collapsed.is_empty() {
                let show = *self.show_collapsed.get(&f.path).unwrap_or(&false);
                let rr = Rect::new(x + m.px(20.0), y, w - m.px(20.0), m.px(20.0));
                let k = self.push(rr, Act::ExpandCollapsed(f.path.clone()));
                if self.hot(k) {
                    scene.fill_rect(rr, th.list_hover_bg);
                }
                let kinds: Vec<&str> = collapsed.iter().map(|h| class_name(&h.class)).collect();
                let l = text(cx, &format!("{} {} hunk(s): {} (click to {})", if show { "\u{25be}" } else { "\u{25b8}" }, collapsed.len(), kinds.join(", "), if show { "hide" } else { "show" }), th.desc_fg, m.ui_small);
                scene.draw_text_line(&l, Point::new(rr.x, rr.y), rr.h);
                y += m.px(22.0);
            }
            let show_c = *self.show_collapsed.get(&f.path).unwrap_or(&false);
            for h in f.hunks.iter().filter(|h| !h.class.collapsible() || show_c) {
                let reviewed = wb.agent.review.state.is_reviewed(h);
                let head = text(cx, &format!("Lines {}-{}{}", h.new_lines.start + 1, h.new_lines.end.max(h.new_lines.start + 1), if reviewed { "  \u{2713} reviewed" } else { "  \u{25cf} unread" }), if reviewed { th.desc_fg } else { th.fg }, m.ui_small);
                scene.draw_text_line(&head, Point::new(x + m.px(20.0), y), m.px(20.0));
                let mut bx = x + m.px(24.0) + head.width();
                bx = self.button(scene, cx, wb, bx, y - m.px(2.0), if reviewed { "Mark Unread" } else { "Mark Reviewed" }, Act::Mark(h.key, !reviewed), !reviewed);
                let _ = self.button(scene, cx, wb, bx, y - m.px(2.0), "Revert", Act::RevertHunk(f.path.clone(), h.key), false);
                y += m.px(26.0);
                if self.pane {
                    y = self.paint_pane_hunk(wb, scene, cx, h, &f.path, Rect::new(x + m.px(20.0), y, w - m.px(20.0), 0.0), deadline);
                    continue;
                }
                let lines: Vec<(String, char)> = h.old_text.lines().map(|l| (format!("- {l}"), '-')).chain(h.new_text.lines().map(|l| (format!("+ {l}"), '+'))).take(30).collect();
                let box_r = Rect::new(x + m.px(20.0), y, w - m.px(20.0), lines.len() as f32 * lh + m.px(4.0));
                scene.fill_rounded(box_r, 3.0, th.editor_bg);
                let mut yy = y + m.px(2.0);
                for (t, k) in lines {
                    let bg = if k == '+' { th.git_added.fade(0.2) } else { th.git_deleted.fade(0.2) };
                    scene.fill_rect(Rect::new(box_r.x, yy, box_r.w, lh), bg);
                    let sl = cx.text().shape_line(&t, FontId::MONO, code, &[(0..t.len(), TextStyle::color(th.editor_fg))]);
                    scene.push_clip(box_r);
                    scene.draw_text_line(&sl, Point::new(box_r.x + m.px(6.0), yy), lh);
                    scene.pop_clip();
                    yy += lh;
                }
                y = box_r.bottom() + m.px(8.0);
            }
        }
        self.content_h = y + self.scroll - rect.y;
        scene.pop_clip();
        // the revealed file at the top of the pane (the next paint shows it there)
        if let Some(ry) = reveal_y.take() {
            self.reveal = None;
            let to = ry.min((self.content_h - rect.h).max(0.0)).max(0.0);
            if (to - self.scroll).abs() > 0.5 {
                self.scroll = to;
                cx.request_redraw();
            }
        }
        if self.painted_pending > 0 {
            // colours for the hunks the budget left: the next frame
            cx.request_redraw();
        }
        if let Some(f) = self.focus
            && f >= self.acts.len()
        {
            self.focus = None;
        }
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        match ev {
            Event::MouseMove { pos, .. } => {
                let h = self.acts.iter().rposition(|(r, _)| r.contains(*pos));
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseDown { button: MouseButton::Left, pos, .. } => {
                if let Some(i) = self.acts.iter().rposition(|(r, _)| r.contains(*pos)) {
                    // a press leaves no keyboard focus behind (a tab switches the page away, and
                    // its index would show a ring on whichever item sits there next time)
                    self.focus = None;
                    let a = self.acts[i].1.clone();
                    self.activate(wb, cx, a);
                }
                true
            }
            Event::Scroll { delta, .. } => {
                self.scroll = (self.scroll + delta.y).clamp(0.0, (self.content_h - self.rect.h).max(0.0));
                cx.request_redraw();
                true
            }
            Event::KeyDown { key, mods, .. } => {
                let n = self.acts.len();
                match key {
                    Key::Tab | Key::Down | Key::Up => {
                        let back = mods.shift || *key == Key::Up;
                        self.focus = match (self.focus, back) {
                            (None, false) => (n > 0).then_some(0),
                            (None, true) => n.checked_sub(1),
                            (Some(f), false) => Some((f + 1).min(n.saturating_sub(1))),
                            (Some(f), true) => Some(f.saturating_sub(1)),
                        };
                    }
                    Key::Enter | Key::Char(' ') => {
                        if let Some(a) = self.focus.and_then(|f| self.acts.get(f)).map(|a| a.1.clone()) {
                            self.activate(wb, cx, a);
                        }
                    }
                    Key::Escape if self.pane => return false,
                    Key::Escape => wb.focus_editor(cx),
                    _ => return false,
                }
                cx.request_redraw();
                true
            }
            _ => false,
        }
    }

    fn dump_state(&self) -> Value {
        let mut v = json!({ "acts": self.acts.iter().map(|(_, a)| format!("{a:?}")).collect::<Vec<_>>(), "ring": self.ring });
        if let Some(t) = &self.term_dump {
            v["terminal"] = t.clone();
        }
        v
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl ReviewView {
    /// The terminal chat's section as last painted (dump-state; Agent Mode's pane).
    pub(crate) fn term_dump(&self) -> Option<&Value> {
        self.term_dump.as_ref()
    }

    /// The list of a terminal chat: what differs in the folder
    /// between the chat's start and the last comparison, not attributed to anything; control files
    /// first (the snapshot's order). A row opens the file and, in a repository, its changes. No
    /// Keep, Undo or hunk action exists here. A path is painted as the turns' list paints it:
    /// relative to the folder where it is inside it and through `pathfmt::escape` (a control or
    /// bidi character is shown escaped).
    #[allow(clippy::too_many_arguments)]
    fn paint_terminal(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, chat: &str, rect: Rect, x: f32, mut y: f32, w: f32) {
        use super::termchat::review as tr;
        let th = wb.theme.clone();
        let m = wb.m;
        let para = |cx: &mut Cx, scene: &mut Scene, y: &mut f32, t: &str, fg: Color, bold: bool| {
            let st = crate::lsp::markdown::Style { th: &th, m: &m, fg, default_lang: None };
            let mut b = crate::lsp::markdown::plain(t);
            if bold && let Some(crate::lsp::markdown::Block::Para(sp)) = b.first_mut() {
                for s in sp.iter_mut() {
                    s.bold = true;
                }
            }
            let l = crate::lsp::markdown::layout(cx, &b, &st, w);
            crate::lsp::markdown::paint(scene, &l, Point::new(x, *y), 0.0, rect);
            *y += l.height + m.px(3.0);
        };
        para(cx, scene, &mut y, tr::HEADING, th.fg, true);
        para(cx, scene, &mut y, tr::NOTE, th.desc_fg, false);
        // the run's "before" snapshot is the folder's last one a terminal chat's own sentence (it has no message and no turns)
        let approx = tr::approx(wb, chat).then_some(tr::APPROX_TEXT);
        if let Some(t) = approx {
            para(cx, scene, &mut y, t, th.warning_icon, false);
        }
        y += m.px(4.0);
        let repo = crate::scm::shared(wb).is_some_and(|s| s.borrow().is_repo == Some(true));
        // a chat whose snapshot the cap dropped keeps its last list, without
        // Refresh (nothing to compare with)
        let dropped = tr::dropped(wb, chat);
        // a chat whose snapshot is another agent host's (a reconnect since): its last
        // list, without Refresh (with its own sentences)
        let stale = tr::stale(wb, chat);
        let mut buttons: Vec<Value> = Vec::new();
        if !dropped && !stale {
            self.term_button(scene, cx, wb, &mut buttons, x, y, "Refresh", Act::Refresh);
            y += m.px(32.0);
        }
        let refresh = buttons.first().map_or(Value::Null, |b| b["rect"].clone());
        let mut lines: Vec<Value> = Vec::new();
        // the line that stands for the list or above it (dump-state `status`)
        let mut status: Option<&str> = None;
        // the sentences painted for an empty list (dump-state `empty`)
        let mut empty: Vec<&str> = Vec::new();
        match tr::changes(wb, chat) {
            None => {
                let t = if stale {
                    // never compared before the connection was replaced
                    tr::STALE_EARLY_TEXT
                } else if tr::comparing(wb, chat) {
                    tr::COMPARING_TEXT
                } else if tr::has_snapshot(wb, chat) {
                    tr::NOT_COMPARED_TEXT
                } else if dropped {
                    // There is no list to call the last comparison
                    tr::DROPPED_EARLY_TEXT
                } else if tr::ended_first(wb, chat) {
                    // (Terminal in chat) the shell ended before its snapshot came
                    tr::ENDED_FIRST_TEXT
                } else if tr::taking(wb, chat) {
                    // (Terminal in chat) the snapshot beside the start is still on its way
                    tr::TAKING_TEXT
                } else {
                    tr::NO_SNAPSHOT_YET_TEXT
                };
                para(cx, scene, &mut y, t, th.desc_fg, false);
                status = Some(t);
                // (Terminal in chat) the shell started before its snapshot was complete
                if tr::ahead(wb, chat) {
                    para(cx, scene, &mut y, tr::AHEAD_TEXT, th.warning_icon, false);
                    lines.push(json!({"text": tr::AHEAD_TEXT, "ahead": true}));
                }
            }
            Some(c) => {
                if dropped {
                    para(cx, scene, &mut y, tr::DROPPED_TEXT, th.desc_fg, false);
                    status = Some(tr::DROPPED_TEXT);
                } else if stale {
                    // the last list, and why it cannot be refreshed
                    para(cx, scene, &mut y, tr::STALE_TEXT, th.desc_fg, false);
                    status = Some(tr::STALE_TEXT);
                }
                let root = super::hostfs::root_display(wb);
                // (Terminal in chat) the list's first row: the shell started before its
                // snapshot was complete
                if c.ahead {
                    para(cx, scene, &mut y, tr::AHEAD_TEXT, th.warning_icon, false);
                    lines.push(json!({"text": tr::AHEAD_TEXT, "ahead": true}));
                }
                if c.partial {
                    // the first row of the list
                    para(cx, scene, &mut y, tr::PARTIAL_TEXT, th.warning_icon, false);
                    lines.push(json!({"text": tr::PARTIAL_TEXT, "partial": true}));
                }
                // (Terminal in chat) a run that started ahead of its snapshot never says "no changes"
                if c.rows.is_empty() && !c.partial && !c.ahead {
                    para(cx, scene, &mut y, tr::NO_CHANGES_TEXT, th.desc_fg, false);
                    empty.push(tr::NO_CHANGES_TEXT);
                }
                if c.rows.is_empty() && !c.partial && c.ahead {
                    para(cx, scene, &mut y, tr::AHEAD_NONE_TEXT, th.desc_fg, false);
                    empty.push(tr::AHEAD_NONE_TEXT);
                }
                let rows = c.rows.clone();
                let dirs = c.dirs.clone();
                for u in rows.iter().take(100) {
                    let rel = crate::pathfmt::escape(&rel_of(root.as_deref(), &u.path));
                    let (line, danger) = match u.dangerous {
                        Some(why) => (format!("\u{26a0} {rel} {} \u{2014} DANGEROUS: {why}", u.change), true),
                        None => (format!("{rel} {}", u.change), false),
                    };
                    para(cx, scene, &mut y, &line, if danger { th.error_fg } else { th.fg }, false);
                    lines.push(json!({"text": line, "dangerous": danger, "change": u.change}));
                    let mut bx = x + m.px(12.0);
                    // a directory is not opened in the editor
                    if u.change != "deleted" && !dirs.contains(&u.path) {
                        bx = self.term_button(scene, cx, wb, &mut buttons, bx, y, "Open File", Act::OpenFile(u.path.clone(), 1));
                    }
                    // a name that is not UTF-8 is never handed to a command
                    // as a lossy string (it could name another file): no Open Changes for it
                    if repo && u.path.to_str().is_some() {
                        self.term_button(scene, cx, wb, &mut buttons, bx, y, "Open Changes", Act::OpenChanges(u.path.clone()));
                    }
                    y += m.px(30.0);
                }
                if rows.len() > 100 {
                    para(cx, scene, &mut y, &format!("\u{2026} and {} more", rows.len() - 100), th.desc_fg, false);
                }
            }
        }
        self.content_h = y + self.scroll - rect.y;
        self.term_dump = Some(json!({"heading": tr::HEADING, "note": tr::NOTE, "approx": approx, "refresh": refresh, "status": status, "empty": empty, "buttons": buttons, "rows": lines}));
    }

    /// A button of a terminal chat's list, recorded for dump-state (its label and rectangle).
    #[allow(clippy::too_many_arguments)]
    fn term_button(&mut self, scene: &mut Scene, cx: &mut Cx, wb: &Workbench, out: &mut Vec<Value>, x: f32, y: f32, label: &str, a: Act) -> f32 {
        let next = self.button(scene, cx, wb, x, y, label, a, false);
        let r = self.acts.last().map_or(Rect::ZERO, |a| a.0);
        out.push(json!({"label": label, "rect": [r.x, r.y, r.w, r.h]}));
        next
    }

    /// A hunk in the side pane: fill `textCodeBlock.background`
    /// (#141210), radius 8, `code.small`; removed / added lines on the diff editor's line
    /// colours with "−" Clay / "+" Moss in a 14 px gutter; syntax colours from the chat's
    /// code-block highlighter per hunk side, cached by the hunk key, computed while the
    /// frame's layout budget lasts (a hunk not highlighted yet is painted in
    /// `editor.foreground` and repainted once). Returns the y under the hunk.
    #[allow(clippy::too_many_arguments)]
    fn paint_pane_hunk(&mut self, wb: &Workbench, scene: &mut Scene, cx: &mut Cx, h: &rv::Hunk, path: &Path, at: Rect, deadline: Option<u64>) -> f32 {
        let th = &wb.theme;
        let m = wb.m;
        let code = (m.editor_font - 1.5).max(8.0);
        let lh = m.px(18.0);
        let pad = m.px(6.0);
        let gutter = m.px(14.0);
        let old: Vec<&str> = h.old_text.lines().collect();
        let new: Vec<&str> = h.new_text.lines().collect();
        let total = (old.len() + new.len()).min(30);
        let box_r = Rect::new(at.x, at.y, at.w, total as f32 * lh + pad * 2.0);
        self.painted_hunks += 1;
        let visible = box_r.bottom() >= self.rect.y && box_r.y <= self.rect.bottom();
        if !visible {
            return box_r.bottom() + m.px(8.0);
        }
        // syntax colours of both sides, within the budget
        if self.hl_colours != wb.agent.review.colours {
            self.hl_colours = wb.agent.review.colours;
            self.hl.clear();
        }
        let lang = wb.docs.registry.detect(Some(path), None);
        let mut ready = true;
        for (side, text) in [(false, &h.old_text), (true, &h.new_text)] {
            let key = (h.key.0, side);
            if self.hl.contains_key(&key) {
                continue;
            }
            let within = match (deadline, ferrum_platform::process::thread_cpu_ns()) {
                (Some(d), Some(now)) => now < d,
                _ => true,
            };
            if !within {
                ready = false;
                continue;
            }
            if self.hl.len() > 512 {
                self.hl.clear();
            }
            self.hl.insert(key, std::rc::Rc::new(crate::lsp::markdown::highlight(text, Some(lang), th, th.editor_fg)));
        }
        if ready {
            self.painted_highlighted += 1;
        } else {
            self.painted_pending += 1;
        }
        scene.fill_rounded(box_r, m.px(8.0), th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
        let ins = th.get("diffEditor.insertedLineBackground", th.git_added.fade(0.2));
        let rem = th.get("diffEditor.removedLineBackground", th.git_deleted.fade(0.2));
        scene.push_clip(box_r);
        let mut yy = box_r.y + pad;
        let rows = old.iter().enumerate().map(|(i, l)| (false, i, *l)).chain(new.iter().enumerate().map(|(i, l)| (true, i, *l))).take(30);
        for (added, i, line) in rows {
            let row = Rect::new(box_r.x, yy, box_r.w, lh);
            scene.fill_rect(row, if added { ins } else { rem });
            let mark = if added { "+" } else { "\u{2212}" };
            let ml = cx.text().shape(mark, FontId::MONO, code, if added { th.state_success } else { th.state_danger });
            scene.draw_text_line(&ml, Point::new(row.x + (gutter - ml.width()) * 0.5 + m.px(2.0), yy), lh);
            let runs = self.hl.get(&(h.key.0, added)).and_then(|v| v.get(i)).filter(|r| r.last().map_or(line.is_empty(), |x| x.0.end == line.len())).cloned();
            let runs = runs.unwrap_or_else(|| vec![(0..line.len(), TextStyle::color(th.editor_fg))]);
            let sl = cx.text().shape_line(line, FontId::MONO, code, &runs);
            scene.draw_text_line(&sl, Point::new(row.x + gutter + m.px(6.0), yy), lh);
            yy += lh;
        }
        scene.pop_clip();
        box_r.bottom() + m.px(8.0)
    }
}

fn class_name(c: &Class) -> &'static str {
    match c {
        Class::FormattingOnly => "formatting only",
        Class::RenameOnly { .. } => "rename only",
        Class::MovedCode { .. } => "moved code",
        Class::Unclassified => "changed",
    }
}

impl ReviewView {
    fn activate(&mut self, wb: &mut Workbench, cx: &mut Cx, a: Act) {
        match a {
            Act::TabChat => {
                if let Some(i) = wb.aux.index_of(super::VIEW_ID) {
                    wb.aux.active = i;
                }
            }
            Act::History => super::chat::show_history_tab(wb, cx),
            Act::PickTurn => pick_turn(wb),
            Act::Keep => keep_turn_cmd(wb, cx, &Value::Null),
            Act::Revert => revert_turn_cmd(wb, cx, &Value::Null),
            Act::ReplayPrev => replay_cmd(wb, cx, &json!({"delta": -1})),
            Act::ReplayNext => replay_cmd(wb, cx, &json!({"delta": 1})),
            Act::Details => self.show_checks = !self.show_checks,
            Act::ToggleFile(p) => {
                let cur = self.expanded.get(&p).copied();
                let first = wb.agent.review.cache.as_ref().and_then(|c| c.review.order.first().and_then(|&i| c.review.files.get(i)).map(|f| f.path == p)).unwrap_or(false);
                self.expanded.insert(p, !cur.unwrap_or(first));
            }
            // Agent Mode: Open in Editor on that file
            // the path as it is (a name that is not UTF-8 is never spelt another way, which
            // could name another file), through the folder's host as the IDE's own open below
            Act::OpenFile(p, line) if crate::agent_mode::is_agent(wb) => {
                crate::agent_mode::open_path_in_editor(wb, cx, &p, crate::workbench::OpenOptions { preview: true, goto: Some((line, 1)), ..Default::default() });
            }
            Act::OpenFile(p, line) => {
                super::hostfs::open_in_editor(wb, cx, &p, crate::workbench::OpenOptions { preview: true, goto: Some((line, 1)), ..Default::default() });
            }
            Act::RevertFile(p) => revert_file(wb, cx, &p),
            Act::Mark(k, on) => mark(wb, k, on),
            Act::RevertHunk(p, k) => revert_hunk(wb, cx, &p, k),
            Act::ExpandCollapsed(p) => {
                let v = self.show_collapsed.get(&p).copied().unwrap_or(false);
                self.show_collapsed.insert(p, !v);
            }
            Act::ExtBack => {
                wb.agent.review.external = None;
                wb.agent.review.last_action = None;
                wb.agent.review.invalidate();
            }
            Act::Refresh => {
                if let Some(id) = super::termchat::shown(wb).map(|c| c.id.clone()) {
                    super::termchat::review::refresh(wb, &id);
                }
            }
            Act::OpenChanges(p) => {
                wb.run_command(cx, "git.openChange", &json!({"path": p.to_string_lossy()}));
            }
            Act::ExtDiff(rel) => crate::routines::review_ext::open_diff(wb, cx, &rel),
            Act::ExtRevert(rel) => crate::routines::review_ext::revert(wb, &rel),
        }
        cx.request_redraw();
    }

    /// Changes from a routine's run or a Codex Cloud task (no chat turn behind them: no
    /// op-log group, so a revert puts the kept text back, file by file).
    #[allow(clippy::too_many_arguments)]
    fn paint_external(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, ext: &crate::routines::review_ext::External, x: f32, mut y: f32, w: f32) {
        let th = wb.theme.clone();
        let m = wb.m;
        let rect = self.rect;
        let text = |cx: &mut Cx, t: &str, c: Color, size: f32| cx.text().shape(t, FontId::UI, size, c);
        let hl = text(cx, &ext.origin, th.fg, m.ui + 1.0);
        scene.draw_text_line(&hl, Point::new(x, y), m.px(24.0));
        y += m.px(24.0);
        let unread = wb.agent.review.state.unread(&ext.review);
        let n = ext.review.files.len() + ext.omitted.len();
        let sum = text(cx, &format!("{n} file{} changed \u{00b7} {unread} unread", if n == 1 { "" } else { "s" }), th.desc_fg, m.ui_small + 1.0);
        scene.draw_text_line(&sum, Point::new(x, y), m.px(20.0));
        y += m.px(24.0);
        let _ = self.button(scene, cx, wb, x, y, "Back to Chat Turns", Act::ExtBack, false);
        y += m.px(32.0);
        let para = |cx: &mut Cx, scene: &mut Scene, y: &mut f32, t: &str, fg: Color| {
            let st = crate::lsp::markdown::Style { th: &th, m: &m, fg, default_lang: None };
            let l = crate::lsp::markdown::layout(cx, &crate::lsp::markdown::plain(t), &st, w);
            crate::lsp::markdown::paint(scene, &l, Point::new(x, *y), 0.0, rect);
            *y += l.height + m.px(3.0);
        };
        if let Some(a) = wb.agent.review.last_action.clone() {
            para(cx, scene, &mut y, &a, th.fg);
        }
        para(cx, scene, &mut y, "Revert File puts the earlier text back, only if the file has not changed since.", th.desc_fg);
        for (p, why) in &ext.omitted {
            para(cx, scene, &mut y, &format!("\u{2022} {p}: {why}"), th.warning_icon);
        }
        let code = (m.editor_font - 1.5).max(8.0);
        let lh = m.px(17.0);
        for &fi in &ext.review.order {
            let Some(f) = ext.review.files.get(fi) else { continue };
            let unread_f = f.hunks.iter().filter(|h| !h.class.collapsible() && !wb.agent.review.state.is_reviewed(h)).count();
            let label = format!("{}  {}", f.rel, if unread_f > 0 { format!("{unread_f} unread") } else { "reviewed".into() });
            let l = text(cx, &label, th.fg, m.ui);
            scene.draw_text_line(&l, Point::new(x, y), m.px(24.0));
            y += m.px(24.0);
            for fact in f.facts.iter().filter(|x| x.weight > 0 && !matches!(x.risk, rv::Risk::NoneDetected { .. })).take(3) {
                para(cx, scene, &mut y, &format!("\u{2691} {}", fact.reason), th.warning_icon);
            }
            let mut bx = x + m.px(20.0);
            bx = self.button(scene, cx, wb, bx, y, "Open", Act::OpenFile(f.path.clone(), f.hunks.first().map_or(1, |h| h.new_lines.start as u32 + 1)), false);
            bx = self.button(scene, cx, wb, bx, y, "Open Diff", Act::ExtDiff(f.rel.clone()), false);
            let _ = self.button(scene, cx, wb, bx, y, "Revert File", Act::ExtRevert(f.rel.clone()), false);
            y += m.px(30.0);
            for h in f.hunks.iter().filter(|h| !h.class.collapsible()) {
                let reviewed = wb.agent.review.state.is_reviewed(h);
                let head = text(cx, &format!("Lines {}-{}{}", h.new_lines.start + 1, h.new_lines.end.max(h.new_lines.start + 1), if reviewed { "  \u{2713} reviewed" } else { "  \u{25cf} unread" }), if reviewed { th.desc_fg } else { th.fg }, m.ui_small);
                scene.draw_text_line(&head, Point::new(x + m.px(20.0), y), m.px(20.0));
                let _ = self.button(scene, cx, wb, x + m.px(24.0) + head.width(), y - m.px(2.0), if reviewed { "Mark Unread" } else { "Mark Reviewed" }, Act::Mark(h.key, !reviewed), !reviewed);
                y += m.px(26.0);
                let lines: Vec<(String, char)> = h.old_text.lines().map(|l| (format!("- {l}"), '-')).chain(h.new_text.lines().map(|l| (format!("+ {l}"), '+'))).take(30).collect();
                let box_r = Rect::new(x + m.px(20.0), y, w - m.px(20.0), lines.len() as f32 * lh + m.px(4.0));
                scene.fill_rounded(box_r, 3.0, th.editor_bg);
                let mut yy = y + m.px(2.0);
                for (t, k) in lines {
                    let bg = if k == '+' { th.git_added.fade(0.2) } else { th.git_deleted.fade(0.2) };
                    scene.fill_rect(Rect::new(box_r.x, yy, box_r.w, lh), bg);
                    let sl = cx.text().shape_line(&t, FontId::MONO, code, &[(0..t.len(), TextStyle::color(th.editor_fg))]);
                    scene.push_clip(box_r);
                    scene.draw_text_line(&sl, Point::new(box_r.x + m.px(6.0), yy), lh);
                    scene.pop_clip();
                    yy += lh;
                }
                y = box_r.bottom() + m.px(8.0);
            }
        }
        self.content_h = y + self.scroll - rect.y;
    }
}

fn pick_turn(wb: &mut Workbench) {
    let id = wb.agent.selected.clone();
    let Some(rt) = wb.agent.rt(&id) else { return };
    let items: Vec<crate::quick_input::QuickItem> = rt
        .turns()
        .iter()
        .filter(|t| super::is_chat_turn(rt, t.id))
        .rev()
        .map(|t| crate::quick_input::QuickItem {
            label: format!("Turn {}", t.id.0),
            description: format!("{} file(s) changed", t.files.len()),
            id: t.id.0.to_string(),
            ..Default::default()
        })
        .collect();
    crate::quick_input::open_pick(wb, "Review which turn?", items, |wb, _cx, it| {
        wb.agent.review.selected_turn = it.id.parse().ok().map(TurnId);
        wb.agent.review.invalidate();
    });
}
