//! Crash-recovery journal service (format: `ferrum_text::oplog::journal`).
//!
//! * **UI thread** (this file): [`Journal::note_edit`] marks a document (one `Vec` check per
//!   edit); the first unflushed edit arms ONE timer (`ferrum.journal.flushIntervalMs`, default
//!   1 s). When it fires (or on focus loss, a save, quit) every marked document's committed
//!   ops are pulled ([`ferrum_text::Buffer::take_committed`], borrowed) and encoded into one
//!   byte batch handed to the writer thread with an O(1) rope clone for the checkpoint. No
//!   disk IO, fsync, CRC or hashing of document-sized data happens here. Nothing dirty: no
//!   timer, no wakeup.
//! * **Writer thread** ([`writer`]): blocks on its channel; frames, checksums and fsyncs.
//! * **Recovery** ([`restore`]): on the loader thread when a file is opened, on a scan thread
//!   at startup for untitled documents and to find which files have leftovers.
//!
//! Files: `<state>/journals/<key>/<replica>-<segment>.fjl`, owner-only (0700 / 0600 on Unix,
//! the per-user profile's ACL on Windows), created with create-new semantics, never through
//! a link, locked while live. `<key>`: 32 hex digits of the hash of the canonical path, or
//! `u-<document id>` for untitled documents. `<state>`: `FERRUM_STATE_DIR`, else
//! `$FERRUM_CONFIG_DIR/state` when that is set, else `$XDG_STATE_HOME/ferrum` (Linux,
//! `~/.local/state/ferrum`) / `%LOCALAPPDATA%\ferrum` (Windows) / the local data dir.

pub mod faults;
pub mod restore;
pub mod ui;
pub mod writer;

use crate::docs::{DocId, DocStore, Document};
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_text::hash::{hash128, hash_rope};
use ferrum_text::oplog::{
    BaseSource, CloseReason, DiskIdentity, DocumentId, FRAME_OVERHEAD, Frontier, JOURNAL_FORMAT, JOURNAL_MIN_READER, JournalHeader, OpEncoder, RecoveryStatus,
    ReplicaId, SavedRecord,
};
use ferrum_text::{Buffer, Rope, SaveSnapshot, WrittenBytes};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use writer::{BatchEnd, Msg, Stats};

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Files up to this size get a full copy (snapshot) at the start of their journal, so a
/// "file changed on disk since" recovery can still offer the unsaved text as a copy.
pub const SNAPSHOT_BASE_MAX: usize = 2 << 20;
/// Rotate a document's journal after this many op records.
pub const ROTATE_OPS: u64 = 200_000;
/// Journals larger than this are read only this far at recovery (startup never hangs).
pub const READ_CAP: u64 = 2 << 30;
const QUIT_WAIT: Duration = Duration::from_secs(3);
const SAVE_WAIT: Duration = Duration::from_secs(5);

/// The per-user state directory of Ferrum (see the module docs).
pub fn state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("FERRUM_STATE_DIR") {
        return PathBuf::from(d);
    }
    if let Some(c) = std::env::var_os("FERRUM_CONFIG_DIR") {
        return PathBuf::from(c).join("state");
    }
    #[cfg(windows)]
    let base = dirs::data_local_dir();
    #[cfg(not(windows))]
    let base = dirs::state_dir().or_else(dirs::data_local_dir);
    base.unwrap_or_else(|| PathBuf::from(".")).join("ferrum")
}

pub fn journals_root() -> PathBuf {
    state_dir().join("journals")
}

/// Directory name of a file document's journals.
pub fn dir_key_for_path(p: &Path) -> String {
    format!("{:032x}", hash128(ferrum_platform::paths::key(p).as_bytes()))
}

/// Directory name of a REMOTE file document's journals: the hash of its remote key
/// (`wsl+<distro>:<canonical remote path>`, see `docs::RemoteIdent::key_of`). The header's
/// `path` holds the key itself, so the startup scan knows the journal is remote and never
/// opens it as a local file.
pub fn dir_key_for_remote(key: &str) -> String {
    format!("{:032x}", hash128(key.as_bytes()))
}

/// A header `path` that names a remote file (`wsl+Ubuntu:/..` / `test+name:/..`).
pub fn is_remote_key(path: &str) -> bool {
    (path.starts_with("wsl+") || path.starts_with("test+")) && path.contains(":/")
}

