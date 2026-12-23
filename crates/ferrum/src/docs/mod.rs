//! Document store: one [`Document`] (buffer + syntax + language + disk state) per file,
//! shared by every editor view showing it. Loading and saving run on worker threads.
//!
//! **Remote documents** (a WSL window): the document's identity is its `HostPath::Remote`
//! (the server's canonical path, `Document::remote`); its buffer has NO local path, so no
//! code can reach the local file system with it. Loads, saves, stats and change
//! notifications go through [`RemoteBackend`] (`ferrum_remote::RemoteDocs` + a
//! `RemoteWatcher` of the open files) and come back as the same [`StoreEvent`]s a local
//! file produces; the bytes are decoded and recovered against leftover journals by the
//! same code as a local load ([`load_bytes`]). Saves are the two-phase save: the journal's
//! saved record is made durable between the server's prepare and commit. While the host is
//! disconnected, remote documents stay open and editable; loads / saves fail fast
//! ([`SaveFailure::NotConnected`]) and every open remote document is re-validated (stat,
//! then the normal external-change flow) once a backend is attached again.

pub mod bus;
pub mod diff;
pub mod effects;
pub mod lane;
pub mod syntax;

use crate::workbench::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_syntax::{Language, LanguageRegistry, ScopeId};
use ferrum_text::commands::EditConfig;
use ferrum_text::{Buffer, SaveError, SaveOptions, TextEdit, decode_bytes_with_report};
use crate::host::HostPath;
use ferrum_remote::RemotePath;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use ferrum_platform::vfs::Vfs;
use lane::{Lane, Phase, Pushed, Req, SaveReq, Token};
use syntax::SyntaxHandle;

pub type DocId = u32;

/// The (length, hash) of a save's durable saved record in the journal (its own slot).
pub type SavedRecord = (u64, u128);
/// A remote save of unknown outcome: state id, the bytes the server would have written, the
/// identity of the text, the journal's saved record of that save.
pub type UncertainSave = (u64, ferrum_text::WrittenBytes, Option<TextIdent>, Option<SavedRecord>);
/// What a remote save's gate recorded on the save thread (bytes prepared, text, saved record).
type RemoteWritten = Arc<Mutex<Option<(ferrum_text::WrittenBytes, TextIdent, Option<SavedRecord>)>>>;

/// Files above this size get no syntax highlighting (like VS Code's large file mode).
pub const LARGE_FILE_BYTES: usize = 16 * 1024 * 1024;
/// A file that changes while it is read is read again at most this often.
const LOAD_STABLE_TRIES: u32 = 3;
/// Files above this size are refused.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Failed re-reads in a row after which the user is told ([`StoreEvent::RereadFailed`]).
pub const REREAD_FAILURES_SHOWN: u32 = 3;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Ready,
    /// Could not be shown as text (binary, unreadable...). The message is displayed.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub mtime: Option<SystemTime>,
    pub len: u64,
    /// (device, inode) where known (local files on Unix): a file REPLACED by another with
    /// the same length and time is still another file.
    pub id: Option<(u64, u64)>,
}

impl DiskStamp {
    /// What a save's identity check compares against ([`ferrum_text::save::save_check`]).
    pub fn file_stamp(&self) -> ferrum_text::FileStamp {
        ferrum_text::FileStamp { id: self.id, len: self.len, mtime: self.mtime }
    }
}

/// Spans of one line: (start col, end col, scope), byte columns.
pub type LineSpans = Arc<[(u32, u32, ScopeId)]>;

#[derive(Default)]
pub struct HighlightCache {
    generation: u64,
    lines: HashMap<u32, LineSpans>,
    /// Lines longer than [`HL_LONG_LINE`]: the byte range (within the line) their cached
    /// spans cover — only that window was highlighted.
    windows: HashMap<u32, Range<usize>>,
}

/// A line longer than this is never highlighted whole on the UI thread: only a window
/// around what is shown ([`HL_WINDOW_MARGIN`] on each side), so a keystroke on a 10 MB
/// minified line costs what one screen of it costs.
pub const HL_LONG_LINE: usize = 64 * 1024;
/// Bytes highlighted beyond the shown part of a long line on each side (horizontal
/// scrolling reuses the window until it leaves it).
pub const HL_WINDOW_MARGIN: usize = 8 * 1024;

pub struct Document {
    pub id: DocId,
    pub buffer: Buffer,
    pub language: &'static Language,
    pub syntax: Option<SyntaxHandle>,
    /// The syntax handle was released while the document was not shown (its tree and
    /// thread freed, [`DocStore::park_syntax`]); painting the document brings it back.
    pub syntax_parked: bool,
    pub load: LoadState,
    /// Why the document is read-only, if it is.
    pub read_only: Option<String>,
    pub untitled: Option<u32>,
    pub disk: Option<DiskStamp>,
    /// A save of this state id is in flight.
    pub saving: Option<u64>,
    pub large: bool,
    pub hl: HighlightCache,
    /// What the document BELIEVES is on disk is `disk` — only ever the stamp of the file its
    /// buffer was loaded from or wrote (a load, an applied reload / revert, its own save's
    /// written handle). Observing that the file differs never changes `disk`: it sets this
    /// flag ("changed on disk", with unsaved changes in the buffer) and `disk_now`.
    pub conflict: bool,
    /// The stamp last OBSERVED on disk while it differs from `disk` (`None` with `conflict`:
    /// no file was found). What an "Overwrite" answer is bound to.
    pub disk_now: Option<DiskStamp>,
    /// Number of views showing this document.
    pub views: u32,
    pub edit_config: EditConfig,
    /// A virtual (non-file) document such as the diff view: its title. Virtual documents
    /// have no path, are never saved, and LSP / search / session / reopen-closed skip them.
    pub virtual_name: Option<String>,
    /// The file was deleted on disk while the document was open (the buffer is kept).
    pub deleted_on_disk: bool,
    /// Auto Save skipped this dirty document (why: read-only file, ...): shown once in the
    /// status bar, cleared by a save.
    pub autosave_skipped: Option<String>,
    /// Identity of the file's bytes as last loaded / saved (length + hash, encoding...):
    /// the base a crash-recovery journal is matched against.
    pub disk_ident: Option<ferrum_text::oplog::DiskIdentity>,
    /// A remote document: its canonical path on the window's remote host (the buffer then
    /// has no local path). See the module docs.
    pub remote: Option<RemotePath>,
    /// The remote server reported the file read-only (autosave skips it; a manual save
    /// asks to overwrite).
    pub disk_readonly: bool,
    /// A remote save whose outcome is unknown (the commit was sent, then the link timed out
    /// or broke): the state id and the identity of the bytes the server would have written.
    /// The next stat / reload that finds exactly these bytes on disk completes the save.
    /// The last element: the journal's durable saved record of that save (its own slot).
    pub save_uncertain: Option<UncertainSave>,
    /// The identity of the TEXT that a completed load / save / reload confirmed to be the
    /// file's contents (None: nothing confirmed — untitled, missing, rebound by Save As and
    /// not saved yet). "Clean" is a fact only while the buffer's text has this identity
    /// ([`DocStore::mark_clean`], `journal::store::Nothing::clean_document`).
    pub disk_text: Option<TextIdent>,
    /// Bumped by every rebind (rename / move / Save As, local or remote): a save result for
    /// an earlier generation is for another path (only possible when the store is rebound
    /// directly, outside the lane).
    pub path_gen: u64,
    /// View: Toggle Word Wrap (Alt+Z) for this file, over `editor.wordWrap` (VS Code keeps
    /// it per file for the session; never written to settings).
    pub wrap_override: Option<bool>,
    /// A collaboration guest's document (`crate::collab::docs`): the host's text, never
    /// journaled, saved or prompted for on the guest.
    pub collab: bool,
    /// A guest's document: its dirty dot, from the host's word (`DocState`).
    /// Never "unsaved work" of the guest: no prompt, no journal ([`Document::is_dirty`]
    /// stays false).
    pub collab_dirty: bool,
}

/// Length (UTF-8 bytes) and 128-bit hash of a document's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextIdent {
    pub len: u64,
    pub hash: u128,
}

impl TextIdent {
    /// O(n): hashes the whole text (never on the per-keystroke path).
    pub fn of(r: &ferrum_text::Rope) -> TextIdent {
        TextIdent { len: r.len_bytes() as u64, hash: ferrum_text::hash::hash_rope(r) }
    }
}

impl Document {
    /// The LOCAL path of a local file document (`None` for remote, untitled and virtual
    /// documents: code that touches the disk with it can only touch local files).
    pub fn path(&self) -> Option<&Path> {
        self.buffer.path()
    }

    /// The document's file on its host (local or remote).
    pub fn host_path(&self) -> Option<HostPath> {
        match &self.remote {
            Some(r) => Some(HostPath::Remote(r.clone())),
            None => self.path().map(|p| HostPath::Local(p.to_path_buf())),
        }
    }

    /// Backed by a file (local or remote): not untitled, not virtual.
    pub fn is_file(&self) -> bool {
        self.remote.is_some() || self.path().is_some()
    }

    pub fn is_remote(&self) -> bool {
        self.remote.is_some()
    }

    /// The tab's hover text (VS Code: the long title): the full path on the document's
    /// host (the Linux path in a WSL window, never `~`-abbreviated), the virtual name, or
    /// `Untitled-N`.
    pub fn tab_tooltip(&self) -> String {
        match self.host_path() {
            Some(p) => p.display(),
            None => self.title(),
        }
    }

    /// Tab title: file name, virtual name or `Untitled-N`.
    pub fn title(&self) -> String {
        if let Some(v) = &self.virtual_name {
            return v.clone();
        }
        if let Some(r) = &self.remote {
            return r.file_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_else(|| r.display().into_owned());
        }
        match (self.path(), self.untitled) {
            (Some(p), _) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string()),
            (None, Some(n)) => format!("Untitled-{n}"),
            _ => "Untitled".into(),
        }
    }

    /// Unsaved changes (virtual documents never have any: they are not files). An Untitled
    /// document has them exactly while it is not empty (VS Code: one typed into and emptied
    /// again is not dirty — no prompt, no recovery data, before or after a crash).
    pub fn is_dirty(&self) -> bool {
        self.load == LoadState::Ready
            && self.virtual_name.is_none()
            && !self.collab
            && if self.untitled.is_some() { !self.buffer.is_empty() } else { self.buffer.is_dirty() }
    }

    pub fn is_ready(&self) -> bool {
        self.load == LoadState::Ready
    }

    /// The tab's dirty dot: unsaved changes, or (a collaboration guest's document) the
    /// host's document is dirty.
    pub fn shows_dirty(&self) -> bool {
        self.is_dirty() || (self.collab && self.collab_dirty && self.is_ready())
    }

    /// A virtual (non-file) document (see [`Document::virtual_name`]).
    pub fn is_virtual(&self) -> bool {
        self.virtual_name.is_some()
    }

    /// Line comment token of the language.
    pub fn line_comment(&self) -> Option<&'static str> {
        self.language.line_comment
    }

    /// Generation of the highlight cache (changes when a new parse replaced the spans).
    pub fn hl_generation(&self) -> u64 {
        self.hl.generation
    }

    /// Cached lines that have at least one highlight span (tests).
    pub fn highlighted_lines(&self) -> usize {
        self.hl.lines.values().filter(|s| !s.is_empty()).count()
    }

    /// Cached highlight spans for `row`.
    pub fn line_spans(&self, row: u32) -> Option<&LineSpans> {
        self.hl.lines.get(&row)
    }

    /// Fill the highlight cache for `rows` (visible window) from the latest tree, if
    /// it matches the current text. Cheap when already cached.
    pub fn ensure_highlights(&mut self, rows: Range<u32>) {
        self.ensure_highlights_in(rows, &[]);
    }

    /// [`Document::ensure_highlights`]; `shown`: for lines longer than [`HL_LONG_LINE`], the
    /// byte range (within the line) the view shows. Such a line is highlighted only in a
    /// window around it ([`HL_WINDOW_MARGIN`]; a long line not listed: its start) — never
    /// whole on the UI thread (2–4 s per key on a 10 MB JSON line).
    pub fn ensure_highlights_in(&mut self, rows: Range<u32>, shown: &[(u32, Range<usize>)]) {
        let Some(syn) = &self.syntax else { return };
        let generation = syn.generation();
        if generation != self.hl.generation {
            // Only drop the cache once the new tree matches the current text;
            // until then keep painting the (shifted) old spans.
            if syn.parsed_version() == Some(self.buffer.version()) {
                self.hl.lines.clear();
                self.hl.windows.clear();
                self.hl.generation = generation;
            } else {
                return;
            }
        }
        if self.hl.lines.len() > 4000 {
            self.hl.lines.clear();
            self.hl.windows.clear();
        }
        let long = |b: &Buffer, r: u32| b.line_len(r) > HL_LONG_LINE;
        // Long lines: each its own window.
        for row in rows.clone().filter(|r| long(&self.buffer, *r)) {
            let len = self.buffer.line_len(row);
            let want = shown.iter().find(|(r, _)| *r == row).map_or(0..len.min(HL_LONG_LINE), |(_, w)| w.start.min(len)..w.end.min(len));
            if self.hl.lines.contains_key(&row) && self.hl.windows.get(&row).is_some_and(|w| w.start <= want.start && want.end <= w.end) {
                continue;
            }
            let ls = self.buffer.line_start(row);
            let a = self.buffer.clip_offset(ls + want.start.saturating_sub(HL_WINDOW_MARGIN));
            let b = self.buffer.clip_offset(ls + (want.end + HL_WINDOW_MARGIN).min(len));
            let Some(spans) = syn.highlights(a..b.max(a + 1), self.buffer.version()) else {
                return;
            };
            let v: Vec<(u32, u32, ScopeId)> = spans
                .into_iter()
                .filter_map(|s| {
                    let (x, y) = (s.range.start.max(a), s.range.end.min(b));
                    (y > x).then(|| ((x - ls) as u32, (y - ls) as u32, s.scope))
                })
                .collect();
            self.hl.lines.insert(row, v.into());
            self.hl.windows.insert(row, a - ls..b - ls);
        }
        let missing: Vec<u32> = rows.clone().filter(|r| !self.hl.lines.contains_key(r) && !long(&self.buffer, *r)).collect();
        // (The short lines between the first and last missing one, in one query; a long
        // line among them is cut out of it.)
        let mut groups: Vec<(u32, u32)> = Vec::new();
        for &r in &missing {
            match groups.last_mut() {
                Some(g) if (g.1 + 1..r).all(|x| !long(&self.buffer, x)) => g.1 = r,
                _ => groups.push((r, r)),
            }
        }
        for (first, last) in groups {
            self.highlight_rows(first, last, &missing);
        }
    }

    /// Highlight the (short) lines `first..=last` in one query; `missing` are cached.
    fn highlight_rows(&mut self, first: u32, last: u32, missing: &[u32]) {
        let Some(syn) = &self.syntax else { return };
        let start = self.buffer.line_start(first);
        let end = self.buffer.line_end(last);
        let Some(spans) = syn.highlights(start..end.max(start + 1), self.buffer.version()) else {
            return;
        };
        let missing: Vec<u32> = missing.iter().copied().filter(|r| (first..=last).contains(r)).collect();
        let mut per_line: HashMap<u32, Vec<(u32, u32, ScopeId)>> = HashMap::new();
        for s in spans {
            let mut r = s.range.clone();
            while r.start < r.end {
                let row = self.buffer.row_of(r.start);
                let ls = self.buffer.line_start(row);
                let le = self.buffer.line_end(row);
                let seg_end = r.end.min(le);
                if seg_end > r.start {
                    per_line.entry(row).or_default().push((
                        (r.start - ls) as u32,
                        (seg_end - ls) as u32,
                        s.scope,
                    ));
                }
                if r.end <= le {
                    break;
                }
                r.start = le + 1;
            }
        }
        for row in missing {
            let v = per_line.remove(&row).unwrap_or_default();
            self.hl.lines.insert(row, v.into());
        }
    }

    /// Shift cached highlight rows through edits (keeps colors while reparsing).
    fn shift_highlights(&mut self, edits: &[TextEdit]) {
        if self.hl.lines.is_empty() {
            return;
        }
        for e in edits {
            let first = e.start_point.row;
            let old_last = e.old_end_point.row;
            let delta = e.new_end_point.row as i64 - old_last as i64;
            let keep = |row: u32| -> Option<u32> {
                if row < first || (row == first && delta == 0) {
                    // (Same line edited: keep (slightly stale) spans until the reparse.)
                    Some(row)
                } else if row > old_last {
                    Some((row as i64 + delta) as u32)
                } else {
                    None
                }
            };
            let old = std::mem::take(&mut self.hl.lines);
            for (row, spans) in old {
                if let Some(r) = keep(row) {
                    self.hl.lines.insert(r, spans);
                }
            }
            let old = std::mem::take(&mut self.hl.windows);
            for (row, w) in old {
                if let Some(r) = keep(row) {
                    self.hl.windows.insert(r, w);
                }
            }
        }
    }
}

