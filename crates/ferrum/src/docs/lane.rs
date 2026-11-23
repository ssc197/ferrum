//! The per-document **operation lane**.
//!
//! Every operation that reads or writes a document's file, or changes which file the
//! document is bound to, is a request on that document's lane: Load, Reload (an external
//! change; also how an uncertain remote save is resolved), Revert, Save (explicit, auto,
//! close / quit / Save All, Save As) and Rebind (an explorer / LSP rename or move, folder
//! moves included). The lane runs exactly ONE operation at a time, to completion (success,
//! failure or cancellation), before the next one starts.
//!
//! An operation is PREPARED when it reaches the head of the lane, never when it is
//! requested: the request carries only the user's intent (and, for a destructive intent,
//! the buffer version the user saw). Everything else — the buffer snapshot, the save
//! participants, the target path, the conflict check, the journal's saved record — is taken
//! from the document's state at the head.
//!
//! This module is the pure core: the queue, its coalescing rules, the choice of the next
//! operation, the move book (renames that wait for lanes and compose), and the decisions
//! made at the head and when a read or a write lands. It does no IO and owns no timer: an
//! empty lane is no state at all; a queued operation starts when the one before it
//! completes (an event that already wakes the UI thread). `docs::DocStore` and the
//! workbench drive it; the model test (`tests/lane_model.rs`) drives the same code against
//! an in-memory file system with every interleaving of completions.

use std::collections::VecDeque;
use std::path::PathBuf;

pub use ferrum_text::save::{FileStamp, rename_allowed, same_file, save_check};

/// Identifies one lane operation (unique per store).
pub type Token = u64;

/// Why a document is saved: selects prompts, skip rules and coalescing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SaveKind {
    /// Save (ctrl+s).
    Manual,
    /// Save As (has a target by the time it is on the lane).
    SaveAs,
    /// File: Save All (skips conflicted documents).
    SaveAll,
    /// `files.autoSave` (silent: skips lossy, read-only, conflicted, deleted documents).
    AutoSave,
    /// The Save button of an unsaved-changes prompt (close editor / close all / folder switch / quit).
    ClosePrompt,
}

impl SaveKind {
    pub fn silent(self) -> bool {
        self == SaveKind::AutoSave
    }

    /// Which of two kinds a merged save keeps (the one whose follow-ups and prompts matter
    /// most: a close prompt's save over an explicit one over Save All over auto-save).
    fn rank(self) -> u8 {
        match self {
            SaveKind::AutoSave => 0,
            SaveKind::SaveAll => 1,
            SaveKind::Manual => 2,
            SaveKind::SaveAs => 3,
            SaveKind::ClosePrompt => 4,
        }
    }
}

/// A save request: the intent only (prepared at the head).
#[derive(Clone, Debug, PartialEq)]
pub struct SaveReq {
    pub kind: SaveKind,
    pub opts: ferrum_text::SaveOptions,
    /// Save As target (local).
    pub target: Option<PathBuf>,
    /// Save As target on the window's remote host.
    pub remote_target: Option<ferrum_remote::RemotePath>,
    /// The user chose "Overwrite" for a file that changed on disk (or confirmed replacing a
    /// Save As target).
    pub overwrite: bool,
    /// What that choice was made about: the file the user was shown —
    /// `Some(None)`: no file was there. The save replaces only THAT file; anything else at
    /// the path when the save gets there asks again. `None`: not known (a remote document):
    /// the file as it is then.
    pub overwrite_of: Option<Option<FileStamp>>,
    /// Prepared by the store itself (no workbench: tests, tools) — no participants.
    pub direct: bool,
}

impl SaveReq {
    pub fn new(kind: SaveKind) -> SaveReq {
        SaveReq { kind, opts: ferrum_text::SaveOptions::new(), target: None, remote_target: None, overwrite: false, overwrite_of: None, direct: false }
    }
    pub fn is_save_as(&self) -> bool {
        self.target.is_some() || self.remote_target.is_some()
    }
}