/// The directory a journal must live in, from its own header: untitled documents by
/// document id, remote files by their remote key (never interpreted as a local path: on
/// Windows that key would be case-folded and the journal mistaken for a foreign one),
/// local files by path.
pub fn home_dir_key(h: &ferrum_text::oplog::JournalHeader) -> String {
    if h.untitled != 0 || h.path.is_empty() {
        dir_key_untitled(h.document)
    } else if is_remote_key(&h.path) {
        dir_key_for_remote(&h.path)
    } else {
        dir_key_for_path(Path::new(&h.path))
    }
}

/// Directory name of an untitled document's journals.
pub fn dir_key_untitled(d: DocumentId) -> String {
    format!("u-{:032x}", d.0)
}

/// `ferrum.journal.*` settings (user layer only in untrusted workspaces: `trust.rs`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub interval: Duration,
    /// Rotate a document's journal beyond this size (`ferrum.journal.maxSizeMB`).
    pub max_doc_bytes: u64,
    /// No new journals beyond this total (16 x maxSizeMB).
    pub max_total_bytes: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config { enabled: true, interval: Duration::from_millis(1000), max_doc_bytes: 64 << 20, max_total_bytes: 1 << 30 }
    }
}

impl Config {
    pub fn from_settings(s: &ferrum_workspace::Settings) -> Config {
        let d = Config::default();
        let enabled = s.get::<bool>("ferrum.journal.enabled").unwrap_or(d.enabled);
        let ms = s.get::<f64>("ferrum.journal.flushIntervalMs").filter(|v| v.is_finite()).unwrap_or(1000.0).clamp(100.0, 60_000.0);
        let mb = s.get::<f64>("ferrum.journal.maxSizeMB").filter(|v| v.is_finite()).unwrap_or(64.0).clamp(0.01, 4096.0);
        let max_doc_bytes = (mb * 1024.0 * 1024.0) as u64;
        Config { enabled, interval: Duration::from_millis(ms as u64), max_doc_bytes, max_total_bytes: max_doc_bytes.saturating_mul(16) }
    }
}

/// What the next journal of a document starts from.
#[derive(Clone)]
struct Base {
    rope: Rope,
    frontier: Frontier,
    disk: Option<DiskIdentity>,
    /// `rope` is exactly the decoded file `disk` names.
    is_disk_text: bool,
}

struct Seg {
    enc: OpEncoder,
    bytes: u64,
    ops: u64,
    path: PathBuf,
}

#[derive(Default)]
struct DocJ {
    key: u64,
    seg: Option<Seg>,
    base: Option<Base>,
    next_segment: u32,
    /// Never journaled again (too large for the total budget, encoder refusal).
    refused: bool,
}

/// What the user decides about a recovery (toast buttons, by token).
enum Pending {
    Restored { doc: DocId, disk: Option<Rope> },
    Copy { text: String, files: Vec<PathBuf>, title: String },
}

/// Results of the startup scan (scan thread -> UI).
pub enum ScanEvent {
    OpenFile(PathBuf),
    Untitled(Box<restore::Restored>),
    /// Leftovers of a remote document (its key): kept untouched until that host is
    /// connected, then the document is opened (and recovered against the remote bytes).
    OpenRemote(String),
}

/// The journal of a save (the save worker records it before the rename).
pub struct SaveHook {
    tx: Sender<Msg>,
    key: u64,
    frontier: Frontier,
    path: String,
}

impl SaveHook {
    /// Called on the save worker with the bytes about to become the file: the saved record
    /// is written and synced before this returns (bounded wait; a journal problem never
    /// blocks or fails the save).
    pub fn record(&self, w: &WrittenBytes, snap: &SaveSnapshot) {
        faults::hit("save.beforeSavedRecord");
        let disk = DiskIdentity::from_parts(w.len, w.hash, snap.encoding, snap.line_ending, false, false);
        let record = SavedRecord { frontier: self.frontier.clone(), disk, text_chars: snap.rope.len_chars() as u64, text_hash: hash_rope(&snap.rope), path: self.path.clone() };
        let (ack, rx) = crossbeam_channel::bounded(1);
        if self.tx.send(Msg::Saved { key: self.key, record: Box::new(record), ack }).is_ok() && rx.recv_timeout(SAVE_WAIT) != Ok(true) {
            log::warn!("journal: the saved record of {} was not confirmed", self.path);
        }
        faults::hit("save.afterSavedRecord");
    }
}