struct Loaded {
    buffer: Buffer,
    /// None: the file does not exist (only loaded to recover its journal).
    stamp: Option<DiskStamp>,
    ident: Option<ferrum_text::oplog::DiskIdentity>,
    /// Leftover crash-recovery journals of the file, recovered on this thread.
    restored: Option<Box<crate::journal::restore::Restored>>,
    /// Remote loads: the server's canonical path and read-only flag.
    canonical: Option<RemotePath>,
    readonly: bool,
    /// The file has recovery data but cannot be reached (why): not opened, data untouched.
    unreachable: Option<String>,
    /// The identity of the file's decoded text (computed on the loader thread).
    text: Option<TextIdent>,
}

enum LoadMsg {
    Open(DocId, Result<Loaded, String>),
    /// A re-read; the token of the lane operation it belongs to (an answer for an operation
    /// that was cancelled is dropped).
    Reload(DocId, Token, Result<Loaded, String>),
    /// A remote document whose file does not exist yet: ready (and empty) now.
    NewRemote(DocId),
}

/// Result of a background save.
#[derive(Debug)]
pub struct SaveDone {
    pub doc: DocId,
    pub state_id: u64,
    pub result: Result<DiskStamp, SaveFailure>,
    pub allowed_lossy: bool,
    /// Identity of the bytes written.
    pub written: Option<ferrum_text::oplog::DiskIdentity>,
    /// Identity of the text saved (computed on the saving thread).
    pub text: Option<TextIdent>,
    /// The document's path generation when the save started, and the file it wrote: a
    /// completion for another generation is never "clean".
    pub path_gen: u64,
    pub target: Option<HostPath>,
    /// The lane operation this write belongs to.
    pub token: Token,
    /// The journal's saved record of THIS save, once durable (length, hash): its own slot.
    pub recorded: Option<(u64, u128)>,
    /// A failed write IN PLACE left the file with (part of) this save's bytes: its stamp.
    pub partial: Option<DiskStamp>,
}

/// Why a save failed (the first two can be retried with an override).
#[derive(Clone, Debug, PartialEq)]
pub enum SaveFailure {
    ReadOnly,
    Lossy,
    Other(String),
    /// A remote document while its host is not connected (`label`: `WSL: Ubuntu`).
    NotConnected(String),
    /// A remote save that did not complete: the link timed out or broke. `maybe_written`:
    /// the commit had been sent (the file may hold the new text; the next stat decides).
    RemoteIncomplete { why: String, maybe_written: bool },
    /// The file is not the one the save was prepared for (changed on disk, replaced, renamed
    /// away, appeared where none was): it was NOT touched and nothing was left behind.
    /// `written`: found after the save's bytes had been written to its temp file (the file
    /// changed WHILE the save ran), not before anything was written.
    /// `found`: what the save found at the path instead (`None`: no file).
    Changed { written: bool, found: Option<DiskStamp> },
    /// The user cancelled the save before its point of no return: nothing was written to
    /// the file (never reported: the cancel already told the user).
    Cancelled,
}

impl SaveFailure {
    fn from_err(e: &anyhow::Error) -> SaveFailure {
        match e.downcast_ref::<SaveError>() {
            Some(SaveError::ReadOnly { .. }) => SaveFailure::ReadOnly,
            Some(SaveError::LossyEncoding { .. }) => SaveFailure::Lossy,
            Some(SaveError::Changed { written, found, .. }) => SaveFailure::Changed { written: *written, found: found.map(stamp_from) },
            Some(SaveError::Aborted { .. }) => SaveFailure::Cancelled,
            _ => SaveFailure::Other(format!("{e:#}")),
        }
    }
}

/// Loader / saver results for the workbench after `poll` (the document lifecycle events
/// subscribers see are [`bus::DocEvent`]).
// Windows' larger std types push `Buffer` over clippy's threshold; events are few and
// short-lived, so boxing would only add an allocation.
#[cfg_attr(windows, allow(clippy::large_enum_variant))]
pub enum StoreEvent {
    Loaded(DocId),
    LoadFailed(DocId, String),
    /// A save landed and the file holds the saved text. `recorded`: the journal's durable
    /// saved record of this save (its own slot), the proof its recovery data may go.
    Saved { doc: DocId, recorded: Option<(u64, u128)> },
    SaveFailed(DocId, SaveFailure),
    /// A save reached the head of the document's lane: the workbench prepares it NOW (skip
    /// rules, participants, conflict prompt, Save As rebind, journal hook) and starts the
    /// write ([`DocStore::start_write`]) or ends the operation ([`DocStore::finish_op`]).
    PrepareSave { doc: DocId, token: Token, req: Box<SaveReq> },
    /// A rename / move reached the head of the document's lane (everything before it is
    /// done): the workbench's move book may rename the file on disk now.
    MoveReady { doc: DocId, ticket: u64 },
    /// "Revert File" reached the head of the lane after a save had made the document clean:
    /// nothing to revert (its press is forgotten).
    RevertSkipped(DocId),
    /// Changed on disk while the buffer had no unsaved changes, or the reload "Revert File"
    /// asked for (`revert`); `new` is the disk text. The workbench applies it through the
    /// edit path and marks the document clean once its text is the disk text.
    Reloaded {
        doc: DocId,
        new: Box<Buffer>,
        ident: Option<ferrum_text::oplog::DiskIdentity>,
        revert: bool,
        /// The buffer version the read is for: the workbench applies it only while the
        /// document still has it.
        at: u64,
        /// The stamp of the handle `new` was read through: what the document believes is on
        /// disk once (and only when) `new` is its text.
        stamp: Option<DiskStamp>,
    },
    /// The "changed on disk" state of a document ended without its text being replaced (the
    /// file is again the one the document believes).
    ConflictCleared(DocId),
    /// "Revert File" was not applied: the document was edited while the file was being
    /// read. Its text and recovery data are kept; the user is told once.
    RevertStale(DocId),
    /// A save completed for a path the document is no longer bound to (renamed / moved /
    /// rebound while it was being written): `saved_to` holds the saved text; the
    /// document stays dirty with its journal.
    SavedElsewhere { doc: DocId, saved_to: Option<HostPath> },
    /// "Revert File" could not read the file (why): nothing changed, the document keeps
    /// its unsaved changes (and stays dirty).
    RevertFailed(DocId, String),
    /// The re-read after an external change failed [`REREAD_FAILURES_SHOWN`] times in a row:
    /// the editor may not show the file's current contents (the workbench says so, with
    /// Retry). The state ends when a read lands ([`DocStore::reread_failure`]).
    RereadFailed(DocId, String),
    /// The document's "could not re-read" mark ([`DocStore::reread_failure`]) came or went
    /// (shown at the FIRST failed re-read; its tab says so).
    RereadMark(DocId),
    ExternalConflict(DocId),
    /// Loaded, but invalid bytes were replaced with U+FFFD.
    LoadedLossy(DocId),
    /// Leftover crash-recovery journals were found when the file was opened (after
    /// `Loaded`; the document's buffer is already the restored one when they applied).
    Recovered { doc: DocId, info: Box<crate::journal::restore::Restored> },
    /// A remote document turned out to be another path's file (its canonical path is
    /// already open as `existing`): the workbench shows `existing` instead and drops `doc`.
    Duplicate { doc: DocId, existing: DocId },
    /// A remote document was rebound to its canonical path (`old` was a symlinked or
    /// non-canonical spelling).
    Rebound { doc: DocId, old: RemotePath },
    /// The remote file behind an open document is gone (stat after a watcher event or a
    /// reconnect): the buffer stays, marked deleted.
    RemoteDeleted(DocId),
    /// A collaboration guest's document received the host's edits (already applied to the
    /// buffer): views, syntax and the other observers follow, as for an edit by a tool.
    CollabEdited { doc: DocId, edits: Vec<TextEdit> },
    /// A collaboration guest's document was resynchronised: the host's fresh
    /// snapshot replaced the text that was `old` (its length in bytes, its end point and
    /// LSP end); `lost` local changes were not applied; `undo_reset`: it had undo history.
    CollabReloaded { doc: DocId, old: (usize, ferrum_text::Point, (u32, u32)), lost: usize, undo_reset: bool },
    /// What a collaboration guest is told about one of its documents (a failed save).
    CollabMessage { doc: DocId, text: String },
    /// A collaboration guest's document loads from the host: the percentage received
    /// (`None`: done).
    CollabProgress { doc: DocId, percent: Option<u8> },
    /// Another participant's presence reached a collaboration guest, after the
    /// edits that came before it; `doc`: the local document it is about (0: none).
    CollabPresence { doc: DocId, participant: u8, presence: ferrum_remote::msg_types::PresenceW },
}

impl StoreEvent {
    /// The document the event is about.
    pub fn doc(&self) -> DocId {
        match self {
            StoreEvent::Loaded(d)
            | StoreEvent::LoadFailed(d, _)
            | StoreEvent::SaveFailed(d, _)
            | StoreEvent::RevertSkipped(d)
            | StoreEvent::RevertStale(d)
            | StoreEvent::RevertFailed(d, _)
            | StoreEvent::RereadFailed(d, _)
            | StoreEvent::RereadMark(d)
            | StoreEvent::ExternalConflict(d)
            | StoreEvent::LoadedLossy(d)
            | StoreEvent::RemoteDeleted(d)
            | StoreEvent::ConflictCleared(d) => *d,
            StoreEvent::Saved { doc, .. }
            | StoreEvent::PrepareSave { doc, .. }
            | StoreEvent::MoveReady { doc, .. }
            | StoreEvent::Reloaded { doc, .. }
            | StoreEvent::SavedElsewhere { doc, .. }
            | StoreEvent::Recovered { doc, .. }
            | StoreEvent::Duplicate { doc, .. }
            | StoreEvent::Rebound { doc, .. }
            | StoreEvent::CollabEdited { doc, .. }
            | StoreEvent::CollabReloaded { doc, .. }
            | StoreEvent::CollabMessage { doc, .. }
            | StoreEvent::CollabProgress { doc, .. }
            | StoreEvent::CollabPresence { doc, .. } => *doc,
        }
    }
}

/// What the remote backend is doing for a request id.
enum RemoteOp {
    /// `reload`: the lane operation of a re-read (`None`: the first load).
    Load { doc: DocId, reload: Option<Token> },
    /// An LSP resource operation (result kept for `take_remote_resource_result`).
    Resource,
    Save {
        doc: DocId,
        state_id: u64,
        allowed_lossy: bool,
        written: RemoteWritten,
        token: Token,
        encoding: ferrum_text::Encoding,
        line_ending: ferrum_text::LineEnding,
        /// The server's prepared identity was not the text sent (the save was aborted).
        mismatch: Arc<std::sync::atomic::AtomicBool>,
        /// The document's path generation at the start, and the file written.
        path_gen: u64,
        path: RemotePath,
    },
    Stat { doc: DocId, why: StatWhy },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatWhy {
    /// After a reconnect: unchanged -> nothing; changed -> reload; gone -> deleted.
    Revalidate,
    /// After our own save (a write by someone else may have been ignored meanwhile).
    AfterSave,
    /// The watcher reported the file removed (a rename-over save shows as removed too).
    Removed,
}

/// The documents service of the connected remote host (one per connection generation).
pub struct RemoteBackend {
    pub generation: u64,
    docs: ferrum_remote::RemoteDocs,
    watcher: ferrum_remote::RemoteWatcher,
    ops: HashMap<u64, RemoteOp>,
    /// The server has the two-phase save and the document identity (protocol 3).
    pub capable: bool,
}

/// Who the remote host is, for journal keys and messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteIdent {
    /// `wsl+Ubuntu` / `test+name`.
    pub prefix: String,
    /// `WSL: Ubuntu`.
    pub label: String,
}

impl RemoteIdent {
    /// `wsl+Ubuntu:/home/me/x.rs` (the encoding of `ferrum_remote::path::remote_key`).
    pub fn key_of(&self, p: &RemotePath) -> String {
        let k = ferrum_remote::path::remote_key("x", p);
        format!("{}:{}", self.prefix, k.split_once(':').map(|x| x.1).unwrap_or(""))
    }
}

/// Are `w` (what a remote server prepared) exactly the bytes `snap` encodes to (BOM, line
/// endings, encoding — the local save's own encoder)? One encoding pass on the save thread.
pub fn prepared_matches(snap: &ferrum_text::SaveSnapshot, w: &ferrum_text::WrittenBytes) -> bool {
    let mut h = ferrum_text::hash::Hasher128::new();
    snap.write_to(&mut h).is_ok() && h.len() == w.len && h.finish() == w.hash
}

/// Server refusal messages that mean "the remote file does not exist".
fn remote_missing(code: u16) -> bool {
    code == ferrum_remote::code::NOT_FOUND
}

pub struct DocStore {
    /// Per-document tree-sitter (`ferrum-syntax`, one thread and a full parse each). Off in
    /// Agent Mode: the language is recorded, no parse is spawned.
    syntax_enabled: bool,
    docs: HashMap<DocId, Document>,
    by_path: HashMap<PathBuf, DocId>,
    by_virtual: HashMap<String, DocId>,
    next_id: DocId,
    next_untitled: u32,
    load_tx: Sender<LoadMsg>,
    load_rx: Receiver<LoadMsg>,
    save_tx: Sender<SaveDone>,
    save_rx: Receiver<SaveDone>,
    waker: Waker,
    /// The effects seam: file system and worker threads ([`effects`]).
    fx: Arc<dyn effects::Effects>,
    pub registry: LanguageRegistry,
    pub tab_width: u32,
    /// Pending reload contents for conflicted docs (applied if the user chooses Reload).
    pending_reload: HashMap<DocId, Buffer>,
    pending_ident: HashMap<DocId, Option<ferrum_text::oplog::DiskIdentity>>,
    in_flight: usize,
    /// Where leftover crash-recovery journals are looked for when a file is opened (None:
    /// journaling disabled).
    pub journal_root: Option<PathBuf>,
    /// Remote documents by canonical (or, until the server answered, lexically normalized)
    /// path.
    by_remote: HashMap<RemotePath, DocId>,
    /// The connected remote host's documents service (`None` locally and while
    /// disconnected).
    remote: Option<RemoteBackend>,
    /// The window's remote host (kept while disconnected: journal keys, messages).
    pub remote_ident: Option<RemoteIdent>,
    /// A collaboration guest window's documents (`crate::collab::docs`), instead of
    /// [`RemoteBackend`].
    pub collab: Option<crate::collab::docs::CollabBackend>,
    /// Remote documents whose load failed because the link was down: loaded again when a
    /// backend is attached.
    retry_load: HashSet<DocId>,
    /// Remote documents with their first load still running: a leftover journal is looked
    /// for once the bytes arrive.
    first_load: HashSet<DocId>,
    /// Finished remote resource operations (by request id).
    resource_results: HashMap<u64, Result<ferrum_remote::ResourceApplied, String>>,
    /// The documents' operation lanes ([`lane`]): an entry exists only while an operation
    /// is running or queued.
    lanes: HashMap<DocId, Lane>,
    /// Reverts that failed without a load answer (not connected): reported by the next poll.
    revert_failed: Vec<(DocId, String)>,
    /// Re-reads after an external change that FAILED (consecutive failures, the last error):
    /// owed — retried at the next relevant event ([`DocStore::retry_reread`]: a watcher event
    /// for the file, the window regaining focus, a save or revert of the document; never a
    /// timer). Cleared by any read that lands.
    reread_failed: HashMap<DocId, (u32, String)>,
    /// Events produced when an operation started outside `poll` (a request on an idle lane):
    /// handed out by the next [`DocStore::pump`] / [`DocStore::poll`].
    deferred: Vec<StoreEvent>,
    next_token: u64,
    /// Remote keys as this window spells them -> the key an existing journal was written
    /// under (another case of the distribution name): journals are found by lookup.
    pub remote_key_alias: HashMap<String, String>,
    /// The commit gate of each local write in flight (its lane operation): cancelling a
    /// write goes through it — see [`DocStore::cancel_lane`].
    write_gates: HashMap<DocId, (Token, Arc<std::sync::atomic::AtomicU8>)>,
}

/// States of a write's commit gate: the worker moves it from OPEN to COMMITTED right before
/// the new bytes become the file (its point of no return); a cancel moves it from OPEN to
/// CANCELLED — whoever is first wins.
const GATE_OPEN: u8 = 0;
const GATE_COMMITTED: u8 = 1;
const GATE_CANCELLED: u8 = 2;

/// Normalize a path for identity: canonical if it exists, else its canonical parent
/// joined with the file name (so a file created later keeps the same identity), else
/// absolute. One path <=> one document relies on every lookup going through this.
pub fn normalize_path(p: &Path) -> PathBuf {
    // `paths::canonicalize`: Windows drops the `\\?\` prefix so keys match user spellings.
    if let Ok(c) = ferrum_platform::paths::canonicalize(p) {
        return c;
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(p)).unwrap_or_else(|_| p.to_path_buf())
    };
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(cp) = ferrum_platform::paths::canonicalize(parent)
    {
        return cp.join(name);
    }
    abs
}

fn stamp_of(meta: &ferrum_platform::vfs::Meta) -> DiskStamp {
    DiskStamp { mtime: meta.mtime, len: meta.len, id: meta.id }
}

fn stamp_from(s: ferrum_text::FileStamp) -> DiskStamp {
    DiskStamp { mtime: s.mtime, len: s.len, id: s.id }
}