/// One operation on a document's file.
// (A save request carries the stamps of its guard; requests are few and short-lived, so
// boxing it would only add an allocation per save.)
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Req {
    /// The first read of the document (open; again after a reconnect).
    Load,
    /// Re-read after an external change (watcher, stat after a reconnect / our own save);
    /// also how an uncertain remote save is resolved (the bytes found decide).
    Reload,
    /// "Revert File", pressed when the buffer had version `at` (valid only for it).
    Revert { at: u64 },
    Save(SaveReq),
    /// A rename / move of the document's file (a ticket of the move book): it waits here for
    /// the operations before it; while it is the head the file is renamed on disk and the
    /// document rebound.
    Rebind { ticket: u64 },
}

impl Req {
    pub fn name(&self) -> &'static str {
        match self {
            Req::Load => "load",
            Req::Reload => "reload",
            Req::Revert { .. } => "revert",
            Req::Save(s) if s.is_save_as() => "saveAs",
            Req::Save(_) => "save",
            Req::Rebind { .. } => "rebind",
        }
    }
    pub fn is_save(&self) -> bool {
        matches!(self, Req::Save(_))
    }
    /// A save the user asked for (not auto-save).
    pub fn is_explicit_save(&self) -> bool {
        matches!(self, Req::Save(s) if !s.kind.silent())
    }
}

/// What the head is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Being prepared on the UI thread (save participants, format on save in flight).
    Prepare,
    /// A read on a worker / the remote link.
    Read,
    /// A write on a worker / the remote link.
    Write,
    /// Waiting for the move book (the rename of the file on disk).
    Move,
}

#[derive(Clone, Debug)]
pub struct Head {
    pub token: Token,
    pub req: Req,
    pub phase: Phase,
    /// The buffer version when the head's read started (a reload is applied to a clean
    /// document only while it is still that version).
    pub version: u64,
}

/// What [`Lane::push`] did with a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    /// Queued under its own token.
    Queued(Token),
    /// Merged into a queued request with this token (follow-ups attach to it).
    Absorbed(Token),
    /// Not needed: what it asks for happens anyway (a re-read while a save is running or
    /// queued: the save checks the file itself).
    Dropped,
}

/// One document's lane. Empty: no head, nothing queued — the store keeps no entry for it.
#[derive(Clone, Debug, Default)]
pub struct Lane {
    pub queue: VecDeque<(Token, Req)>,
    pub head: Option<Head>,
    /// A re-read was dropped in favour of a save: if that save ends without having written
    /// (skipped, refused, cancelled, failed), the re-read is asked for again.
    pub recheck: bool,
}

impl Lane {
    pub fn is_empty(&self) -> bool {
        self.head.is_none() && self.queue.is_empty()
    }

    pub fn idle(&self) -> bool {
        self.head.is_none()
    }

    pub fn head_token(&self) -> Option<Token> {
        self.head.as_ref().map(|h| h.token)
    }

    /// A save is running or queued.
    pub fn has_save(&self) -> bool {
        self.head.as_ref().is_some_and(|h| h.req.is_save()) || self.queue.iter().any(|(_, r)| r.is_save())
    }

    /// An explicit (not auto) save is running or queued.
    pub fn has_explicit_save(&self) -> bool {
        self.head.as_ref().is_some_and(|h| h.req.is_explicit_save()) || self.queue.iter().any(|(_, r)| r.is_explicit_save())
    }

