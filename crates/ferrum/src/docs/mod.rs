//! Document store: one [`Document`] (buffer + syntax + language + disk state) per file,
//! shared by every editor view showing it. Loading and saving run on worker threads.

pub mod bus;
pub mod diff;
pub mod syntax;

use crate::workbench::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_syntax::{Language, LanguageRegistry, ScopeId};
use ferrum_text::commands::EditConfig;
use ferrum_text::{Buffer, SaveError, SaveOptions, TextEdit, decode_bytes_with_report};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use syntax::SyntaxHandle;

pub type DocId = u32;

/// Files above this size get no syntax highlighting (like VS Code's large file mode).
pub const LARGE_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Files above this size are refused.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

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
}

/// Spans of one line: (start col, end col, scope), byte columns.
pub type LineSpans = Arc<[(u32, u32, ScopeId)]>;

#[derive(Default)]
pub struct HighlightCache {
    generation: u64,
    lines: HashMap<u32, LineSpans>,
}

pub struct Document {
    pub id: DocId,
    pub buffer: Buffer,
    pub language: &'static Language,
    pub syntax: Option<SyntaxHandle>,
    pub load: LoadState,
    /// Why the document is read-only, if it is.
    pub read_only: Option<String>,
    pub untitled: Option<u32>,
    pub disk: Option<DiskStamp>,
    /// A save of this state id is in flight.
    pub saving: Option<u64>,
    pub large: bool,
    pub hl: HighlightCache,
    /// The file changed on disk while the buffer had unsaved changes.
    pub conflict: bool,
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
}

impl Document {
    pub fn path(&self) -> Option<&Path> {
        self.buffer.path()
    }