/// Is there (certainly) no file at `p`?
fn missing(fs: &dyn Vfs, p: &Path) -> bool {
    matches!(fs.symlink_metadata(p), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// Do two local paths name the same file now (a case-only rename on a case-insensitive
/// file system)?
fn same_file_on_disk(fs: &dyn Vfs, a: &Path, b: &Path) -> bool {
    // Windows: a stat by path carries no file identity; it is read through a handle.
    #[cfg(windows)]
    if let (Ok(x), Ok(y)) = (ferrum_platform::fsid::path_id(a), ferrum_platform::fsid::path_id(b)) {
        return x == y;
    }
    matches!((fs.metadata(a).map(|m| m.id), fs.metadata(b).map(|m| m.id)), (Ok(Some(x)), Ok(Some(y))) if x == y)
}

/// The journal directory of `path` under `root`, if it exists (one stat).
pub fn journal_dir(root: Option<&Path>, path: &Path) -> Option<PathBuf> {
    let d = root?.join(crate::journal::dir_key_for_path(path));
    std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()).then_some(d)
}

/// The journal directory of the remote file with key `key` (`wsl+Ubuntu:/home/..`), if it
/// exists (one local stat: journals are client-side).
pub fn journal_dir_remote(root: Option<&Path>, key: &str) -> Option<PathBuf> {
    let d = root?.join(crate::journal::dir_key_for_remote(key));
    std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()).then_some(d)
}

/// Decode a file's bytes like the local loader (binary refusal, identity = raw length +
/// `hash128`, BOM / encoding / line-ending detection) and recover leftover journals of
/// `jdir` against them. `path`: the buffer's local path (`None` for a remote document).
/// `ident`: the identity the server computed (remote); checked against the bytes.
fn load_bytes(bytes: Vec<u8>, path: Option<&Path>, jdir: Option<PathBuf>, ident: Option<(u64, u128)>) -> Result<(Buffer, ferrum_text::oplog::DiskIdentity, Option<Box<crate::journal::restore::Restored>>), String> {
    let head = &bytes[..bytes.len().min(8000)];
    let utf16 = head.starts_with(&[0xff, 0xfe]) || head.starts_with(&[0xfe, 0xff]);
    if !utf16 && head.contains(&0) {
        return Err("The file is not displayed in the text editor because it is either binary or uses an unsupported text encoding.".into());
    }
    let (len, hash) = (bytes.len() as u64, ferrum_text::hash::hash128(&bytes));
    if ident.is_some_and(|i| i != (len, hash)) {
        return Err("The file cannot be opened: the bytes received differ from the file on the server.".into());
    }
    let raw = jdir.as_ref().map(|_| bytes.clone());
    let (loaded, report) = decode_bytes_with_report(bytes);
    let ident = ferrum_text::oplog::DiskIdentity::from_parts(len, hash, loaded.encoding, loaded.line_ending, loaded.lossy, report.mixed_line_endings);
    let mut buffer = Buffer::from_loaded_with_report(loaded.clone(), report);
    buffer.set_path(path.map(Path::to_path_buf));
    let restored = match (jdir, raw) {
        (Some(d), Some(raw)) => {
            let p = path.map(Path::to_path_buf);
            crate::journal::restore::recover_dir(&d, Some(&raw), crate::journal::READ_CAP, move || {
                let mut b = Buffer::from_loaded_with_report(loaded, report);
                b.set_path(p);
                b
            })
        }
        _ => None,
    };
    Ok((buffer, ident, restored.map(Box::new)))
}

/// A missing file with leftover journals: recover them with no disk text.
fn load_journal_only(jdir: &Path, path: Option<&Path>) -> Loaded {
    let mut base = Buffer::new();
    base.set_path(path.map(Path::to_path_buf));
    let restored = crate::journal::restore::recover_dir(jdir, None, crate::journal::READ_CAP, || base);
    let mut buffer = Buffer::new();
    buffer.set_path(path.map(Path::to_path_buf));
    Loaded { buffer, stamp: None, ident: None, restored: restored.map(Box::new), canonical: None, readonly: false, unreachable: None, text: None }
}

/// Background loader: kind / size checked before reading (`safe_read`: regular files only,
/// opened non-blocking, at most `MAX_FILE_BYTES` read even from files that report size 0).
/// With `journal`: the file's leftover crash-recovery journals are recovered against the
/// bytes just read (on this thread).
fn load_file(fx: &dyn effects::Effects, path: &Path, journal: Option<&Path>) -> Result<Loaded, String> {
    use effects::ReadFail;
    let jdir = journal_dir(journal, path);
    if let Some(d) = &jdir {
        // Unreachable is not deleted is not changed: each is recovered (or not) differently.
        match crate::journal::restore_reach_on(fx.fs(), path) {
            crate::journal::Reach::Present => {}
            crate::journal::Reach::Missing => {
                // Only the journal remains (the file was deleted / renamed, or never written).
                let mut base = Buffer::new();
                base.set_path(Some(path.to_path_buf()));
                let restored = crate::journal::restore::recover_dir(d, None, crate::journal::READ_CAP, || base);
                let mut buffer = Buffer::new();
                buffer.set_path(Some(path.to_path_buf()));
                return Ok(Loaded { buffer, stamp: None, ident: None, restored: restored.map(Box::new), unreachable: None, canonical: None, readonly: false, text: None });
            }
            crate::journal::Reach::Unreachable(why) => {
                // Folder not mounted, permission denied...: the journals are left exactly as
                // they are and looked at again when the file can be reached.
                let mut buffer = Buffer::new();
                buffer.set_path(Some(path.to_path_buf()));
                let r = crate::journal::restore::Restored::unreachable(path, why.clone());
                return Ok(Loaded { buffer, stamp: None, ident: None, restored: Some(Box::new(r)), unreachable: Some(why), canonical: None, readonly: false, text: None });
            }
        }
    }
    // The stamp comes from the handle the bytes were read through, taken before AND
    // after the read: a file changed while it was read is read again (bounded), so a
    // document is never "clean" with text older than its stamp says. After the bound the
    // stamp from before the read is kept (a later save then sees a change: conflict prompt).
    let mut tries = 0;
    let (bytes, meta) = loop {
        tries += 1;
        match fx.read_doc(path, MAX_FILE_BYTES) {
            Ok((b, before, after)) if stamp_of(&before) == stamp_of(&after) || tries >= LOAD_STABLE_TRIES => break (b, before),
            Ok(_) => continue,
            Err(ReadFail::TooLarge(len)) => {
                return Err(format!("The file is too large to open ({} MB).", len / (1024 * 1024)));
            }
            Err(ReadFail::NotFound) => return Err("The file cannot be opened: file not found.".into()),
            Err(ReadFail::Other(e)) => return Err(format!("The file cannot be opened: {e}.")),
        }
    };
    // No journal at this LOCAL path: one whose local file moved here (same bytes) is restored
    // here (the index holds local leftovers only, never a remote journal's base).
    let jdir = match jdir {
        Some(d) => Some(d),
        None if crate::journal::moved_len_indexed(bytes.len() as u64) => crate::journal::moved_match(journal, path, bytes.len() as u64, ferrum_text::hash::hash128(&bytes)),
        None => None,
    };
    let (buffer, ident, restored) = load_bytes(bytes, Some(path), jdir, None)?;
    let text = Some(TextIdent::of(buffer.rope()));
    Ok(Loaded { buffer, stamp: Some(stamp_of(&meta)), ident: Some(ident), restored, canonical: None, readonly: false, unreachable: None, text })
}

fn stamp_from_remote(s: ferrum_remote::DiskStamp) -> DiskStamp {
    DiskStamp { mtime: s.mtime, len: s.len, id: s.id }
}

fn edit_config(lang: &Language) -> EditConfig {
    let mut cfg = EditConfig::default();
    if !lang.auto_close.is_empty() {
        cfg.pairs = lang
            .auto_close
            .iter()
            .filter(|p| p.open != p.close)
            .map(|p| (p.open, p.close))
            .collect();
        cfg.quotes = lang
            .auto_close
            .iter()
            .filter(|p| p.open == p.close)
            .map(|p| p.open)
            .collect();
    }
    cfg
}

impl DocStore {
    pub fn new(waker: Waker) -> DocStore {
        DocStore::with_effects(waker, effects::os())
    }

    /// A store on the given effects (file system, worker threads): [`effects::os`] in
    /// production, [`effects::Sim`] in the model test.
    pub fn with_effects(waker: Waker, fx: Arc<dyn effects::Effects>) -> DocStore {
        let (load_tx, load_rx) = unbounded();
        let (save_tx, save_rx) = unbounded();
        DocStore {
            syntax_enabled: true,
            docs: HashMap::new(),
            by_path: HashMap::new(),
            by_virtual: HashMap::new(),
            next_id: 1,
            next_untitled: 1,
            load_tx,
            load_rx,
            save_tx,
            save_rx,
            waker,
            fx,
            registry: LanguageRegistry::builtin(),
            tab_width: 4,
            pending_reload: HashMap::new(),
            pending_ident: HashMap::new(),
            in_flight: 0,
            journal_root: None,
            by_remote: HashMap::new(),
            remote: None,
            remote_ident: None,
            collab: None,
            retry_load: HashSet::new(),
            first_load: HashSet::new(),
            resource_results: HashMap::new(),
            lanes: HashMap::new(),
            revert_failed: Vec::new(),
            reread_failed: HashMap::new(),
            deferred: Vec::new(),
            next_token: 0,
            remote_key_alias: HashMap::new(),
            write_gates: HashMap::new(),
        }
    }

    /// The effects this store runs on (the workbench's file operations use the same).
    pub fn effects(&self) -> &Arc<dyn effects::Effects> {
        &self.fx
    }

    /// The file system documents live on.
    pub fn fs(&self) -> &dyn Vfs {
        self.fx.fs()
    }

    pub fn get(&self, id: DocId) -> Option<&Document> {
        self.docs.get(&id)
    }
    pub fn get_mut(&mut self, id: DocId) -> Option<&mut Document> {
        self.docs.get_mut(&id)
    }
    pub fn iter(&self) -> impl Iterator<Item = &Document> {
        self.docs.values()
    }
    pub fn ids(&self) -> Vec<DocId> {
        let mut v: Vec<DocId> = self.docs.keys().copied().collect();
        v.sort_unstable();
        v
    }
    pub fn by_path(&self, p: &Path) -> Option<DocId> {
        self.by_path.get(&normalize_path(p)).copied()
    }
    /// The open remote document of `p` (canonical or lexically normalized spelling).
    pub fn by_remote(&self, p: &RemotePath) -> Option<DocId> {
        self.by_remote.get(p).or_else(|| self.by_remote.get(&crate::host::path::normalize_remote(p))).copied()
    }
    /// The open document of a host path.
    pub fn by_host_path(&self, p: &HostPath) -> Option<DocId> {
        match p {
            HostPath::Local(l) => self.by_path(l),
            HostPath::Remote(r) => self.by_remote(r),
        }
    }
    /// Background loads / saves in flight.
    pub fn busy(&self) -> bool {
        self.in_flight > 0
    }

    fn new_doc(&mut self, buffer: Buffer, load: LoadState) -> DocId {
        let id = self.next_id;
        self.next_id += 1;
        let language = self.registry.plain_text();
        self.docs.insert(
            id,
            Document {
                id,
                buffer,
                language,
                syntax: None,
                syntax_parked: false,
                load,
                read_only: None,
                untitled: None,
                disk: None,
                saving: None,
                large: false,
                hl: HighlightCache::default(),
                conflict: false,
                disk_now: None,
                views: 0,
                edit_config: EditConfig::default(),
                virtual_name: None,
                deleted_on_disk: false,
                autosave_skipped: None,
                disk_ident: None,
                remote: None,
                disk_readonly: false,
                save_uncertain: None,
                disk_text: None,
                path_gen: 0,
                wrap_override: None,
                collab: false,
                collab_dirty: false,
            },
        );
        id
    }

    /// A new empty untitled document.
    pub fn new_untitled(&mut self) -> DocId {
        let mut b = Buffer::new();
        b.tab_width = self.tab_width;
        let id = self.new_doc(b, LoadState::Ready);
        let n = self.next_untitled;
        self.next_untitled += 1;
        if let Some(d) = self.docs.get_mut(&id) {
            d.untitled = Some(n);
        }
        id
    }

    /// A new empty untitled document numbered `n` when no open document has that number
    /// (a restored `Untitled-N` keeps its name), else the next free number.
    pub fn new_untitled_numbered(&mut self, n: u32) -> DocId {
        if n == 0 || self.docs.values().any(|d| d.untitled == Some(n)) {
            return self.new_untitled();
        }
        let mut b = Buffer::new();
        b.tab_width = self.tab_width;
        let id = self.new_doc(b, LoadState::Ready);
        self.next_untitled = self.next_untitled.max(n.saturating_add(1));
        if let Some(d) = self.docs.get_mut(&id) {
            d.untitled = Some(n);
        }
        id
    }

    /// Open (or find) the document for `path`. Loading happens on a worker thread;
    /// a missing file opens as an empty document that will be created on save.
    pub fn open(&mut self, path: &Path) -> DocId {
        let path = normalize_path(path);
        if let Some(&id) = self.by_path.get(&path) {
            return id;
        }
        let mut b = Buffer::new();
        b.set_path(Some(path.clone()));
        b.tab_width = self.tab_width;
        // A missing file is loaded anyway when crash-recovery data for it remains.
        let exists = self.fx.fs().symlink_metadata(&path).is_ok() || journal_dir(self.journal_root.as_deref(), &path).is_some();
        let id = self.new_doc(b, if exists { LoadState::Loading } else { LoadState::Ready });
        self.by_path.insert(path.clone(), id);
        if exists {
            self.queue_load(id);
        } else {
            self.detect_language(id);
        }
        id
    }

    /// Open (or find) the virtual document identified by `key` (e.g. `diff:<path>`),
    /// titled `title`. It is ready, read-only, has no path and is never saved.
    pub fn open_virtual(&mut self, key: &str, title: &str, read_only: &str) -> DocId {
        if let Some(&id) = self.by_virtual.get(key)
            && self.docs.contains_key(&id)
        {
            return id;
        }
        let mut b = Buffer::new();
        b.tab_width = self.tab_width;
        let id = self.new_doc(b, LoadState::Ready);
        if let Some(d) = self.docs.get_mut(&id) {
            d.virtual_name = Some(title.to_string());
            d.read_only = Some(read_only.to_string());
        }
        self.by_virtual.insert(key.to_string(), id);
        id
    }

    /// Bind document `id` to `new` (rename / move / Save As). Returns the old path.
    /// The caller makes sure no other document is bound to `new`.
    pub fn rebind(&mut self, id: DocId, new: &Path) -> Option<PathBuf> {
        let new = normalize_path(new);
        let d = self.docs.get_mut(&id)?;
        let old = d.buffer.path().map(Path::to_path_buf);
        d.buffer.set_path(Some(new.clone()));
        d.untitled = None;
        d.deleted_on_disk = false;
        d.path_gen += 1;
        if let Some(o) = &old
            && self.by_path.get(o) == Some(&id)
        {
            self.by_path.remove(o);
        }
        self.by_path.insert(new, id);
        old
    }

    /// Mark the document clean at its current state — ONLY when that is a fact: its text has
    /// the identity a completed load / save / reload confirmed to be the file's
    /// ([`Document::disk_text`]). Virtual documents (not files) always. Returns whether it
    /// is clean now; when not, it stays dirty (the caller tells the user).
    pub fn mark_clean(&mut self, id: DocId) -> bool {
        let Some(d) = self.docs.get_mut(&id) else { return false };
        if !d.is_virtual() && d.disk_text != Some(TextIdent::of(d.buffer.rope())) {
            return false;
        }
        if let Ok(snap) = d.buffer.content_snapshot_with(&SaveOptions::new().with_allow_lossy(true), "") {
            d.buffer.mark_saved(snap.state_id);
        }
        true
    }

    /// "Revert File": a request on the document's lane, valid for the buffer version at
    /// this press. When it reaches the head: a document made clean by a save queued before
    /// it has nothing to revert ([`StoreEvent::RevertSkipped`]); typed since the press, it
    /// does not run ([`StoreEvent::RevertStale`]); otherwise the file is read and replaces
    /// the document only when that read lands (`StoreEvent::Reloaded { revert: true }`); a
    /// read that fails or a lost connection leaves it as it is (`RevertFailed` / Err).
    pub fn revert(&mut self, id: DocId) -> Result<(), String> {
        let label = self.remote_ident.as_ref().map(|i| i.label.clone()).unwrap_or_else(|| "WSL".into());
        let connected = self.remote.as_ref().is_some_and(|b| b.docs.dead().is_none());
        let d = self.docs.get_mut(&id).ok_or_else(|| "it is not open".to_string())?;
        if !d.is_ready() {
            return Err("it is not loaded".into());
        }
        match d.host_path() {
            Some(HostPath::Remote(_)) if !connected => return Err(format!("not connected to {label}")),
            Some(_) => {}
            None => return Err("it has no file".into()),
        }
        let at = d.buffer.version();
        self.request(id, Req::Revert { at });
        Ok(())
    }

    // --------------------------------------------------------------------- the operation lane