pub struct Journal {
    pub cfg: Config,
    root: PathBuf,
    tx: Option<Sender<Msg>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub stats: Arc<Stats>,
    docs: HashMap<DocId, DocJ>,
    pending: Vec<DocId>,
    pub timer_armed: bool,
    next_key: u64,
    warned_total: bool,
    scan_rx: Receiver<ScanEvent>,
    scan_tx: Sender<ScanEvent>,
    actions: HashMap<u64, Pending>,
    next_token: u64,
    /// Recoveries handled (dump-state `/journal/restored`).
    pub restored: Vec<Value>,
    /// UI-thread time spent pulling and encoding ops, and the edits it covered.
    pub ui_nanos: u64,
    pub ui_edits: u64,
    edits_since_drain: u64,
    pub scans: u64,
}

impl Journal {
    pub fn new(cfg: Config) -> Journal {
        Journal::with_root(cfg, journals_root())
    }

    /// A journal service writing below `root` (tests).
    pub fn with_root(cfg: Config, root: PathBuf) -> Journal {
        let (scan_tx, scan_rx) = unbounded();
        let mut j = Journal {
            cfg,
            root,
            tx: None,
            thread: None,
            stats: Arc::new(Stats::default()),
            docs: HashMap::new(),
            pending: Vec::new(),
            timer_armed: false,
            next_key: 1,
            warned_total: false,
            scan_rx,
            scan_tx,
            actions: HashMap::new(),
            next_token: 1,
            restored: Vec::new(),
            ui_nanos: 0,
            ui_edits: 0,
            edits_since_drain: 0,
            scans: 0,
        };
        if cfg.enabled {
            j.start_thread();
        }
        j
    }