    /// Add a request (the coalescing table):
    ///
    /// | request | the lane holds | result |
    /// |---|---|---|
    /// | Save / auto-save (not Save As) | a QUEUED Save (not Save As) | absorbed: one save, the stronger kind, options merged |
    /// | auto-save | a QUEUED Save As | absorbed (it writes the text anyway) |
    /// | Save, auto-save | only a RUNNING save | queued: prepared from the buffer as it is when the first finished |
    /// | Reload | a QUEUED Reload | dropped (one re-read covers both) |
    /// | Reload | a running or queued Save | dropped: the save checks the file's identity itself (before writing and after) |
    /// | Revert | a QUEUED Revert | absorbed: the newer press replaces the older |
    /// | Revert | a RUNNING Revert pressed for the same buffer version | absorbed: its read answers both |
    /// | Rebind | anything | queued in order (two renames compose in the move book) |
    /// | anything else | | queued in order |
    pub fn push(&mut self, token: Token, req: Req) -> Pushed {
        match &req {
            Req::Save(s) if !s.is_save_as() => {
                let silent = s.kind.silent();
                if let Some((t, Req::Save(q))) = self.queue.iter_mut().find(|(_, r)| matches!(r, Req::Save(q) if silent || !q.is_save_as())) {
                    if !q.is_save_as() {
                        if s.kind.rank() > q.kind.rank() {
                            q.kind = s.kind;
                        }
                        q.opts.allow_lossy |= s.opts.allow_lossy;
                        q.opts.overwrite_readonly |= s.opts.overwrite_readonly;
                        if s.overwrite {
                            // (The newer answer is about what the user was shown last.)
                            q.overwrite = true;
                            q.overwrite_of = s.overwrite_of;
                        }
                        q.direct &= s.direct;
                    }
                    return Pushed::Absorbed(*t);
                }
            }
            Req::Reload => {
                if self.has_save() {
                    self.recheck = true;
                    return Pushed::Dropped;
                }
                if self.queue.iter().any(|(_, r)| *r == Req::Reload) {
                    return Pushed::Dropped;
                }
            }
            Req::Revert { at } => {
                if let Some((t, r)) = self.queue.iter_mut().find(|(_, r)| matches!(r, Req::Revert { .. })) {
                    *r = Req::Revert { at: *at };
                    return Pushed::Absorbed(*t);
                }
                // The same press again while its read is running: that read answers it.
                if let Some(h) = self.head.as_ref().filter(|h| h.req == req) {
                    return Pushed::Absorbed(h.token);
                }
            }
            _ => {}
        }
        self.queue.push_back((token, req));
        Pushed::Queued(token)
    }

    /// The next operation, when the lane is idle: it becomes the head (phase Prepare) and is
    /// returned. An explicit save has priority over plain re-reads queued before it (F8: a
    /// file rewritten faster than it can be read never starves a save — the save's own
    /// conflict check then asks the user in the normal "changed on disk" way).
    pub fn next(&mut self, version: u64) -> Option<(Token, Req)> {
        if self.head.is_some() {
            return None;
        }
        if let Some(i) = self.queue.iter().position(|(_, r)| r.is_explicit_save()) {
            let before = self.queue.len();
            let mut k = 0;
            self.queue.retain(|(_, r)| {
                k += 1;
                k > i || *r != Req::Reload
            });
            self.recheck |= self.queue.len() != before;
        }
        let (token, req) = self.queue.pop_front()?;
        self.head = Some(Head { token, req: req.clone(), phase: Phase::Prepare, version });
        Some((token, req))
    }

    pub fn set_phase(&mut self, token: Token, phase: Phase) {
        if let Some(h) = self.head.as_mut().filter(|h| h.token == token) {
            h.phase = phase;
        }
    }

    /// The head `token` completed (success, failure or cancellation). False when it is not
    /// the head (a late answer for an operation already cancelled: ignored).
    pub fn finish(&mut self, token: Token) -> bool {
        if self.head.as_ref().is_some_and(|h| h.token == token) {
            self.head = None;
            true
        } else {
            false
        }
    }

    /// A re-read was dropped for a save that then did not write: ask for it again (once).
    pub fn take_recheck(&mut self) -> bool {
        std::mem::take(&mut self.recheck)
    }