    /// Put an operation on the document's lane (see [`lane`]); it starts now when the lane
    /// is idle, else when the operations before it completed. Events an immediate start
    /// produces are handed out by the next [`DocStore::pump`] / [`DocStore::poll`].
    pub fn request(&mut self, id: DocId, req: Req) -> Pushed {
        if !self.docs.contains_key(&id) {
            return Pushed::Dropped;
        }
        self.next_token += 1;
        let t = self.next_token;
        let r = self.lanes.entry(id).or_default().push(t, req);
        let mut out = std::mem::take(&mut self.deferred);
        self.advance(id, &mut out);
        self.deferred = out;
        r
    }

    /// The lane of `id` (`None`: nothing running or queued).
    pub fn lane(&self, id: DocId) -> Option<&Lane> {
        self.lanes.get(&id)
    }

    /// A save of `id` is running or queued.
    pub fn save_pending(&self, id: DocId) -> bool {
        self.lanes.get(&id).is_some_and(Lane::has_save)
    }

    /// The Save As targets waiting in a lane or at its head (also one held in its Prepare
    /// phase by format on save): (document, target).
    pub fn pending_save_as_targets(&self) -> Vec<(DocId, HostPath)> {
        let mut v = Vec::new();
        for (id, l) in &self.lanes {
            for r in l.head.iter().map(|h| &h.req).chain(l.queue.iter().map(|(_, r)| r)) {
                if let Req::Save(s) = r {
                    if let Some(p) = &s.target {
                        v.push((*id, HostPath::Local(p.clone())));
                    }
                    if let Some(p) = &s.remote_target {
                        v.push((*id, HostPath::Remote(p.clone())));
                    }
                }
            }
        }
        v
    }

    /// Some document has an operation running or queued.
    pub fn any_lane(&self) -> bool {
        !self.lanes.is_empty()
    }

    /// The documents with an operation running or queued.
    pub fn lane_docs(&self) -> Vec<DocId> {
        let mut v: Vec<DocId> = self.lanes.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// Start the next operation of every idle lane and hand out the events that produced
    /// (and those of starts since the last call). Called by the workbench after it handled
    /// events; cheap when no lane exists.
    pub fn pump(&mut self) -> Vec<StoreEvent> {
        let mut out = std::mem::take(&mut self.deferred);
        if !self.lanes.is_empty() {
            let ids: Vec<DocId> = self.lanes.iter().filter(|(_, l)| l.idle()).map(|(id, _)| *id).collect();
            for id in ids {
                self.advance(id, &mut out);
            }
        }
        out
    }

    /// Start the next operation(s) of one lane while it is idle.
    fn advance(&mut self, id: DocId, out: &mut Vec<StoreEvent>) {
        loop {
            let Some(d) = self.docs.get(&id) else {
                self.lanes.remove(&id);
                return;
            };
            let (version, dirty, ready) = (d.buffer.version(), d.is_dirty(), d.is_ready());
            let Some(l) = self.lanes.get_mut(&id) else { return };
            if !l.idle() {
                return;
            }
            let Some((token, req)) = l.next(version) else {
                if l.is_empty() {
                    self.lanes.remove(&id);
                }
                return;
            };
            match req {
                Req::Load => self.begin_load(id, token),
                // A document that is not loaded (failed, unreachable) has no file operations.
                Req::Save(s) if !ready => {
                    self.finish_op(id, token);
                    if !s.kind.silent() {
                        out.push(StoreEvent::SaveFailed(id, SaveFailure::Other("the document is not loaded".into())));
                    }
                }
                Req::Reload | Req::Revert { .. } if !ready => self.finish_op(id, token),
                Req::Reload => self.begin_read(id, token, false),
                Req::Revert { at } => match lane::revert_start(dirty, version, at) {
                    lane::RevertStart::Stale => {
                        out.push(StoreEvent::RevertStale(id));
                        self.finish_op(id, token);
                    }
                    lane::RevertStart::Read => self.begin_read(id, token, true),
                },
                Req::Save(s) if s.direct => {
                    if let Err(e) = self.start_write(id, token, s.opts, None, s.overwrite, s.overwrite_of) {
                        out.push(StoreEvent::SaveFailed(id, e));
                    }
                }
                Req::Save(s) => out.push(StoreEvent::PrepareSave { doc: id, token, req: Box::new(s) }),
                Req::Rebind { ticket } => {
                    l.set_phase(token, Phase::Move);
                    out.push(StoreEvent::MoveReady { doc: id, ticket });
                }
            }
        }
    }

    /// The head operation `token` of `id` ended without (or before) an IO result: skipped,
    /// refused, cancelled, waiting for the user, or a move that completed. A late answer
    /// for it is ignored. A re-read that had been dropped in favour of a save that did not
    /// write is asked for again.
    pub fn finish_op(&mut self, id: DocId, token: Token) {
        let Some(l) = self.lanes.get_mut(&id) else { return };
        let Some(h) = l.head.as_ref().filter(|h| h.token == token) else { return };
        let (save, writing) = (h.req.is_save(), h.phase == Phase::Write);
        l.finish(token);
        if save && l.take_recheck() {
            self.next_token += 1;
            l.push(self.next_token, Req::Reload);
        }
        if l.is_empty() {
            self.lanes.remove(&id);
        }
        if writing && let Some(d) = self.docs.get_mut(&id) {
            d.saving = None;
        }
        if self.write_gates.get(&id).is_some_and(|g| g.0 == token) {
            self.write_gates.remove(&id);
        }
    }

    /// Is `token` the head of the lane of `id`?
    pub fn is_head(&self, id: DocId, token: Token) -> bool {
        self.lanes.get(&id).and_then(Lane::head_token) == Some(token)
    }

    /// Cancel everything on the lane of `id` (the user chose not to wait): the requests
    /// that will NOT run are returned. A local write is cancelled through its commit gate: before its point of no return it stops there — its temp file is
    /// removed, the file is never touched, its late answer is ignored; PAST that point
    /// (the new bytes are, or are about to be, the file) it is not cancelled: it stays the
    /// head, completes, and is reported as saved — it is not among the returned requests.
    /// (A remote write has no such gate: it is abandoned; its outcome is found by the next
    /// look at the file.)
    pub fn cancel_lane(&mut self, id: DocId) -> Vec<Req> {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(l) = self.lanes.get_mut(&id) else { return Vec::new() };
        let mut v: Vec<Req> = Vec::new();
        let head = l.head_token();
        let committed = l.head.as_ref().is_some_and(|h| h.phase == Phase::Write)
            && self.write_gates.get(&id).is_some_and(|(t, g)| Some(*t) == head && g.compare_exchange(GATE_OPEN, GATE_CANCELLED, SeqCst, SeqCst).is_err());
        // Looking at the file after an external change is not an operation of the user's:
        // a re-read is never cancelled (found by the model test: a cancelled re-read left
        // the document "clean" with a text that was no longer the file's).
        let reading = l.head.as_ref().is_some_and(|h| h.req == Req::Reload);
        if !committed && !reading {
            if let Some(h) = l.head.take() {
                v.push(h.req);
            }
            self.write_gates.remove(&id);
            if let Some(d) = self.docs.get_mut(&id) {
                d.saving = None;
            }
        }
        let mut rereads = Vec::new();
        for (t, r) in l.cancel_queued() {
            if r == Req::Reload {
                rereads.push((t, r));
            } else {
                v.push(r);
            }
        }
        // A re-read dropped in favour of a save that is now cancelled is asked for again.
        // (Owed further while a save is still there — found by the model test: the flag was
        // consumed here while a write was in flight; when that write failed nobody looked
        // at the external change any more.)
        if rereads.is_empty() && !reading && !l.has_save() && l.take_recheck() {
            self.next_token += 1;
            rereads.push((self.next_token, Req::Reload));
        }
        l.queue.extend(rereads);
        if l.is_empty() {
            self.lanes.remove(&id);
        }
        v
    }

    /// Cancel what is QUEUED on the lane of `id`, leaving its head (a rename / delete of
    /// its file that has already started on disk cannot be cancelled: the lane stays blocked
    /// until it is done, so no save writes the old name meanwhile). Re-reads stay.
    pub fn cancel_queued(&mut self, id: DocId) -> Vec<Req> {
        let Some(l) = self.lanes.get_mut(&id) else { return Vec::new() };
        let mut v = Vec::new();
        let mut keep = Vec::new();
        for (t, r) in l.cancel_queued() {
            if r == Req::Reload { keep.push((t, r)) } else { v.push(r) }
        }
        l.queue.extend(keep);
        if l.is_empty() {
            self.lanes.remove(&id);
        }
        v
    }

    /// The pending saves of `id` are cancelled (the user confirmed deleting its file: a save
    /// asked for before must not bring the file back): queued ones, one being
    /// prepared, a write that has not passed its commit gate. A write past it completes
    /// (what follows on the lane — the delete — waits for it). Returns whether a save that
    /// was being prepared was cancelled (the caller drops its preparation state).
    pub fn cancel_saves(&mut self, id: DocId) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(l) = self.lanes.get_mut(&id) else { return false };
        l.queue.retain(|(_, r)| !r.is_save());
        l.recheck = false;
        let mut preparing = false;
        if let Some(h) = l.head.as_ref().filter(|h| h.req.is_save()) {
            let token = h.token;
            let cancel = match h.phase {
                Phase::Write => !self.write_gates.get(&id).is_some_and(|(t, g)| *t == token && g.compare_exchange(GATE_OPEN, GATE_CANCELLED, SeqCst, SeqCst).is_err()),
                _ => {
                    preparing = true;
                    true
                }
            };
            if cancel {
                l.head = None;
                self.write_gates.remove(&id);
                if let Some(d) = self.docs.get_mut(&id) {
                    d.saving = None;
                }
            }
        }
        if l.is_empty() {
            self.lanes.remove(&id);
        }
        preparing
    }

    /// Drop the saves and reverts QUEUED on every lane (not what is running): the user
    /// decided to quit without saving — no save starts any more. Renames / deletes the user
    /// asked for stay (the quit waits for them).
    /// A re-read that is owed (dropped for a save that is now not going to run) stays owed:
    /// it is queued (it was forgotten — when a failed save then stopped the
    /// quit, a clean document kept its old text and the change was never told).
    pub fn cancel_queued_all(&mut self) {
        for l in self.lanes.values_mut() {
            l.queue.retain(|(_, r)| matches!(r, Req::Reload | Req::Rebind { .. }));
            if !l.has_save() && l.take_recheck() {
                self.next_token += 1;
                l.push(self.next_token, Req::Reload);
            }
        }
        self.lanes.retain(|_, l| !l.is_empty());
    }

    /// The write at the head of the lane of `id` is past its point of no return.
    pub fn write_committed(&self, id: DocId) -> bool {
        self.write_gates.get(&id).is_some_and(|(_, g)| g.load(std::sync::atomic::Ordering::SeqCst) == GATE_COMMITTED)
    }

    /// Save participants changed the buffer of `id` from version `from` to `to` while its
    /// save was prepared at the head ([`Lane::participants_ran`]).
    pub fn participants_ran(&mut self, id: DocId, from: u64, to: u64) {
        if let Some(l) = self.lanes.get_mut(&id) {
            l.participants_ran(from, to);
        }
    }

    /// The first read of a document, as the head of its (new) lane.
    fn queue_load(&mut self, id: DocId) {
        self.next_token += 1;
        let t = self.next_token;
        self.lanes.entry(id).or_default().push(t, Req::Load);
        let mut out = std::mem::take(&mut self.deferred);
        self.advance(id, &mut out);
        self.deferred = out;
    }

    fn begin_load(&mut self, id: DocId, token: Token) {
        let Some(d) = self.docs.get(&id) else { return };
        let host = d.host_path();
        if let Some(l) = self.lanes.get_mut(&id) {
            l.set_phase(token, Phase::Read);
        }
        let started = match host {
            Some(HostPath::Local(p)) => self.spawn_load(id, p, None),
            Some(HostPath::Remote(_)) => self.spawn_remote_load(id, None),
            None => false,
        };
        if !started {
            self.finish_op(id, token);
        }
    }

    /// Start the read of a Reload / Revert at the head of its lane.
    fn begin_read(&mut self, id: DocId, token: Token, revert: bool) {
        let Some(d) = self.docs.get(&id) else { return };
        let host = d.host_path();
        if let Some(l) = self.lanes.get_mut(&id) {
            l.set_phase(token, Phase::Read);
        }
        let started = match host {
            Some(HostPath::Local(p)) => self.spawn_load(id, normalize_path(&p), Some(token)),
            Some(HostPath::Remote(_)) => self.spawn_remote_load(id, Some(token)),
            None => false,
        };
        if !started {
            // Not connected / no thread: nothing will answer this read.
            if revert {
                self.revert_failed.push((id, "not connected".into()));
            }
            self.finish_op(id, token);
        }
    }

    /// The first load of `id` ended (loaded, failed, new): its lane goes on.
    fn load_ended(&mut self, id: DocId) {
        if let Some(t) = self.lanes.get(&id).and_then(|l| l.head.as_ref()).filter(|h| h.req == Req::Load).map(|h| h.token) {
            self.finish_op(id, t);
        }
    }

    /// `reload`: the lane operation of a re-read (`None`: the first load). False when no
    /// thread could be started (nothing will answer).
    fn spawn_load(&mut self, id: DocId, path: PathBuf, reload: Option<Token>) -> bool {
        let tx = self.load_tx.clone();
        let waker = self.waker.clone();
        // Leftover journals are looked for on the first load only (a reload is our own
        // document: its journal is live).
        let journal = if reload.is_some() { None } else { self.journal_root.clone() };
        self.in_flight += 1;
        let fx = self.fx.clone();
        let ok = self.fx.spawn(
            "ferrum-load",
            Box::new(move || {
                let res = load_file(&*fx, &path, journal.as_deref());
                let _ = tx.send(match reload {
                    Some(token) => LoadMsg::Reload(id, token, res),
                    None => LoadMsg::Open(id, res),
                });
                waker();
            }),
        );
        if !ok {
            self.in_flight -= 1;
        }
        ok
    }

    /// Re-read a host file after an external change notification.
    pub fn check_external_host(&mut self, path: &HostPath) {
        match path {
            HostPath::Local(p) => self.check_external(p),
            HostPath::Remote(r) => {
                if let Some(id) = self.by_remote(r)
                    && self.docs.get(&id).is_some_and(|d| d.is_ready())
                {
                    self.request(id, Req::Reload);
                }
            }
        }
    }

    /// A re-read of `id` failed and is owed: (failures in a row, the last error).
    pub fn reread_failure(&self, id: DocId) -> Option<&(u32, String)> {
        self.reread_failed.get(&id)
    }

    /// Ask again for the owed re-read of `id` (a relevant event: the window regained focus,
    /// the user saves or reverts it, Retry). Nothing when none is owed.
    pub fn retry_reread(&mut self, id: DocId) {
        if !self.reread_failed.contains_key(&id) {
            return;
        }
        if !self.docs.get(&id).is_some_and(|d| d.is_ready()) {
            self.reread_failed.remove(&id);
            return;
        }
        self.request(id, Req::Reload);
    }

    /// Re-read the file of `id` (the user's Retry; a re-check while no watcher works).
    pub fn check_external_doc(&mut self, id: DocId) {
        if self.docs.get(&id).is_some_and(|d| d.is_ready() && d.is_file()) {
            self.request(id, Req::Reload);
        }
    }

    /// [`DocStore::retry_reread`] for every document that owes one.
    pub fn retry_failed_rereads(&mut self) {
        let ids: Vec<DocId> = self.reread_failed.keys().copied().collect();
        for id in ids {
            self.retry_reread(id);
        }
    }

    /// Re-read a file after an external change notification: a Reload on its lane (dropped
    /// there while a save is running or queued: the save checks the file itself).
    pub fn check_external(&mut self, path: &Path) {

        let path = normalize_path(path);
        if let Some(&id) = self.by_path.get(&path)
            && self.docs.get(&id).is_some_and(|d| d.is_ready())
        {
            self.request(id, Req::Reload);
        }
    }

    pub fn detect_language(&mut self, id: DocId) {
        let Some(d) = self.docs.get(&id) else { return };
        // A shebang is short: never copy a huge first line (single-line multi-MB files).
        let end = d.buffer.line_end(0).min(d.buffer.clip_offset(256));
        let first = d.buffer.slice(0..end).into_owned();
        // Remote documents: by the remote file name (a name only: never a local path).
        let remote_name = d.remote.as_ref().and_then(|r| r.file_name()).map(|n| PathBuf::from(String::from_utf8_lossy(n).into_owned()));
        let lang = self.registry.detect(d.path().or(remote_name.as_deref()), Some(&first));
        self.set_language(id, lang);
    }

    pub fn set_language(&mut self, id: DocId, lang: &'static Language) {
        let waker = self.waker.clone();
        let enabled = self.syntax_enabled;
        let Some(d) = self.docs.get_mut(&id) else { return };
        // An opened document: a grammar group that failed with an error that may pass is tried
        // again by this document's parse (components::grammars; never on a parse alone).
        crate::components::grammars::opened(lang);
        d.language = lang;
        d.edit_config = edit_config(lang);
        d.hl = HighlightCache::default();
        d.syntax_parked = false;
        if d.large || !lang.has_grammar() || !enabled {
            d.syntax = None;
            return;
        }
        let rope = d.buffer.rope().clone();
        let v = d.buffer.version();
        match &d.syntax {
            Some(s) => s.set_language(lang, rope, v),
            None => d.syntax = Some(SyntaxHandle::spawn(lang, rope, v, waker)),
        }
    }

