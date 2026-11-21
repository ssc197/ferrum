//! Model / property test of the per-document operation lane
//! the pure core (`ferrum::docs::lane`: queue, coalescing, choice of the
//! next operation, decisions at the head and on landing, the move book, the save's identity
//! checks) driven against an in-memory file system by a driver that mirrors what
//! `DocStore` and the workbench do with it — with EVERY interleaving of IO completions the
//! scheduler can produce, injected failures, external programs writing / renaming /
//! creating / deleting files, and a reference of what the user intended.
//!
//! Invariants, checked after every step and at the end:
//! (a) the document is clean (and not marked deleted) => its bound path exists and holds
//!     exactly the buffer text (while an external change is not yet observed: at the end);
//! (b) recovery data is removed => (a) held at that moment for that text, or the user made a
//!     destructive choice for exactly that buffer; after a crash the latest text is in the
//!     recovery data or in the file;
//! (c) no file was created or replaced by a save except at the path the document was bound
//!     to when the save was prepared (or the Save As path the user chose), and never a file
//!     whose identity differs from the one checked when it was prepared;
//! (d) no buffer text was replaced except by a Revert / Reload choice for exactly the text
//!     the user saw, or an external-change reload of a CLEAN document;
//! (e) every explicit Save runs or the user is told why not (or cancelled it by Don't Save);
//! (f) the lane and the move book are empty when nothing is outstanding.
//!
//! `LANE_MODEL_CASES` (default 200000), `LANE_MODEL_SEED` (default fixed), `LANE_MODEL_ONE`
//! (run one case seed verbosely). A failure prints its seed and the shrunk steps in words.

// (The driver mirrors the store step by step: its nesting is kept as it reads.)
#![allow(clippy::collapsible_if, clippy::too_many_arguments, clippy::type_complexity)]

use ferrum::docs::lane::*;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

const DOC: u32 = 7;
/// Paths 0..NP are names in one folder (a.txt, b.txt, ...); kept save texts get NP...
const NP: u8 = 4;
const NORM: u32 = 0x8000_0000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct F {
    id: u64,
    text: u32,
    mtime: u64,
}

fn stamp(f: &F) -> FileStamp {
    FileStamp { id: Some((1, f.id)), len: (f.text % 5) as u64, mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(f.mtime)) }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Type,
    Save,
    AutoSave,
    Revert,
    RenameApp(u8),
    ExtWrite(u8),
    ExtRename(u8, u8),
    ExtCreate(u8),
    ExtDelete(u8),
    /// Save As to a path; the bool: the user confirms replacing a file there.
    SaveAs(u8, bool),
    /// Close the editor; answer of the unsaved-changes prompt: 0 Save, 1 Don't Save, 2 Cancel.
    Close(u8),
    Quit(u8),
    Crash,
    /// Answer the open dialog: 0 = its first button (Overwrite / Reload), 1 = the safe one.
    Answer(u8),
    /// Advance the k-th outstanding IO operation by one stage.
    Io(u8),
    /// The k-th outstanding IO operation fails at its next stage.
    FailIo(u8),
    /// Deliver the next file-watcher event.
    Watch,
}

fn name(p: u8) -> String {
    if p < NP { format!("{}.txt", (b'a' + p) as char) } else { format!("kept-{}", p - NP) }
}

fn words(s: &Step) -> String {
    match *s {
        Step::Type => "the user types".into(),
        Step::Save => "the user presses Save".into(),
        Step::AutoSave => "auto-save triggers".into(),
        Step::Revert => "the user chooses Revert File".into(),
        Step::RenameApp(to) => format!("the user renames the document's file to {} in the explorer", name(to)),
        Step::ExtWrite(p) => format!("another program writes {}", name(p)),
        Step::ExtRename(a, b) => format!("another program renames {} to {}", name(a), name(b)),
        Step::ExtCreate(p) => format!("another program creates a new {}", name(p)),
        Step::ExtDelete(p) => format!("another program deletes {}", name(p)),
        Step::SaveAs(p, c) => format!("the user chooses Save As {}{}", name(p), if c { " (and confirms replacing a file there)" } else { " (cancels if a file is there)" }),
        Step::Close(c) => format!("the user closes the editor (prompt answer: {})", ["Save", "Don't Save", "Cancel"][c as usize % 3]),
        Step::Quit(c) => format!("the user quits (prompt answer: {})", ["Save All", "Don't Save", "Cancel"][c as usize % 3]),
        Step::Crash => "the process is killed".into(),
        Step::Answer(a) => format!("the user answers the open dialog with its {} button", if a == 0 { "first (Overwrite / Reload)" } else { "safe (Cancel / Keep)" }),
        Step::Io(k) => format!("outstanding IO #{k} advances one stage"),
        Step::FailIo(k) => format!("outstanding IO #{k} fails"),
        Step::Watch => "a file-watcher event is delivered".into(),
    }
}

#[derive(Clone, Debug)]
enum Io {
    Read { token: Token, path: u8, stage: u8, data: Option<Option<(u32, F)>>, ext_gen: u64, fail: bool },
    Write {
        token: Token,
        path: u8,
        text: u32,
        version: u64,
        believed: Option<FileStamp>,
        overwrite: bool,
        stage: u8,
        expect: Option<FileStamp>,
        /// Outcome: Ok(the file written) / Err(kept path if the text was kept elsewhere).
        result: Option<Result<F, (bool, Option<u8>)>>,
        ext_gen: u64,
        fail: bool,
        user_path: bool,
    },
    Move { ticket: u64, from: u8, to: u8, stage: u8, ok: bool, fail: bool },
}