    /// Save participants ran at the head and changed the buffer from version `from` to `to`:
    /// a Revert the user pressed for `from` (queued behind this save) is for `to` now — the
    /// participants' edits are part of the user's own Save, never "typing since".
    pub fn participants_ran(&mut self, from: u64, to: u64) {
        for (_, r) in self.queue.iter_mut() {
            if let Req::Revert { at } = r
                && *at == from
            {
                *at = to;
            }
        }
    }

    /// A Revert is waiting behind the head (the latest press belongs to it).
    pub fn revert_queued(&self) -> bool {
        self.queue.iter().any(|(_, r)| matches!(r, Req::Revert { .. }))
    }

    /// Remove every queued (not running) request: the document closes / the lane is
    /// cancelled. Returned so the caller can tell the user about explicit saves that will
    /// not run and release the moves that waited here.
    pub fn cancel_queued(&mut self) -> Vec<(Token, Req)> {
        self.queue.drain(..).collect()
    }
}

// ---------------------------------------------------------------- decisions at the head

/// What a Revert does when it reaches the head (pressed at version `at`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevertStart {
    /// The buffer has unsaved changes that are not the ones of the press (typing since):
    /// not run, the user is told (Revert Again).
    Stale,
    /// Read the file. Revert File ALWAYS reads it — also for a document
    /// without unsaved changes (a save queued before it wrote this text; a document whose
    /// stamp agrees with a file whose bytes do not): what lands replaces the buffer when the
    /// file's text differs from it, whatever the stamps say.
    Read,
}

pub fn revert_start(dirty: bool, version: u64, at: u64) -> RevertStart {
    if dirty && version != at { RevertStart::Stale } else { RevertStart::Read }
}

/// What a Revert's landed read does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevertLanded {
    /// Unsaved changes, exactly the ones of the press: they are replaced (the press lets
    /// the recovery data go).
    Apply,
    /// No unsaved changes (now): nothing of the user's to discard — the file's text
    /// replaces the buffer if it differs (like an external change of a clean document).
    Refresh,
    /// Edited since the press: nothing is replaced, the user is told.
    Stale,
}

pub fn revert_landing(dirty: bool, version: u64, at: u64) -> RevertLanded {
    if !dirty {
        RevertLanded::Refresh
    } else if version == at {
        RevertLanded::Apply
    } else {
        RevertLanded::Stale
    }
}

/// The document when a re-read (external change) lands.
#[derive(Clone, Copy, Debug)]
pub struct ReloadFacts {
    /// The file's stamp is the one the document already believes (our own save, or nothing
    /// changed).
    pub same_stamp: bool,
    /// A remote save of unknown outcome is pending and the bytes read are exactly the ones
    /// it would have written.
    pub resolves_uncertain: bool,
    pub dirty: bool,
    /// The document is already marked "changed on disk" (the user was asked).
    pub conflict: bool,
    /// Buffer version when the read started / now.
    pub version_at_read: u64,
    pub version: u64,
}

/// What a landed re-read does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadLanded {
    /// Nothing changed (or the change was our own save).
    Unchanged,
    /// The uncertain remote save completed: the document is saved at that state.
    SaveResolved,
    /// Unsaved changes: nothing is replaced; the newest disk text is kept for a Reload
    /// choice (`ask`: the user has not been asked yet).
    Conflict { ask: bool },
    /// A clean document, untouched since the read started: its text is replaced.
    Replace,
    /// Clean, but edited and undone back while the read ran: read again.
    Again,
}

pub fn reload_landed(f: ReloadFacts) -> ReloadLanded {
    if f.resolves_uncertain {
        ReloadLanded::SaveResolved
    } else if f.same_stamp {
        ReloadLanded::Unchanged
    } else if f.dirty {
        // (A document flagged "changed on disk" that has NO unsaved changes any more — the
        // user undid them — is a clean document with a pending external change: replaced.)
        ReloadLanded::Conflict { ask: !f.conflict }
    } else if f.version != f.version_at_read {
        ReloadLanded::Again
    } else {
        ReloadLanded::Replace
    }
}