    /// The grammars of `group` may have arrived (components). `installed` (an install or
    /// a download of the group): every document of the group with a live syntax worker, and every
    /// injection host (Markdown, HTML), is parsed again from scratch (`SyntaxState::set_language`,
    /// then a full parse: an edit-less parse would keep the old injection layers). Otherwise (the
    /// group was loaded by some thread): only the group's documents whose last parse found no
    /// grammar, and the injection hosts whose last parse found a block of the group without one
    /// (a fence whose group failed to load then; the worker records it at parse time). The cached
    /// spans keep painting until the new tree replaces them. Returns how many documents were sent.
    pub fn reload_grammars(&mut self, group: ferrum_syntax::GrammarGroup, installed: bool) -> usize {
        use ferrum_syntax::GrammarKind;
        let mut n = 0;
        for d in self.docs.values_mut() {
            let is_host = matches!(d.language.grammar_kind(), GrammarKind::Markdown | GrammarKind::Html);
            let own = d.language.group() == Some(group);
            if !own && !is_host {
                continue;
            }
            if let Some(s) = &d.syntax {
                let wanted = installed || (own && s.missed_grammar()) || (is_host && s.missed_fence(group));
                if !wanted {
                    continue;
                }
                s.set_language(d.language, d.buffer.rope().clone(), d.buffer.version());
                d.hl.generation = u64::MAX;
                n += 1;
            }
        }
        n
    }

    pub fn syntax_enabled(&self) -> bool {
        self.syntax_enabled
    }