/// Defects of the tree before the lane, planted into the driver to show the model fails.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Defect {
    None,
    NoIdentityCheck,
    /// The "changed on disk" dialog's Reload replaces the buffer directly, outside the lane.
    ReloadOutsideLane,
    SecondSaveDropped,
    /// F1 / F5: a rename through the app renames the file at once, whatever the lane does.
    RenameDoesNotWait,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Modal {
    /// "has changed on disk since you opened it": Overwrite / Cancel (asked by a Save).
    SaveConflict,
    /// "has changed on disk": Reload / Keep My Changes.
    External,
}

struct W {
    fs: Vec<Option<F>>,
    next_file: u64,
    clock: u64,
    next_text: u32,
    // the document
    open: bool,
    path: u8,
    text: u32,
    version: u64,
    saved_version: Option<u64>,
    believed: Option<FileStamp>,
    conflict: bool,
    pending: Option<(u32, F)>,
    deleted: bool,
    /// A completed load / save / reload confirmed the file at the bound path holds the text
    /// the document was clean with (`Document::disk_text`).
    confirmed: bool,
    participants: bool,
    /// Recovery data: the latest text journaled (every edit is journaled).
    journal: Option<u32>,
    // reference of what the user did
    user_seq: u64,
    revert_press: Option<(u64, u64)>,
    ext_gen: u64,
    observed_gen: u64,
    // the machinery under test
    lane: Lane,
    moves: MoveBook<u8>,
    token: Token,
    io: Vec<Io>,
    watch: VecDeque<u8>,
    modal: Option<Modal>,
    close_after_save: bool,
    close_when_idle: bool,
    /// Explicit saves: (the token they ride on, resolved).
    oblig: Vec<(Token, bool)>,
    crashed: bool,
    /// The file stamps the document has confirmed (load, reload, its own saves): ground
    /// truth for (c), kept apart from the checks under test.
    known: Vec<FileStamp>,
    /// A planted defect (the model must catch each: `planted_defects_are_caught`).
    defect: Defect,
    /// A re-read failed with an IO error (injected).
    read_failed: bool,
    trace: bool,
    told: Vec<&'static str>,
}

type R = Result<(), String>;

impl W {
    fn new(participants: bool, trace: bool) -> W {
        let f = F { id: 1, text: NORM, mtime: 1 };
        let mut fs = vec![None; NP as usize];
        fs[0] = Some(f);
        W {
            fs,
            next_file: 2,
            clock: 2,
            next_text: 1,
            open: true,
            path: 0,
            text: NORM,
            version: 0,
            saved_version: Some(0),
            believed: Some(stamp(&f)),
            conflict: false,
            pending: None,
            deleted: false,
            confirmed: true,
            participants,
            journal: None,
            user_seq: 0,
            revert_press: None,
            ext_gen: 0,
            observed_gen: 0,
            lane: Lane::default(),
            moves: MoveBook::default(),
            token: 0,
            io: Vec::new(),
            watch: VecDeque::new(),
            modal: None,
            close_after_save: false,
            close_when_idle: false,
            oblig: Vec::new(),
            crashed: false,
            known: vec![stamp(&f)],
            defect: Defect::None,
            read_failed: false,
            trace,
            told: Vec::new(),
        }
    }

    /// The head of the lane is the document's own rename (the file is being moved).
    fn rebinding(&self) -> bool {
        self.lane.head.as_ref().is_some_and(|h| matches!(h.req, Req::Rebind { .. }))
    }

    /// A revert ended without replacing anything: its press is forgotten — unless a later
    /// press is waiting on the lane (the press belongs to that one).
    fn forget_press(&mut self) {
        if !self.lane.revert_queued() {
            self.revert_press = None;
        }
    }

    fn dirty(&self) -> bool {
        self.saved_version != Some(self.version)
    }

    fn tell(&mut self, what: &'static str) {
        if self.trace {
            eprintln!("      told: {what}");
        }
        self.told.push(what);
    }