    fn start_thread(&mut self) {
        let (tx, rx) = unbounded();
        match writer::spawn(rx, self.stats.clone()) {
            Ok(h) => {
                self.tx = Some(tx);
                self.thread = Some(h);
            }
            Err(e) => log::warn!("journal: cannot start the writer thread: {e}"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn enabled(&self) -> bool {
        self.tx.is_some()
    }

    /// The root the loader checks for leftovers of a file being opened (None: disabled).
    pub fn loader_root(&self) -> Option<PathBuf> {
        self.enabled().then(|| self.root.clone())
    }

    /// Scan for leftovers off the UI thread (a single directory read when there are none;
    /// the UI is woken only when something was found).
    pub fn start_scan(&mut self, waker: Waker) {
        if !self.enabled() {
            return;
        }
        self.scans += 1;
        let root = self.root.clone();
        let tx = self.scan_tx.clone();
        let r = std::thread::Builder::new().name("ferrum-journal-scan".into()).spawn(move || {
            if scan(&root, &tx) {
                waker();
            }
        });
        if let Err(e) = r {
            log::warn!("journal: cannot start the scan: {e}");
        }
    }

    pub fn take_scan_events(&mut self) -> Vec<ScanEvent> {
        self.scan_rx.try_iter().collect()
    }

    /// Settings changed (live): disabling closes and deletes this session's journals (the
    /// user's choice); enabling starts the thread.
    pub fn configure(&mut self, cfg: Config, docs: &mut DocStore) {
        let was = self.cfg.enabled;
        self.cfg = cfg;
        if was && !cfg.enabled {
            for (_, j) in self.docs.drain() {
                if j.seg.is_some()
                    && let Some(tx) = &self.tx
                {
                    let _ = tx.send(Msg::Close { key: j.key, reason: CloseReason::Discarded });
                }
            }
            self.pending.clear();
            self.stop(QUIT_WAIT);
        } else if !was && cfg.enabled {
            self.start_thread();
            for id in docs.ids() {
                self.note_edit(id);
            }
        }
    }

    // ---------------------------------------------------------------- edits

    /// A document changed (every edit goes through `Workbench::notify_edit`).
    #[inline]
    pub fn note_edit(&mut self, doc: DocId) {
        self.edits_since_drain += 1;
        if self.tx.is_some() && !self.pending.contains(&doc) {
            self.pending.push(doc);
        }
    }

    /// Something is waiting for the flush timer.
    pub fn wants_timer(&self) -> bool {
        !self.pending.is_empty() && !self.timer_armed && self.tx.is_some()
    }

    fn entry(&mut self, id: DocId) -> &mut DocJ {
        let key = &mut self.next_key;
        self.docs.entry(id).or_insert_with(|| {
            *key += 1;
            DocJ { key: *key, ..Default::default() }
        })
    }

    /// A document finished loading (or is new): its journal will start from this text.
    pub fn loaded(&mut self, docs: &mut DocStore, id: DocId) {
        let Some(d) = docs.get_mut(id) else { return };
        if d.is_virtual() || self.docs.get(&id).is_some_and(|j| j.seg.is_some()) {
            return; // (a restored document: its journal already runs)
        }
        // Everything up to here is the base (nothing to journal: drop the pull cursor's
        // backlog so only later ops are delivered).
        let _ = d.buffer.take_committed().count();
        let base = Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: d.disk_ident.is_some() };
        let j = self.entry(id);
        if j.seg.is_none() {
            j.base = Some(base);
        }
    }

    /// Flush every marked document now (timer, focus loss, quit). `wait`: until durable.
    pub fn flush(&mut self, docs: &mut DocStore, wait: bool) {
        let t0 = std::time::Instant::now();
        let ids = std::mem::take(&mut self.pending);
        let mut keep = Vec::new();
        for id in ids {
            if !self.drain(docs, id) {
                keep.push(id);
            }
        }
        self.pending = keep;
        self.ui_nanos += t0.elapsed().as_nanos() as u64;
        self.ui_edits += std::mem::take(&mut self.edits_since_drain);
        if wait {
            self.sync(QUIT_WAIT);
        }
    }

    /// Wait (bounded) until everything sent is durable.
    pub fn sync(&self, bound: Duration) -> bool {
        let Some(tx) = &self.tx else { return true };
        let (ack, rx) = crossbeam_channel::bounded(1);
        tx.send(Msg::Sync { ack: Some(ack) }).is_ok() && rx.recv_timeout(bound).is_ok()
    }

    /// Pull and hand over `id`'s committed ops. Returns false when it must be retried (an
    /// atomic hold is open, or the document is still loading).
    fn drain(&mut self, docs: &mut DocStore, id: DocId) -> bool {
        let Some(tx) = self.tx.clone() else { return true };
        let cfg = self.cfg;
        // Remote documents are keyed by `wsl+<distro>:<path>` (the store knows the host).
        let ident = docs.remote_ident.clone();
        let docs_key = ident.map(|i| move |r: &ferrum_remote::RemotePath| i.key_of(r));
        let Some(d) = docs.get_mut(id) else {
            self.docs.remove(&id);
            return true;
        };
        if d.is_virtual() {
            return true;
        }
        if !d.is_ready() {
            // Still loading: retried at the next deadline. Failed to load: nothing to journal
            // (never retried, so no timer keeps firing).
            return d.load != crate::docs::LoadState::Loading;
        }
        let live_total: u64 = self.docs.values().filter_map(|j| j.seg.as_ref().map(|s| s.bytes)).sum();
        let mut warn_total = None;
        let j = {
            let key = &mut self.next_key;
            self.docs.entry(id).or_insert_with(|| {
                *key += 1;
                DocJ { key: *key, ..Default::default() }
            })
        };
        if j.refused {
            let _ = d.buffer.take_committed().count();
            return true;
        }
        if j.seg.is_none() {
            if !d.is_dirty() {
                // Clean (e.g. undone back to the saved text): nothing to protect; the base
                // moves along.
                let _ = d.buffer.take_committed().count();
                if d.buffer.frontier() == d.buffer.committed_frontier() {
                    j.base = Some(Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: d.disk_ident.is_some() });
                }
                return true;
            }
            if live_total + d.buffer.len_bytes() as u64 > cfg.max_total_bytes {
                j.refused = true;
                warn_total = Some(d.title());
            } else {
                let base = match j.base.take() {
                    Some(b) => b,
                    None => {
                        // No known base: start from the current text (a snapshot); the ops
                        // so far are part of it.
                        let _ = d.buffer.take_committed().count();
                        if d.buffer.frontier() != d.buffer.committed_frontier() {
                            return false;
                        }
                        Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: false }
                    }
                };
                let rkey = d.remote.as_ref().and_then(|r| docs_key.clone().map(|f| f(r)));
                let (seg, msg) = start_segment(&self.root, j, d, base, rkey.as_deref());
                if tx.send(msg).is_err() {
                    return true;
                }
                j.seg = Some(seg);
            }
        }
        if let Some(t) = warn_total {
            self.warn_total(&t);
            return true;
        }
        let Some(seg) = j.seg.as_mut() else { return true };
        // The batch.
        let mut payloads = Vec::new();
        let mut n = 0u64;
        let mut refused = false;
        for op in d.buffer.take_committed() {
            let Ok(op) = op else { continue };
            let at = payloads.len();
            payloads.extend_from_slice(&[0; 4]);
            if seg.enc.encode(&op, &mut payloads).is_err() {
                payloads.truncate(at);
                refused = true;
                continue;
            }
            let len = (payloads.len() - at - 4) as u32;
            payloads[at..at + 4].copy_from_slice(&len.to_le_bytes());
            n += 1;
        }
        if refused {
            log::warn!("journal: an op of '{}' could not be journaled", d.title());
        }
        // A hold still open: the rope holds uncommitted text; send the ops and checkpoint
        // with the next batch (ops after the last checkpoint never apply on recovery).
        let settled = d.buffer.frontier() == d.buffer.committed_frontier();
        if n == 0 {
            return settled;
        }
        let end = settled.then(|| BatchEnd { frontier: d.buffer.committed_frontier(), chars: d.buffer.rope().len_chars() as u64, rope: Some(d.buffer.rope().clone()) });
        seg.bytes += payloads.len() as u64 + n * FRAME_OVERHEAD as u64 + 64;
        seg.ops += n;
        let rotate = settled && ((seg.bytes > cfg.max_doc_bytes && seg.bytes > 2 * d.buffer.len_bytes() as u64) || seg.ops > ROTATE_OPS);
        let _ = tx.send(Msg::Batch { key: j.key, payloads, end });
        if rotate {
            let old = seg.path.clone();
            let base = Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: false };
            let rkey = d.remote.as_ref().and_then(|r| docs_key.clone().map(|f| f(r)));
            let (seg2, mut msg) = start_segment(&self.root, j, d, base, rkey.as_deref());
            if let Msg::Start { supersede, .. } = &mut msg {
                supersede.push(old);
            }
            if tx.send(msg).is_ok() {
                j.seg = Some(seg2);
            }
        }
        settled
    }

    fn warn_total(&mut self, title: &str) {
        if !self.warned_total {
            self.warned_total = true;
            log::warn!("journal: recovery data limit reached; '{title}' is not protected against a crash");
        }
    }

    /// Before a save is written: hand over the document's ops; the save worker then records
    /// the save in the journal before the rename ([`SaveHook::record`]).
    pub fn before_save(&mut self, docs: &mut DocStore, id: DocId) -> Option<SaveHook> {
        let tx = self.tx.clone()?;
        self.pending.retain(|d| *d != id);
        if !self.drain(docs, id) {
            self.pending.push(id);
            return None;
        }
        let d = docs.get(id)?;
        let j = self.docs.get(&id)?;
        j.seg.as_ref()?;
        if d.buffer.frontier() != d.buffer.committed_frontier() {
            return None;
        }
        let path = match &d.remote {
            Some(r) => docs.remote_key(r).unwrap_or_default(),
            None => d.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        Some(SaveHook { tx, key: j.key, frontier: d.buffer.committed_frontier(), path })
    }

    /// A save completed (or the document was reloaded from disk): a clean document needs no
    /// journal — close and delete it; the next edit starts a new one from this text.
    pub fn disk_synced(&mut self, docs: &mut DocStore, id: DocId) {
        let Some(d) = docs.get_mut(id) else { return };
        if d.is_dirty() || d.saving.is_some() {
            return; // typed meanwhile: the journal (with its saved record) stays
        }
        let tx = self.tx.clone();
        let j = self.entry(id);
        if let Some(_seg) = j.seg.take()
            && let Some(tx) = tx
        {
            let _ = tx.send(Msg::Close { key: j.key, reason: CloseReason::Clean });
        }
        let _ = d.buffer.take_committed().count();
        if d.buffer.frontier() == d.buffer.committed_frontier() {
            j.base = Some(Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: d.disk_ident.is_some() });
        } else {
            j.base = None;
        }
        self.pending.retain(|x| *x != id);
    }

    /// A document was closed (the user saved it or chose "Don't Save"): its journal goes.
    pub fn closed(&mut self, id: DocId, was_dirty: bool) {
        self.pending.retain(|x| *x != id);
        if let Some(j) = self.docs.remove(&id)
            && j.seg.is_some()
            && let Some(tx) = &self.tx
        {
            let _ = tx.send(Msg::Close { key: j.key, reason: if was_dirty { CloseReason::Discarded } else { CloseReason::Clean } });
        }
    }

    /// Quit after the user decided about every unsaved document: close and delete every
    /// journal, then stop the thread (bounded).
    pub fn quit(&mut self, docs: &mut DocStore) {
        // Hand over what is pending first (the journals are then closed and deleted; this
        // keeps the documents' op logs in the same state as after any other flush).
        if self.tx.is_some() {
            self.flush(docs, false);
        }
        self.pending.clear();
        let ids: Vec<DocId> = self.docs.keys().copied().collect();
        for id in ids {
            let dirty = docs.get(id).is_some_and(Document::is_dirty);
            self.closed(id, dirty);
        }
        self.stop(QUIT_WAIT);
    }

    /// End of the process without a quit decision (scripted runs end, the app is torn
    /// down): flush what is pending and stop; journals of dirty documents stay.
    pub fn shutdown(&mut self, docs: &mut DocStore) {
        if self.tx.is_some() {
            self.flush(docs, false);
        }
        self.stop(QUIT_WAIT);
    }

    /// After [`Journal::shutdown`]: delete this session's journal files (the scripted test
    /// runner's normal end; a crash test uses the `crash` step instead).
    pub fn remove_session_files(&mut self) {
        self.stop(QUIT_WAIT);
        for (_, j) in self.docs.drain() {
            if let Some(seg) = j.seg {
                let _ = std::fs::remove_file(&seg.path);
                if let Some(d) = seg.path.parent() {
                    let _ = std::fs::remove_dir(d);
                }
            }
        }
    }

    fn stop(&mut self, bound: Duration) {
        if let Some(tx) = self.tx.take() {
            let (ack, rx) = crossbeam_channel::bounded(1);
            if tx.send(Msg::Stop { ack }).is_ok() && rx.recv_timeout(bound).is_err() {
                log::warn!("journal: the writer did not stop within {bound:?}");
            }
        }
        if let Some(h) = self.thread.take()
            && h.is_finished()
        {
            let _ = h.join();
        }
    }

    // ---------------------------------------------------------------- recovery

    /// A restored document (from the loader or the startup scan): its new journal starts
    /// now (the recovered ops are its first batch), and the old journal files are deleted
    /// once that is durable. Returns the toast token.
    pub fn adopt(&mut self, docs: &mut DocStore, id: DocId, old_files: Vec<PathBuf>, disk: Option<Rope>) -> u64 {
        let base = docs.get(id).map(|d| Base {
            rope: disk.clone().unwrap_or_default(),
            frontier: Frontier::empty(),
            disk: d.disk_ident,
            is_disk_text: d.disk_ident.is_some() && disk.is_some(),
        });
        let j = self.entry(id);
        j.base = base;
        let key = j.key;
        self.note_edit(id);
        self.pending.retain(|x| *x != id);
        self.drain(docs, id);
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Delete { after: Some(key), paths: old_files });
        }
        let t = self.next_token;
        self.next_token += 1;
        self.actions.insert(t, Pending::Restored { doc: id, disk });
        t
    }

    /// A copy that may not be applied: kept until the user opens or discards it.
    pub fn hold_copy(&mut self, text: String, files: Vec<PathBuf>, title: String) -> u64 {
        let t = self.next_token;
        self.next_token += 1;
        self.actions.insert(t, Pending::Copy { text, files, title });
        t
    }

    /// Delete journal files now (nothing to recover in them).
    pub fn delete_files(&self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        match &self.tx {
            Some(tx) => {
                let _ = tx.send(Msg::Delete { after: None, paths: files });
            }
            None => {
                for f in files {
                    let _ = std::fs::remove_file(f);
                }
            }
        }
    }

    /// "Developer: Delete Recovery Data": every journal no live session holds, this
    /// session's included (they start again, from a full copy, at the next edit).
    pub fn delete_all(&mut self, docs: &DocStore) -> usize {
        for j in self.docs.values_mut() {
            j.seg = None;
            j.base = None;
        }
        let mut files: Vec<PathBuf> = Vec::new();
        for (_, p) in self.actions.drain() {
            if let Pending::Copy { files: f, .. } = p {
                files.extend(f);
            }
        }
        let mut n = 0;
        if let Some(tx) = &self.tx {
            let (ack, rx) = crossbeam_channel::bounded(1);
            if tx.send(Msg::DeleteAll { root: self.root.clone(), ack }).is_ok() {
                n = rx.recv_timeout(QUIT_WAIT).unwrap_or(0);
            }
        } else if let Ok(rd) = std::fs::read_dir(&self.root) {
            for d in rd.flatten() {
                if let Ok(fs) = std::fs::read_dir(d.path()) {
                    for f in fs.flatten() {
                        n += std::fs::remove_file(f.path()).is_ok() as usize;
                    }
                }
                let _ = std::fs::remove_dir(d.path());
            }
        }
        for f in files {
            n += std::fs::remove_file(f).is_ok() as usize;
        }
        for id in docs.ids() {
            if docs.get(id).is_some_and(Document::is_dirty) {
                self.note_edit(id);
            }
        }
        n
    }

    /// The restored document a toast token is about.
    pub fn doc_of(&self, token: u64) -> Option<DocId> {
        match self.actions.get(&token)? {
            Pending::Restored { doc, .. } => Some(*doc),
            Pending::Copy { .. } => None,
        }
    }

    /// The user answered a recovery toast. Returns what the workbench must do.
    pub fn take_action(&mut self, token: u64) -> Option<Action> {
        match self.actions.remove(&token)? {
            Pending::Restored { doc, disk } => Some(Action::Restored { doc, disk }),
            Pending::Copy { text, files, title } => Some(Action::Copy { text, files, title }),
        }
    }

    pub fn dump(&self, docs: &DocStore) -> Value {
        let s = &self.stats;
        let segs: Vec<Value> = self
            .docs
            .iter()
            .filter_map(|(id, j)| {
                j.seg.as_ref().map(|g| json!({"doc": id, "title": docs.get(*id).map(|d| d.title()), "file": g.path.to_string_lossy(), "bytes": g.bytes, "ops": g.ops}))
            })
            .collect();
        json!({
            "enabled": self.enabled(),
            "dir": self.root.to_string_lossy(),
            "intervalMs": self.cfg.interval.as_millis() as u64,
            "timerArmed": self.timer_armed,
            "pending": self.pending.len(),
            "segments": segs,
            "fsyncs": s.fsyncs.load(Ordering::Relaxed),
            "batches": s.batches.load(Ordering::Relaxed),
            "durable": s.durable.load(Ordering::Relaxed),
            "bytes": s.bytes.load(Ordering::Relaxed),
            "writerWakes": s.wakes.load(Ordering::Relaxed),
            "errors": s.errors.load(Ordering::Relaxed),
            "started": s.segments_started.load(Ordering::Relaxed),
            "deleted": s.segments_deleted.load(Ordering::Relaxed),
            "peakBatch": s.peak_batch.load(Ordering::Relaxed),
            "uiNanos": self.ui_nanos,
            "uiEdits": self.ui_edits,
            "restored": self.restored,
            "pendingActions": self.actions.len(),
            "scans": self.scans,
        })
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.stop(Duration::from_millis(500));
    }
}