// ---------------------------------------------------------------- the move book

/// Who performs a move once every lane it waits for allows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveExec {
    /// The explorer's file tree.
    Tree,
    /// A language server's workspace edit (its job runs the file operation).
    Lsp,
    /// A scripted move (tests: performed synchronously).
    Script,
}

#[derive(Clone, Debug)]
pub struct Move<P> {
    pub ticket: u64,
    pub from: P,
    pub to: P,
    pub exec: MoveExec,
    /// The documents (bound to `from` or below it) whose lanes the move waits for.
    pub docs: Vec<u32>,
    /// The documents whose lane reached this move's Rebind.
    pub ready: Vec<u32>,
    /// The rename on disk was started (it can no longer be composed).
    pub started: bool,
    /// Not a move: `from` (a file, or a folder with everything below it) is deleted
    /// (a delete through Ferrum waits for the lanes like a rename does).
    pub delete: bool,
}

/// Renames / moves of files that open documents are bound to. A move waits until every
/// affected document's lane reached its Rebind (the operations before it — a running save —
/// finished with the path they were prepared for), then the file is renamed on disk and the
/// documents are rebound. A second move of the same file requested while the first has not
/// started composes with it (a -> b, then b -> c = a -> c; F5). A move of files no open
/// document is bound to never waits.
#[derive(Clone, Debug)]
pub struct MoveBook<P> {
    pub moves: Vec<Move<P>>,
    next: u64,
}

impl<P> Default for MoveBook<P> {
    fn default() -> Self {
        MoveBook { moves: Vec::new(), next: 1 }
    }
}

/// What [`MoveBook::request`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveRequest {
    /// A new move (its ticket): its documents' lanes get a Rebind each.
    New(u64),
    /// Composed into the waiting move with this ticket (its target is the new one now).
    Composed(u64),
    /// It overlaps a move / delete that is still waiting and cannot be composed with it
    /// (another executor, other documents, a delete): refused — the user is told.
    Refused,
}