    fn file(&self, p: u8) -> Option<F> {
        self.fs.get(p as usize).copied().flatten()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    // ------------------------------------------------------------ the lane's driver (mirror)

    fn request(&mut self, req: Req) -> Pushed {
        self.token += 1;
        self.lane.push(self.token, req)
    }

    fn resolve(&mut self, token: Token) {
        for o in self.oblig.iter_mut().filter(|o| o.0 == token) {
            o.1 = true;
        }
    }

    /// The head ended. `wrote`: a save that wrote the file.
    fn finish(&mut self, token: Token, save: bool, wrote: bool) {
        if !self.lane.finish(token) {
            return;
        }
        if save && !wrote && self.lane.take_recheck() {
            self.request(Req::Reload);
        } else if wrote {
            self.lane.recheck = false;
        }
    }

    /// Start whatever is next on the lane (mirror of `DocStore::pump` + the workbench's
    /// preparation of a save at the head).
    fn pump(&mut self) -> R {
        while self.open && self.lane.idle() {
            let Some((token, req)) = self.lane.next(self.version) else { break };
            match req {
                Req::Load => self.finish(token, false, false),
                Req::Reload => {
                    self.lane.set_phase(token, Phase::Read);
                    self.io.push(Io::Read { token, path: self.path, stage: 0, data: None, ext_gen: 0, fail: false });
                }
                Req::Revert { at } => match revert_start(self.dirty(), self.version, at) {
                    RevertStart::NoOp => {
                        self.forget_press();
                        self.finish(token, false, false);
                    }
                    RevertStart::Stale => {
                        self.forget_press();
                        self.tell("edited while it was being reverted");
                        self.finish(token, false, false);
                    }
                    RevertStart::Read => {
                        self.lane.set_phase(token, Phase::Read);
                        self.io.push(Io::Read { token, path: self.path, stage: 0, data: None, ext_gen: 0, fail: false });
                    }
                },
                Req::Save(s) => self.prepare_save(token, s)?,
                Req::Rebind { ticket } => {
                    self.lane.set_phase(token, Phase::Move);
                    self.moves.lane_ready(ticket, DOC);
                }
            }
        }
        for m in self.moves.take_startable() {
            self.io.push(Io::Move { ticket: m.ticket, from: m.from, to: m.to, stage: 0, ok: false, fail: false });
        }
        if self.open && self.close_when_idle && self.lane.is_empty() && !self.dirty() {
            self.close_now();
        }
        Ok(())
    }

    fn prepare_save(&mut self, token: Token, s: SaveReq) -> R {
        if s.kind.silent() && (!self.dirty() || self.conflict || self.deleted) {
            self.finish(token, true, false);
            return Ok(());
        }
        if self.conflict && !s.overwrite && !s.is_save_as() {
            // The explicit save asks (the user is told); answered later.
            self.modal = Some(Modal::SaveConflict);
            self.tell("changed on disk (save asks)");
            self.resolve(token);
            self.finish(token, true, false);
            return Ok(());
        }
        // Participants: at the head, on the buffer as it is now.
        if self.participants && self.text & NORM == 0 {
            let v0 = self.version;
            self.text |= NORM;
            self.version += 1;
            self.journal = Some(self.text);
            self.lane.participants_ran(v0, self.version);
            if let Some(p) = self.revert_press.as_mut().filter(|p| p.0 == v0) {
                p.0 = self.version;
            }
        }
        let mut user_path = false;
        if let Some(t) = &s.target {
            // Save As: bound to the target from here on (nothing confirmed there yet).
            let t: u8 = t.to_string_lossy().trim_start_matches('/').parse().map_err(|_| "target".to_string())?;
            self.path = t;
            self.believed = None;
            // (Its dirty state is the buffer's; but nothing is confirmed on disk at the new
            // path until this save lands: never "clean as a fact" before.)
            self.confirmed = false;
            self.conflict = false;
            self.pending = None;
            self.deleted = false;
            self.observed_gen = self.ext_gen;
            user_path = true;
        }
        self.lane.set_phase(token, Phase::Write);
        self.resolve(token); // it runs: its outcome is always reported
        self.io.push(Io::Write {
            token,
            path: self.path,
            text: self.text,
            version: self.version,
            believed: self.believed,
            overwrite: s.overwrite,
            stage: 0,
            expect: None,
            result: None,
            ext_gen: 0,
            fail: false,
            user_path,
        });
        Ok(())
    }

    fn close_now(&mut self) {
        self.open = false;
        for (t, r) in self.lane.cancel_queued() {
            if r.is_explicit_save() {
                self.resolve(t); // cancelled by the user's own decision
            }
        }
        if let Some(h) = self.lane.head.take() {
            self.resolve(h.token);
        }
        self.moves.forget_doc(DOC);
        self.modal = None;
        self.watch.clear();
    }

    // ------------------------------------------------------------ IO stages

    fn advance(&mut self, k: usize) -> R {
        if self.io.is_empty() {
            return Ok(());
        }
        let k = k % self.io.len();
        let mut op = self.io[k].clone();
        let mut done = false;
        match &mut op {
            Io::Read { token, path, stage, data, ext_gen, fail } => {
                if *stage == 0 {
                    *data = Some(if *fail { None } else { self.file(*path).map(|f| (f.text, f)) });
                    *ext_gen = self.ext_gen;
                    *stage = 1;
                } else {
                    done = true;
                    let (token, data, eg) = (*token, data.take().flatten(), *ext_gen);
                    self.io.remove(k);
                    self.read_landed(token, data, eg)?;
                }
            }
            Io::Write { token, path, text, version, believed, overwrite, stage, expect, result, ext_gen, fail, user_path } => match *stage {
                0 => {
                    // The conflict check, on the worker, right before anything is written.
                    let now = self.file(*path).map(|f| stamp(&f));
                    match save_check(*believed, now, *overwrite) {
                        Ok(e) => {
                            *expect = e;
                            *stage = 1;
                        }
                        Err(()) => {
                            *result = Some(Err((true, None)));
                            *stage = 3;
                        }
                    }
                }
                1 => {
                    // The temp file is written and the journal's saved record is durable.
                    if *fail {
                        *result = Some(Err((false, None)));
                        *stage = 3;
                    } else {
                        *stage = 2;
                    }
                }
                2 => {
                    // The rename into place: only over the file checked at the head.
                    let now = self.file(*path).map(|f| stamp(&f));
                    if rename_allowed(*expect, now) || self.defect == Defect::NoIdentityCheck {
                        // (c): ground truth, independent of the checks above.
                        if !*user_path && self.open && *path != self.path {
                            return Err(format!("(c) a save wrote {} while the document is bound to {}", name(*path), name(self.path)));
                        }
                        // Replaced only a file the document confirmed, or the one the user
                        // chose to overwrite (as it was when the save was prepared).
                        if let Some(n) = now
                            && !self.known.contains(&n)
                            && !(*overwrite && *expect == Some(n))
                        {
                            return Err(format!("(c) a save replaced {} — a file (or contents) the document never saw — without asking", name(*path)));
                        }
                        let id = self.next_file;
                        self.next_file += 1;
                        let f = F { id, text: *text, mtime: self.tick() };
                        self.fs[*path as usize] = Some(f);
                        self.known.push(stamp(&f));
                        *ext_gen = self.ext_gen;
                        *result = Some(Ok(f));
                    } else {
                        // Kept next to it, never deleted silently.
                        let id = self.next_file;
                        self.next_file += 1;
                        let f = F { id, text: *text, mtime: self.tick() };
                        self.fs.push(Some(f));
                        *result = Some(Err((true, Some((self.fs.len() - 1) as u8))));
                    }
                    *stage = 3;
                }
                _ => {
                    done = true;
                    let (token, path, text, version, result, eg) = (*token, *path, *text, *version, result.take(), *ext_gen);
                    self.io.remove(k);
                    self.write_landed(token, path, text, version, result.unwrap_or(Err((false, None))), eg)?;
                }
            },
            Io::Move { ticket, from, to, stage, ok, fail } => {
                if *stage == 0 {
                    // The rename on disk (never over an existing file).
                    if !*fail && self.file(*from).is_some() && self.file(*to).is_none() {
                        self.fs[*to as usize] = self.fs[*from as usize].take();
                        *ok = true;
                    }
                    *stage = 1;
                } else {
                    done = true;
                    let (ticket, to, ok) = (*ticket, *to, *ok);
                    self.io.remove(k);
                    self.move_landed(ticket, to, ok)?;
                }
            }
        }
        if !done {
            self.io[k] = op;
        }
        self.pump()
    }

    fn read_landed(&mut self, token: Token, data: Option<(u32, F)>, ext_gen: u64) -> R {
        let Some(h) = self.lane.head.clone().filter(|h| h.token == token) else { return Ok(()) };
        self.finish(token, false, false);
        if !self.open {
            return Ok(());
        }
        match h.req {
            Req::Revert { at } => match data {
                None => {
                    self.forget_press();
                    self.tell("could not be reverted");
                }
                // Marked deleted since the read was taken: there is no file to revert to.
                Some(_) if self.deleted && self.file(self.path).is_none() => {
                    self.forget_press();
                    self.tell("could not be reverted");
                }
                Some((text, f)) if revert_landed(self.version, at) => {
                    // (d): only for exactly what the user saw when pressing.
                    match self.revert_press.take() {
                        Some((_, seq)) if seq == self.user_seq => {}
                        other => return Err(format!("(d) a revert replaced the text without a press for it (press {other:?}, typing #{})", self.user_seq)),
                    }
                    self.replace_text(text, f, ext_gen);
                    self.journal = None; // the user's press, for this buffer
                }
                Some(_) => {
                    self.forget_press();
                    self.tell("edited while it was being reverted");
                }
            },
            _ => {
                let Some((text, f)) = data else {
                    // The file is gone: the document is marked deleted (its text stays).
                    if self.file(self.path).is_none() {
                        self.deleted = true;
                        self.believed = None;
                        self.observed_gen = self.observed_gen.max(ext_gen);
                    } else {
                        // A read error: the change stays unobserved until the next event or
                        // the next save's identity check.
                        self.read_failed = true;
                    }
                    return Ok(());
                };
                // Marked deleted since the read was taken: what it read is the file that is
                // gone (applied only if a file is there again).
                if self.deleted && self.file(self.path).is_none() {
                    return Ok(());
                }
                let facts = ReloadFacts { same_stamp: self.believed == Some(stamp(&f)), resolves_uncertain: false, dirty: self.dirty(), conflict: self.conflict, version_at_read: h.version, version: self.version };
                match reload_landed(facts) {
                    ReloadLanded::Unchanged | ReloadLanded::SaveResolved => self.observed_gen = self.observed_gen.max(ext_gen),
                    ReloadLanded::Conflict { ask } => {
                        self.conflict = true;
                        self.believed = Some(stamp(&f));
                        self.pending = Some((text, f));
                        self.observed_gen = self.observed_gen.max(ext_gen);
                        if ask && self.modal.is_none() {
                            self.modal = Some(Modal::External);
                            self.tell("changed on disk");
                        }
                    }
                    ReloadLanded::Replace => {
                        if self.dirty() {
                            return Err("(d) an external change replaced the text of a document with unsaved changes".into());
                        }
                        self.replace_text(text, f, ext_gen);
                    }
                    ReloadLanded::Again => {
                        self.request(Req::Reload);
                    }
                }
            }
        }
        Ok(())
    }

    fn replace_text(&mut self, text: u32, f: F, ext_gen: u64) {
        self.text = text;
        self.version += 1;
        self.saved_version = Some(self.version);
        self.confirmed = true;
        self.believed = Some(stamp(&f));
        self.known.push(stamp(&f));
        self.conflict = false;
        self.pending = None;
        self.deleted = false;
        self.observed_gen = self.observed_gen.max(ext_gen);
    }

    fn write_landed(&mut self, token: Token, path: u8, text: u32, version: u64, result: Result<F, (bool, Option<u8>)>, ext_gen: u64) -> R {
        let Some(h) = self.lane.head.clone().filter(|h| h.token == token) else { return Ok(()) };
        let explicit = h.req.is_explicit_save();
        if !self.open {
            return Ok(());
        }
        match result {
            Ok(f) => {
                self.finish(token, true, true);
                self.saved_version = Some(version);
                self.confirmed = true;
                self.believed = Some(stamp(&f));
                self.conflict = false;
                self.pending = None;
                self.deleted = false;
                self.observed_gen = self.observed_gen.max(ext_gen);
                if !self.dirty() {
                    // (b): the recovery data goes on the save's proof — the file held this
                    // text when the save committed (anything later is an external change).
                    if self.text != text {
                        return Err("(b) marked clean with a text that is not the one written".into());
                    }
                    if path != self.path {
                        return Err(format!("(b) recovery data removed for a save of {}, but the document is bound to {}", name(path), name(self.path)));
                    }
                    self.journal = None;
                }
                // What another program did to the file after our rename into place: gone —
                // marked deleted; a stamp that is not ours — read again.
                match self.file(self.path) {
                    None => {
                        self.deleted = true;
                        self.believed = None;
                    }
                    Some(f) if Some(stamp(&f)) != self.believed => {
                        self.request(Req::Reload);
                    }
                    Some(_) => {}
                }
                if self.close_after_save && !self.dirty() {
                    self.close_after_save = false;
                    self.close_when_idle = true;
                }
            }
            Err((changed, kept)) => {
                self.finish(token, true, false);
                self.close_after_save = false;
                if let Some(_k) = kept {
                    self.tell("changed on disk while it was being saved (text kept in a file next to it)");
                } else if changed {
                    // (A document without unsaved changes has nothing to overwrite the file
                    // with: it is simply read again.)
                    if explicit && self.dirty() {
                        self.conflict = true;
                        self.modal = Some(Modal::SaveConflict);
                        self.tell("changed on disk (save asks)");
                    }
                } else {
                    self.tell("failed to save");
                }
                if changed {
                    self.request(Req::Reload);
                }
            }
        }
        Ok(())
    }

    fn move_landed(&mut self, ticket: u64, to: u8, ok: bool) -> R {
        let Some(m) = self.moves.finish(ticket) else { return Ok(()) };
        if !ok {
            self.tell("rename failed");
        }
        if !self.open || !m.docs.contains(&DOC) {
            return Ok(());
        }
        let Some(h) = self.lane.head.clone().filter(|h| matches!(h.req, Req::Rebind { ticket: t } if t == ticket)) else {
            return Err("(f) a move completed without its Rebind at the head of the lane".into());
        };
        // (Only a document still bound to the moved file: a Save As that ran before this
        // Rebind bound it elsewhere.)
        if ok && self.path == m.from {
            self.path = to;
        }
        {
            // Watcher events about the file were not acted on while it was being moved (and
            // nobody watched the new name): one stat of the document's file decides — gone:
            // marked deleted; not the file the document believes: read again. Also after a
            // move that failed.
            match self.file(self.path) {
                None => {
                    self.deleted = true;
                    self.believed = None;
                }
                Some(f) if Some(stamp(&f)) != self.believed => {
                    self.ext_gen += 1;
                    self.request(Req::Reload);
                }
                // The document's file, intact at its new name (whatever happened at the old
                // name since the rename is not about this file).
                Some(_) => self.observed_gen = self.ext_gen,
            }
        }
        self.finish(h.token, false, false);
        Ok(())
    }

    // ------------------------------------------------------------ steps

    fn ext_touch(&mut self, p: u8) {
        if self.open && p == self.path {
            self.ext_gen += 1;
            self.watch.push_back(p);
        }
    }

    /// The path the document will be bound to once the waiting moves are done.
    fn projected(&self) -> u8 {
        let mut p = self.path;
        for m in &self.moves.moves {
            if m.docs.contains(&DOC) && m.from == p {
                p = m.to;
            }
        }
        p
    }

    fn step(&mut self, s: Step) -> R {
        if self.crashed {
            return Ok(());
        }
        if self.trace {
            eprintln!("  - {}", words(&s));
        }
        match s {
            Step::Type => {
                if self.open && self.modal.is_none() {
                    self.text = self.next_text;
                    self.next_text += 1;
                    self.version += 1;
                    self.user_seq += 1;
                    self.journal = Some(self.text);
                }
            }
            Step::Save if self.defect == Defect::SecondSaveDropped && self.lane.has_save() => {
                self.oblig.push((u64::MAX, false)); // (asked for, never queued)
            }
            Step::Save => {
                if self.open && self.modal.is_none() {
                    let t = match self.request(Req::Save(SaveReq::new(SaveKind::Manual))) {
                        Pushed::Queued(t) | Pushed::Absorbed(t) => t,
                        Pushed::Dropped => return Err("an explicit save was dropped".into()),
                    };
                    self.oblig.push((t, false));
                }
            }
            Step::AutoSave => {
                if self.open && self.dirty() {
                    self.request(Req::Save(SaveReq::new(SaveKind::AutoSave)));
                }
            }
            Step::Revert => {
                if self.open && self.modal.is_none() {
                    if self.dirty() {
                        self.revert_press = Some((self.version, self.user_seq));
                        self.request(Req::Revert { at: self.version });
                    } else {
                        self.request(Req::Reload);
                    }
                }
            }
            Step::RenameApp(to) => {
                let from = self.projected();
                if self.open && self.modal.is_none() && to != from && self.defect == Defect::RenameDoesNotWait {
                    // The tree before the lane: renamed on disk and rebound at once.
                    if self.file(from).is_some() && self.file(to).is_none() {
                        self.fs[to as usize] = self.fs[from as usize].take();
                        self.path = to;
                    }
                } else if self.open && self.modal.is_none() && to != from {
                    if let MoveRequest::New(t) = self.moves.request(from, to, MoveExec::Tree, vec![DOC]) {
                        self.request(Req::Rebind { ticket: t });
                    }
                }
            }
            Step::ExtWrite(p) => {
                let m = self.tick();
                match self.fs[p as usize].as_mut() {
                    Some(f) => {
                        f.text = self.next_text;
                        f.mtime = m;
                    }
                    None => {
                        self.fs[p as usize] = Some(F { id: self.next_file, text: self.next_text, mtime: m });
                        self.next_file += 1;
                    }
                }
                self.next_text += 1;
                self.ext_touch(p);
            }
            Step::ExtRename(a, b) => {
                if a != b && self.file(a).is_some() {
                    self.fs[b as usize] = self.fs[a as usize].take();
                    self.ext_touch(a);
                    self.ext_touch(b);
                }
            }
            Step::ExtCreate(p) => {
                if self.file(p).is_none() {
                    let m = self.tick();
                    self.fs[p as usize] = Some(F { id: self.next_file, text: self.next_text, mtime: m });
                    self.next_file += 1;
                    self.next_text += 1;
                    self.ext_touch(p);
                }
            }
            Step::ExtDelete(p) => {
                if self.file(p).is_some() {
                    self.fs[p as usize] = None;
                    self.ext_touch(p);
                }
            }
            Step::SaveAs(p, confirm) => {
                if self.open && self.modal.is_none() && p != self.projected() {
                    let exists = self.file(p).is_some();
                    if !exists || confirm {
                        let req = SaveReq { target: Some(PathBuf::from(format!("/{p}"))), overwrite: exists, ..SaveReq::new(SaveKind::SaveAs) };
                        if let Pushed::Queued(t) | Pushed::Absorbed(t) = self.request(Req::Save(req)) {
                            self.oblig.push((t, false));
                        }
                    }
                }
            }
            Step::Close(c) | Step::Quit(c) => {
                if self.open && self.modal.is_none() {
                    if !self.dirty() {
                        // Nothing unsaved: closes once whatever is on the lane is done.
                        self.close_when_idle = true;
                    } else {
                        match c % 3 {
                            0 => {
                                let t = match self.request(Req::Save(SaveReq::new(SaveKind::ClosePrompt))) {
                                    Pushed::Queued(t) | Pushed::Absorbed(t) => t,
                                    Pushed::Dropped => return Err("the close prompt's save was dropped".into()),
                                };
                                self.oblig.push((t, false));
                                self.close_after_save = true;
                            }
                            1 => {
                                // Don't Save: the user's press for this buffer.
                                self.journal = None;
                                self.close_now();
                            }
                            _ => {}
                        }
                    }
                }
            }
            Step::Crash => {
                // (b) after a crash: the latest text is in the recovery data or in the file.
                // (A document without unsaved changes that was never confirmed at its path
                // — a Save As not landed yet — still has its text in the file it came from.)
                let at_risk = self.dirty() || (self.confirmed && !self.deleted && !self.conflict && !self.rebinding());
                if self.open && at_risk && self.journal != Some(self.text) && self.file(self.path).map(|f| f.text) != Some(self.text) && self.observed_gen == self.ext_gen {
                    return Err(format!("(b) killed: the text is neither in the recovery data nor in {}", name(self.path)));
                }
                self.crashed = true;
                return Ok(());
            }
            Step::Answer(a) => match self.modal.take() {
                Some(Modal::SaveConflict) => {
                    if a == 0 && self.open {
                        // Overwrite: the user's decision about the file as they were told it
                        // is now (a later change is asked about again).
                        if let Some(b) = self.believed {
                            self.known.push(b);
                        }
                        self.conflict = false;
                        self.pending = None;
                        let req = SaveReq { overwrite: true, ..SaveReq::new(SaveKind::Manual) };
                        if let Pushed::Queued(t) | Pushed::Absorbed(t) = self.request(Req::Save(req)) {
                            self.oblig.push((t, false));
                        }
                    } else {
                        self.close_after_save = false;
                    }
                }
                Some(Modal::External) => {
                    if a == 0 && self.open && self.defect == Defect::ReloadOutsideLane {
                        if let Some((text, f)) = self.pending.take() {
                            let g = self.observed_gen;
                            self.replace_text(text, f, g);
                            self.journal = None;
                        }
                    } else if a == 0 && self.open {
                        // Reload: a destructive intent like Revert File — a request on the
                        // lane for the buffer the user sees, never applied directly (a save
                        // being written lands first). The "changed on disk" state stays
                        // until that revert LANDS: if it does not (typed meanwhile, a read
                        // error), auto-save still skips the document and a save still asks.
                        if self.dirty() {
                            self.revert_press = Some((self.version, self.user_seq));
                            self.request(Req::Revert { at: self.version });
                        } else {
                            self.conflict = false;
                            self.pending = None;
                            self.request(Req::Reload);
                        }
                    }
                }
                None => {}
            },
            Step::Io(k) => return self.advance(k as usize),
            Step::FailIo(k) => {
                if !self.io.is_empty() {
                    let k = k as usize % self.io.len();
                    match &mut self.io[k] {
                        Io::Read { fail, .. } | Io::Write { fail, .. } | Io::Move { fail, .. } => *fail = true,
                    }
                }
            }
            Step::Watch => {
                if let Some(p) = self.watch.pop_front()
                    && self.open
                    && p == self.path
                {
                    if self.file(p).is_none() {
                        // Marked deleted (a save that lands recreates the file and clears
                        // it) — but not while our own rename of the file is in progress.
                        if !self.rebinding() {
                            self.deleted = true;
                            self.believed = None;
                            self.observed_gen = self.ext_gen;
                        }
                    } else {
                        self.request(Req::Reload);
                    }
                }
            }
        }
        self.pump()?;
        if self.trace {
            let files: Vec<String> = self.fs.iter().enumerate().filter_map(|(i, f)| f.map(|f| format!("{}={}", name(i as u8), f.text & !NORM))).collect();
            let io: Vec<String> = self
                .io
                .iter()
                .map(|o| match o {
                    Io::Read { stage, .. } => format!("read@{stage}"),
                    Io::Write { stage, path, .. } => format!("write({})@{stage}", name(*path)),
                    Io::Move { stage, to, .. } => format!("move(->{})@{stage}", name(*to)),
                })
                .collect();
            eprintln!(
                "      doc {} text {} v{} {}{}{} | files {} | head {:?} queue {:?} recheck {} | io {:?} | watch {} modal {:?}",
                name(self.path),
                self.text & !NORM,
                self.version,
                if self.dirty() { "DIRTY" } else { "clean" },
                if self.conflict { " conflict" } else { "" },
                if self.deleted { " deleted" } else { "" },
                files.join(" "),
                self.lane.head.as_ref().map(|h| h.req.name()),
                self.lane.queue.iter().map(|(_, r)| r.name()).collect::<Vec<_>>(),
                self.lane.recheck,
                io,
                self.watch.len(),
                self.modal
            );
        }
        self.check(false)
    }

    // ------------------------------------------------------------ invariants

    fn check(&self, end: bool) -> R {
        if !self.open || self.crashed {
            return Ok(());
        }
        // (a) (not between our own rename on disk and the rebind that completes it). A
        // change by another program is tolerated only until it is observed — and at rest
        // every change has been observed (no event is lost), unless a re-read failed.
        let observed = self.observed_gen == self.ext_gen;
        if end && !observed && !self.read_failed && !self.deleted {
            return Err(format!("(a) at rest, a change of {} by another program was never looked at", name(self.path)));
        }
        if !self.dirty() && self.confirmed && !self.deleted && !self.conflict && !self.rebinding() && observed {
            match self.file(self.path) {
                Some(f) if f.text == self.text => {}
                other => return Err(format!("(a) clean, but {} holds {:?}, the buffer {}", name(self.path), other.map(|f| f.text), self.text)),
            }
        }
        // (b) while open: unsaved text is always in the recovery data.
        if self.dirty() && self.journal != Some(self.text) {
            return Err("(b) unsaved text without recovery data".into());
        }
        if end {
            // (e)
            if let Some(o) = self.oblig.iter().find(|o| !o.1) {
                return Err(format!("(e) an explicit save (token {}) neither ran nor was reported", o.0));
            }
            // (f)
            if !self.lane.is_empty() {
                return Err(format!("(f) the lane is not empty at rest: {:?}", self.lane));
            }
            if !self.moves.is_empty() {
                return Err(format!("(f) the move book is not empty at rest: {:?}", self.moves.moves));
            }
        }
        Ok(())
    }

    /// Let everything outstanding complete (dialogs answered with their safe button).
    fn settle(&mut self) -> R {
        for _ in 0..2000 {
            if self.crashed {
                return Ok(());
            }
            if !self.io.is_empty() {
                self.step(Step::Io(0))?;
            } else if !self.watch.is_empty() {
                self.step(Step::Watch)?;
            } else if self.modal.is_some() {
                self.step(Step::Answer(1))?;
            } else {
                self.pump()?;
                if self.io.is_empty() {
                    if !self.open {
                        // Closed: whatever it left behind is released.
                        if !self.moves.is_empty() {
                            return Err(format!("(f) moves left after close: {:?}", self.moves.moves));
                        }
                        return Ok(());
                    }
                    return self.check(true);
                }
            }
        }
        Err("(e) the lane never comes to rest (livelock)".into())
    }
}

// ---------------------------------------------------------------- generation, shrinking

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn intent(r: &mut Rng) -> Step {
    let p = |r: &mut Rng| r.below(NP as u64) as u8;
    match r.below(100) {
        0..=21 => Step::Type,
        22..=41 => Step::Save,
        42..=46 => Step::AutoSave,
        47..=55 => Step::Revert,
        56..=65 => Step::RenameApp(p(r)),
        66..=74 => Step::ExtWrite(p(r)),
        75..=79 => Step::ExtRename(p(r), p(r)),
        80..=84 => Step::ExtCreate(p(r)),
        85..=87 => Step::ExtDelete(p(r)),
        88..=92 => Step::SaveAs(p(r), r.below(2) == 0),
        93..=94 => Step::Close(r.below(3) as u8),
        95..=96 => Step::Quit(r.below(3) as u8),
        97 => Step::Crash,
        _ => Step::Answer(r.below(2) as u8),
    }
}

fn generate(seed: u64) -> (bool, Vec<Step>) {
    let mut r = Rng(seed);
    let participants = r.below(2) == 0;
    let n = 12 + r.below(9);
    let mut steps = Vec::new();
    for _ in 0..n {
        steps.push(intent(&mut r));
        // Completions interleave anywhere: none, some, or a burst.
        for _ in 0..r.below(4) {
            steps.push(match r.below(12) {
                0..=7 => Step::Io(r.below(3) as u8),
                8 => Step::FailIo(r.below(3) as u8),
                9..=10 => Step::Watch,
                _ => Step::Answer(r.below(2) as u8),
            });
        }
    }
    (participants, steps)
}

fn run(participants: bool, steps: &[Step], trace: bool) -> R {
    run_with(participants, steps, trace, Defect::None)
}

fn run_with(participants: bool, steps: &[Step], trace: bool, defect: Defect) -> R {
    let mut w = W::new(participants, trace);
    w.defect = defect;
    for s in steps {
        w.step(*s)?;
    }
    w.settle()
}

fn shrink(participants: bool, mut steps: Vec<Step>) -> (Vec<Step>, String) {
    let mut why = run(participants, &steps, false).unwrap_err();
    loop {
        let mut removed = false;
        let mut i = 0;
        while i < steps.len() {
            let mut t = steps.clone();
            t.remove(i);
            match run(participants, &t, false) {
                Err(e) => {
                    steps = t;
                    why = e;
                    removed = true;
                }
                Ok(()) => i += 1,
            }
        }
        if !removed {
            return (steps, why);
        }
    }
}

fn report(seed: u64) -> String {
    let (participants, steps) = generate(seed);
    let (small, why) = shrink(participants, steps.clone());
    let mut s = format!("lane model: case seed {seed:#x} violates {why}\n  save participants: {participants}\n  shrunk from {} to {} steps:\n", steps.len(), small.len());
    for st in &small {
        s.push_str(&format!("    - {}\n", words(st)));
    }
    s.push_str(&format!("  rerun: LANE_MODEL_ONE={seed:#x} cargo test -p ferrum --test lane_model -- --nocapture\n"));
    s
}

fn parse(v: &str) -> Option<u64> {
    match v.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => v.parse().ok(),
    }
}