/// What a recovery toast button asks for.
pub enum Action {
    Restored { doc: DocId, disk: Option<Rope> },
    Copy { text: String, files: Vec<PathBuf>, title: String },
}

/// The header (and snapshot) of a document's next journal.
fn start_segment(root: &Path, j: &mut DocJ, d: &Document, base: Base, remote_key: Option<&str>) -> (Seg, Msg) {
    let replica = d.buffer.replica();
    let (dir_key, path_s, untitled) = match (remote_key, d.path()) {
        (Some(k), _) => (dir_key_for_remote(k), k.to_string(), 0),
        (None, Some(p)) => (dir_key_for_path(p), p.to_string_lossy().into_owned(), 0),
        (None, None) => (dir_key_untitled(d.buffer.document_id()), String::new(), d.untitled.unwrap_or(1)),
    };
    let segment = j.next_segment;
    j.next_segment += 1;
    let empty = base.rope.len_bytes() == 0 && base.frontier.is_empty() && base.disk.is_none();
    let small = base.rope.len_bytes() <= SNAPSHOT_BASE_MAX;
    let (source, snapshot) = if empty {
        (BaseSource::Empty, None)
    } else if base.is_disk_text && !small {
        (BaseSource::Disk, None)
    } else {
        (BaseSource::Snapshot, Some(base.rope.clone()))
    };
    let header = JournalHeader {
        salt: random_salt(),
        format: JOURNAL_FORMAT,
        min_reader: JOURNAL_MIN_READER,
        document: d.buffer.document_id(),
        replica,
        process_replica: ReplicaId::local(),
        created_ms: now_ms(),
        segment,
        base_frontier: base.frontier.clone(),
        // Filled in by the writer thread (hashing the text is not the UI thread's job).
        base_chars: 0,
        base_hash: 0,
        base_source: source,
        disk: if base.is_disk_text || source == BaseSource::Snapshot { base.disk } else { None },
        path: path_s,
        untitled,
    };
    let enc = OpEncoder::new(&header);
    let dir = root.join(dir_key);
    let name = format!("{:016x}-{segment:04}.fjl", replica.0);
    let path = dir.join(&name);
    let seg = Seg { enc, bytes: 256 + snapshot.as_ref().map_or(0, |r| r.len_bytes() as u64), ops: 0, path };
    let write_snapshot = snapshot.is_some();
    let base_rope = (source != BaseSource::Empty).then_some(base.rope);
    (seg, Msg::Start { key: j.key, dir, name, header: Box::new(header), base: base_rope, snapshot: write_snapshot, supersede: Vec::new() })
}