impl<P: Clone + PartialEq> MoveBook<P> {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
    }

    /// Ask for a move of `from` to `to`. `docs`: the open documents the request is about.
    /// `names_moved`: `from` is the TARGET name of a waiting move and nothing else is at that
    /// name on disk — the user means the document being moved, by the name its tab already
    /// shows. A request composes with a waiting move (a -> b, then b -> c = a -> c; F5) only
    /// when it names the file being moved (its source name, which is still on disk, or —
    /// `names_moved` — its target name), for the same documents and the same executor
    /// Naming it otherwise it is refused; anything else is a new move.
    pub fn request(&mut self, from: P, to: P, exec: MoveExec, docs: Vec<u32>, names_moved: bool) -> MoveRequest {
        if let Some(m) = self.moves.iter_mut().find(|m| !m.started && (from == m.from || (from == m.to && names_moved))) {
            let same_docs = m.docs.len() == docs.len() && m.docs.iter().all(|d| docs.contains(d));
            if m.delete || m.exec != exec || !same_docs {
                return MoveRequest::Refused;
            }
            m.to = to;
            return MoveRequest::Composed(m.ticket);
        }
        // The OLD name of a file whose rename is being performed right now: that name is
        // going away (found by the model test: the duplicate request became a second move,
        // and a later "rename back" was composed into it — and silently not done).
        if self.moves.iter().any(|m| m.started && !m.delete && m.from == from) {
            return MoveRequest::Refused;
        }
        let ticket = self.next;
        self.next += 1;
        self.moves.push(Move { ticket, from, to, exec, docs, ready: Vec::new(), started: false, delete: false });
        MoveRequest::New(ticket)
    }

    /// Ask for the deletion of `from` (it waits for the lanes of `docs` like a move).
    /// Refused while a move / delete of that very name is still waiting.
    pub fn request_delete(&mut self, from: P, exec: MoveExec, docs: Vec<u32>) -> MoveRequest {
        // (Also while a delete of that very path is already being performed.)
        if self.moves.iter().any(|m| (m.from == from || m.to == from) && (!m.started || m.delete)) {
            return MoveRequest::Refused;
        }
        let ticket = self.next;
        self.next += 1;
        self.moves.push(Move { ticket, to: from.clone(), from, exec, docs, ready: Vec::new(), started: false, delete: true });
        MoveRequest::New(ticket)
    }

    /// The lane of `doc` reached the Rebind of `ticket`.
    pub fn lane_ready(&mut self, ticket: u64, doc: u32) {
        if let Some(m) = self.moves.iter_mut().find(|m| m.ticket == ticket)
            && !m.ready.contains(&doc)
        {
            m.ready.push(doc);
        }
    }

    /// A document of a waiting move closed: the move no longer waits for it.
    pub fn forget_doc(&mut self, doc: u32) {
        for m in &mut self.moves {
            m.docs.retain(|d| *d != doc);
            m.ready.retain(|d| *d != doc);
        }
    }

    /// The moves whose every lane is ready and that have not started: marked started and
    /// returned (in request order) for the caller to perform.
    pub fn take_startable(&mut self) -> Vec<Move<P>> {
        let mut out = Vec::new();
        for m in &mut self.moves {
            if !m.started && m.docs.iter().all(|d| m.ready.contains(d)) {
                m.started = true;
                out.push(m.clone());
            }
        }
        out
    }

    pub fn get(&self, ticket: u64) -> Option<&Move<P>> {
        self.moves.iter().find(|m| m.ticket == ticket)
    }

    /// The started move of `from` (its completion arrived).
    pub fn started_from(&self, from: &P) -> Option<u64> {
        self.moves.iter().find(|m| m.started && m.from == *from).map(|m| m.ticket)
    }

    /// The move finished (done or failed): removed; its documents' Rebind heads complete.
    pub fn finish(&mut self, ticket: u64) -> Option<Move<P>> {
        let i = self.moves.iter().position(|m| m.ticket == ticket)?;
        Some(self.moves.remove(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn save(kind: SaveKind) -> Req {
        Req::Save(SaveReq::new(kind))
    }

    fn save_as(p: &str) -> Req {
        Req::Save(SaveReq { target: Some(PathBuf::from(p)), ..SaveReq::new(SaveKind::SaveAs) })
    }

    #[test]
    fn a_queued_explicit_save_absorbs_later_saves_and_auto_saves() {
        let mut l = Lane::default();
        assert_eq!(l.push(1, save(SaveKind::Manual)), Pushed::Queued(1));
        assert_eq!(l.next(0).map(|x| x.0), Some(1)); // running
        assert_eq!(l.push(2, save(SaveKind::AutoSave)), Pushed::Queued(2), "behind a RUNNING save: queued");
        assert_eq!(l.push(3, save(SaveKind::Manual)), Pushed::Absorbed(2), "absorbed by the queued one");
        assert_eq!(l.push(4, save(SaveKind::AutoSave)), Pushed::Absorbed(2));
        assert_eq!(l.queue.len(), 1);
        assert!(matches!(&l.queue[0].1, Req::Save(s) if s.kind == SaveKind::Manual), "the stronger kind is kept");
        assert_eq!(l.push(5, save(SaveKind::ClosePrompt)), Pushed::Absorbed(2));
        assert!(matches!(&l.queue[0].1, Req::Save(s) if s.kind == SaveKind::ClosePrompt));
    }

    #[test]
    fn a_save_as_is_never_merged_with_a_plain_save_but_absorbs_an_auto_save() {
        let mut l = Lane::default();
        assert_eq!(l.push(1, save_as("/x")), Pushed::Queued(1));
        assert_eq!(l.push(2, save(SaveKind::AutoSave)), Pushed::Absorbed(1), "the Save As writes the text anyway");
        assert_eq!(l.push(3, save(SaveKind::Manual)), Pushed::Queued(3), "an explicit Save after a Save As is its own operation");
        assert_eq!(l.push(4, save_as("/y")), Pushed::Queued(4), "two Save As keep their order");
        assert!(matches!(&l.queue[0].1, Req::Save(s) if s.kind == SaveKind::SaveAs && s.target.as_deref() == Some(std::path::Path::new("/x"))));
    }

    #[test]
    fn a_reload_is_dropped_while_a_save_is_running_or_queued_and_coalesces_with_one_queued() {
        let mut l = Lane::default();
        assert_eq!(l.push(1, Req::Reload), Pushed::Queued(1));
        assert_eq!(l.push(2, Req::Reload), Pushed::Dropped);
        assert!(!l.recheck, "covered by the queued one");
        l.next(0);
        assert_eq!(l.push(3, Req::Reload), Pushed::Queued(3), "one more after the running read");
        assert_eq!(l.push(4, save(SaveKind::Manual)), Pushed::Queued(4));
        assert_eq!(l.push(5, Req::Reload), Pushed::Dropped, "a queued save checks the file itself");
        assert!(l.take_recheck() && !l.take_recheck(), "remembered once, in case the save does not write");
        l.finish(1);
        assert_eq!(l.next(0).map(|x| x.0), Some(4), "the explicit save has priority over the queued re-read (F8)");
        assert!(l.queue.is_empty() && l.recheck, "re-reads queued before it are dropped (and remembered)");
    }

    #[test]
    fn an_auto_save_does_not_jump_a_queued_reload() {
        let mut l = Lane::default();
        l.push(1, Req::Reload);
        l.push(2, save(SaveKind::AutoSave));
        assert_eq!(l.next(0).map(|x| x.0), Some(1), "only an explicit save has priority");
    }

    #[test]
    fn reverts_and_saves_keep_their_order_and_a_newer_revert_press_replaces_a_queued_one() {
        let mut l = Lane::default();
        l.push(1, Req::Reload);
        l.next(0);
        l.push(2, Req::Revert { at: 5 });
        l.push(3, save(SaveKind::Manual));
        assert_eq!(l.push(4, Req::Revert { at: 7 }), Pushed::Absorbed(2));
        l.finish(1);
        assert_eq!(l.next(0), Some((2, Req::Revert { at: 7 })), "revert first (F2)");
        l.finish(2);
        assert_eq!(l.next(0).map(|x| x.0), Some(3));
        assert!(!l.finish(99), "a late answer for something else is ignored");
        assert!(l.finish(3) && l.is_empty());
    }

    #[test]
    fn participant_edits_do_not_make_a_queued_revert_stale() {
        let mut l = Lane::default();
        l.push(1, save(SaveKind::Manual));
        l.push(2, Req::Revert { at: 5 });
        l.next(5);
        l.participants_ran(5, 6); // the save's final newline
        assert_eq!(l.queue[0].1, Req::Revert { at: 6 });
    }

    #[test]
    fn revert_at_the_head_is_a_no_op_after_a_save_and_stale_after_any_change() {
        assert_eq!(revert_start(false, 9, 5), RevertStart::Read, "always read: the file decides (R2)");
        assert_eq!(revert_start(true, 9, 5), RevertStart::Stale);
        assert_eq!(revert_start(true, 5, 5), RevertStart::Read);
        assert_eq!(revert_landing(true, 5, 5), RevertLanded::Apply);
        assert_eq!(revert_landing(true, 6, 5), RevertLanded::Stale);
        assert_eq!(revert_landing(false, 6, 5), RevertLanded::Refresh, "nothing of the user's to discard");
    }

    #[test]
    fn a_landed_reload_replaces_only_a_clean_untouched_document() {
        let f = ReloadFacts { same_stamp: false, resolves_uncertain: false, dirty: false, conflict: false, version_at_read: 3, version: 3 };
        assert_eq!(reload_landed(f), ReloadLanded::Replace);
        assert_eq!(reload_landed(ReloadFacts { same_stamp: true, ..f }), ReloadLanded::Unchanged);
        assert_eq!(reload_landed(ReloadFacts { dirty: true, ..f }), ReloadLanded::Conflict { ask: true });
        assert_eq!(reload_landed(ReloadFacts { dirty: true, conflict: true, ..f }), ReloadLanded::Conflict { ask: false });
        assert_eq!(reload_landed(ReloadFacts { conflict: true, ..f }), ReloadLanded::Replace, "conflicted, then undone: a clean document with a pending change (R2)");
        assert_eq!(reload_landed(ReloadFacts { version: 5, ..f }), ReloadLanded::Again);
        assert_eq!(reload_landed(ReloadFacts { resolves_uncertain: true, dirty: true, ..f }), ReloadLanded::SaveResolved);
    }

    #[test]
    fn moves_wait_for_their_lanes_and_compose() {
        let mut b: MoveBook<String> = MoveBook::default();
        let t = match b.request("a".into(), "b".into(), MoveExec::Tree, vec![7], false) {
            MoveRequest::New(t) => t,
            x => panic!("{x:?}"),
        };
        assert!(b.take_startable().is_empty(), "waits for the lane of 7");
        assert_eq!(b.request("b".into(), "c".into(), MoveExec::Tree, vec![7], true), MoveRequest::Composed(t), "a -> b -> c = a -> c");
        assert_eq!(b.request("a".into(), "d".into(), MoveExec::Tree, vec![7], false), MoveRequest::Composed(t), "the name still on disk");
        // Another file at the target name is not the moved one: an independent move.
        assert!(matches!(b.request("d".into(), "x".into(), MoveExec::Tree, vec![], false), MoveRequest::New(_)), "a different file named like the target");
        // ... and the moved file named by another executor / for other documents: refused.
        assert_eq!(b.request("a".into(), "y".into(), MoveExec::Lsp, vec![7], false), MoveRequest::Refused);
        assert_eq!(b.request("d".into(), "y".into(), MoveExec::Tree, vec![], true), MoveRequest::Refused);
        assert_eq!(b.request_delete("a".into(), MoveExec::Tree, vec![7]), MoveRequest::Refused, "a delete of a file whose rename waits");
        b.lane_ready(t, 7);
        let s = b.take_startable();
        assert_eq!(s.iter().find(|m| m.ticket == t).map(|m| m.to.as_str()), Some("d"));
        assert_eq!(b.started_from(&"a".to_string()), Some(t));
        // (The old name of a file whose rename is being performed is going away: refused.)
        assert_eq!(b.request("a".into(), "z".into(), MoveExec::Tree, vec![7], false), MoveRequest::Refused);
        let x = b.started_from(&"d".to_string()).expect("the independent move of d started too");
        assert!(b.finish(x).is_some());
        assert!(matches!(b.request("d".into(), "e".into(), MoveExec::Tree, vec![], true), MoveRequest::New(_)), "a started move is not composed");
        assert!(b.finish(t).is_some());
        let MoveRequest::New(d) = b.request_delete("q".into(), MoveExec::Tree, vec![9]) else { panic!() };
        assert!(b.take_startable().iter().all(|m| m.ticket != d), "a delete waits for its lanes too");
        assert_eq!(b.request("q".into(), "r".into(), MoveExec::Tree, vec![9], false), MoveRequest::Refused, "nothing composes into a delete");
        b.lane_ready(d, 9);
        assert!(b.take_startable().iter().any(|m| m.ticket == d && m.delete));
    }
}