#[test]
fn random_intents_and_completion_orders_keep_the_invariants() {
    if let Some(one) = std::env::var("LANE_MODEL_ONE").ok().and_then(|v| parse(&v)) {
        let (participants, steps) = generate(one);
        eprintln!("case {one:#x} (participants {participants}):");
        let r = run(participants, &steps, true);
        eprintln!("=> {r:?}");
        if r.is_err() {
            let (small, why) = shrink(participants, steps.clone());
            eprintln!("shrunk ({why}):");
            let mut w = W::new(participants, true);
            for s in &small {
                if w.step(*s).is_err() {
                    break;
                }
            }
            let _ = w.settle();
            panic!("{}", report(one));
        }
        return;
    }
    let cases: u64 = std::env::var("LANE_MODEL_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(200_000);
    let seed: u64 = std::env::var("LANE_MODEL_SEED").ok().and_then(|v| parse(&v)).unwrap_or(0x1A9E_0007);
    let mut intents = 0u64;
    for i in 0..cases {
        let s = seed.wrapping_mul(0x9E37_79B9).wrapping_add(i);
        let (participants, steps) = generate(s);
        intents += steps.len() as u64;
        if run(participants, &steps, false).is_err() {
            panic!("{}", report(s));
        }
    }
    eprintln!("lane model: {cases} cases, {intents} steps, base seed {seed:#x}: all invariants hold");
}

#[test]
fn scenarios_hold() {
    use Step::*;
    run(false, &[Type, Save, Io(0), RenameApp(1), ExtCreate(0), Io(0), Io(0), Io(0)], false).unwrap();
    // F1 (external): another program renames the file away during the save and creates a new one.
    run(false, &[Type, Save, Io(0), Io(0), ExtRename(0, 1), ExtCreate(0), Io(0), Io(0)], false).unwrap();
    run(true, &[Type, Revert, Save, Io(0), Io(0)], false).unwrap();
    run(false, &[Type, Save, Io(0), Type, Save, Io(0), Io(0), Io(0)], false).unwrap();
    run(false, &[Type, Save, Io(0), RenameApp(1), RenameApp(2), Io(0), Io(0), Io(0)], false).unwrap();
    run(false, &[Type, ExtWrite(0), Watch, ExtWrite(0), Watch, Save, ExtWrite(0), Watch, Io(0), Io(0), ExtWrite(0), Watch], false).unwrap();
}

/// The model has teeth: each defect of the tree before the lane, planted into the driver,
/// is found by the random run within a few thousand cases.
#[test]
fn planted_defects_are_caught() {
    for (defect, letters) in [
        (Defect::NoIdentityCheck, "(c)"),
        (Defect::ReloadOutsideLane, "(b)"),
        (Defect::SecondSaveDropped, "(e)"),
        (Defect::RenameDoesNotWait, "(c)"),
    ] {
        let mut found = None;
        for i in 0..50_000u64 {
            let (participants, steps) = generate(0xD3FE_C700 + i);
            if let Err(e) = run_with(participants, &steps, false, defect) {
                found = Some((i, e));
                break;
            }
        }
        let (i, e) = found.unwrap_or_else(|| panic!("{defect:?} was not caught in 50000 cases"));
        eprintln!("{defect:?}: caught at case {i}: {e}");
        assert!(e.starts_with('('), "{defect:?}: {e}");
        let _ = letters;
    }
}

/// The checks themselves report what they should.
#[test]
fn the_model_detects_a_planted_defect() {
    // A document "clean" although its file holds something else is reported as (a).
    let mut w = W::new(false, false);
    w.fs[0].as_mut().unwrap().text = 99;
    assert!(w.check(true).unwrap_err().starts_with("(a)"));
    // Unsaved text without recovery data is reported as (b).
    let mut w = W::new(false, false);
    w.step(Step::Type).unwrap();
    w.journal = None;
    assert!(w.check(false).unwrap_err().starts_with("(b)"));
    // An explicit save that never ran is reported as (e).
    let mut w = W::new(false, false);
    w.oblig.push((99, false));
    assert!(w.check(true).unwrap_err().starts_with("(e)"));
    // A leftover lane entry is reported as (f).
    let mut w = W::new(false, false);
    w.lane.queue.push_back((1, Req::Reload));
    assert!(w.check(true).unwrap_err().starts_with("(f)"));
}