    /// Tab title: file name, virtual name or `Untitled-N`.
    pub fn title(&self) -> String {
        if let Some(v) = &self.virtual_name {
            return v.clone();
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

    /// Unsaved changes (virtual documents never have any: they are not files).
    pub fn is_dirty(&self) -> bool {
        self.load == LoadState::Ready
            && self.virtual_name.is_none()
            && (self.buffer.is_dirty() || (self.untitled.is_some() && !self.buffer.is_empty()))
    }

    pub fn is_ready(&self) -> bool {
        self.load == LoadState::Ready
    }

    /// A virtual (non-file) document (see [`Document::virtual_name`]).
    pub fn is_virtual(&self) -> bool {
        self.virtual_name.is_some()
    }

    /// Line comment token of the language.
    pub fn line_comment(&self) -> Option<&'static str> {
        self.language.line_comment
    }

    /// Cached highlight spans for `row`.
    pub fn line_spans(&self, row: u32) -> Option<&LineSpans> {
        self.hl.lines.get(&row)
    }

    /// Fill the highlight cache for `rows` (visible window) from the latest tree, if
    /// it matches the current text. Cheap when already cached.
    pub fn ensure_highlights(&mut self, rows: Range<u32>) {
        let Some(syn) = &self.syntax else { return };
        let generation = syn.generation();
        if generation != self.hl.generation {
            // Only drop the cache once the new tree matches the current text;
            // until then keep painting the (shifted) old spans.
            if syn.parsed_version() == Some(self.buffer.version()) {
                self.hl.lines.clear();
                self.hl.generation = generation;
            } else {
                return;
            }
        }
        let missing: Vec<u32> = rows.clone().filter(|r| !self.hl.lines.contains_key(r)).collect();
        let (Some(&first), Some(&last)) = (missing.first(), missing.last()) else {
            return;
        };
        if self.hl.lines.len() > 4000 {
            self.hl.lines.clear();
        }
        let start = self.buffer.line_start(first);
        let end = self.buffer.line_end(last);
        let Some(spans) = syn.highlights(start..end.max(start + 1), self.buffer.version()) else {
            return;
        };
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
            let old = std::mem::take(&mut self.hl.lines);
            for (row, spans) in old {
                if row < first {
                    self.hl.lines.insert(row, spans);
                } else if row > old_last {
                    self.hl.lines.insert((row as i64 + delta) as u32, spans);
                } else if row == first && delta == 0 {
                    // Same line edited: keep (slightly stale) spans until the reparse.
                    self.hl.lines.insert(row, spans);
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
    /// The file has recovery data but cannot be reached (why): not opened, data untouched.
    unreachable: Option<String>,
}

enum LoadMsg {
    Open(DocId, Result<Loaded, String>),
    Reload(DocId, Result<Loaded, String>),
}

/// Result of a background save.
pub struct SaveDone {
    pub doc: DocId,
    pub state_id: u64,
    pub result: Result<DiskStamp, SaveFailure>,
    pub allowed_lossy: bool,
    /// Identity of the bytes written.
    pub written: Option<ferrum_text::oplog::DiskIdentity>,
}

/// Why a save failed (the first two can be retried with an override).
#[derive(Clone, Debug, PartialEq)]
pub enum SaveFailure {
    ReadOnly,
    Lossy,
    Other(String),
}

impl SaveFailure {
    fn from_err(e: &anyhow::Error) -> SaveFailure {
        match e.downcast_ref::<SaveError>() {
            Some(SaveError::ReadOnly { .. }) => SaveFailure::ReadOnly,
            Some(SaveError::LossyEncoding { .. }) => SaveFailure::Lossy,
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
    Saved(DocId),
    SaveFailed(DocId, SaveFailure),
    /// The workbench applies it through the edit path and marks the document clean.
    Reloaded {
        doc: DocId,
        new: Box<Buffer>,
        ident: Option<ferrum_text::oplog::DiskIdentity>,
    },
    ExternalConflict(DocId),
    /// Loaded, but invalid bytes were replaced with U+FFFD.
    LoadedLossy(DocId),
    /// Leftover crash-recovery journals were found when the file was opened (after
    /// `Loaded`; the document's buffer is already the restored one when they applied).
    Recovered { doc: DocId, info: Box<crate::journal::restore::Restored> },
}

pub struct DocStore {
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
    pub registry: LanguageRegistry,
    pub tab_width: u32,
    /// Pending reload contents for conflicted docs (applied if the user chooses Reload).
    pending_reload: HashMap<DocId, Buffer>,
    pending_ident: HashMap<DocId, Option<ferrum_text::oplog::DiskIdentity>>,
    in_flight: usize,
    /// Where leftover crash-recovery journals are looked for when a file is opened (None:
    /// journaling disabled).
    pub journal_root: Option<PathBuf>,
}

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

fn stamp_of(meta: &std::fs::Metadata) -> DiskStamp {
    DiskStamp {
        mtime: meta.modified().ok(),
        len: meta.len(),
    }
}

/// The journal directory of `path` under `root`, if it exists (one stat).
pub fn journal_dir(root: Option<&Path>, path: &Path) -> Option<PathBuf> {
    let d = root?.join(crate::journal::dir_key_for_path(path));
    std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_dir()).then_some(d)
}

/// Background loader: kind / size checked before reading (`safe_read`: regular files only,
/// opened non-blocking, at most `MAX_FILE_BYTES` read even from files that report size 0).
/// With `journal`: the file's leftover crash-recovery journals are recovered against the
/// bytes just read (on this thread).
fn load_file(path: &Path, journal: Option<&Path>) -> Result<Loaded, String> {
    use ferrum_workspace::safe_read::{ReadError, ReadPolicy, Symlinks, read_file};
    let jdir = journal_dir(journal, path);
    if let Some(d) = &jdir {
        // Unreachable is not deleted is not changed: each is recovered (or not) differently.
        match crate::journal::restore_reach(path) {
            crate::journal::Reach::Present => {}
            crate::journal::Reach::Missing => {
                // Only the journal remains (the file was deleted / renamed, or never written).
                let mut base = Buffer::new();
                base.set_path(Some(path.to_path_buf()));
                let restored = crate::journal::restore::recover_dir(d, None, crate::journal::READ_CAP, || base);
                let mut buffer = Buffer::new();
                buffer.set_path(Some(path.to_path_buf()));
                return Ok(Loaded { buffer, stamp: None, ident: None, restored: restored.map(Box::new), unreachable: None });
            }
            crate::journal::Reach::Unreachable(why) => {
                // Folder not mounted, permission denied...: the journals are left exactly as
                // they are and looked at again when the file can be reached.
                let mut buffer = Buffer::new();
                buffer.set_path(Some(path.to_path_buf()));
                let r = crate::journal::restore::Restored::unreachable(path, why.clone());
                return Ok(Loaded { buffer, stamp: None, ident: None, restored: Some(Box::new(r)), unreachable: Some(why) });
            }
        }
    }
    let policy = ReadPolicy { max_bytes: MAX_FILE_BYTES, symlinks: Symlinks::Follow };
    let bytes = match read_file(path, &policy) {
        Ok(b) => b,
        Err(ReadError::TooLarge { len, .. }) => {
            return Err(format!("The file is too large to open ({} MB).", len / (1024 * 1024)));
        }
        Err(e) => return Err(format!("The file cannot be opened: {e}.")),
    };
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let head = &bytes[..bytes.len().min(8000)];
    let utf16 = head.starts_with(&[0xff, 0xfe]) || head.starts_with(&[0xfe, 0xff]);
    if !utf16 && head.contains(&0) {
        return Err("The file is not displayed in the text editor because it is either binary or uses an unsupported text encoding.".into());
    }
    let (len, hash) = (bytes.len() as u64, ferrum_text::hash::hash128(&bytes));
    // No journal at this path: one whose file moved here (same bytes) is restored here.
    let jdir = jdir.or_else(|| crate::journal::moved_match(journal, path, len, hash));
    let raw = jdir.as_ref().map(|_| bytes.clone());
    let (loaded, report) = decode_bytes_with_report(bytes);
    let ident = ferrum_text::oplog::DiskIdentity::from_parts(len, hash, loaded.encoding, loaded.line_ending, loaded.lossy, report.mixed_line_endings);
    let mut buffer = Buffer::from_loaded_with_report(loaded.clone(), report);
    buffer.set_path(Some(path.to_path_buf()));
    let restored = match (jdir, raw) {
        (Some(d), Some(raw)) => {
            let p = path.to_path_buf();
            crate::journal::restore::recover_dir(&d, Some(&raw), crate::journal::READ_CAP, move || {
                let mut b = Buffer::from_loaded_with_report(loaded, report);
                b.set_path(Some(p));
                b
            })
        }
        _ => None,
    };
    Ok(Loaded { buffer, stamp: Some(stamp_of(&meta)), ident: Some(ident), restored: restored.map(Box::new), unreachable: None })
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
        let (load_tx, load_rx) = unbounded();
        let (save_tx, save_rx) = unbounded();
        DocStore {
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
            registry: LanguageRegistry::builtin(),
            tab_width: 4,
            pending_reload: HashMap::new(),
            pending_ident: HashMap::new(),
            in_flight: 0,
            journal_root: None,
        }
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
                load,
                read_only: None,
                untitled: None,
                disk: None,
                saving: None,
                large: false,
                hl: HighlightCache::default(),
                conflict: false,
                views: 0,
                edit_config: EditConfig::default(),
                virtual_name: None,
                deleted_on_disk: false,
                autosave_skipped: None,
                disk_ident: None,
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
        let exists = path.exists() || journal_dir(self.journal_root.as_deref(), &path).is_some();
        let id = self.new_doc(b, if exists { LoadState::Loading } else { LoadState::Ready });
        self.by_path.insert(path.clone(), id);
        if exists {
            self.spawn_load(id, path, false);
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
        if let Some(o) = &old
            && self.by_path.get(o) == Some(&id)
        {
            self.by_path.remove(o);
        }
        self.by_path.insert(new, id);
        old
    }

    /// Mark the document as clean at its current state (after a reload / merge).
    pub fn mark_clean(&mut self, id: DocId) {
        if let Some(d) = self.docs.get_mut(&id)
            && let Ok(snap) = d.buffer.save_snapshot_with(&SaveOptions::new().with_allow_lossy(true))
        {
            d.buffer.mark_saved(snap.state_id);
        }
    }

    fn spawn_load(&mut self, id: DocId, path: PathBuf, reload: bool) {
        let tx = self.load_tx.clone();
        let waker = self.waker.clone();
        // Leftover journals are looked for on the first load only (a reload is our own
        // document: its journal is live).
        let journal = if reload { None } else { self.journal_root.clone() };
        self.in_flight += 1;
        let r = std::thread::Builder::new()
            .name("ferrum-load".into())
            .spawn(move || {
                let res = load_file(&path, journal.as_deref());
                let _ = tx.send(if reload {
                    LoadMsg::Reload(id, res)
                } else {
                    LoadMsg::Open(id, res)
                });
                waker();
            });
        if r.is_err() {
            self.in_flight -= 1;
        }
    }

    /// Re-read a file after an external change notification.
    pub fn check_external(&mut self, path: &Path) {
        let path = normalize_path(path);
        if let Some(&id) = self.by_path.get(&path)
            && self.docs.get(&id).is_some_and(|d| d.is_ready() && d.saving.is_none())
        {
            self.spawn_load(id, path, true);
        }
    }

    pub fn detect_language(&mut self, id: DocId) {
        let Some(d) = self.docs.get(&id) else { return };
        // A shebang is short: never copy a huge first line (single-line multi-MB files).
        let end = d.buffer.line_end(0).min(d.buffer.clip_offset(256));
        let first = d.buffer.slice(0..end).into_owned();
        let lang = self.registry.detect(d.path(), Some(&first));
        self.set_language(id, lang);
    }

    pub fn set_language(&mut self, id: DocId, lang: &'static Language) {
        let waker = self.waker.clone();
        let Some(d) = self.docs.get_mut(&id) else { return };
        d.language = lang;
        d.edit_config = edit_config(lang);
        d.hl = HighlightCache::default();
        if d.large || !lang.has_grammar() {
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

    /// Notify the store about edits applied to a document's buffer.
    pub fn after_edit(&mut self, id: DocId, edits: &[TextEdit]) {
        let Some(d) = self.docs.get_mut(&id) else { return };
        d.shift_highlights(edits);
        if let Some(s) = &d.syntax {
            s.edit(d.buffer.rope().clone(), edits, d.buffer.version());
        }
    }

    /// Start writing the document (on a worker). `path` overrides the target (Save As).
    pub fn start_save(&mut self, id: DocId, path: Option<PathBuf>, opts: SaveOptions, journal: Option<crate::journal::SaveHook>) -> Result<(), SaveFailure> {
        let Some(d) = self.docs.get_mut(&id) else {
            return Err(SaveFailure::Other("no such document".into()));
        };
        if d.is_virtual() {
            return Err(SaveFailure::Other("virtual documents cannot be saved".into()));
        }
        if let Some(p) = &path {
            self.rebind(id, p);
        }
        let Some(d) = self.docs.get_mut(&id) else {
            return Err(SaveFailure::Other("no such document".into()));
        };
        let snap = d
            .buffer
            .save_snapshot_with(&opts)
            .map_err(|e| SaveFailure::from_err(&e))?;
        let allowed_lossy = opts.allow_lossy;
        d.saving = Some(snap.state_id);
        let tx = self.save_tx.clone();
        let waker = self.waker.clone();
        self.in_flight += 1;
        let r = std::thread::Builder::new().name("ferrum-save".into()).spawn(move || {
            if let Some(parent) = snap.path.parent()
                && !parent.exists()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            // The crash journal records the save (durably) right before the new bytes become
            // the file: see `journal::SaveHook`.
            let written = std::cell::Cell::new(None);
            let hook = |w: &ferrum_text::WrittenBytes| {
                written.set(Some(*w));
                if let Some(j) = &journal {
                    j.record(w, &snap);
                }
            };
            let result = snap
                .write_with_hook(&opts, &hook)
                .map_err(|e| SaveFailure::from_err(&e))
                .and_then(|_| {
                    std::fs::metadata(&snap.path)
                        .map(|m| stamp_of(&m))
                        .map_err(|e| SaveFailure::Other(e.to_string()))
                });
            if result.is_ok() {
                crate::journal::faults::hit("save.afterRename");
            }
            let written = written.get().map(|w| ferrum_text::oplog::DiskIdentity::from_parts(w.len, w.hash, snap.encoding, snap.line_ending, false, false));
            let _ = tx.send(SaveDone {
                doc: id,
                state_id: snap.state_id,
                result,
                allowed_lossy,
                written,
            });
            waker();
        });
        if let Err(e) = r {
            self.in_flight -= 1;
            if let Some(d) = self.docs.get_mut(&id) {
                d.saving = None;
            }
            return Err(SaveFailure::Other(e.to_string()));
        }
        Ok(())
    }

    /// Drain loader / saver results.
    pub fn poll(&mut self) -> Vec<StoreEvent> {
        let mut out = Vec::new();
        while let Ok(msg) = self.load_rx.try_recv() {
            self.in_flight = self.in_flight.saturating_sub(1);
            match msg {
                LoadMsg::Open(id, Ok(l)) if l.unreachable.is_some() => {
                    if let Some(d) = self.docs.get_mut(&id) {
                        let why = l.unreachable.unwrap_or_default();
                        let e = format!("The file cannot be reached ({why}).");
                        d.load = LoadState::Failed(e.clone());
                        d.read_only = Some(e.clone());
                        if let Some(info) = l.restored {
                            out.push(StoreEvent::Recovered { doc: id, info });
                        }
                        out.push(StoreEvent::LoadFailed(id, e));
                    }
                }
                LoadMsg::Open(id, Ok(l)) => {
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
                        d.load = LoadState::Ready;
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
                    if let Some(d) = self.docs.get_mut(&id) {
                        d.load = LoadState::Failed(e.clone());
                        d.read_only = Some(e.clone());
                        out.push(StoreEvent::LoadFailed(id, e));
                    }
                }
                LoadMsg::Reload(id, Ok(l)) => {
                    let Some(d) = self.docs.get_mut(&id) else { continue };
                    if d.disk == l.stamp {
                        continue; // our own save, or nothing changed
                    }
                    if d.buffer.is_dirty() || d.conflict {
                        // Keep the newest disk text; ask only once per conflict.
                        let first = !d.conflict;
                        d.conflict = true;
                        d.disk = l.stamp;
                        self.pending_reload.insert(id, l.buffer);
                        self.pending_ident.insert(id, l.ident);
                        if first {
                            out.push(StoreEvent::ExternalConflict(id));
                        }
                        continue;
                    }
                    d.disk = l.stamp;
                    d.deleted_on_disk = false;
                    out.push(StoreEvent::Reloaded { doc: id, new: Box::new(l.buffer), ident: l.ident });
                }
                LoadMsg::Reload(_, Err(e)) => log::debug!("reload failed: {e}"),
            }
        }
        let mut recheck: Vec<(DocId, PathBuf)> = Vec::new();
        while let Ok(s) = self.save_rx.try_recv() {
            self.in_flight = self.in_flight.saturating_sub(1);
            let Some(d) = self.docs.get_mut(&s.doc) else { continue };
            d.saving = None;
            match s.result {
                Ok(stamp) => {
                    d.disk_ident = s.written.or(d.disk_ident);
                    d.buffer.mark_saved(s.state_id);
                    if s.allowed_lossy {
                        d.buffer.clear_lossy();
                    }
                    d.disk = Some(stamp);
                    d.conflict = false;
                    // Saving recreated a file that was deleted on disk.
                    d.deleted_on_disk = false;
                    d.autosave_skipped = None;
                    // A write by someone else that landed while ours was in flight (its watcher
                    // event was ignored: `saving`) shows as a stamp that is not ours: look again.
                    if let Some(p) = d.path()
                        && std::fs::metadata(p).ok().map(|m| stamp_of(&m)).is_some_and(|now| now != stamp)
                    {
                        recheck.push((s.doc, p.to_path_buf()));
                    }
                    out.push(StoreEvent::Saved(s.doc));
                }
                Err(e) => out.push(StoreEvent::SaveFailed(s.doc, e)),
            }
        }
        for (id, p) in recheck {
            self.spawn_load(id, p, true);
        }
        out
    }

    /// Resolve an external-change conflict. Returns the disk text to apply (through the
    /// workbench edit path) when `reload` is chosen; the conflict flag is cleared either way.
    pub fn resolve_conflict(&mut self, id: DocId, reload: bool) -> Option<Buffer> {
        let pending = self.pending_reload.remove(&id);
        let ident = self.pending_ident.remove(&id).flatten();
        let d = self.docs.get_mut(&id)?;
        d.conflict = false;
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
        if let Some(d) = self.docs.remove(&id)
            && let Some(p) = d.buffer.path()
            && self.by_path.get(p) == Some(&id)
        {
            self.by_path.remove(p);
        }
        self.by_virtual.retain(|_, v| *v != id);
        self.pending_reload.remove(&id);
        self.pending_ident.remove(&id);
    }

    /// Paths of every open file document.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.docs
            .values()
            .filter_map(|d| d.path().map(Path::to_path_buf))
            .collect()
    }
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
}