fn random_salt() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish() | 1
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The startup scan (scan thread). Returns whether anything was sent.
fn scan(root: &Path, tx: &Sender<ScanEvent>) -> bool {
    let Ok(rd) = std::fs::read_dir(root) else { return false };
    let mut sent = false;
    for e in rd.flatten().take(10_000) {
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() {
            continue; // never followed: a link here is not ours
        }
        let dir = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("u-") {
            let Some(r) = restore::recover_dir(&dir, None, READ_CAP, Buffer::new) else { continue };
            if r.buffer.is_some() || r.status != RecoveryStatus::NothingToRecover {
                let _ = tx.send(ScanEvent::Untitled(Box::new(r)));
                sent = true;
            } else {
                for f in r.old_files {
                    let _ = std::fs::remove_file(f);
                }
                let _ = std::fs::remove_dir(&dir);
            }
            continue;
        }
        let segs = restore::segments(&dir);
        let Some((_, Some(h))) = segs.first() else { continue };
        if h.path.is_empty() {
            continue;
        }
        if is_remote_key(&h.path) {
            // Remote: never opened as a local file; kept untouched until that host connects.
            if dir_key_for_remote(&h.path) == name {
                let _ = tx.send(ScanEvent::OpenRemote(h.path.clone()));
                sent = true;
            }
            continue;
        }
        let p = PathBuf::from(&h.path);
        // The directory must be the one this path names (a renamed / planted directory is
        // not opened).
        if dir_key_for_path(&p) != name {
            continue;
        }
        let _ = tx.send(ScanEvent::OpenFile(p));
        sent = true;
    }
    sent
}

#[cfg(test)]
mod remote_key_tests {
    use super::*;

    /// A remote journal's home directory is the hash of its remote key exactly as written
    /// (found by the Windows cross-boundary run: interpreting the key as a local path
    /// case-folds it there, which made the journal look foreign and removed it).
    #[test]
    fn remote_journals_live_under_their_exact_key() {
        let key = "wsl+Ubuntu:/Tmp/Proj/Main.rs";
        assert!(is_remote_key(key) && is_remote_key("test+x:/a") && !is_remote_key("/home/me/a.rs") && !is_remote_key(r"C:\x"));
        let mut h = JournalHeader::new(DocumentId(7), ReplicaId(1), &Rope::from("x"), BaseSource::Snapshot);
        h.path = key.to_string();
        assert_eq!(home_dir_key(&h), dir_key_for_remote(key));
        assert_eq!(dir_key_for_remote(key), format!("{:032x}", hash128(key.as_bytes())));
        h.path = String::new();
        assert_eq!(home_dir_key(&h), dir_key_untitled(DocumentId(7)));
    }
}