    /// Turn per-document syntax on or off. Off: every syntax handle is dropped (its thread
    /// ends). On: each document with a grammar gets its parse again (today's behaviour on
    /// a load).
    pub fn set_syntax_enabled(&mut self, on: bool) {
        if self.syntax_enabled == on {
            return;
        }
        self.syntax_enabled = on;
        if on {
            let langs: Vec<(DocId, &'static Language)> = self.docs.iter().filter(|(_, d)| d.is_ready() && d.language.has_grammar()).map(|(id, d)| (*id, d.language)).collect();
            for (id, lang) in langs {
                self.set_language(id, lang);
            }
        } else {
            for d in self.docs.values_mut() {
                d.syntax = None;
                d.syntax_parked = false;
                d.hl = HighlightCache::default();
            }
        }
    }

    /// Release the syntax handle (tree, parser thread) of every document `keep` rejects: a
    /// tree costs ~40x its text (tree-sitter keeps ~120 B per node), and only the shown
    /// rows of a shown document are ever highlighted from it. The cached spans stay and
    /// paint until the document is shown again and reparsed ([`DocStore::unpark_syntax`]).
    pub fn park_syntax(&mut self, keep: impl Fn(DocId) -> bool) {
        for d in self.docs.values_mut() {
            if d.syntax.is_some() && !keep(d.id) {
                d.syntax = None;
                d.syntax_parked = true;
                // the next tree's spans replace the cache once it matches the text
                d.hl.generation = u64::MAX;
            }
        }
    }

    /// Parse a parked document again (it is shown); its cached spans paint meanwhile.
    pub fn unpark_syntax(&mut self, id: DocId) {
        let (waker, enabled) = (self.waker.clone(), self.syntax_enabled);
        let Some(d) = self.docs.get_mut(&id) else { return };
        if !d.syntax_parked {
            return;
        }
        d.syntax_parked = false;
        if enabled && !d.large && d.language.has_grammar() {
            d.syntax = Some(SyntaxHandle::spawn(d.language, d.buffer.rope().clone(), d.buffer.version(), waker));
        }
    }

    /// Parked documents (dump-state `/agentMode/services`).
    pub fn syntax_parked(&self) -> usize {
        self.docs.values().filter(|d| d.syntax_parked).count()
    }

    /// Documents with a live syntax handle (dump-state `/agentMode/services`).
    pub fn syntax_handles(&self) -> usize {
        self.docs.values().filter(|d| d.syntax.is_some()).count()
    }

    /// Notify the store about edits applied to a document's buffer.
    pub fn after_edit(&mut self, id: DocId, edits: &[TextEdit]) {
        let Some(d) = self.docs.get_mut(&id) else { return };
        d.shift_highlights(edits);
        if let Some(s) = &d.syntax {
            s.edit(d.buffer.rope().clone(), edits, d.buffer.version());
        }
    }

    /// A direct save (no workbench: tests, tools; no participants): on the document's lane
    /// like every save. It starts now when the lane is empty (with `journal`), else it is
    /// queued and prepared by the store when it reaches the head (`journal` must be `None`
    /// then: a hook belongs to the state at the head). `path` rebinds first (Save As).
    pub fn start_save(&mut self, id: DocId, path: Option<PathBuf>, opts: SaveOptions, journal: Option<crate::journal::SaveHook>) -> Result<(), SaveFailure> {
        let Some(d) = self.docs.get(&id) else {
            return Err(SaveFailure::Other("no such document".into()));
        };
        if d.is_virtual() {
            return Err(SaveFailure::Other("virtual documents cannot be saved".into()));
        }
        if !self.lanes.get(&id).is_none_or(Lane::is_empty) {
            if journal.is_some() || path.is_some() {
                return Err(SaveFailure::Other("another operation on the document is running".into()));
            }
            self.request(id, Req::Save(SaveReq { opts, direct: true, ..SaveReq::new(lane::SaveKind::Manual) }));
            return Ok(());
        }
        if let Some(p) = &path {
            self.rebind(id, p);
            if let Some(d) = self.docs.get_mut(&id) {
                d.disk = None;
            }
        }
        let version = self.docs.get(&id).map_or(0, |d| d.buffer.version());
        self.next_token += 1;
        let token = self.next_token;
        let l = self.lanes.entry(id).or_default();
        l.push(token, Req::Save(SaveReq { opts, direct: true, ..SaveReq::new(lane::SaveKind::Manual) }));
        l.next(version);
        self.start_write(id, token, opts, journal, path.is_some(), None)
    }

    /// Start the write of the save `token`, the head of the lane of `id`, from the
    /// document's state NOW (snapshot, bound path, the file identity it believes). The
    /// worker checks the file's identity before it writes and again right before the new
    /// bytes become the file ([`ferrum_text::save::Guard`]); `overwrite`: the user chose to
    /// replace the file — `overwrite_of`: the one they were shown (`None`: whatever is
    /// there). On Err the operation is ended.
    pub fn start_write(&mut self, id: DocId, token: Token, opts: SaveOptions, journal: Option<crate::journal::SaveHook>, overwrite: bool, overwrite_of: Option<Option<ferrum_text::FileStamp>>) -> Result<(), SaveFailure> {
        // An Overwrite answer about a file the document has since been re-read from a newer
        // version of (a Revert / reload landed between the answer and this save; found by the
        // model test: the save was refused as "changed on disk" although the document
        // believed exactly the file there): the answer is outdated — an ordinary guarded save.
        // (Also an answer about a file that was GONE while the document now believes one is
        // there.)
        let outdated = self.docs.get(&id).is_some_and(|d| {
            !d.conflict
                && match (overwrite_of, d.disk) {
                    (Some(Some(o)), Some(b)) => !ferrum_text::save::same_file(&o, &b.file_stamp()),
                    (Some(None), Some(_)) => true,
                    _ => false,
                }
        });
        let (overwrite, overwrite_of) = if outdated { (false, None) } else { (overwrite, overwrite_of) };
        let r = if !self.is_head(id, token) {
            Err(SaveFailure::Other("the save was cancelled".into()))
        } else if self.docs.get(&id).is_some_and(|d| d.remote.is_some()) {
            self.start_remote_save(id, token, opts, journal, overwrite, overwrite_of)
        } else {
            self.start_local_save(id, token, opts, journal, overwrite, overwrite_of)
        };
        match &r {
            Ok(()) => {
                if let Some(l) = self.lanes.get_mut(&id) {
                    l.set_phase(token, Phase::Write);
                }
            }
            Err(_) => self.finish_op(id, token),
        }
        r
    }

    fn start_local_save(&mut self, id: DocId, token: Token, opts: SaveOptions, journal: Option<crate::journal::SaveHook>, overwrite: bool, overwrite_of: Option<Option<ferrum_text::FileStamp>>) -> Result<(), SaveFailure> {
        let Some(d) = self.docs.get_mut(&id) else {
            return Err(SaveFailure::Other("no such document".into()));
        };
        if d.is_virtual() {
            return Err(SaveFailure::Other("virtual documents cannot be saved".into()));
        }
        let snap = d
            .buffer
            .save_snapshot_with(&opts)
            .map_err(|e| SaveFailure::from_err(&e))?;
        let allowed_lossy = opts.allow_lossy;
        // The conflict check against the file's identity as the document believes it.
        let opts = opts.with_guard_of(d.disk.map(|s| s.file_stamp()), overwrite, overwrite_of);
        d.saving = Some(snap.state_id);
        let path_gen = d.path_gen;
        let gate = Arc::new(std::sync::atomic::AtomicU8::new(GATE_OPEN));
        self.write_gates.insert(id, (token, gate.clone()));
        let tx = self.save_tx.clone();
        let waker = self.waker.clone();
        self.in_flight += 1;
        let fx = self.fx.clone();
        let ok = self.fx.spawn("ferrum-save", Box::new(move || {
            let fs = fx.fs();
            // (A save cancelled before it started touches nothing — found by the model
            // test: it re-created the folder the user had just deleted.)
            if gate.load(std::sync::atomic::Ordering::SeqCst) != GATE_CANCELLED
                && let Some(parent) = snap.path.parent()
                && fs.metadata(parent).is_err()
            {
                let _ = fs.create_dir_all(parent);
            }
            // The crash journal records the save (durably) right before the new bytes become
            // the file: see `journal::SaveHook`.
            let written = std::cell::Cell::new(None);
            // The commit gate: a cancelled save stops here (nothing recorded, the temp file
            // removed, the file untouched); once it is passed the save completes.
            let hook = |w: &ferrum_text::WrittenBytes| {
                use std::sync::atomic::Ordering::SeqCst;
                if gate.load(SeqCst) == GATE_CANCELLED {
                    return false;
                }
                written.set(Some(*w));
                if let Some(j) = &journal {
                    j.record(w, &snap);
                }
                gate.compare_exchange(GATE_OPEN, GATE_COMMITTED, SeqCst, SeqCst).is_ok()
            };
            // The stamp the document will believe is the one of the handle this save
            // wrote through — never a stat of the path afterwards (which could already be
            // another program's write).
            let (result, partial) = match snap.write_on(fs, &opts, Some(&hook)) {
                Ok(s) => (Ok(stamp_from(s)), None),
                Err(e) => {
                    let partial = match e.downcast_ref::<SaveError>() {
                        Some(SaveError::PartialInPlace { now, .. }) => now.map(stamp_from),
                        _ => None,
                    };
                    (Err(SaveFailure::from_err(&e)), partial)
                }
            };
            if result.is_ok() {
                crate::journal::faults::hit("save.afterRename");
            }
            let written = written.get().map(|w| ferrum_text::oplog::DiskIdentity::from_parts(w.len, w.hash, snap.encoding, snap.line_ending, false, false));
            let text = result.is_ok().then(|| TextIdent::of(&snap.rope));
            let _ = tx.send(SaveDone {
                doc: id,
                state_id: snap.state_id,
                result,
                allowed_lossy,
                written,
                text,
                path_gen,
                target: Some(HostPath::Local(snap.path.clone())),
                token,
                recorded: journal.as_ref().and_then(|j| j.proof()),
                partial,
            });
            waker();
        }));
        if !ok {
            self.in_flight -= 1;
            if let Some(d) = self.docs.get_mut(&id) {
                d.saving = None;
            }
            return Err(SaveFailure::Other("the save worker could not be started".into()));
        }
        Ok(())
    }


    /// Drain loader / saver results; each result belongs to the head operation of its
    /// document's lane (an answer for an operation that was cancelled is dropped), completes
    /// it, and the next operation of that lane starts.
    pub fn poll(&mut self) -> Vec<StoreEvent> {
        let mut out = std::mem::take(&mut self.deferred);
        self.poll_remote(&mut out);
        if let Some(c) = self.collab.as_mut() {
            let from = out.len();
            c.poll(&mut self.docs, self.tab_width, &mut out);
            let loaded: Vec<DocId> = out[from..].iter().filter_map(|e| if let StoreEvent::Loaded(d) = e { Some(*d) } else { None }).collect();
            for id in loaded {
                self.detect_language(id);
            }
        }
        for (id, why) in std::mem::take(&mut self.revert_failed) {
            out.push(StoreEvent::RevertFailed(id, why));
        }
        while let Ok(msg) = self.load_rx.try_recv() {
            self.in_flight = self.in_flight.saturating_sub(1);
            match msg {
                LoadMsg::Open(id, Ok(l)) if l.unreachable.is_some() => {
                    self.load_ended(id);
                    if let Some(d) = self.docs.get_mut(&id) {
                        let why = l.unreachable.unwrap_or_default();
                        let e = format!("The file cannot be reached ({why}).");
                        d.load = LoadState::Failed(e.clone());
                        d.read_only = Some(e.clone());
                        if let Some(info) = l.restored {
                            out.push(StoreEvent::Recovered { doc: id, info });
                        }
                        d.disk_text = None;
                        out.push(StoreEvent::LoadFailed(id, e));
                    }
                }
                LoadMsg::Open(id, Ok(l)) => {
                    self.load_ended(id);
                    let tab_width = self.tab_width;
                    if let Some(d) = self.docs.get_mut(&id) {
                        let mut restored = l.restored;
                        // Restored from a crash journal: the rebuilt (dirty) buffer replaces
                        // the file's text; `disk` stays the file's identity.
                        let mut b = match restored.as_mut().and_then(|r| r.buffer.take()) {
                            Some(rb) => rb,
                            None => l.buffer,
                        };
                        b.tab_width = tab_width;
                        d.large = b.len_bytes() > LARGE_FILE_BYTES;
                        let lossy = b.was_lossy();
                        d.buffer = b;
                        d.disk = l.stamp;
                        d.disk_ident = l.ident;
                        // The file's text as loaded (a restored buffer differs from it: dirty).
                        d.disk_text = l.text;
                        d.disk_readonly = l.readonly;
                        d.load = LoadState::Ready;
                        // One path <=> one document: a remote document takes its canonical
                        // path (or, when that file is already open, gives way to it).
                        if let (Some(old), Some(canon)) = (d.remote.clone(), l.canonical.clone())
                            && canon != old
                        {
                            match self.by_remote.get(&canon).copied().filter(|o| *o != id) {
                                Some(existing) => out.push(StoreEvent::Duplicate { doc: id, existing }),
                                None => {
                                    self.rebind_remote(id, &canon);
                                    out.push(StoreEvent::Rebound { doc: id, old });
                                }
                            }
                        }
                        self.detect_language(id);
                        // Recovered first: its new journal takes the restored ops before
                        // `Loaded` would make the text the journal's base.
                        if let Some(info) = restored {
                            out.push(StoreEvent::Recovered { doc: id, info });
                        }
                        out.push(StoreEvent::Loaded(id));
                        if lossy {
                            out.push(StoreEvent::LoadedLossy(id));
                        }
                    }
                }
                LoadMsg::Open(id, Err(e)) => {
                    self.load_ended(id);
                    if let Some(d) = self.docs.get_mut(&id) {
                        d.load = LoadState::Failed(e.clone());
                        d.read_only = Some(e.clone());
                        out.push(StoreEvent::LoadFailed(id, e));
                    }
                }
                LoadMsg::Reload(id, token, res) => {
                    // Only the answer to the head operation counts (one that was cancelled:
                    // dropped).
                    let Some(head) = self.lanes.get(&id).and_then(|l| l.head.clone()).filter(|h| h.token == token) else { continue };
                    self.finish_op(id, token);
                    let revert_at = match head.req {
                        Req::Revert { at } => Some(at),
                        _ => None,
                    };
                    let gone = self.docs.get(&id).and_then(|d| d.path()).is_some_and(|p| missing(self.fx.fs(), p));
                    let Some(d) = self.docs.get_mut(&id) else { continue };
                    let l = match res {
                        Ok(l) => {
                            if self.reread_failed.remove(&id).is_some() {
                                out.push(StoreEvent::RereadMark(id));
                            }
                            l
                        }
                        Err(e) => {
                            log::debug!("reload failed: {e}");
                            if revert_at.is_some() {
                                out.push(StoreEvent::RevertFailed(id, e));
                            } else if gone {
                                // The file is gone: the document is marked deleted (its text
                                // stays).
                                self.reread_failed.remove(&id);
                                self.mark_remote_deleted(id, &mut out);
                            } else {
                                // Any other read error: the re-read stays OWED (it was forgotten — a clean document kept showing the
                                // old text, untold). Retried at the next relevant event;
                                // after a few failures in a row the user is told.
                                let f = self.reread_failed.entry(id).or_insert((0, String::new()));
                                f.0 += 1;
                                f.1 = e.clone();
                                let n = f.0;
                                log::warn!("re-reading a changed file failed ({n} in a row): {e}");
                                // Marked at once ("could not re-read", in its
                                // tab) — never clean-and-current-looking until the next event.
                                if n == 1 {
                                    out.push(StoreEvent::RereadMark(id));
                                }
                                if n == REREAD_FAILURES_SHOWN {
                                    out.push(StoreEvent::RereadFailed(id, e));
                                }
                            }
                            continue;
                        }
                    };
                    // Marked deleted since the read was taken: what it read is the file that
                    // is gone (never "revived" by it; applied only if a file is there again).
                    if d.deleted_on_disk && gone {
                        if revert_at.is_some() {
                            out.push(StoreEvent::RevertFailed(id, "the file no longer exists".into()));
                        }
                        continue;
                    }
                    d.disk_readonly = l.readonly;
                    // A file is there (again): the document is not "deleted on disk".
                    if !gone {
                        d.deleted_on_disk = false;
                    }
                    // The believed stamp (`d.disk`) is set only where the buffer's text IS the
                    // text read: here when it already is, else by the workbench when it
                    // applied `Reloaded` (`Workbench::apply_disk_text`).
                    // "Revert File": the file as it is now replaces the document — the document
                    // AS IT WAS WHEN REVERT WAS PRESSED: typed since, nothing is replaced.
                    if let Some(at) = revert_at {
                        match lane::revert_landing(d.is_dirty(), d.buffer.version(), at) {
                            lane::RevertLanded::Apply => {
                                d.save_uncertain = None;
                                out.push(StoreEvent::Reloaded { doc: id, new: Box::new(l.buffer), ident: l.ident, revert: true, at, stamp: l.stamp });
                            }
                            // No unsaved changes: nothing to discard (the press is
                            // forgotten); the file's text replaces the buffer when it
                            // differs — whatever the stamps said.
                            lane::RevertLanded::Refresh => {
                                out.push(StoreEvent::RevertSkipped(id));
                                if l.text.is_some() && l.text == Some(TextIdent::of(d.buffer.rope())) {
                                    // The buffer holds exactly what this handle read.
                                    d.disk = l.stamp;
                                    d.disk_ident = l.ident;
                                    d.disk_text = l.text;
                                    d.conflict = false;
                                    d.disk_now = None;
                                    self.pending_reload.remove(&id);
                                    self.pending_ident.remove(&id);
                                    out.push(StoreEvent::ConflictCleared(id));
                                } else {
                                    let at = d.buffer.version();
                                    out.push(StoreEvent::Reloaded { doc: id, new: Box::new(l.buffer), ident: l.ident, revert: false, at, stamp: l.stamp });
                                }
                            }
                            lane::RevertLanded::Stale => {
                                out.push(StoreEvent::RevertStale(id));
                                // Not applied (typed since), but what it read is an
                                // observation of the file: one that is not the file the
                                // document believes puts it in the "changed on disk" state
                                // like a re-read would (dropping it would also drop
                                // the re-read this read stood for).
                                if d.disk != l.stamp && d.is_dirty() {
                                    let first = !d.conflict;
                                    d.conflict = true;
                                    d.disk_now = l.stamp;
                                    self.pending_reload.insert(id, l.buffer);
                                    self.pending_ident.insert(id, l.ident);
                                    if first {
                                        out.push(StoreEvent::ExternalConflict(id));
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    // A remote save whose outcome was unknown: are these exactly the bytes it
                    // wrote? Then it completed.
                    let resolves = matches!((d.save_uncertain, l.ident), (Some((_, w, _, _)), Some(ident)) if ident.len == w.len && ident.hash == w.hash);
                    let facts = lane::ReloadFacts {
                        same_stamp: d.disk == l.stamp,
                        resolves_uncertain: resolves,
                        dirty: d.is_dirty(),
                        conflict: d.conflict,
                        version_at_read: head.version,
                        version: d.buffer.version(),
                    };
                    match lane::reload_landed(facts) {
                        lane::ReloadLanded::SaveResolved => {
                            let Some((state, _, text, recorded)) = d.save_uncertain.take() else { continue };
                            d.disk = l.stamp;
                            d.disk_ident = l.ident;
                            d.disk_text = text.or(l.text);
                            d.buffer.mark_saved(state);
                            d.conflict = false;
                            d.disk_now = None;
                            d.deleted_on_disk = false;
                            out.push(StoreEvent::Saved { doc: id, recorded });
                        }
                        // Our own save, or nothing changed — or the file is again the one
                        // the document believes: a "changed on disk" state is over.
                        lane::ReloadLanded::Unchanged => {
                            if d.conflict {
                                d.conflict = false;
                                d.disk_now = None;
                                self.pending_reload.remove(&id);
                                self.pending_ident.remove(&id);
                                out.push(StoreEvent::ConflictCleared(id));
                            }
                        }
                        lane::ReloadLanded::Conflict { ask } => {
                            // Keep the newest disk text; tell only once per conflict. What
                            // the document BELIEVES (`d.disk`) is not touched: its buffer was
                            // not loaded from this file.
                            d.conflict = true;
                            d.disk_now = l.stamp;
                            self.pending_reload.insert(id, l.buffer);
                            self.pending_ident.insert(id, l.ident);
                            if ask {
                                out.push(StoreEvent::ExternalConflict(id));
                            }
                        }
                        lane::ReloadLanded::Again => {
                            // Edited and undone back while the read ran: read again.
                            self.request_quiet(id, Req::Reload);
                        }
                        lane::ReloadLanded::Replace => {
                            out.push(StoreEvent::Reloaded { doc: id, new: Box::new(l.buffer), ident: l.ident, revert: false, at: head.version, stamp: l.stamp });
                        }
                    }
                }
                LoadMsg::NewRemote(id) => {
                    self.in_flight += 1; // (not counted when sent)
                    self.load_ended(id);
                    if self.docs.contains_key(&id) {
                        out.push(StoreEvent::Loaded(id));
                    }
                }
            }
        }
        let mut recheck_remote: Vec<DocId> = Vec::new();
        while let Ok(s) = self.save_rx.try_recv() {
            self.in_flight = self.in_flight.saturating_sub(1);
            // A write whose operation was cancelled: whatever it did on disk, nothing is
            // marked for it (the next save's identity check sees the file as it is).
            if !self.is_head(s.doc, s.token) {
                continue;
            }
            if self.write_gates.get(&s.doc).is_some_and(|g| g.0 == s.token) {
                self.write_gates.remove(&s.doc);
            }
            let Some(d) = self.docs.get_mut(&s.doc) else {
                self.lanes.remove(&s.doc);
                continue;
            };
            d.saving = None;
            // A save for a path the document no longer has is never "clean". With the
            // lane a rebind never overlaps a save; this is the guard for a store rebound
            // directly. The SAME file under another name (a case-only rename) is the
            // document's file.
            let elsewhere = d.path_gen != s.path_gen
                && !matches!((&s.target, d.path()), (Some(HostPath::Local(t)), Some(n)) if same_file_on_disk(self.fx.fs(), t, n));
            let mut wrote = false;
            let mut reread = false;
            match s.result {
                Ok(_) if elsewhere => {
                    out.push(StoreEvent::SavedElsewhere { doc: s.doc, saved_to: s.target });
                }
                Ok(stamp) => {
                    wrote = true;
                    d.disk_ident = s.written.or(d.disk_ident);
                    // The saved text is the file's now (None: unknown, never "clean" proof).
                    d.disk_text = s.text;
                    d.buffer.mark_saved(s.state_id);
                    if s.allowed_lossy {
                        d.buffer.clear_lossy();
                    }
                    // What the document believes is on disk: what this save WROTE (the stamp
                    // of its written handle; remote: the server's, taken the same way).
                    d.disk = Some(stamp);
                    d.conflict = false;
                    d.disk_now = None;
                    // Saving recreated a file that was deleted on disk.
                    d.deleted_on_disk = false;
                    d.autosave_skipped = None;
                    d.save_uncertain = None;
                    self.pending_reload.remove(&s.doc);
                    self.pending_ident.remove(&s.doc);
                    // Remote: the same check through a stat (`StatWhy::AfterSave`).
                    if d.remote.is_some() {
                        recheck_remote.push(s.doc);
                    }
                    // What another program did to the file after our rename into place (its
                    // watcher event was dropped in favour of the save): a stamp that is not
                    // ours — read again; gone — marked deleted.
                    let mut gone = false;
                    if let Some(p) = d.path() {
                        if missing(self.fx.fs(), p) {
                            gone = true;
                        } else if self.fx.fs().metadata(p).ok().map(|m| stamp_of(&m)).is_some_and(|now| now != stamp) {
                            reread = true;
                        }
                    }
                    out.push(StoreEvent::Saved { doc: s.doc, recorded: s.recorded });
                    if gone {
                        self.mark_remote_deleted(s.doc, &mut out);
                    }
                }
                Err(e) => {
                    // The file is not the one the save was prepared for: look at it again
                    // (a dirty document then gets the "changed on disk" state).
                    // The file is not the one the document believes: observed by the save's
                    // worker (the believed stamp stays; what an Overwrite is bound to).
                    if let SaveFailure::Changed { found, .. } = &e {
                        reread = true;
                        d.disk_now = *found;
                    }
                    // A write in place that failed half-way: the file holds what THIS save
                    // wrote of the document (part of its bytes) — that, not the old file, is
                    // what is on disk now, so the next save replaces it without a false
                    // "changed on disk". Nothing is clean.
                    if let Some(p) = s.partial {
                        d.disk = Some(p);
                        d.disk_text = None;
                        // No state of the buffer is known to be the file any more (also
                        // not the one it was loaded from: Undo back to it is NOT "saved").
                        d.buffer.mark_unsaved();
                        // The file the "changed on disk" state was about (a Save As over an
                        // existing file, an Overwrite) was rewritten by this save: what is
                        // there now is what the document believes — not "changed on disk"
                        // (a false notification and question remained).
                        d.conflict = false;
                        d.disk_now = None;
                        self.pending_reload.remove(&s.doc);
                        self.pending_ident.remove(&s.doc);
                    }
                    if let (SaveFailure::RemoteIncomplete { maybe_written: true, .. }, Some(u)) = (&e, d.save_uncertain.as_mut()) {
                        u.3 = s.recorded;
                    }
                    out.push(StoreEvent::SaveFailed(s.doc, e));
                }
            }
            if let Some(l) = self.lanes.get_mut(&s.doc) {
                if wrote {
                    l.recheck = false;
                }
                l.finish(s.token);
                // A re-read that is owed (dropped for this save, or asked for by its
                // outcome) is asked for now — or stays owed while another save is queued
                // (found by the model test: it was forgotten there, and when that second
                // save was then cancelled the external change was never looked at).
                if l.has_save() {
                    l.recheck |= reread;
                } else if reread || l.take_recheck() {
                    self.next_token += 1;
                    l.push(self.next_token, Req::Reload);
                }
                if l.is_empty() {
                    self.lanes.remove(&s.doc);
                }
            }
        }
        for id in recheck_remote {
            self.remote_stat(id, StatWhy::AfterSave);
        }
        // The next operation of every lane that became idle.
        if !self.lanes.is_empty() {
            let ids: Vec<DocId> = self.lanes.iter().filter(|(_, l)| l.idle()).map(|(id, _)| *id).collect();
            for id in ids {
                self.advance(id, &mut out);
            }
        }
        out
    }

    /// [`DocStore::request`] from inside `poll` (the lanes are advanced at its end).
    fn request_quiet(&mut self, id: DocId, req: Req) {
        self.next_token += 1;
        let t = self.next_token;
        self.lanes.entry(id).or_default().push(t, req);
    }

    /// Resolve an external-change conflict. Returns the disk text to apply (through the
    /// workbench edit path) when `reload` is chosen; the conflict flag is cleared either way.
    pub fn resolve_conflict(&mut self, id: DocId, reload: bool) -> Option<Buffer> {
        let pending = self.pending_reload.remove(&id);
        let ident = self.pending_ident.remove(&id).flatten();
        let d = self.docs.get_mut(&id)?;
        d.conflict = false;
        d.disk_now = None;
        if reload {
            if pending.is_some() {
                d.disk_ident = ident;
            }
            pending
        } else {
            None
        }
    }

    /// The newest disk text of a conflicted document (re-read when a later external change
    /// arrives while the conflict is unresolved).
    pub fn has_pending_reload(&self, id: DocId) -> bool {
        self.pending_reload.contains_key(&id)
    }

    /// Drop a document (no views left).
    pub fn close(&mut self, id: DocId) {
        if let Some(c) = self.collab.as_mut() {
            c.close(id);
        }
        if let Some(d) = self.docs.remove(&id) {
            if let Some(p) = d.buffer.path()
                && self.by_path.get(p) == Some(&id)
            {
                self.by_path.remove(p);
            }
            if let Some(r) = &d.remote {
                if self.by_remote.get(r) == Some(&id) {
                    self.by_remote.remove(r);
                }
                if let Some(b) = &self.remote {
                    b.watcher.unwatch_file(r);
                }
            }
        }
        self.by_remote.retain(|_, v| *v != id);
        self.retry_load.remove(&id);
        self.first_load.remove(&id);
        self.by_virtual.retain(|_, v| *v != id);
        self.pending_reload.remove(&id);
        self.pending_ident.remove(&id);
        self.lanes.remove(&id);
        // A write of it still in flight stops at its gate (unless it is past it).
        if let Some((_, g)) = self.write_gates.remove(&id) {
            let _ = g.compare_exchange(GATE_OPEN, GATE_CANCELLED, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Remote paths of every open remote document.
    pub fn remote_paths(&self) -> Vec<RemotePath> {
        self.docs.values().filter_map(|d| d.remote.clone()).collect()
    }

    /// Paths of every open file document.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.docs
            .values()
            .filter_map(|d| d.path().map(Path::to_path_buf))
            .collect()
    }
}

impl DocStore {
    /// A save of some document is running or queued.
    pub fn any_save_pending(&self) -> bool {
        self.lanes.values().any(Lane::has_save)
    }

    /// A write of some document is on its way to disk.
    pub fn any_writing(&self) -> bool {
        self.lanes.values().any(|l| l.head.as_ref().is_some_and(|h| h.phase == Phase::Write))
    }

    /// The Rebind of move `ticket` on the lane of `id` is over (the move was performed and
    /// the document rebound, or it failed): the lane goes on.
    pub fn finish_rebind(&mut self, id: DocId, ticket: u64) {
        let want = Req::Rebind { ticket };
        let Some(l) = self.lanes.get_mut(&id) else { return };
        match l.head.as_ref().filter(|h| h.req == want).map(|h| h.token) {
            Some(t) => self.finish_op(id, t),
            None => {
                l.queue.retain(|(_, r)| *r != want);
                if l.is_empty() {
                    self.lanes.remove(&id);
                }
            }
        }
    }

    /// The move `ticket` was given up before it started.
    pub fn cancel_rebind(&mut self, id: DocId, ticket: u64) {
        self.finish_rebind(id, ticket);
    }

    /// `id` was just rebound to a file moved to a new name, which nothing watched until now:
    /// one stat decides whether the file there is still what the document believes; if
    /// not, it is read again (the usual external-change flow).
    /// The file of an open document is not watched (no watcher, or the system refused the
    /// watch): one stat decides what its watcher event would have — gone: marked deleted;
    /// not the file the document believes (nor the one last observed): read again.
    pub fn recheck_file(&mut self, path: &Path) {
        let path = normalize_path(path);
        let Some(&id) = self.by_path.get(&path) else { return };
        let Some(d) = self.docs.get(&id).filter(|d| d.is_ready() && d.disk.is_some()) else { return };
        if missing(self.fx.fs(), &path) {
            if !d.deleted_on_disk {
                let mut out = std::mem::take(&mut self.deferred);
                self.mark_remote_deleted(id, &mut out);
                self.deferred = out;
            }
            return;
        }
        let now = self.fx.fs().metadata(&path).ok().map(|m| stamp_of(&m));
        if now != d.disk && !(d.conflict && now == d.disk_now) || d.deleted_on_disk {
            self.request(id, Req::Reload);
        }
    }

    pub fn recheck_after_move(&mut self, id: DocId) {
        let Some(d) = self.docs.get(&id) else { return };
        let Some(p) = d.path() else { return };
        if d.disk.is_none() && !d.deleted_on_disk {
            // Never had a file (a new document, a Save As not written yet). A file at its
            // name now is not the document's: "changed on disk" (found by the model test:
            // the refusal of its Save As had been cancelled by a delete that then failed).
            // (Not while a save of it is on its way: the file there may be its own.)
            let saving = self.save_pending(id);
            let there = self.fx.fs().metadata(p).ok().map(|m| stamp_of(&m));
            if let (Some(now), Some(d)) = (there, self.docs.get_mut(&id))
                && !d.conflict
                && !saving
                && d.saving.is_none()
            {
                d.conflict = true;
                d.disk_now = Some(now);
            }
            return;
        }
        if missing(self.fx.fs(), p) {
            let mut out = std::mem::take(&mut self.deferred);
            self.mark_remote_deleted(id, &mut out);
            self.deferred = out;
        } else if self.fx.fs().metadata(p).ok().map(|m| stamp_of(&m)).is_some_and(|now| Some(now) != d.disk) {
            self.request_quiet(id, Req::Reload);
        }
    }

    /// The head of the lane of `id` is its own rename / move (the file is being moved).
    pub fn rebinding(&self, id: DocId) -> bool {
        self.lanes.get(&id).and_then(|l| l.head.as_ref()).is_some_and(|h| matches!(h.req, Req::Rebind { .. }))
    }
}

// ------------------------------------------------------------------------- remote documents

impl DocStore {
    /// Attach the documents service of a (re)connected remote host. Every open remote
    /// document is watched again and re-validated (stat: unchanged -> nothing; changed ->
    /// the normal external-change flow; gone -> marked deleted); loads that failed because
    /// the link was down run again. Work of an older backend that never got an answer is
    /// failed first (nothing waits forever).
    pub fn attach_remote(&mut self, conn: &ferrum_remote::Connection, generation: u64, ident: RemoteIdent) {
        self.detach_remote("the connection was replaced");
        let capable = conn.server_has(ferrum_remote_proto_caps::SAVE_TWO_PHASE) && conn.server_has(ferrum_remote_proto_caps::DOC_IDENTITY) && conn.server_has(ferrum_remote_proto_caps::SAVE_GUARD);
        if !capable {
            log::warn!("remote: the server lacks the two-phase save / document identity / save guard: remote documents are read-only");
        }
        let docs = ferrum_remote::RemoteDocs::new(conn, self.waker.clone());
        let watcher = ferrum_remote::RemoteWatcher::new(conn, self.waker.clone());
        self.remote = Some(RemoteBackend { generation, docs, watcher, ops: HashMap::new(), capable });
        self.remote_ident = Some(ident);
        let ids: Vec<DocId> = self.docs.values().filter(|d| d.remote.is_some()).map(|d| d.id).collect();
        for id in ids {
            let Some(d) = self.docs.get(&id) else { continue };
            let Some(r) = d.remote.clone() else { continue };
            if let Some(b) = &self.remote {
                b.watcher.watch_file(&r);
            }
            if self.retry_load.remove(&id) {
                if let Some(d) = self.docs.get_mut(&id) {
                    d.load = LoadState::Loading;
                    d.read_only = None;
                }
                self.queue_load(id);
            } else if d.is_ready() {
                self.remote_stat(id, StatWhy::Revalidate);
            }
        }
    }

    /// The remote host's connection is gone (or replaced): fail what is still waiting for
    /// it (saves stay dirty, loads are retried after the next connect) and drop the backend.
    pub fn detach_remote(&mut self, why: &str) {
        let mut out = Vec::new();
        self.poll_remote(&mut out);
        let Some(mut b) = self.remote.take() else { return };
        for (_, op) in b.ops.drain() {
            self.in_flight = self.in_flight.saturating_sub(1);
            match op {
                RemoteOp::Load { doc, reload: None } => self.remote_load_failed(doc, ferrum_remote::code::DISCONNECTED, why),
                RemoteOp::Load { doc, reload: Some(token) } => {
                    if self.head_is_revert(doc, token) {
                        self.revert_failed.push((doc, format!("the connection was lost ({why})")));
                    }
                    self.finish_op(doc, token);
                }
                RemoteOp::Stat { .. } => {}
                RemoteOp::Resource => {
                    // (its id is no longer known here: the edit job sees a dead backend)
                }
                RemoteOp::Save { doc, state_id, allowed_lossy, path_gen, path, token, .. } => {
                    let _ = self.save_tx.send(SaveDone {
                        doc,
                        state_id,
                        result: Err(SaveFailure::RemoteIncomplete { why: why.to_string(), maybe_written: false }),
                        allowed_lossy,
                        written: None,
                        text: None,
                        path_gen,
                        target: Some(HostPath::Remote(path)),
                        token,
                        recorded: None,
                        partial: None,
                    });
                    self.in_flight += 1; // drained (and decremented) by `poll`
                }
            }
        }
        // Events produced above (load failures) are re-queued for the next poll.
        let _ = out;
    }

    /// The backend's generation (`None`: no live remote documents service).
    pub fn remote_generation(&self) -> Option<u64> {
        self.remote.as_ref().filter(|b| b.docs.dead().is_none()).map(|b| b.generation)
    }

    /// The journal key of remote path `p` (`wsl+Ubuntu:/home/..`).
    pub fn remote_key(&self, p: &RemotePath) -> Option<String> {
        self.remote_ident.as_ref().map(|i| i.key_of(p))
    }

    /// Open (or find) the remote document of `path`. Loading happens through the server; a
    /// missing file opens as an empty document that will be created on save. Without a
    /// live backend the document opens in the "failed" state and loads after reconnecting.
    pub fn open_remote(&mut self, path: &RemotePath) -> DocId {
        let path = crate::host::path::normalize_remote(path);
        if let Some(id) = self.by_remote(&path) {
            return id;
        }
        if self.collab.is_some() {
            return self.open_collab(&path);
        }
        let mut b = Buffer::new();
        b.tab_width = self.tab_width;
        let id = self.new_doc(b, LoadState::Loading);
        if let Some(d) = self.docs.get_mut(&id) {
            d.remote = Some(path.clone());
        }
        self.by_remote.insert(path.clone(), id);
        if let Some(b) = &self.remote {
            b.watcher.watch_file(&path);
        }
        self.first_load.insert(id);
        self.queue_load(id);
        id
    }

    /// A collaboration guest window: the document at the host's virtual `path`, loaded from
    /// the host's snapshot (`crate::collab::docs`). Read-only until it is loaded, and for now
    /// afterwards too.
    fn open_collab(&mut self, path: &RemotePath) -> DocId {
        let mut b = Buffer::new();
        b.tab_width = self.tab_width;
        let id = self.new_doc(b, LoadState::Loading);
        if let Some(d) = self.docs.get_mut(&id) {
            d.remote = Some(path.clone());
            d.collab = true;
            d.read_only = Some(crate::collab::docs::READ_ONLY.into());
        }
        self.by_remote.insert(path.clone(), id);
        if let Some(c) = self.collab.as_mut() {
            c.open(id, path);
        }
        id
    }

    /// Attach a collaboration guest's documents channel (the window joined a session).
    pub fn attach_collab(&mut self, backend: crate::collab::docs::CollabBackend, ident: RemoteIdent) {
        self.collab = Some(backend);
        self.remote_ident = Some(ident);
    }

    /// A collaboration guest rejoined: its documents continue on the new channel.
    pub fn collab_reattach(&mut self, chan: ferrum_remote::CollabChannel, resumed: bool, ident: RemoteIdent) {
        if let Some(c) = self.collab.as_mut() {
            c.reattach(chan, resumed, &mut self.docs);
        }
        self.remote_ident = Some(ident);
    }

    /// The collaboration guest's documents as dump-state shows them.
    pub fn collab_dump(&self) -> serde_json::Value {
        self.collab.as_ref().map_or(serde_json::Value::Null, |c| c.dump(&self.docs))
    }

    /// The collaboration guest's connection is gone: its documents stay, read-only.
    pub fn collab_detach(&mut self) {
        if let Some(c) = self.collab.as_mut() {
            c.detach(&mut self.docs);
        }
    }

    /// Ctrl+S on a collaboration guest's document: the host saves it.
    pub fn collab_save(&mut self, id: DocId) -> bool {
        self.collab.as_mut().is_some_and(|c| c.save(id))
    }

    /// Ask the host for a fresh snapshot of a guest's document.
    pub fn collab_resync(&mut self, id: DocId) {
        if let Some(c) = self.collab.as_mut() {
            c.resync(id, &mut self.docs);
        }
    }

    /// A collaboration guest's documents: the end of a UI turn sends this turn's edits.
    /// What it integrated (ops that waited for an atomic hold) is reported at
    /// the next poll.
    pub fn collab_end_of_turn(&mut self) {
        let Some(c) = self.collab.as_mut() else { return };
        let before = self.deferred.len();
        c.flush(&mut self.docs, &mut self.deferred);
        if self.deferred.len() > before {
            (self.waker)();
        }
    }

    /// Bind remote document `id` to `new` (canonical path, explorer move, Save As within
    /// the host, LSP rename). Returns the old path.
    pub fn rebind_remote(&mut self, id: DocId, new: &RemotePath) -> Option<RemotePath> {
        let new = crate::host::path::normalize_remote(new);
        let d = self.docs.get_mut(&id)?;
        let old = d.remote.replace(new.clone());
        d.untitled = None;
        d.deleted_on_disk = false;
        d.path_gen += 1;
        // An unknown save outcome was about the old path.
        d.save_uncertain = None;
        if let Some(o) = &old {
            if self.by_remote.get(o) == Some(&id) {
                self.by_remote.remove(o);
            }
            if let Some(b) = &self.remote {
                b.watcher.unwatch_file(o);
            }
        }
        if let Some(b) = &self.remote {
            b.watcher.watch_file(&new);
        }
        self.by_remote.insert(new, id);
        old
    }

    /// Turn an untitled (or local) document into a remote file document at `path` (Save
    /// As into the distro).
    pub fn bind_remote_new(&mut self, id: DocId, path: &RemotePath) {
        if let Some(d) = self.docs.get_mut(&id) {
            let local = d.buffer.path().map(Path::to_path_buf);
            d.buffer.set_path(None);
            if let Some(l) = local
                && self.by_path.get(&l) == Some(&id)
            {
                self.by_path.remove(&l);
            }
        }
        self.rebind_remote(id, path);
    }

    /// Is the head `token` of the lane of `doc` a Revert?
    fn head_is_revert(&self, doc: DocId, token: Token) -> bool {
        self.lanes.get(&doc).and_then(|l| l.head.as_ref()).is_some_and(|h| h.token == token && matches!(h.req, Req::Revert { .. }))
    }

    /// `reload`: the lane operation of a re-read (`None`: the first load). False when
    /// nothing will answer (a re-read while not connected).
    fn spawn_remote_load(&mut self, id: DocId, reload: Option<Token>) -> bool {
        let Some(path) = self.docs.get(&id).and_then(|d| d.remote.clone()) else { return false };
        match self.remote.as_mut().filter(|b| b.docs.dead().is_none()) {
            Some(b) => {
                let rid = b.docs.load_raw(&path);
                b.ops.insert(rid, RemoteOp::Load { doc: id, reload });
                self.in_flight += 1;
                true
            }
            None if reload.is_some() => false,
            None => {
                let why = self.remote_ident.as_ref().map_or_else(|| "not connected".to_string(), |i| format!("not connected to {}", i.label));
                self.remote_load_failed(id, ferrum_remote::code::DISCONNECTED, &why);
                true
            }
        }
    }

    fn remote_stat(&mut self, id: DocId, why: StatWhy) {
        let Some(path) = self.docs.get(&id).and_then(|d| d.remote.clone()) else { return };
        if let Some(b) = self.remote.as_mut().filter(|b| b.docs.dead().is_none()) {
            let rid = b.docs.stat(&path);
            b.ops.insert(rid, RemoteOp::Stat { doc: id, why });
            self.in_flight += 1;
        }
    }

    /// A remote load failed: a missing file is a new (empty) document — or, when journals
    /// are left for it, recovered without disk text; a link failure is retried after the
    /// next connect; anything else leaves the document failed (read-only, message shown).
    fn remote_load_failed(&mut self, id: DocId, code: u16, message: &str) {
        let first = self.first_load.remove(&id);
        let key = self.docs.get(&id).and_then(|d| d.remote.clone()).and_then(|r| self.remote_key(&r));
        if remote_missing(code) {
            let jdir = if first { key.as_deref().and_then(|k| self.journal_dir_for_key(k)) } else { None };
            match jdir {
                Some(dir) => {
                    // Recovery reads local journal files: on a loader thread.
                    let tx = self.load_tx.clone();
                    let waker = self.waker.clone();
                    self.in_flight += 1;
                    let ok = self.fx.spawn("ferrum-load", Box::new(move || {
                        let _ = tx.send(LoadMsg::Open(id, Ok(load_journal_only(&dir, None))));
                        waker();
                    }));
                    if !ok {
                        self.in_flight -= 1;
                    }
                }
                None => {
                    if let Some(d) = self.docs.get_mut(&id) {
                        d.load = LoadState::Ready;
                        d.disk = None;
                    }
                    self.detect_language(id);
                    let _ = self.load_tx.send(LoadMsg::NewRemote(id));
                }
            }
            return;
        }
        if code == ferrum_remote::code::DISCONNECTED || code == ferrum_remote::code::TIMEOUT {
            self.retry_load.insert(id);
            if first {
                self.first_load.insert(id);
            }
        }
        let _ = self.load_tx.send(LoadMsg::Open(id, Err(message.to_string())));
        self.in_flight += 1;
    }

    fn start_remote_save(&mut self, id: DocId, token: Token, opts: SaveOptions, journal: Option<crate::journal::SaveHook>, overwrite: bool, overwrite_of: Option<Option<ferrum_text::FileStamp>>) -> Result<(), SaveFailure> {
        let label = self.remote_ident.as_ref().map(|i| i.label.clone()).unwrap_or_else(|| "WSL".into());
        let Some(d) = self.docs.get_mut(&id) else {
            return Err(SaveFailure::Other("no such document".into()));
        };
        let Some(path) = d.remote.clone() else {
            return Err(SaveFailure::Other("not a remote document".into()));
        };
        let Some(b) = self.remote.as_mut().filter(|b| b.docs.dead().is_none()) else {
            return Err(SaveFailure::NotConnected(label));
        };
        if !b.capable {
            return Err(SaveFailure::Other(format!("the Ferrum server in {label} is too old to save documents safely; reconnect to update it")));
        }
        let snap = d.buffer.content_snapshot_with(&opts, &path.display()).map_err(|e| SaveFailure::from_err(&e))?;
        let allowed_lossy = opts.allow_lossy;
        // The same identity guard as a local save, checked BY THE SERVER (where
        // the file is): what this document believes is on disk travels with the save.
        let opts = opts.with_guard_of(d.disk.map(|s| s.file_stamp()), overwrite, overwrite_of);
        d.saving = Some(snap.state_id);
        let path_gen = d.path_gen;
        let written = Arc::new(Mutex::new(None));
        let w2 = written.clone();
        let (encoding, line_ending) = (snap.encoding, snap.line_ending);
        let state_id = snap.state_id;
        let rope = snap.rope.clone();
        // The saved record is durable in the journal BEFORE the server renames (the gate runs
        // on the save thread, between the server's prepare and our commit).
        let mismatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let m2 = mismatch.clone();
        let gate: ferrum_remote::SaveGate = Box::new(move |w| {
            // The server's prepared bytes must be exactly the encoding of what we sent
            // (computed here, on the save thread) before anything is recorded or committed.
            if !prepared_matches(&snap, w) {
                log::warn!("remote save: the server prepared {} bytes that are not the text sent; the save is aborted", w.len);
                m2.store(true, std::sync::atomic::Ordering::SeqCst);
                return false;
            }
            if let Some(j) = &journal {
                j.record(w, &snap);
            }
            *w2.lock().unwrap_or_else(|e| e.into_inner()) = Some((*w, TextIdent::of(&snap.rope), journal.as_ref().and_then(|j| j.proof())));
            crate::journal::faults::hit("save.beforeCommit");
            true
        });
        let rid = b.docs.save_gated(&path, &rope, line_ending, encoding, opts, true, gate);
        b.ops.insert(rid, RemoteOp::Save { doc: id, state_id, allowed_lossy, written, encoding, line_ending, mismatch, path_gen, path, token });
        self.in_flight += 1;
        Ok(())
    }

    /// Drain the remote backend (from `poll`): results become the local loader / saver
    /// messages, watcher events re-read or stat the open documents.
    fn poll_remote(&mut self, out: &mut Vec<StoreEvent>) {
        let Some(b) = self.remote.as_mut() else { return };
        let events = b.docs.poll();
        let fs = b.watcher.poll();
        for ev in events {
            let Some(b) = self.remote.as_mut() else { return };
            let Some(op) = b.ops.remove(&ev.id()) else { continue };
            self.in_flight = self.in_flight.saturating_sub(1);
            match (op, ev) {
                (RemoteOp::Load { doc, reload }, ferrum_remote::DocEvent::LoadedRaw { bytes, stamp, readonly, canonical, ident, .. }) => {
                    let first = self.first_load.remove(&doc);
                    let key = canonical.as_ref().or(self.docs.get(&doc).and_then(|d| d.remote.as_ref())).and_then(|r| self.remote_key(r));
                    let jdir = if first && reload.is_none() { key.as_deref().and_then(|k| self.journal_dir_for_key(k)) } else { None };
                    let tx = self.load_tx.clone();
                    let waker = self.waker.clone();
                    self.in_flight += 1;
                    // Decode (and recover) on a loader thread, exactly like a local load.
                    let ok = self.fx.spawn("ferrum-load", Box::new(move || {
                        let res = load_bytes(bytes, None, jdir, ident).map(|(buffer, ident, restored)| Loaded {
                            text: Some(TextIdent::of(buffer.rope())),
                            buffer,
                            stamp: Some(stamp_from_remote(stamp)),
                            ident: Some(ident),
                            restored,
                            canonical,
                            readonly,
                            unreachable: None,
                        });
                        let _ = tx.send(match reload {
                            Some(token) => LoadMsg::Reload(doc, token, res),
                            None => LoadMsg::Open(doc, res),
                        });
                        waker();
                    }));
                    if !ok {
                        self.in_flight -= 1;
                    }
                }
                (RemoteOp::Load { doc, reload }, ferrum_remote::DocEvent::LoadFailed { code, message, .. }) => {
                    if let Some(token) = reload {
                        if self.head_is_revert(doc, token) {
                            out.push(StoreEvent::RevertFailed(doc, message.clone()));
                        }
                        self.finish_op(doc, token);
                        if remote_missing(code) {
                            self.mark_remote_deleted(doc, out);
                        } else {
                            log::debug!("remote reload failed: {message}");
                        }
                    } else {
                        self.remote_load_failed(doc, code, &message);
                    }
                }
                (RemoteOp::Save { doc, state_id, allowed_lossy, written, encoding, line_ending, mismatch, path_gen, path, token }, ev) => {
                    let wt = *written.lock().unwrap_or_else(|e| e.into_inner());
                    let (w, text, recorded) = (wt.map(|x| x.0), wt.map(|x| x.1), wt.and_then(|x| x.2));
                    let ident = w.map(|w| ferrum_text::oplog::DiskIdentity::from_parts(w.len, w.hash, encoding, line_ending, false, false));
                    let result = match ev {
                        ferrum_remote::DocEvent::Saved { stamp, .. } => {
                            crate::journal::faults::hit("save.afterRename");
                            Ok(stamp_from_remote(stamp))
                        }
                        ferrum_remote::DocEvent::SaveFailed { failure, committed, prepared, .. } => {
                            if committed
                                && let (Some(p), Some(d)) = (prepared, self.docs.get_mut(&doc))
                            {
                                d.save_uncertain = Some((state_id, p, text, recorded));
                            }
                            Err(match failure {
                                ferrum_remote::SaveFailure::ReadOnly => SaveFailure::ReadOnly,
                                ferrum_remote::SaveFailure::Lossy => SaveFailure::Lossy,
                                ferrum_remote::SaveFailure::Timeout => SaveFailure::RemoteIncomplete { why: "the WSL server did not answer in time".into(), maybe_written: committed },
                                ferrum_remote::SaveFailure::Disconnected(why) => SaveFailure::RemoteIncomplete { why: format!("the connection was lost ({why})"), maybe_written: committed },
                                ferrum_remote::SaveFailure::Other(m) => SaveFailure::Other(m),
                                // The server's guard refused: the normal "changed on disk" flow.
                                ferrum_remote::SaveFailure::Changed { written, found } => SaveFailure::Changed { written, found: found.map(stamp_from_remote) },
                            })
                        }
                        _ => Err(SaveFailure::Other("unexpected answer".into())),
                    };
                    let result = if mismatch.load(std::sync::atomic::Ordering::SeqCst) {
                        Err(SaveFailure::Other("the WSL server prepared different bytes than the text sent; nothing was saved".into()))
                    } else {
                        result
                    };
                    let text = if result.is_ok() { text } else { None };
                    let _ = self.save_tx.send(SaveDone { doc, state_id, result, allowed_lossy, written: ident, text, path_gen, target: Some(HostPath::Remote(path)), token, recorded, partial: None });
                    self.in_flight += 1;
                }
                (RemoteOp::Resource, ferrum_remote::DocEvent::ResourceOpDone { id, result }) => {
                    self.resource_results.insert(id, result);
                }
                (RemoteOp::Stat { doc, why }, ferrum_remote::DocEvent::Stat { stamp, failed, .. }) => {
                    // A stat that could not be answered (timeout, lost link) says nothing about
                    // the file: never "deleted". A reconnect re-validates everything anyway.
                    if failed {
                        continue;
                    }
                    let Some(d) = self.docs.get(&doc) else { continue };
                    let now = stamp.map(stamp_from_remote);
                    match now {
                        None if why != StatWhy::AfterSave || d.disk.is_some() => {
                            if !d.deleted_on_disk && !self.save_pending(doc) {
                                self.mark_remote_deleted(doc, out);
                            }
                        }
                        None => {}
                        Some(n) => {
                            let changed = d.disk != Some(n) || d.deleted_on_disk || d.save_uncertain.is_some();
                            if changed {
                                self.request_quiet(doc, Req::Reload);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if fs.is_empty() {
            return;
        }
        let mut seen = HashSet::new();
        for e in fs {
            let Some(id) = self.by_remote.get(&e.path).copied() else { continue };
            if !seen.insert(id) {
                continue;
            }
            let Some(d) = self.docs.get(&id) else { continue };
            if !d.is_ready() {
                continue;
            }
            if e.kind == ferrum_workspace::FsEventKind::Removed {
                if !self.save_pending(id) && !self.rebinding(id) {
                    self.remote_stat(id, StatWhy::Removed);
                }
            } else {
                self.request_quiet(id, Req::Reload);
            }
        }
    }

    /// The journal folder of a remote key: its own, else the one an alias names (an older
    /// spelling of the distribution name).
    fn journal_dir_for_key(&self, k: &str) -> Option<PathBuf> {
        journal_dir_remote(self.journal_root.as_deref(), k).or_else(|| self.remote_key_alias.get(k).and_then(|a| journal_dir_remote(self.journal_root.as_deref(), a)))
    }

    fn mark_remote_deleted(&mut self, id: DocId, out: &mut Vec<StoreEvent>) {
        if let Some(d) = self.docs.get_mut(&id)
            && !d.deleted_on_disk
        {
            // (Observed, not believed: `d.disk` stays the stamp of the file the buffer came
            // from; a save then creates the file without ever replacing one that appears.)
            d.deleted_on_disk = true;
            out.push(StoreEvent::RemoteDeleted(id));
        }
    }

    /// Remote work in flight that the scripted `settle` should wait for.
    pub fn remote_busy(&self) -> bool {
        self.remote.as_ref().is_some_and(|b| !b.ops.is_empty())
    }

    /// Run one LSP resource operation on the remote host (result through
    /// [`DocStore::take_remote_resource_results`]).
    pub fn remote_resource_op(&mut self, op: &ferrum_remote::RemoteResourceOp, roots: &[RemotePath]) -> Option<u64> {
        let b = self.remote.as_mut().filter(|b| b.docs.dead().is_none())?;
        let id = b.docs.resource_op(op, roots);
        b.ops.insert(id, RemoteOp::Resource);
        self.in_flight += 1;
        Some(id)
    }

    /// The result of a remote resource operation, once it arrived.
    pub fn take_remote_resource_result(&mut self, id: u64) -> Option<Result<ferrum_remote::ResourceApplied, String>> {
        self.resource_results.remove(&id)
    }
}

/// Capability names (re-exported here so the store does not depend on the proto crate).
mod ferrum_remote_proto_caps {
    pub const SAVE_TWO_PHASE: &str = "save-two-phase";
    pub const SAVE_GUARD: &str = "save-guard";
    pub const DOC_IDENTITY: &str = "doc-identity";
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Wait (deadline, no sleeping) for the next wake the store's workers raise.
    fn wait_wake(rx: &Receiver<()>) {
        rx.recv_timeout(Duration::from_secs(10)).expect("worker wake");
    }

    /// An external write that lands while our save is in flight (its watcher event is ignored
    /// because `saving` is set) must still be noticed once the save completes.
    #[test]
    fn external_write_during_a_save_is_detected_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x\n").unwrap();
        let (tx, rx) = unbounded::<()>();
        let mut store = DocStore::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        let id = store.open(&path);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !store.get(id).is_some_and(|d| d.is_ready()) {
            assert!(Instant::now() < deadline, "load");
            wait_wake(&rx);
            store.poll();
        }
        while rx.try_recv().is_ok() {}
        store.start_save(id, None, SaveOptions::default(), None).unwrap();
        wait_wake(&rx); // the worker finished writing; its result is not drained yet
        // Someone else writes the file now (different length, so a different stamp).
        std::fs::write(&path, "written by another program\n").unwrap();
        let mut events = store.poll();
        let mut reloaded = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            reloaded |= events.iter().any(|e| matches!(e, StoreEvent::Reloaded { .. } | StoreEvent::ExternalConflict(_)));
            if reloaded {
                break;
            }
            assert!(Instant::now() < deadline, "the external write was never noticed");
            wait_wake(&rx);
            events = store.poll();
        }
    }

    fn ready_store(path: &Path) -> (DocStore, Receiver<()>, DocId) {
        let (tx, rx) = unbounded::<()>();
        let mut store = DocStore::new(Arc::new(move || {
            let _ = tx.send(());
        }));
        let id = store.open(path);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !store.get(id).is_some_and(|d| d.is_ready()) {
            assert!(Instant::now() < deadline, "load");
            wait_wake(&rx);
            store.poll();
        }
        while rx.try_recv().is_ok() {}
        assert!(store.lane(id).is_none(), "the load's lane is gone once it landed");
        (store, rx, id)
    }

    /// Drive the store as the workbench does until the lane of `id` is empty: a save at the
    /// head is prepared from the document as it is then; a landed revert replaces the text.
    fn drive(store: &mut DocStore, rx: &Receiver<()>, id: DocId) -> Vec<&'static str> {
        let mut order = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut events = store.pump();
        loop {
            for e in std::mem::take(&mut events) {
                match e {
                    StoreEvent::PrepareSave { doc, token, req } => {
                        order.push("save prepared");
                        store.start_write(doc, token, req.opts, None, req.overwrite, req.overwrite_of).unwrap();
                    }
                    StoreEvent::Reloaded { doc, new, revert: true, .. } => {
                        order.push("revert landed");
                        let d = store.get_mut(doc).unwrap();
                        let len = d.buffer.len_bytes();
                        d.buffer.edit(&[(0..len, new.text().as_str())]);
                    }
                    StoreEvent::Saved { .. } => order.push("saved"),
                    StoreEvent::SaveFailed(_, e) => panic!("save failed: {e:?}"),
                    StoreEvent::RevertSkipped(_) => order.push("revert skipped"),
                    StoreEvent::RevertStale(_) => order.push("revert stale"),
                    _ => {}
                }
            }
            events = store.pump();
            if !events.is_empty() {
                continue;
            }
            if store.lane(id).is_none() {
                return order;
            }
            assert!(Instant::now() < deadline, "the lane never emptied: {:?}", store.lane(id));
            let _ = rx.recv_timeout(Duration::from_millis(200));
            events = store.poll();
        }
    }

    /// A Save requested while a Revert of the document is
    /// being read is PREPARED only when the revert has landed — from the reverted buffer.
    /// One operation at a time: a revert's read can never land after a save of the same
    /// document wrote the file.
    #[test]
    fn a_save_requested_during_a_revert_is_prepared_from_the_reverted_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "base\n").unwrap();
        let (mut store, rx, id) = ready_store(&path);
        store.get_mut(id).unwrap().buffer.edit(&[(0..0, "WORK ")]);
        store.revert(id).unwrap();
        let Pushed::Queued(t) = store.request(id, Req::Save(SaveReq::new(lane::SaveKind::Manual))) else { panic!("queued behind the revert") };
        assert_eq!(store.request(id, Req::Save(SaveReq::new(lane::SaveKind::Manual))), Pushed::Absorbed(t), "two saves queued behind the revert are one");
        assert!(store.get(id).unwrap().saving.is_none(), "not started: the revert runs first");
        assert!(store.pump().is_empty(), "nothing to prepare while the revert is the head");
        let order = drive(&mut store, &rx, id);
        assert_eq!(order, ["revert landed", "save prepared", "saved"]);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "base\n", "the reverted text was saved, not the discarded work");
    }

    /// Save, type, Save while the first is being written: the second is
    /// queued and prepared when the first landed — the file ends with the newest text, the
    /// document clean. A Revert pressed after them finds nothing to revert.
    #[test]
    fn a_second_save_is_queued_behind_the_first_and_saves_the_newest_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "base\n").unwrap();
        let (mut store, rx, id) = ready_store(&path);
        let big = "a line of text\n".repeat(400_000);
        store.get_mut(id).unwrap().buffer.edit(&[(0..0, big.as_str())]);
        store.request(id, Req::Save(SaveReq::new(lane::SaveKind::Manual)));
        let ev = store.pump();
        let [StoreEvent::PrepareSave { token, req, .. }] = ev.as_slice() else { panic!("the first save is prepared at once") };
        store.start_write(id, *token, req.opts, None, false, None).unwrap();
        // While it is being written: type, save again, and press Revert.
        store.get_mut(id).unwrap().buffer.edit(&[(0..0, "NEWEST ")]);
        assert!(matches!(store.request(id, Req::Save(SaveReq::new(lane::SaveKind::Manual))), Pushed::Queued(_)));
        assert!(matches!(store.request(id, Req::Save(SaveReq::new(lane::SaveKind::AutoSave))), Pushed::Absorbed(_)));
        assert_eq!(store.request(id, Req::Reload), Pushed::Dropped, "the saves check the file themselves");
        store.revert(id).unwrap();
        let order = drive(&mut store, &rx, id);
        assert_eq!(order, ["saved", "save prepared", "saved", "revert skipped"]);
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("NEWEST a line of text"), "the newest text is on disk");
        assert!(!store.get(id).unwrap().is_dirty());
    }

    /// A save that lands for a document rebound meanwhile to ANOTHER NAME OF
    /// THE SAME FILE (a case-only rename on a case-insensitive file system; here: a second
    /// hard link) is a save of the document's file — never "saved elsewhere".
    #[test]
    fn a_save_landing_under_another_name_of_the_same_file_is_not_saved_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("name.txt"), dir.path().join("NAME2.txt"));
        std::fs::write(&a, "base\n").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        let (mut store, rx, id) = ready_store(&a);
        let big = "a line of text\n".repeat(300_000);
        store.get_mut(id).unwrap().buffer.edit(&[(0..0, big.as_str())]);
        store.start_save(id, None, SaveOptions::new(), None).unwrap();
        store.rebind(id, &b); // (directly, outside the lane: what the guard is for)
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut events = Vec::new();
        while store.lane(id).is_some() {
            assert!(Instant::now() < deadline);
            let _ = rx.recv_timeout(Duration::from_millis(200));
            events.extend(store.poll());
        }
        assert!(events.iter().any(|e| matches!(e, StoreEvent::Saved { .. })), "saved");
        assert!(!events.iter().any(|e| matches!(e, StoreEvent::SavedElsewhere { .. })), "not elsewhere: the same file");
        assert!(!store.get(id).unwrap().is_dirty());
        assert!(std::fs::read_to_string(&b).unwrap().starts_with("a line of text"));
    }

    /// The file is renamed away and a NEW file created at its name while the
    /// save is being written: the save never replaces the new file; its text is kept next
    /// to it and the failure says where.
    #[test]
    fn a_save_never_replaces_a_file_that_is_not_the_one_it_was_prepared_for() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "base\n").unwrap();
        let (mut store, rx, id) = ready_store(&path);
        store.get_mut(id).unwrap().buffer.edit(&[(0..0, "WORK ")]);
        // Another program replaced the file (same length and time would not help it: another
        // inode) before the save was prepared: the save does not write at all.
        std::fs::rename(&path, dir.path().join("b.txt")).unwrap();
        std::fs::write(&path, "new!\n").unwrap();
        store.start_save(id, None, SaveOptions::new(), None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let failure = loop {
            if let Some(StoreEvent::SaveFailed(_, f)) = store.poll().into_iter().find(|e| matches!(e, StoreEvent::SaveFailed(..))) {
                break f;
            }
            assert!(Instant::now() < deadline);
            let _ = rx.recv_timeout(Duration::from_millis(200));
        };
        assert!(matches!(failure, SaveFailure::Changed { written: false, found: Some(_) }), "{failure:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new!\n", "the new file is untouched");
        assert!(store.get(id).unwrap().is_dirty());
    }
}

#[cfg(test)]
mod prepared_tests {
    /// What a remote server prepared is checked against the encoding of the text sent
    /// (the same encoder the local save writes with: BOM, CRLF, UTF-16), so a server that
    /// prepared anything else never makes the saved record durable.
    #[test]
    fn prepared_identity_is_the_encoding_of_the_text_sent() {
        let t = tempfile::tempdir().unwrap();
        for (enc, le) in [(ferrum_text::Encoding::Utf8, ferrum_text::LineEnding::Lf), (ferrum_text::Encoding::Utf8Bom, ferrum_text::LineEnding::Crlf), (ferrum_text::Encoding::Utf16Le, ferrum_text::LineEnding::Crlf)] {
            let p = t.path().join(format!("{enc:?}.txt"));
            let mut b = ferrum_text::Buffer::new();
            b.set_path(Some(p.clone()));
            b.edit(&[(0..0, "line one\nline two é\n")]);
            b.set_encoding(enc);
            b.set_line_ending(le);
            let snap = b.save_snapshot().unwrap();
            let seen = std::cell::Cell::new(None);
            snap.write_with_hook(&ferrum_text::SaveOptions::new(), &|w: &ferrum_text::WrittenBytes| seen.set(Some(*w))).unwrap();
            let w = seen.get().unwrap();
            assert!(super::prepared_matches(&snap, &w), "{enc:?}: what a correct server prepares matches");
            assert_eq!(w.len, std::fs::metadata(&p).unwrap().len());
            assert!(!super::prepared_matches(&snap, &ferrum_text::WrittenBytes { len: w.len, hash: w.hash ^ 1, in_place: false }), "another hash");
            assert!(!super::prepared_matches(&snap, &ferrum_text::WrittenBytes { len: w.len + 1, hash: w.hash, in_place: false }), "another length");
        }
    }
}
