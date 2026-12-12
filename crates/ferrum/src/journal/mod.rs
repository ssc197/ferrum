//! Crash-recovery journal service (roadmap item 5; format: `ferrum_text::oplog::journal`).
//!
//! * **UI thread** (this file): [`Journal::note_edit`] marks a document (one `Vec` check per
//!   edit); the first unflushed edit arms ONE timer (`ferrum.journal.flushIntervalMs`, default
//!   1 s). When it fires (or on focus loss, a save, quit) every marked document's committed
//!   ops are pulled ([`ferrum_text::Buffer::take_committed`], borrowed) and encoded into one
//!   byte batch handed to the writer thread with an O(1) rope clone for the checkpoint. No
//!   disk IO, fsync, CRC or hashing of document-sized data happens here. Nothing dirty: no
//!   timer, no wakeup.
//! * **Writer thread** ([`writer`]): blocks on its channel; frames, checksums and fsyncs;
//!   reports every failure back ([`writer::Event`]): the user is told once per cause.
//! * **Recovery** ([`restore`]): on the loader thread when a file is opened, on a scan thread
//!   at startup (documents of the last session are restored in place, the others listed).
//! * **Removal** ([`store::remove`]): the only way recovery data goes, with a typed reason.
//!
//! Files: `<state>/journals/<key>/<replica>-<segment>.fjl`, owner-only (0700 / 0600 on Unix,
//! the per-user profile's ACL on Windows), created with create-new semantics, never through
//! a link, locked while live. `<key>`: 32 hex digits of the hash of the canonical path, or
//! `u-<document id>` for untitled documents. `<state>`: `FERRUM_STATE_DIR`, else
//! `$FERRUM_CONFIG_DIR/state` when that is set, else `$XDG_STATE_HOME/ferrum` (Linux,
//! `~/.local/state/ferrum`) / `%LOCALAPPDATA%\ferrum` (Windows) / the local data dir.

pub mod faults;
pub mod restore;
pub mod store;
pub mod ui;
pub mod writer;

use crate::docs::bus::EditOrigin;
use crate::docs::{DocId, DocStore, Document};
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_text::hash::{hash128, hash_rope};
use ferrum_text::oplog::{
    BaseSource, DiskIdentity, DocumentId, FRAME_OVERHEAD, Frontier, JOURNAL_FORMAT, JOURNAL_MIN_READER, JournalHeader, LinkKind, OpEncoder, PathRecord,
    RawPath, RecoveryStatus, ReplicaId, SavedRecord,
};
use ferrum_text::{Buffer, Rope, SaveSnapshot, WrittenBytes};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use store::{Choice, Nothing, Reason, SavedProof, Target, UserProof};
use writer::{BatchEnd, Cause, Msg, SegStart, Stats};

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Why a document's text was replaced by the file's ([`Journal::reloaded`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadWhy {
    /// An external change of a document without unsaved changes: its journal goes only with
    /// the evidence that it is clean ([`Nothing::clean_document`]).
    External,
    /// "Reload" in the "changed on disk" prompt: the press registered by
    /// [`Journal::reload_pressed`] (consumed here) lets the discarded changes go.
    ReloadPressed,
    /// "Revert File" of this document (the user's command for exactly it), pressed when the
    /// document had version `at` (the press counts only for that version).
    Revert { at: u64 },
}

/// Files up to this size get a full copy (snapshot) at the start of their journal, so the
/// journal is self-contained: a "file changed on disk / deleted / unreachable" recovery
/// can still offer the unsaved text as a copy. Larger files journal against the file on
/// disk and get a snapshot whenever that base is at risk.
pub const SNAPSHOT_BASE_MAX: usize = 16 << 20;
/// Rotate a document's journal after this many op records.
pub const ROTATE_OPS: u64 = 200_000;
/// Journals larger than this are read only this far at recovery (startup never hangs).
pub const READ_CAP: u64 = 2 << 30;
/// At startup at most this many documents of the last session are restored in place
/// (tabs opened); every other leftover is listed ("Review…").
pub const AUTO_RESTORE_MAX: usize = 20;
/// The startup scan looks at most at this many journal folders.
pub const SCAN_MAX_DIRS: usize = 20_000;
/// Leftovers are handed to the UI in batches of this many.
const LIST_BATCH: usize = 256;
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
    default_state_dir()
}

/// The state directory Ferrum uses when none is named (the user's real one).
pub fn default_state_dir() -> PathBuf {
    #[cfg(windows)]
    let base = dirs::data_local_dir();
    #[cfg(not(windows))]
    let base = dirs::state_dir().or_else(dirs::data_local_dir);
    base.unwrap_or_else(|| PathBuf::from(".")).join("ferrum")
}

pub fn journals_root() -> PathBuf {
    state_dir().join("journals")
}

/// Directory name of a file document's journals: the hash of the path's RAW bytes on Unix
/// (two names that differ only in invalid UTF-8 stay distinct), of its NTFS key on Windows
/// (`store::ntfs_key`: one key per file whatever the case).
pub fn dir_key_for_path(p: &Path) -> String {
    #[cfg(unix)]
    let k: Vec<u8> = {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    };
    #[cfg(windows)]
    let k: Vec<u8> = store::ntfs_key(&p.to_string_lossy()).into_bytes();
    #[cfg(not(any(unix, windows)))]
    let k: Vec<u8> = p.to_string_lossy().as_bytes().to_vec();
    format!("{:032x}", hash128(&k))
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
    ["wsl+", "test+", "ssh-remote+", "attached-container+"].iter().any(|p| path.starts_with(p)) && path.contains(":/")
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
        dir_key_for_path(&restore::header_path(h))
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
    salt: u64,
    bytes: u64,
    ops: u64,
    path: PathBuf,
    /// The writer confirmed it is durable (header + base fsynced).
    confirmed: bool,
    /// Its base is a snapshot (a copy can be rebuilt without the file on disk).
    self_contained: bool,
}

/// Why a rotation is wanted now (besides size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    /// The document has another path (Save As, rename): into the new path's directory.
    Rebind,
    /// The file on disk the journal applies to changed / went away while dirty.
    AtRisk,
    /// Delete Recovery Data: drop the history, keep the protection.
    Fresh,
    /// Retry after a write failure.
    Retry,
    /// The user decided about a restore from damaged recovery data: a segment without the
    /// "damaged, undecided" mark.
    Decided,
}

#[derive(Default)]
struct DocJ {
    key: u64,
    seg: Option<Seg>,
    /// A rotation sent, not yet confirmed: batches are encoded for both segments.
    rotating: Option<Seg>,
    base: Option<Base>,
    next_segment: u32,
    /// Protection is off (the user was told): committed ops are dropped until a Retry.
    off: Option<(Cause, String)>,
    /// Batches sent (numbered from 1).
    batch: u64,
    /// After a failed rotation: the next size-triggered one only beyond this size.
    rotate_floor: u64,
    want: Option<Want>,
    /// The next journal continues this one (adoption of a recovered chain).
    link: Option<(u64, LinkKind)>,
    /// Recovered work was adopted into this document's journal (never this run's own).
    adopted: bool,
    /// An undecided restore from damaged recovery data: the salt every new segment names
    /// (`JournalHeader::damaged_origin`), and the damaged original journals, kept (locked)
    /// until the user chooses Keep or Discard.
    damaged_origin: u64,
    held_original: Vec<Target>,
    /// Protection is off and a new segment (salt) is on its way: shown off until the writer
    /// confirms it (Started / Rotated), off again if it fails.
    awaiting: Option<u64>,
    /// The rotation (salt) Delete Recovery Data asked for (its result is reported).
    fresh: Option<u64>,
    /// Writing the live segment failed (the writer writes nothing more to it).
    seg_failed: bool,
    /// The user decided about an undecided restore by saving it explicitly: its held
    /// original goes once a save is DURABLE (`Reason::Saved` in [`Journal::disk_synced`]).
    keep_on_save: bool,
    /// A start failed: the next edit of this document tries ONE more time by itself
    /// (no timer, no polling); `auto_used`: that attempt was made (its failure schedules
    /// none — the manual Retry stays). Both reset when a segment is confirmed.
    auto_retry: bool,
    auto_used: bool,
    /// This document is a recovered copy the user opened: its identity (original id,
    /// kind; written into every segment header: `copy_of` / `copy_kind`), and the shared
    /// original it holds (an id of [`Journal::originals`]) until it is decided.
    copy_key: (u64, u8),
    copy_hold: Vec<u64>,
}

/// Recovery data that several copies are derived from: it goes only when EVERY copy
/// derived from it is decided (Discard, or a durable save of the opened copy, or Don't Save
/// of it). A holder that goes undecided (closed / quit keeping its work, a crash) leaves it.
struct Original {
    files: Vec<Target>,
    holders: HashSet<Holder>,
    /// A holder went away without a decision: the files stay (offered again next time).
    left_undecided: bool,
}

/// Who holds an [`Original`]: a copy notification (its token) or an opened copy (document).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Holder {
    Token(u64),
    Doc(DocId),
}

/// The result of one "Delete Recovery Data", reported once every part of it answered.
#[derive(Default)]
struct DeleteReport {
    removed: usize,
    in_use: usize,
    failed: usize,
    /// Removal answers (`Event::Removed`) still awaited.
    parts: usize,
    /// This window's documents whose history is being dropped (a fresh segment).
    fresh: HashMap<DocId, String>,
    /// Documents whose history could not be removed: (title, why).
    history: Vec<(String, String)>,
    /// What failed, exactly: the files that could not be removed, the documents whose
    /// history could not be dropped (the only scope a Retry may act on).
    failed_paths: Vec<PathBuf>,
    history_docs: Vec<DocId>,
}

/// The most one live segment may grow to without a successful rotation (4 x the rotation
/// threshold; at most half the recovery read limit).
fn live_cap(cfg: Config, doc_len: u64) -> u64 {
    cfg.max_doc_bytes.max(2 * doc_len).saturating_mul(4).min(READ_CAP / 2)
}

/// What the user decides about a recovery (toast buttons, by token).
enum Pending {
    Restored { doc: DocId, disk: Option<Rope> },
    Copy { text: String, files: Vec<Target>, title: String, untitled: u32, origin: Option<u64>, key: (u64, u8) },
    Kept { files: Vec<PathBuf> },
    Leftover(Box<Leftover>),
}

/// A leftover of an earlier session waiting in the "Review…" list (no text in memory).
#[derive(Clone, Debug)]
pub struct Leftover {
    pub dir: PathBuf,
    pub title: String,
    pub path: Option<PathBuf>,
    pub untitled: u32,
    pub when_ms: u64,
    pub status: LeftoverStatus,
    pub files: Vec<PathBuf>,
    /// A REMOTE document's leftover (its key, `wsl+<distro>:<path>`): never read as a local
    /// path; "Open Recovered Copy" reads the journal's own text and leaves it untouched.
    pub remote: Option<String>,
}

/// The distro / host label of a remote key (`wsl+Ubuntu:/a` -> `WSL: Ubuntu`).
pub fn remote_key_label(key: &str) -> String {
    crate::host::Authority::label_of_prefix(key.split(':').next().unwrap_or(key))
}

/// Does the remote key `key` belong to the host with key prefix `prefix` (`wsl+Ubuntu`)? The
/// host part compares case-insensitively (WSL distribution names are: `wsl.exe -d ubuntu`
/// and `-d Ubuntu` are one distribution), the path exactly.
pub fn remote_key_matches(key: &str, prefix: &str) -> bool {
    key.len() > prefix.len() && key.is_char_boundary(prefix.len()) && key[..prefix.len()].eq_ignore_ascii_case(prefix) && key.as_bytes()[prefix.len()] == b':'
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeftoverStatus {
    /// Restorable in place.
    Unsaved,
    /// Restorable in place, part of it lost (damaged recovery data).
    Damaged,
    /// The file changed on disk since: a copy can be opened.
    Changed,
    /// The file no longer exists: a copy can be opened.
    Missing,
    /// The changes apply to a version of the file that is gone and there is no copy.
    NoCopy,
    /// The file cannot be reached now.
    Unreachable(String),
    /// The document was renamed / saved as this path.
    Moved(PathBuf),
    /// Written by a newer Ferrum.
    Newer,
    /// A remote document's journal whose host is not connected (its label, `WSL: Ubuntu`):
    /// its text can be opened as a copy without connecting; nothing else is done with it.
    Remote(String),
    /// Damaged recovery data: what its intact records show can be opened as a copy.
    DamagedParts,
    /// Conflicting history links: each journal can be opened as a copy.
    Conflicting,
    /// Damaged recovery data of which nothing can be read (kept until Discard).
    Unreadable,
}

impl LeftoverStatus {
    pub fn label(&self) -> String {
        match self {
            LeftoverStatus::DamagedParts => "recovery data damaged: parts can be opened as a copy".into(),
            LeftoverStatus::Conflicting => "conflicting recovery data: can be opened as a copy".into(),
            LeftoverStatus::Unreadable => "recovery data damaged: nothing can be read".into(),
            LeftoverStatus::Unsaved => "unsaved changes".into(),
            LeftoverStatus::Damaged => "unsaved changes (recovery data damaged)".into(),
            LeftoverStatus::Changed => "the file on disk changed since (or a save of it was interrupted)".into(),
            LeftoverStatus::Missing => "the file no longer exists".into(),
            LeftoverStatus::NoCopy => "cannot be applied: the original file is gone".into(),
            LeftoverStatus::Unreachable(r) => format!("the file cannot be reached ({r})"),
            LeftoverStatus::Moved(p) => format!("renamed to {}", p.display()),
            LeftoverStatus::Newer => "written by a newer Ferrum".into(),
            LeftoverStatus::Remote(label) => format!("{label} — not connected"),
        }
    }
    pub fn can_restore(&self) -> bool {
        matches!(self, LeftoverStatus::Unsaved | LeftoverStatus::Damaged)
    }
    /// "Open Recovered Copy" is offered. An unreachable file's journal is read without the
    /// file (its snapshot, when it has one: most journals do) — work stays reachable when
    /// paths change.
    pub fn can_copy(&self) -> bool {
        matches!(
            self,
            LeftoverStatus::Unsaved
                | LeftoverStatus::Damaged
                | LeftoverStatus::Changed
                | LeftoverStatus::Missing
                | LeftoverStatus::Moved(_)
                | LeftoverStatus::Unreachable(_)
                | LeftoverStatus::DamagedParts
                | LeftoverStatus::Conflicting
                | LeftoverStatus::Remote(_)
        )
    }
}

/// Results of the scan threads (-> UI).
pub enum ScanEvent {
    /// A file of the last session: open it (its loader restores it in place).
    OpenFile(PathBuf),
    /// An untitled document of the last session, recovered.
    Untitled(Box<restore::Restored>),
    /// Leftovers of a remote document (its key): kept untouched until that host is
    /// connected, then the document is opened (and recovered against the remote bytes).
    OpenRemote(String),
    /// Leftovers for the "Review…" list.
    Listed(Vec<Leftover>),
    /// "Open Recovered Copy" from the list: the recovery, and the title to show. `keep`: the
    /// journal stays exactly as it is (a remote leftover read without its host).
    Copy { r: Box<restore::Restored>, title: String, keep: bool },
    /// A leftover whose file moved to where `doc` (open, unedited) is now: its recovery.
    Moved { doc: DocId, r: Box<restore::Restored> },
    /// The scan ended (`more`: folders were left for a later check).
    Done { more: bool },
}

/// A message for the user (shown once by `ui`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub warning: bool,
    pub text: String,
    /// Offer "Retry" (protection is off).
    pub retry: bool,
    /// Offer "Check for Recoverable Files".
    pub check: bool,
    /// Offer "Retry" of Delete Recovery Data (part of it failed): the token of exactly what
    /// failed in that confirmed operation ([`Journal::retry_delete_recovery_data`]).
    pub retry_delete: Option<u64>,
}

/// What a finished removal was for.
enum Purpose {
    DeleteRecoveryData(Box<DeleteReport>),
    Quiet,
}

/// The journal of a save (the save worker records it before the rename).
pub struct SaveHook {
    tx: Sender<Msg>,
    key: u64,
    frontier: Frontier,
    path: String,
    /// Set to the (length, hash) of the saved record once the writer acknowledged it durable:
    /// what a `SavedProof` is checked against. Each save has its OWN slot (it belongs to
    /// that save's lane operation: two saves of one document never share a proof).
    recorded: Mutex<Option<(u64, u128)>>,
}

impl SaveHook {
    /// Called on the save worker with the bytes about to become the file: the saved record
    /// — preceded by a full snapshot of the text when the file is about to be rewritten in
    /// place — is written and synced before this returns (bounded wait; a journal problem
    /// never blocks or fails the save).
    pub fn record(&self, w: &WrittenBytes, snap: &SaveSnapshot) {
        faults::hit("save.beforeSavedRecord");
        let disk = DiskIdentity::from_parts(w.len, w.hash, snap.encoding, snap.line_ending, false, false);
        let record = SavedRecord { frontier: self.frontier.clone(), disk, text_chars: snap.rope.len_chars() as u64, text_hash: hash_rope(&snap.rope), path: self.path.clone() };
        let snapshot = w.in_place.then(|| snap.rope.clone());
        let (ack, rx) = crossbeam_channel::bounded(1);
        if self.tx.send(Msg::Saved { key: self.key, record: Box::new(record), snapshot, ack }).is_ok() && rx.recv_timeout(SAVE_WAIT) == Ok(true) {
            *self.recorded.lock().unwrap_or_else(|e| e.into_inner()) = Some((w.len, w.hash));
        } else {
            log::warn!("journal: the saved record of {} was not confirmed", self.path);
        }
        faults::hit("save.afterSavedRecord");
    }

    /// The (length, hash) of this save's durable saved record (`None`: not confirmed).
    pub fn proof(&self) -> Option<(u64, u128)> {
        *self.recorded.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Journal {
    pub cfg: Config,
    root: PathBuf,
    tx: Option<Sender<Msg>>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub stats: Arc<Stats>,
    docs: HashMap<DocId, DocJ>,
    keys: HashMap<u64, DocId>,
    pending: Vec<DocId>,
    pub timer_armed: bool,
    next_key: u64,
    scan_rx: Receiver<ScanEvent>,
    scan_tx: Sender<ScanEvent>,
    ev_rx: Receiver<writer::Event>,
    ev_tx: Sender<writer::Event>,
    waker: Arc<Mutex<Option<Waker>>>,
    actions: HashMap<u64, Pending>,
    next_token: u64,
    /// Restored documents the user has not decided about (value: a Partial restore).
    undecided: HashMap<DocId, bool>,
    /// Leftovers waiting in the "Review…" list.
    pub leftovers: Vec<Leftover>,
    /// Leftover files held (locked) because nothing durable covers them yet.
    held: Vec<Target>,
    told: HashSet<Cause>,
    exposed_told: bool,
    notices: Vec<Notice>,
    purposes: HashMap<u64, Purpose>,
    next_tag: u64,
    /// Recoveries handled (dump-state `/journal/restored`).
    pub restored: Vec<Value>,
    /// UI-thread time spent pulling and encoding ops, and the edits it covered.
    pub ui_nanos: u64,
    pub ui_edits: u64,
    edits_since_drain: u64,
    pub scans: u64,
    pub scan_done: bool,
    /// The "more than one scan looks at" notice was shown (once per session).
    pub scan_limit_told: bool,
    /// UI-thread time spent handling scan results (dump-state `/journal/scanUiNanos`).
    pub scan_ui_nanos: u64,
    /// This run is not an interactive window (a script, a headless run, a timed exit).
    unattended: bool,
    /// The state folder was named explicitly (`FERRUM_STATE_DIR` / `FERRUM_CONFIG_DIR`, or a
    /// root given to [`Journal::with_root`]).
    private_state: bool,
    /// Journaling can never be turned on in this run (unattended, real state folder).
    forced_off: bool,
    /// "Don't Save" / "Replace" / "Reload" / "Discard" presses of the workbench's prompts, per
    /// document: the only way a dirty document's journal goes when it is closed
    /// ([`store::UserProof`]). Each is tied to the document's version at the press, consumed
    /// once by the action it authorises, and expired by the caller right after that action
    /// ([`Journal::expire_presses`]) — a press never outlives its dialog.
    pressed: HashMap<DocId, Press>,
    /// "Revert File" presses (document -> its version at the press), kept apart from the
    /// close-prompt presses so a pending revert never authorises a close; consumed by the
    /// revert that lands for that version, expired when it fails or goes stale.
    revert_press: HashMap<DocId, u64>,
    /// Segment sizes the invariant check saw last (a protected segment never shrinks).
    inv_seen: Mutex<HashMap<PathBuf, u64>>,
    /// Retry tokens of Delete Recovery Data results: the files / documents that failed in
    /// that confirmed operation (consumed by the Retry press, once).
    retry_scopes: HashMap<u64, (Vec<PathBuf>, Vec<DocId>)>,
    /// Shared originals of copies, by id; the open copies by their identity; the copy
    /// notifications by the identity of what they offer (the same work is offered once).
    originals: HashMap<u64, Original>,
    next_gid: u64,
    copy_docs: HashMap<(u64, u8), DocId>,
    offered: HashMap<(u64, u8), u64>,
}

/// A registered press: what was chosen, for the document at which version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Press {
    choice: Choice,
    version: u64,
}

/// Was the state folder named explicitly for this process — and is it NOT the real one? A
/// named folder that resolves to the user's real state folder (same canonical path, or the
/// same directory identity through a link) is not private.
pub fn private_state_dir() -> bool {
    let named = std::env::var_os("FERRUM_STATE_DIR").is_some() || std::env::var_os("FERRUM_CONFIG_DIR").is_some();
    named && !same_dir(&state_dir(), &default_state_dir())
}

/// Do `a` and `b` name the same directory? Canonical paths, then file identity (dev + inode
/// / volume serial + file id) when both exist; lexically equal paths otherwise.
pub fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| ferrum_platform::paths::canonicalize(p).ok();
    match (canon(a), canon(b)) {
        (Some(x), Some(y)) => x == y || matches!((ferrum_platform::fsid::path_id(&x), ferrum_platform::fsid::path_id(&y)), (Ok(i), Ok(j)) if i == j),
        _ => a == b,
    }
}

/// What a run that is not an interactive window prints when it leaves recovery data alone.
pub const UNATTENDED_OFF_MESSAGE: &str = "ferrum: crash recovery is off for this run (not an interactive window and no private FERRUM_STATE_DIR / FERRUM_CONFIG_DIR): recovery data in the state folder is left untouched.";

impl Journal {
    /// The journal of this run. `unattended`: not an interactive window (`--script`,
    /// `--no-render`, `--screenshot`, a windowed script, `FERRUM_EXIT_AFTER`). Such a run with
    /// the REAL state folder never scans, adopts, restores or deletes recovery data: its
    /// journal is off for the whole run (said on stderr). With a private state folder it
    /// works normally and, at its end, removes only the journals it created itself.
    pub fn for_run(cfg: Config, unattended: bool) -> Journal {
        if unattended && !private_state_dir() {
            eprintln!("{UNATTENDED_OFF_MESSAGE}");
            let mut j = Journal::with_root(Config { enabled: false, ..cfg }, journals_root());
            j.unattended = true;
            j.private_state = false;
            j.forced_off = true;
            return j;
        }
        let mut j = Journal::new(cfg);
        j.unattended = unattended;
        j
    }

    pub fn new(cfg: Config) -> Journal {
        let j = Journal::with_root(cfg, journals_root());
        // An overridden state directory outside the user profile (Windows): its ACL may not be
        // owner-only. Told once.
        let overridden = private_state_dir();
        let profile: Vec<String> = ["USERPROFILE", "LOCALAPPDATA", "APPDATA"].iter().filter_map(|v| std::env::var(v).ok()).collect();
        let mut j = j;
        j.private_state = overridden;
        if store::exposure_warning(&state_dir().to_string_lossy(), overridden, &profile, cfg!(windows)) {
            j.exposed_told = true;
            j.notices.push(Notice {
                warning: true,
                text: format!("Recovery data is stored in '{}', outside your user profile: other users may be able to read it.", state_dir().display()),
                retry: false,
                check: false,
                retry_delete: None,
            });
        }
        j
    }

    /// A journal service writing below `root` (tests).
    pub fn with_root(cfg: Config, root: PathBuf) -> Journal {
        let (scan_tx, scan_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let mut j = Journal {
            cfg,
            root,
            tx: None,
            thread: None,
            stats: Arc::new(Stats::default()),
            docs: HashMap::new(),
            keys: HashMap::new(),
            pending: Vec::new(),
            timer_armed: false,
            next_key: 1,
            scan_rx,
            scan_tx,
            ev_rx,
            ev_tx,
            waker: Arc::new(Mutex::new(None)),
            actions: HashMap::new(),
            next_token: 1,
            undecided: HashMap::new(),
            leftovers: Vec::new(),
            held: Vec::new(),
            told: HashSet::new(),
            exposed_told: false,
            notices: Vec::new(),
            purposes: HashMap::new(),
            next_tag: 1,
            restored: Vec::new(),
            ui_nanos: 0,
            ui_edits: 0,
            edits_since_drain: 0,
            scans: 0,
            scan_done: false,
            scan_limit_told: false,
            scan_ui_nanos: 0,
            unattended: false,
            private_state: true,
            forced_off: false,
            pressed: HashMap::new(),
            revert_press: HashMap::new(),
            inv_seen: Mutex::new(HashMap::new()),
            retry_scopes: HashMap::new(),
            originals: HashMap::new(),
            next_gid: 1,
            copy_docs: HashMap::new(),
            offered: HashMap::new(),
        };
        if cfg.enabled {
            j.start_thread();
        }
        j
    }

    /// Where the writer's (and the scans') events go: the event channel, then a wake.
    fn sink(&self) -> Arc<dyn Fn(writer::Event) + Send + Sync> {
        let tx = self.ev_tx.clone();
        let w = self.waker.clone();
        Arc::new(move |e| {
            let _ = tx.send(e);
            if let Some(w) = w.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                w();
            }
        })
    }

    fn wake(&self) {
        if let Some(w) = self.waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            w();
        }
    }

    fn start_thread(&mut self) {
        let (tx, rx) = unbounded();
        match writer::spawn(rx, self.stats.clone(), self.sink()) {
            Ok(h) => {
                self.tx = Some(tx);
                self.thread = Some(h);
            }
            Err(e) => {
                log::warn!("journal: cannot start the writer thread: {e}");
                self.tell(Cause::Writer, "", &format!("the recovery writer could not be started ({e})"));
            }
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
        (self.enabled() && self.cfg.enabled).then(|| self.root.clone())
    }

    /// The waker the writer and scan threads use to report back.
    pub fn set_waker(&mut self, waker: Waker) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }

    /// Scan for leftovers off the UI thread (a single directory read when there are none;
    /// the UI is woken only when something was found). `startup`: documents of the last
    /// session are restored in place (at most [`AUTO_RESTORE_MAX`]); everything else, and
    /// everything found by a later check, is listed.
    pub fn start_scan(&mut self, waker: Waker) {
        self.set_waker(waker);
        self.scan(true);
    }

    /// "Check for Recoverable Files": list every leftover (none is opened automatically).
    pub fn check_now(&mut self) {
        self.leftovers.clear();
        self.scan(false);
    }

    fn scan(&mut self, startup: bool) {
        if !self.enabled() || !self.cfg.enabled {
            return;
        }
        self.scans += 1;
        self.scan_done = false;
        let root = self.root.clone();
        let tx = self.scan_tx.clone();
        let stats = self.stats.clone();
        let waker = self.waker.clone();
        let r = std::thread::Builder::new().name("ferrum-journal-scan".into()).spawn(move || {
            let wake = move || {
                if let Some(w) = waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    w();
                }
            };
            scan(&root, &tx, &stats, startup, &wake);
        });
        if let Err(e) = r {
            log::warn!("journal: cannot start the scan: {e}");
        }
    }

    pub fn take_scan_events(&mut self) -> Vec<ScanEvent> {
        self.scan_rx.try_iter().collect()
    }

    /// Recover one listed leftover on a worker ("Restore" of an untitled one, "Open Recovered
    /// Copy"): the result comes back as a scan event.
    pub fn recover_leftover(&mut self, l: &Leftover, as_copy: bool) {
        let tx = self.scan_tx.clone();
        let waker = self.waker.clone();
        let l = l.clone();
        let _ = std::thread::Builder::new().name("ferrum-journal-recover".into()).spawn(move || {
            // A remote leftover: its own text only (never classified against a file).
            let disk = l.path.as_ref().filter(|_| l.remote.is_none()).and_then(|p| match restore_reach(p) {
                Reach::Present => ferrum_workspace::safe_read::read_file(p, &ferrum_workspace::safe_read::ReadPolicy { max_bytes: crate::docs::MAX_FILE_BYTES, symlinks: ferrum_workspace::safe_read::Symlinks::Follow }).ok(),
                _ => None,
            });
            let Some(r) = restore::recover_dir(&l.dir, disk.as_deref(), READ_CAP, Buffer::new) else { return };
            let keep = l.remote.is_some();
            let ev = if as_copy || l.path.is_some() || keep { ScanEvent::Copy { r: Box::new(r), title: l.title.clone(), keep } } else { ScanEvent::Untitled(Box::new(r)) };
            let _ = tx.send(ev);
            if let Some(w) = waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                w();
            }
        });
    }

    /// Settings changed (live). Disabling STOPS WRITING and deletes nothing (a settings
    /// change — a workspace settings file changing with a `git checkout` — is no user's
    /// decision about recovery data): every live journal stays as it is and is still retired
    /// for a real reason (a save, a "Don't Save"); otherwise it is a leftover offered as
    /// usual. Only "Delete Recovery Data" deletes. Enabling starts journaling again (from each
    /// document's current text).
    pub fn configure(&mut self, cfg: Config, docs: &mut DocStore) {
        let was = self.cfg.enabled;
        self.cfg = if self.forced_off { Config { enabled: false, ..cfg } } else { cfg };
        let cfg = self.cfg;
        if was && !cfg.enabled {
            for j in self.docs.values_mut() {
                // What is journaled stays; nothing more is appended; the next journal starts
                // from the text it has then (the base is unknown from now on).
                j.base = None;
                j.want = None;
                if j.seg.is_some() && j.off.is_none() {
                    j.off = Some((Cause::Disabled, String::new()));
                }
            }
            self.pending.clear();
        } else if !was && cfg.enabled {
            if self.tx.is_none() {
                self.start_thread();
            }
            // Journals paused by the setting continue in a fresh segment (as a Retry does).
            self.retry(docs);
            for id in docs.ids() {
                self.note_edit(id);
            }
        }
    }

    /// The user pressed "Don't Save" in a close / close-all / quit prompt that listed these
    /// documents (or "Replace" over a document open with unsaved changes): when each is
    /// closed its journal goes (`Reason::User`). Without this press a dirty document's
    /// journal is never deleted by closing.
    pub fn dont_save_pressed(&mut self, docs: &DocStore, ids: &[DocId]) {
        for id in ids {
            if let Some(d) = docs.get(*id) {
                self.pressed.insert(*id, Press { choice: Choice::DontSave, version: d.buffer.version() });
            }
        }
    }

    /// The user pressed "Reload" in the "changed on disk" prompt of this document: its
    /// unsaved changes are discarded (see [`Journal::reloaded`]).
    pub fn reload_pressed(&mut self, docs: &DocStore, id: DocId) {
        if let Some(d) = docs.get(id) {
            self.pressed.insert(id, Press { choice: Choice::Discard, version: d.buffer.version() });
        }
    }

    /// "Revert File" pressed for `id` (at its current version).
    pub fn revert_pressed(&mut self, docs: &DocStore, id: DocId) {
        if let Some(d) = docs.get(id) {
            self.revert_press.insert(id, d.buffer.version());
        }
    }

    /// The revert of `id` failed or went stale: its press is over.
    /// Save participants (trim whitespace, final newline) changed the document from version
    /// `from` to `to` while its save was prepared: a Revert pressed for `from` and still
    /// waiting on the lane is for `to` now (the participants' edits belong to the user's own
    /// Save, not "typing since").
    pub fn retarget_revert(&mut self, id: DocId, from: u64, to: u64) {
        if let Some(v) = self.revert_press.get_mut(&id).filter(|v| **v == from) {
            *v = to;
        }
    }

    pub fn expire_revert(&mut self, id: DocId) {
        self.revert_press.remove(&id);
    }

    /// "Discard" of a restored untitled document (its notification): closing it deletes its
    /// journal.
    pub fn discard_pressed(&mut self, docs: &DocStore, id: DocId) {
        if let Some(d) = docs.get(id) {
            self.pressed.insert(id, Press { choice: Choice::Discard, version: d.buffer.version() });
        }
    }

    /// The dialog / action the presses for `ids` were made in is over: whatever was not
    /// consumed by it (a view that vanished, a close that did not happen, a reload that
    /// failed) can never authorise a later deletion.
    pub fn expire_presses(&mut self, ids: &[DocId]) {
        if self.pressed.is_empty() {
            return;
        }
        for id in ids {
            self.pressed.remove(id);
        }
    }

    /// Is a press registered for `id`? (Tests / dump.)
    pub fn has_press(&self, id: DocId) -> bool {
        self.pressed.contains_key(&id)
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

    /// [`Journal::note_edit`] with the edit's origin: the user typing into an exactly
    /// restored document keeps it (a Partial restore needs the explicit choice).
    #[inline]
    pub fn note_edit_from(&mut self, doc: DocId, origin: EditOrigin) {
        self.note_edit(doc);
        if origin == EditOrigin::User && !self.undecided.is_empty() && self.undecided.get(&doc) == Some(&false) {
            self.undecided.remove(&doc);
        }
    }

    /// Something is waiting for the flush timer.
    pub fn wants_timer(&self) -> bool {
        !self.pending.is_empty() && !self.timer_armed && self.tx.is_some()
    }

    fn entry(&mut self, id: DocId) -> &mut DocJ {
        let key = &mut self.next_key;
        let keys = &mut self.keys;
        self.docs.entry(id).or_insert_with(|| {
            *key += 1;
            keys.insert(*key, id);
            DocJ { key: *key, ..Default::default() }
        })
    }

    /// A document finished loading (or is new): its journal will start from this text.
    pub fn loaded(&mut self, docs: &mut DocStore, id: DocId) {
        let Some(d) = docs.get_mut(id) else { return };
        if d.is_virtual() || d.collab || self.docs.get(&id).is_some_and(|j| j.seg.is_some()) {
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
            // An Untitled document emptied again is not "unsaved" (no prompt) — but
            // while it has undoable history in this session its journal STAYS (the text is
            // one Undo away, before a crash and after it); with no history left it holds no
            // work and its journal goes.
            if !self.undecided.contains_key(&id)
                && self.docs.get(&id).is_some_and(|j| j.seg.is_some() && j.copy_key.0 == 0 && j.held_original.is_empty())
                && let Some(n) = docs.get(id).filter(|d| d.untitled.is_some() && d.buffer.is_empty() && !d.buffer.can_undo()).and_then(Nothing::clean_document)
            {
                self.retire_clean(docs, id, Some(Reason::Nothing(n)));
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
        let root = self.root.clone();
        let Some(d) = docs.get_mut(id) else {
            if let Some(j) = self.docs.remove(&id) {
                self.keys.remove(&j.key);
            }
            return true;
        };
        // Collaboration guest documents: the host's text is never persisted on the guest.
        if d.is_virtual() || d.collab {
            let _ = d.buffer.take_committed().count();
            return true;
        }
        if !cfg.enabled {
            // Journaling turned off by the setting: nothing is appended or started.
            let _ = d.buffer.take_committed().count();
            return true;
        }
        if !d.is_ready() {
            // Still loading: retried at the next deadline. Failed to load: nothing to journal
            // (never retried, so no timer keeps firing).
            return d.load != crate::docs::LoadState::Loading;
        }
        // (A segment being rotated away counts with its successor's size: see the live cap.)
        let live_total: u64 = self.docs.values().filter_map(|j| j.seg.as_ref().map(|s| j.rotating.as_ref().map_or(s.bytes, |r| r.bytes.min(s.bytes)))).sum();
        let mut tell: Option<(Cause, String, String)> = None;
        let j = {
            let key = &mut self.next_key;
            let keys = &mut self.keys;
            self.docs.entry(id).or_insert_with(|| {
                *key += 1;
                keys.insert(*key, id);
                DocJ { key: *key, ..Default::default() }
            })
        };
        // Not protected (the user was told): keep the op log's backlog bounded. Except: a new
        // segment is on its way (Retry, Delete Recovery Data) or awaited; after a failed
        // rotation the old segment is still live and keeps being written, up to the cap.
        let rotate_off = matches!(j.off, Some((Cause::Rotate, _))) && j.seg.is_some();
        // The one automatic retry a failed start scheduled, now that the document was
        // edited again (from its current text, like Retry).
        if j.off.is_some() && j.auto_retry && j.awaiting.is_none() && j.rotating.is_none() {
            j.auto_retry = false;
            j.auto_used = true;
            if j.seg.is_none() {
                j.base = None;
            }
            j.want = Some(Want::Retry);
        }
        if j.off.is_some() && j.awaiting.is_none() && !rotate_off && !matches!(j.want, Some(Want::Retry | Want::Fresh)) {
            let _ = d.buffer.take_committed().count();
            return true;
        }
        // The caps hold for LIVE growth too (a rotation that keeps failing must not grow a
        // journal without bound): past them nothing more is appended, the user is told once.
        // (4 x the rotation threshold. Not while a rotation is in flight: its answer decides
        // — the writer answers every rotation; a failure ends it and the cap then holds. A
        // new segment the user asked for — Retry, Delete Recovery Data — or one awaited is
        // let through.)
        let cur = j.seg.as_ref().map(|s| s.bytes);
        if let Some(cur) = cur
            && j.rotating.is_none()
            && !matches!(j.want, Some(Want::Retry | Want::Fresh))
            && j.awaiting.is_none()
            && (cur > live_cap(cfg, d.buffer.len_bytes() as u64) || live_total > cfg.max_total_bytes)
        {
            let _ = d.buffer.take_committed().count();
            let (cause, detail, why) = if live_total > cfg.max_total_bytes {
                let mb = cfg.max_total_bytes >> 20;
                (Cause::Limit, format!("{mb} MB"), format!("the recovery data limit ({mb} MB) is reached"))
            } else {
                let mb = (live_cap(cfg, d.buffer.len_bytes() as u64) as f64 / (1 << 20) as f64).max(0.01);
                (Cause::Limit, format!("{mb:.2} MB"), format!("its recovery data reached its size limit ({mb:.2} MB) and could not be rotated"))
            };
            j.off = Some((cause, detail));
            let title = d.title();
            self.tell(cause, &title, &why);
            return true;
        }
        if j.seg.is_none() && j.rotating.is_none() {
            if !d.is_dirty() {
                // Clean (e.g. undone back to the saved text): nothing to protect; the base
                // moves along.
                let _ = d.buffer.take_committed().count();
                if d.buffer.frontier() == d.buffer.committed_frontier() {
                    j.base = Some(Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: d.disk_ident.is_some() });
                }
                j.want = None;
                return true;
            }
            if live_total + d.buffer.len_bytes() as u64 > cfg.max_total_bytes {
                let _ = d.buffer.take_committed().count();
                let mb = cfg.max_total_bytes >> 20;
                j.off = Some((Cause::Limit, format!("{mb} MB")));
                j.want = None;
                tell = Some((Cause::Limit, d.title(), format!("the recovery data limit ({mb} MB) is reached")));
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
                let (pred, link) = j.link.take().unwrap_or((0, LinkKind::None));
                let rkey = d.remote.as_ref().and_then(|r| docs_key.clone().map(|f| f(r)));
                let (seg, start) = start_segment(&root, j, d, base, pred, link, rkey.as_deref());
                // Still "off" (if it was) until the writer confirms this segment.
                if j.off.is_some() {
                    j.awaiting = Some(seg.salt);
                }
                j.want = None;
                if tx.send(Msg::Start { key: j.key, seg: Box::new(start) }).is_err() {
                    return true;
                }
                j.seg = Some(seg);
            }
        }
        if let Some((cause, title, why)) = tell {
            self.tell(cause, &title, &why);
            return true;
        }
        // The batch: encoded for the live segment, and for the one a rotation is switching
        // to (the writer uses whichever is live when it gets the batch).
        let mut parts: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut n = 0u64;
        let mut refused = false;
        {
            let mut encs: Vec<&mut Seg> = j.seg.iter_mut().chain(j.rotating.iter_mut()).collect();
            for s in &encs {
                parts.push((s.salt, Vec::new()));
            }
            for op in d.buffer.take_committed() {
                let Ok(op) = op else { continue };
                let mut ok = true;
                for (k, s) in encs.iter_mut().enumerate() {
                    let out = &mut parts[k].1;
                    let at = out.len();
                    out.extend_from_slice(&[0; 4]);
                    if s.enc.encode(&op, out).is_err() {
                        out.truncate(at);
                        ok = false;
                        continue;
                    }
                    let len = (out.len() - at - 4) as u32;
                    out[at..at + 4].copy_from_slice(&len.to_le_bytes());
                }
                if ok {
                    n += 1;
                } else {
                    refused = true;
                }
            }
        }
        if refused {
            log::warn!("journal: an op of '{}' could not be journaled", d.title());
        }
        // A hold still open: the rope holds uncommitted text; send the ops and checkpoint
        // with the next batch (ops after the last checkpoint never apply on recovery).
        let settled = d.buffer.frontier() == d.buffer.committed_frontier();
        if n > 0 {
            let end = settled.then(|| BatchEnd { frontier: d.buffer.committed_frontier(), chars: d.buffer.rope().len_chars() as u64, rope: Some(d.buffer.rope().clone()) });
            let size = parts.first().map_or(0, |p| p.1.len() as u64);
            for s in j.seg.iter_mut().chain(j.rotating.iter_mut()) {
                s.bytes += size + n * FRAME_OVERHEAD as u64 + 64;
                s.ops += n;
            }
            j.batch += 1;
            let _ = tx.send(Msg::Batch { key: j.key, parts, end, batch: j.batch });
        }
        // Rotation: past the size / op limits (backing off after a failure: no retry until
        // the journal grew again — bounded by events, no timer), or wanted now.
        if settled && j.rotating.is_none() {
            let size_due = j.seg.as_ref().is_some_and(|s| ((s.bytes > cfg.max_doc_bytes && s.bytes > 2 * d.buffer.len_bytes() as u64) || s.ops > ROTATE_OPS) && s.bytes >= j.rotate_floor);
            let wanted = match j.want {
                Some(Want::AtRisk) => j.seg.as_ref().is_some_and(|s| !s.self_contained),
                Some(_) => true,
                None => false,
            };
            if (size_due || wanted)
                && let Some(old) = &j.seg
            {
                let rebind = j.want == Some(Want::Rebind);
                let base = Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: false };
                let old_salt = old.salt;
                let rkey = d.remote.as_ref().and_then(|r| docs_key.clone().map(|f| f(r)));
                let (seg, start) = start_segment(&root, j, d, base, old_salt, if rebind { LinkKind::Rebind } else { LinkKind::Rotation }, rkey.as_deref());
                // A remote document's PATH record is its remote key (no raw local path).
                let rec = rebind.then(|| match &rkey {
                    Some(k) => PathRecord { path: k.clone(), raw: None },
                    None => PathRecord { path: d.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), raw: d.path().map(RawPath::of) },
                });
                let salt = seg.salt;
                if tx.send(Msg::Rotate { key: j.key, seg: Box::new(start), rebind: rec }).is_ok() {
                    j.rotating = Some(seg);
                    if j.off.is_some() {
                        j.awaiting = Some(salt); // off until this segment is confirmed
                    }
                    if j.want == Some(Want::Fresh) {
                        j.fresh = Some(salt);
                    }
                }
                j.want = None;
            } else if wanted {
                j.want = None;
            }
        }
        settled
    }

    /// Tell the user (once per cause per session) that a document is not protected.
    fn tell(&mut self, cause: Cause, title: &str, why: &str) {
        if self.told.insert(cause) {
            let text = if title.is_empty() { format!("Crash recovery is not available: {why}.") } else { ui::unavailable_message(title, why) };
            self.notices.push(Notice { warning: true, text, retry: cause != Cause::Limit, check: false, retry_delete: None });
            self.wake();
        }
    }

    fn set_off(&mut self, docs: &DocStore, id: DocId, cause: Cause, detail: &str) {
        let title = docs.get(id).map(|d| d.title()).unwrap_or_default();
        if let Some(j) = self.docs.get_mut(&id) {
            j.off = Some((cause, detail.to_string()));
            j.want = None;
        }
        let why = match cause {
            Cause::Start => format!("its recovery data could not be written ({detail})"),
            Cause::Lock => format!("its recovery data could not be locked ({detail})"),
            Cause::Write => format!("writing its recovery data failed ({detail})"),
            Cause::Limit => format!("the recovery data limit ({detail}) is reached"),
            Cause::Writer => "the recovery writer stopped unexpectedly".to_string(),
            Cause::Rotate => format!("a new recovery data file could not be started ({detail})"),
            Cause::Unlinked => format!("its recovery data file was removed or replaced by another program ({detail})"),
            Cause::Disabled => return,
        };
        self.tell(cause, &title, &why);
    }

    /// Writer events (on wake). Returns whether something the user sees changed.
    pub fn on_events(&mut self, docs: &DocStore) -> bool {
        let evs: Vec<writer::Event> = self.ev_rx.try_iter().collect();
        let mut changed = false;
        for ev in evs {
            use writer::Event as E;
            match ev {
                // Protection is a POSITIVE confirmation of the current segment (Started /
                // Rotated); every failure event turns it off (and tells the user once).
                E::Started { key, salt, path } => {
                    if let Some(j) = self.keys.get(&key).and_then(|d| self.docs.get_mut(d))
                        && let Some(s) = j.seg.as_mut().filter(|s| s.salt == salt)
                    {
                        s.confirmed = true;
                        s.path = path;
                        j.auto_retry = false;
                        j.auto_used = false;
                        if j.awaiting == Some(salt) {
                            j.awaiting = None;
                            j.off = None;
                            changed = true;
                        }
                    }
                }
                E::StartFailed { key, salt, cause, detail } => {
                    let Some(&id) = self.keys.get(&key) else { continue };
                    if let Some(j) = self.docs.get_mut(&id) {
                        if j.seg.as_ref().is_some_and(|s| s.salt == salt) {
                            j.seg = None;
                        }
                        if j.rotating.as_ref().is_some_and(|s| s.salt == salt) {
                            j.rotating = None;
                        }
                        if j.awaiting == Some(salt) {
                            j.awaiting = None;
                        }
                        // One automatic retry on the next edit (not after the automatic one).
                        j.auto_retry = !j.auto_used;
                    }
                    self.set_off(docs, id, cause, &detail);
                    changed = true;
                }
                E::WriteFailed { key, detail } => {
                    let Some(&id) = self.keys.get(&key) else { continue };
                    if let Some(j) = self.docs.get_mut(&id) {
                        j.seg_failed = true;
                    }
                    self.set_off(docs, id, Cause::Write, &detail);
                    changed = true;
                }
                E::Rotated { key, salt, path } => {
                    if let Some(j) = self.keys.get(&key).and_then(|d| self.docs.get_mut(d))
                        && j.rotating.as_ref().is_some_and(|s| s.salt == salt)
                    {
                        let mut s = j.rotating.take();
                        if let Some(s) = s.as_mut() {
                            s.confirmed = true;
                            s.path = path;
                        }
                        j.seg = s;
                        // Protected again only by the segment started AFTER the protection
                        // went off (from the text as it was then): one sent earlier misses
                        // what was dropped meanwhile.
                        if j.awaiting == Some(salt) || matches!(j.off, Some((Cause::Rotate, _))) {
                            j.off = None;
                        }
                        j.awaiting = None;
                        j.seg_failed = false;
                        j.rotate_floor = 0;
                        changed = true;
                    }
                }
                E::RotationFailed { key, salt, detail } => {
                    let Some(&id) = self.keys.get(&key) else { continue };
                    let Some(j) = self.docs.get_mut(&id).filter(|j| j.rotating.as_ref().is_some_and(|s| s.salt == salt)) else { continue };
                    j.rotating = None;
                    if j.awaiting == Some(salt) {
                        j.awaiting = None;
                    }
                    let fresh_failed = j.fresh.take() == Some(salt);
                    // Back off: no new attempt until the journal doubled (events, no timer).
                    j.rotate_floor = j.seg.as_ref().map_or(0, |s| s.bytes.saturating_mul(2).max(1 << 20));
                    // A failed segment and no new one: nothing is written at all.
                    let cause = if j.seg_failed { Cause::Write } else { Cause::Rotate };
                    if fresh_failed {
                        self.fresh_result(id, Err(detail.clone()));
                    }
                    // Off (shown, told once per cause) — the old segment may still be written,
                    // up to the cap, but the protection the user sees is never assumed.
                    self.set_off(docs, id, cause, &detail);
                    changed = true;
                }
                E::Removed { tag, removed, in_use, failed } => {
                    match self.purposes.get_mut(&tag) {
                        Some(Purpose::DeleteRecoveryData(r)) => {
                            r.removed += removed;
                            r.in_use += in_use;
                            r.failed += failed.len();
                            r.failed_paths.extend(failed);
                            r.parts = r.parts.saturating_sub(1);
                            changed |= self.finish_delete(tag);
                        }
                        Some(Purpose::Quiet) => {
                            self.purposes.remove(&tag);
                        }
                        None => {}
                    }
                }
                E::Unlinked { key, salt, detail } => {
                    let Some(&id) = self.keys.get(&key) else { continue };
                    if let Some(j) = self.docs.get_mut(&id)
                        && j.seg.as_ref().is_some_and(|s| s.salt == salt)
                    {
                        j.seg_failed = true;
                    }
                    self.set_off(docs, id, Cause::Unlinked, &detail);
                    changed = true;
                }
                E::Superseded { key, salt, gone, detail } => {
                    // The old segment of a rotation: for Delete Recovery Data, whether its
                    // history really went.
                    if let Some(&id) = self.keys.get(&key)
                        && let Some(j) = self.docs.get_mut(&id)
                        && j.fresh == Some(salt)
                    {
                        j.fresh = None;
                        changed |= self.fresh_result(id, if gone { Ok(()) } else { Err(detail) });
                    }
                }
                E::Exposed { path } => {
                    if !self.exposed_told {
                        self.exposed_told = true;
                        self.notices.push(Notice {
                            warning: true,
                            text: format!("The recovery data folder '{}' can be read by other users (its permissions were left as they are).", path.display()),
                            retry: false,
                            check: false,
                            retry_delete: None,
                        });
                        changed = true;
                    }
                }
                E::Panicked { detail } => {
                    log::error!("journal: the writer thread panicked: {detail}");
                    self.tx = None;
                    let ids: Vec<DocId> = self.docs.iter().filter(|(_, j)| j.seg.is_some()).map(|(id, _)| *id).collect();
                    for id in ids {
                        self.set_off(docs, id, Cause::Writer, &detail);
                    }
                    // Nothing more will answer: report what is known.
                    let tags: Vec<u64> = self.purposes.keys().copied().collect();
                    for tag in tags {
                        if let Some(Purpose::DeleteRecoveryData(r)) = self.purposes.get_mut(&tag) {
                            let titles: Vec<(DocId, String)> = r.fresh.drain().collect();
                            r.history_docs.extend(titles.iter().map(|x| x.0));
                            r.history.extend(titles.into_iter().map(|(_, t)| (t, "the recovery writer stopped".to_string())));
                            r.parts = 0;
                            self.finish_delete(tag);
                        }
                    }
                    changed = true;
                }
            }
        }
        changed
    }

    /// One of this window's documents had its history dropped (Ok) or not (Err: why) for a
    /// Delete Recovery Data: recorded in its report (which is finished when complete).
    fn fresh_result(&mut self, id: DocId, r: Result<(), String>) -> bool {
        let Some(tag) = self.purposes.iter().find_map(|(t, p)| matches!(p, Purpose::DeleteRecoveryData(d) if d.fresh.contains_key(&id)).then_some(*t)) else { return false };
        if let Some(Purpose::DeleteRecoveryData(d)) = self.purposes.get_mut(&tag) {
            let title = d.fresh.remove(&id).unwrap_or_default();
            match r {
                Ok(()) => d.removed += 1,
                Err(why) => {
                    d.history.push((title, why));
                    d.history_docs.push(id);
                }
            }
        }
        self.finish_delete(tag)
    }

    /// Report a Delete Recovery Data once every part answered (true: a notice was added).
    fn finish_delete(&mut self, tag: u64) -> bool {
        let done = matches!(self.purposes.get(&tag), Some(Purpose::DeleteRecoveryData(r)) if r.parts == 0 && r.fresh.is_empty());
        if !done {
            return false;
        }
        let Some(Purpose::DeleteRecoveryData(r)) = self.purposes.remove(&tag) else { return false };
        let failed = r.failed > 0 || !r.history.is_empty();
        // Retry acts only on what failed here (never on whatever exists at the press).
        let retry = failed.then(|| {
            let t = self.next_token;
            self.next_token += 1;
            self.retry_scopes.insert(t, (r.failed_paths.clone(), r.history_docs.clone()));
            t
        });
        self.notices.push(Notice { warning: failed, text: ui::deleted_report(r.removed, r.in_use, r.failed, &r.history), retry: false, check: false, retry_delete: retry });
        self.wake();
        true
    }

    /// Messages for the user (drained by `ui`).
    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// THE protection state of a document — the only place it is derived: protected exactly
    /// when the writer CONFIRMED its current segment durable (`Started` / `Rotated`) and no
    /// failure event came since (start, write, rotation, unlink, size cap, writer death all
    /// set `off`; only a confirmation of a new segment clears it). The status item, the dump
    /// and the invariant check all read this.
    pub fn protected(&self, id: DocId) -> bool {
        self.cfg.enabled && self.tx.is_some() && self.docs.get(&id).is_some_and(|j| j.off.is_none() && !j.seg_failed && j.seg.as_ref().is_some_and(|s| s.confirmed))
    }

    /// The invariant (checked by tests through dump-state, and by debug builds): every
    /// document [`Journal::protected`] says is protected has a durable, locked, growing
    /// segment on disk. Returns the violations (empty: it holds). Does file IO: not for
    /// the hot path.
    pub fn invariant_violations(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = self.inv_seen.lock().unwrap_or_else(|e| e.into_inner());
        for (id, j) in &self.docs {
            if !self.protected(*id) {
                continue;
            }
            let Some(s) = j.seg.as_ref() else { continue };
            let len = match std::fs::symlink_metadata(&s.path) {
                Ok(m) if m.is_file() => m.len(),
                _ => {
                    out.push(format!("{}: protected but its segment is missing", s.path.display()));
                    continue;
                }
            };
            if len < FRAME_OVERHEAD as u64 {
                out.push(format!("{}: protected but its segment holds no header", s.path.display()));
            }
            if let Ok(f) = ferrum_platform::private::open_private_read(&s.path)
                && f.try_lock_shared().is_ok()
            {
                let _ = f.unlock();
                out.push(format!("{}: protected but its segment is not locked", s.path.display()));
            }
            let prev = seen.insert(s.path.clone(), len).unwrap_or(0);
            if len < prev {
                out.push(format!("{}: protected but its segment shrank ({prev} -> {len} bytes)", s.path.display()));
            }
        }
        out
    }

    /// Documents whose protection is off (status item).
    pub fn unprotected(&self, docs: &DocStore) -> Vec<String> {
        if !self.cfg.enabled {
            return Vec::new(); // the user turned it off: nothing to warn about
        }
        let mut v: Vec<String> = self.docs.iter().filter(|(_, j)| j.off.is_some()).filter_map(|(id, _)| docs.get(*id).filter(|d| d.is_dirty()).map(|d| d.title())).collect();
        v.sort();
        v
    }

    /// "Retry": try again to protect every unprotected document (a new journal from its
    /// current text; the writer thread is restarted if it died). The document stays "off"
    /// (shown) until the writer confirms the new segment; a failure tells the user again.
    pub fn retry(&mut self, docs: &DocStore) {
        if self.tx.is_none() && self.cfg.enabled {
            self.start_thread();
        }
        self.told.clear();
        let ids: Vec<DocId> = self.docs.iter().filter(|(_, j)| j.off.is_some()).map(|(id, _)| *id).collect();
        for id in ids {
            if let Some(j) = self.docs.get_mut(&id) {
                if j.seg.is_none() {
                    j.base = None; // start from the current text
                }
                j.want = Some(Want::Retry);
                j.auto_retry = false;
                j.auto_used = false;
            }
            if docs.get(id).is_some_and(Document::is_dirty) {
                self.note_edit(id);
            }
        }
    }

    /// The document now has another path (Save As, explorer rename, LSP rename): its journal
    /// rotates into the new path's directory with a self-contained base, so work typed from
    /// now on is recovered for the NEW path and the old path's journal never brings the
    /// document back under the old name.
    pub fn rebound(&mut self, docs: &mut DocStore, id: DocId) {
        let Some(j) = self.docs.get_mut(&id) else { return };
        if j.seg.is_some() || j.rotating.is_some() {
            j.want = Some(Want::Rebind);
            self.pending.retain(|d| *d != id);
            self.drain(docs, id);
            if self.docs.get(&id).is_some_and(|j| j.want.is_some()) {
                self.note_edit(id); // (a rotation in flight: after it)
            }
        } else if let Some(b) = j.base.as_mut() {
            // Not journaled yet: the next journal starts in the new directory.
            b.is_disk_text = b.is_disk_text && docs.get(id).is_some_and(|d| d.disk_ident == b.disk);
        }
    }

    /// The file the journal applies to changed or went away on disk while the document has
    /// unsaved changes: make the journal self-contained now (a snapshot of the current text),
    /// so a crash can still offer the work as a copy.
    pub fn base_at_risk(&mut self, docs: &mut DocStore, id: DocId) {
        let Some(j) = self.docs.get_mut(&id) else { return };
        match &j.seg {
            Some(s) if !s.self_contained => {
                j.want = Some(Want::AtRisk);
                self.note_edit(id);
                self.flush(docs, false);
            }
            Some(_) => {}
            None => {
                if let Some(b) = j.base.as_mut() {
                    b.is_disk_text = false; // its first journal will carry a snapshot
                }
            }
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
        if j.off.is_some() || d.buffer.frontier() != d.buffer.committed_frontier() {
            return None;
        }
        let path = match &d.remote {
            Some(r) => docs.remote_key(r).unwrap_or_default(),
            None => d.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
        };
        Some(SaveHook { tx, key: j.key, frontier: d.buffer.committed_frontier(), path, recorded: Mutex::new(None) })
    }

    /// A save completed and left the document clean: its journal is closed and removed (the
    /// work is on disk, durably: `Reason::Saved`, proven by [`SavedProof::of_save`] — the
    /// bytes written are the ones the journal's durable saved record names); without that
    /// proof it is released (kept on disk: the next start finds it equal to the file). The
    /// next edit starts a new one.
    ///
    /// `recorded`: the durable saved record of THE SAVE THAT LANDED (its own slot, carried
    /// by its lane operation's completion) — never another save's.
    pub fn disk_synced(&mut self, docs: &mut DocStore, id: DocId, recorded: Option<(u64, u128)>) {
        // Without the save's own record (a save asked for while the document had no journal
        // yet — it was clean — whose journal started during the write: type, Undo) the
        // document may still be clean AS A FACT now (its text is the text this completed
        // save confirmed on disk): the same proof a close uses. Found by the model test:
        // the journal was released instead, WITHOUT the undo that had not been
        // flushed, and the next start "restored" the undone text.
        let reason = docs.get(id).and_then(|d| SavedProof::of_save(d, recorded).map(Reason::Saved).or_else(|| Nothing::clean_document(d).map(Reason::Nothing)));
        self.retire_clean(docs, id, reason);
    }

    /// The document was made identical to the file on disk by a reload that LANDED (its text
    /// replaced, clean as a fact): see [`ReloadWhy`] for which proof lets its journal go
    /// (none: the journal is kept as a leftover).
    pub fn reloaded(&mut self, docs: &mut DocStore, id: DocId, why: ReloadWhy) {
        let reason = match why {
            ReloadWhy::External => docs.get(id).and_then(Nothing::clean_document).map(Reason::Nothing),
            ReloadWhy::ReloadPressed => (self.pressed.get(&id).map(|p| p.choice) == Some(Choice::Discard)).then(|| Reason::User(UserProof::pressed(Choice::Discard))),
            // Only the press for exactly the version the revert read was taken at.
            ReloadWhy::Revert { at } => (self.revert_press.remove(&id) == Some(at)).then(|| Reason::User(UserProof::pressed(Choice::Revert))),
        };
        // Whatever press there was is used up by this reload (never by a later close).
        self.pressed.remove(&id);
        self.retire_clean(docs, id, reason);
    }

    /// `reason` None: no proof that the journal may go: it is released (closed, kept on disk
    /// as a leftover) instead.
    fn retire_clean(&mut self, docs: &mut DocStore, id: DocId, reason: Option<Reason>) {
        let Some(d) = docs.get_mut(id) else { return };
        if d.is_dirty() || d.saving.is_some() {
            return; // typed meanwhile: the journal (with its saved record) stays
        }
        let tx = self.tx.clone();
        let j = self.entry(id);
        j.rotating = None;
        // The damaged original of an undecided restore goes only with the user's press.
        let held = std::mem::take(&mut j.held_original);
        j.damaged_origin = 0;
        // (An explicit save was the user's Keep: the original goes now that it is durable.)
        let keep = std::mem::take(&mut j.keep_on_save);
        // An opened copy decided by a durable save / the user's press: its shared
        // original loses this holder (it goes when no copy of it is undecided).
        let copy_hold = std::mem::take(&mut j.copy_hold);
        let copy_reason = reason.clone().filter(|r| matches!(r, Reason::Saved(_) | Reason::User(_)));
        if j.copy_key.0 != 0 && copy_reason.is_some() {
            j.copy_key = (0, 0);
        }
        let held_reason = match &reason {
            Some(r @ Reason::User(_)) => Some(r.clone()),
            Some(Reason::Saved(_)) if keep => Some(Reason::User(UserProof::pressed(Choice::Keep))),
            _ => None,
        };
        if let (Some(tx), Some(r)) = (&tx, held_reason)
            && !held.is_empty()
        {
            let _ = tx.send(Msg::Remove { files: held, reason: r });
        }
        let mut fresh = None;
        if j.seg.take().is_some()
            && let Some(tx) = tx
        {
            fresh = Some(if reason.is_some() { Ok(()) } else { Err("its recovery data was kept".to_string()) });
            let _ = tx.send(match reason {
                Some(reason) => Msg::Close { key: j.key, reason },
                None => Msg::Release { key: j.key },
            });
        }
        j.fresh = None;
        j.awaiting = None;
        j.seg_failed = false;
        j.off = None;
        j.want = None;
        j.link = None;
        let _ = d.buffer.take_committed().count();
        if d.buffer.frontier() == d.buffer.committed_frontier() {
            j.base = Some(Base { rope: d.buffer.rope().clone(), frontier: d.buffer.committed_frontier(), disk: d.disk_ident, is_disk_text: d.disk_ident.is_some() });
        } else {
            j.base = None;
        }
        self.undecided.remove(&id);
        self.pending.retain(|x| *x != id);
        if let Some(r) = fresh {
            self.fresh_result(id, r);
        }
        for g in copy_hold {
            self.release(g, Holder::Doc(id), copy_reason.clone());
            if copy_reason.is_some() {
                self.copy_docs.retain(|_, d| *d != id);
            }
        }
    }

    /// A document is being closed (still in `docs`). Clean AS A FACT ([`Nothing::clean_document`]:
    /// its text is the confirmed disk text): its journal goes. Dirty: only when the user
    /// pressed "Don't Save" / "Replace" for it ([`Journal::dont_save_pressed`]); a dirty
    /// document closed without that press — or a "clean" one without the evidence — keeps
    /// its journal (released: a leftover).
    pub fn closed(&mut self, docs: &DocStore, id: DocId) {
        let was_dirty = docs.get(id).is_none_or(Document::is_dirty);
        let clean = if was_dirty { None } else { docs.get(id).and_then(Nothing::clean_document) };
        self.pending.retain(|x| *x != id);
        self.undecided.remove(&id);
        // A press counts only for the document as it was when it was pressed (typed since:
        // stale, ignored); it is consumed here either way.
        let pressed = self.pressed.remove(&id).filter(|p| docs.get(id).is_some_and(|d| d.buffer.version() == p.version)).map(|p| p.choice);
        self.revert_press.remove(&id);
        self.copy_docs.retain(|_, d| *d != id);
        if let Some(mut j) = self.docs.remove(&id) {
            self.keys.remove(&j.key);
            // An opened copy closed: decided only by "Don't Save" of it (dirty); closed
            // otherwise, its shared original stays (offered again).
            for g in std::mem::take(&mut j.copy_hold) {
                let r = pressed.filter(|_| was_dirty).map(|c| Reason::User(UserProof::pressed(c)));
                self.release(g, Holder::Doc(id), r);
            }
            // The damaged original of an undecided restore: only with the press (otherwise its
            // handles close here and it stays, offered again).
            if let (Some(c), Some(tx)) = (pressed.filter(|_| was_dirty), &self.tx)
                && !j.held_original.is_empty()
            {
                let _ = tx.send(Msg::Remove { files: std::mem::take(&mut j.held_original), reason: Reason::User(UserProof::pressed(c)) });
            }
            if (j.seg.is_some() || j.rotating.is_some())
                && let Some(tx) = &self.tx
            {
                let msg = if !was_dirty {
                    match clean {
                        Some(n) => Msg::Close { key: j.key, reason: Reason::Nothing(n) },
                        None => Msg::Release { key: j.key },
                    }
                } else if let Some(c) = pressed {
                    Msg::Close { key: j.key, reason: Reason::User(UserProof::pressed(c)) }
                } else {
                    Msg::Release { key: j.key }
                };
                let gone = matches!(msg, Msg::Close { .. });
                let _ = tx.send(msg);
                // A Delete Recovery Data waiting for this document's fresh segment.
                self.fresh_result(id, if gone { Ok(()) } else { Err("it was closed and its recovery data kept".into()) });
            }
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
        // The user's "Don't Save" is recorded durably FIRST (a small
        // decision record naming the journals it lets go, by path and salt); the files are
        // removed after. If the process ends before the writer got to them (a slow disk, a
        // large batch still being written, the bounded wait below), the next start applies
        // the record instead of offering discarded work — marked damaged — again.
        let decided: Vec<(u64, PathBuf)> = ids
            .iter()
            .filter(|id| docs.get(**id).is_some_and(|d| d.is_dirty() && self.pressed.get(*id).is_some_and(|p| p.version == d.buffer.version())))
            .filter_map(|id| self.docs.get(id))
            .flat_map(|j| j.seg.iter().chain(j.rotating.iter()).map(|s| (s.salt, s.path.clone())))
            .collect();
        let record = if self.tx.is_some() { decisions::write(&self.root, &decided) } else { None };
        for id in ids {
            self.closed(docs, id);
        }
        self.pressed.clear();
        if self.stop(QUIT_WAIT)
            && let Some(r) = record
        {
            // Everything it names was removed by the writer before it acknowledged.
            let _ = std::fs::remove_file(r);
        }
    }

    /// End of the process without a quit decision (scripted runs end, the app is torn
    /// down): flush what is pending and stop; journals of dirty documents stay.
    pub fn shutdown(&mut self, docs: &mut DocStore) {
        if self.tx.is_some() {
            self.flush(docs, false);
        }
        self.stop(QUIT_WAIT);
    }

    /// After [`Journal::shutdown`], at the end of a run nobody attends (a script's end, a
    /// windowed script, `FERRUM_EXIT_AFTER`): remove the journals THIS run created and never
    /// adopted recovered work into — only in a private state folder ([`store::OwnRunProof`]),
    /// so runs stay independent. Anything adopted, held or found stays; a crash test uses the
    /// `crash` step instead.
    pub fn remove_session_files(&mut self) {
        self.stop(QUIT_WAIT);
        let docs = std::mem::take(&mut self.docs);
        let Some(proof) = store::OwnRunProof::of_run(self.unattended, self.private_state) else { return };
        let mut files = Vec::new();
        for (_, j) in docs {
            if j.adopted {
                continue; // it holds recovered work of an earlier session
            }
            for s in j.seg.into_iter().chain(j.rotating) {
                files.push(Target::path(&s.path));
            }
        }
        store::remove(files, &Reason::OwnRun(proof), &self.stats);
    }

    /// Returns whether the writer acknowledged the stop (everything sent before it was
    /// done, its files closed) within `bound`.
    fn stop(&mut self, bound: Duration) -> bool {
        let mut stopped = true;
        if let Some(tx) = self.tx.take() {
            let (ack, rx) = crossbeam_channel::bounded(1);
            if tx.send(Msg::Stop { ack }).is_ok() && rx.recv_timeout(bound).is_err() {
                log::warn!("journal: the writer did not stop within {bound:?}");
                stopped = false;
            }
        }
        if let Some(h) = self.thread.take()
            && h.is_finished()
        {
            let _ = h.join();
        }
        stopped
    }

    // ---------------------------------------------------------------- recovery

    /// A restored document (from the loader or a scan): its new journal starts now (the
    /// recovered ops are its first batch, it names the recovered chain as predecessor), and
    /// the old journal files are removed only once that batch is durable (`Reason::Covered`).
    /// The document is "restored, undecided" until the user keeps, edits (Exact) or saves
    /// it. Returns the toast token.
    pub fn adopt(&mut self, docs: &mut DocStore, id: DocId, old_files: Vec<Target>, tail_salt: u64, disk: Option<Rope>, partial: bool) -> u64 {
        let base = docs.get(id).map(|d| Base {
            rope: disk.clone().unwrap_or_default(),
            frontier: Frontier::empty(),
            disk: d.disk_ident,
            is_disk_text: d.disk_ident.is_some() && disk.is_some(),
        });
        let j = self.entry(id);
        j.base = base;
        j.link = (tail_salt != 0).then_some((tail_salt, LinkKind::Adoption));
        j.adopted = true;
        let key = j.key;
        self.note_edit(id);
        self.pending.retain(|x| *x != id);
        self.drain(docs, id);
        let through = self.docs.get(&id).filter(|j| j.seg.is_some() && j.off.is_none()).map(|j| j.batch).filter(|b| *b > 0);
        match (&self.tx, through) {
            (Some(tx), Some(through)) => {
                let _ = tx.send(Msg::Adopt { key, through, files: old_files });
            }
            // Nothing durable will cover them: they stay (held until this session ends).
            _ => self.held.extend(old_files),
        }
        self.undecided.insert(id, partial);
        let t = self.next_token;
        self.next_token += 1;
        self.actions.insert(t, Pending::Restored { doc: id, disk });
        t
    }

    /// Is `doc` a restored document the user has not decided about? (No auto-save, no save
    /// hooks, not in Save All without confirmation.)
    pub fn is_undecided(&self, doc: DocId) -> bool {
        !self.undecided.is_empty() && self.undecided.contains_key(&doc)
    }

    /// Is `doc` an undecided restore from DAMAGED recovery data (some of the last changes
    /// are missing)? Prompts never make a button that writes it their default.
    pub fn is_undecided_damaged(&self, doc: DocId) -> bool {
        self.undecided.get(&doc) == Some(&true)
    }

    /// The user decided about a restored document (Keep, an explicit save of it). A restore
    /// from damaged recovery data: its damaged original goes now (`Reason::User(Keep)`), and
    /// its journal rotates into a segment that no longer says "damaged, undecided" (until
    /// that is durable a crash still shows the damage: never the other way round).
    pub fn decide(&mut self, doc: DocId) {
        self.undecided.remove(&doc);
        let tx = self.tx.clone();
        let Some(j) = self.docs.get_mut(&doc) else { return };
        if j.damaged_origin == 0 && j.held_original.is_empty() {
            return;
        }
        let held = std::mem::take(&mut j.held_original);
        j.damaged_origin = 0;
        if j.seg.is_some() {
            j.want = Some(Want::Decided);
        }
        if let Some(tx) = tx
            && !held.is_empty()
        {
            let _ = tx.send(Msg::Remove { files: held, reason: Reason::User(UserProof::pressed(Choice::Keep)) });
        }
        self.note_edit(doc);
    }

    /// An explicit save of a restored document is the user's decision (Keep): it is no longer
    /// undecided, but a damaged original it holds goes only when a save of it is DURABLE
    /// (a save that fails leaves it).
    pub fn decide_by_save(&mut self, doc: DocId) {
        self.undecided.remove(&doc);
        if let Some(j) = self.docs.get_mut(&doc)
            && !j.held_original.is_empty()
        {
            j.keep_on_save = true;
        }
    }

    /// Before [`Journal::adopt`] of a restore from damaged recovery data (`origin` != 0):
    /// every segment of the document names `origin` until the user decides, and `files` —
    /// the damaged original journals — are held (locked) until Keep / Discard / Don't Save.
    pub fn hold_damaged(&mut self, id: DocId, origin: u64, files: Vec<Target>) {
        if origin == 0 && files.is_empty() {
            return;
        }
        let j = self.entry(id);
        j.damaged_origin = origin;
        j.held_original.extend(files);
    }

    /// "Discard" of a restored document whose text was put back to the file's: its journal
    /// (and the leftovers it adopted) go — the user's choice.
    pub fn discarded(&mut self, docs: &mut DocStore, id: DocId) {
        self.retire_clean(docs, id, Some(Reason::User(UserProof::pressed(Choice::Discard))));
    }

    /// A copy that may not be applied: kept (and its files locked) until the user opens or
    /// discards it. `origin`: the shared original it holds ([`Journal::share_original`]);
    /// `key`: what it is (the same work is offered once).
    pub fn hold_copy(&mut self, text: String, files: Vec<Target>, title: String, untitled: u32, origin: Option<u64>, key: (u64, u8)) -> u64 {
        let t = self.next_token;
        self.next_token += 1;
        if let Some(o) = origin.and_then(|g| self.originals.get_mut(&g)) {
            o.holders.insert(Holder::Token(t));
        }
        if key.0 != 0 {
            self.offered.insert(key, t);
        }
        self.actions.insert(t, Pending::Copy { text, files, title, untitled, origin, key });
        t
    }

    /// Recovery data several copies are derived from; each copy then holds it
    /// (`hold_copy(.., Some(id), ..)`). Returns its id.
    pub fn share_original(&mut self, files: Vec<Target>) -> u64 {
        let g = self.next_gid;
        self.next_gid += 1;
        self.originals.insert(g, Original { files, holders: HashSet::new(), left_undecided: false });
        g
    }

    /// `holder` of the shared original `g` is decided (`reason`: why the original may
    /// go as far as this holder is concerned; None: it went undecided). The original's files
    /// are removed only when no holder is left and none of them went undecided.
    fn release(&mut self, g: u64, holder: Holder, reason: Option<Reason>) {
        let Some(o) = self.originals.get_mut(&g) else { return };
        o.holders.remove(&holder);
        if reason.is_none() {
            o.left_undecided = true;
        }
        if !o.holders.is_empty() {
            return;
        }
        let Some(o) = self.originals.remove(&g) else { return };
        match reason.filter(|_| !o.left_undecided) {
            Some(r) => self.remove(o.files, r),
            None => drop(o.files), // unlocked; the files stay (offered again next time)
        }
    }

    /// The copy notification `token` (of the shared original `origin`) was discarded.
    pub fn copy_discarded(&mut self, token: u64, origin: Option<u64>, files: Vec<Target>, key: (u64, u8)) {
        let r = Reason::User(UserProof::pressed(Choice::Discard));
        self.offered.remove(&key);
        if !files.is_empty() {
            self.remove(files, r.clone());
        }
        if let Some(g) = origin {
            self.release(g, Holder::Token(token), Some(r));
        }
    }

    /// The copy `token` was opened as document `doc`: the document holds what the
    /// notification held, carries the copy's identity in its journal, and is the open copy
    /// of that identity.
    pub fn copy_opened(&mut self, token: Option<u64>, origin: Option<u64>, doc: DocId, key: (u64, u8)) {
        if let Some(t) = token {
            self.offered.remove(&key);
            if let Some(o) = origin.and_then(|g| self.originals.get_mut(&g)) {
                o.holders.remove(&Holder::Token(t));
            }
        }
        if let Some(o) = origin.and_then(|g| self.originals.get_mut(&g)) {
            o.holders.insert(Holder::Doc(doc));
        }
        let j = self.entry(doc);
        if key.0 != 0 {
            j.copy_key = key;
        }
        if origin.is_some() {
            j.copy_hold.extend(origin);
        }
        if key.0 != 0 {
            self.copy_docs.insert(key, doc);
        }
    }

    /// The open copy of `key`, if any (the same work is never opened / offered twice).
    pub fn open_copy_of(&self, key: (u64, u8), docs: &DocStore) -> Option<DocId> {
        self.copy_docs.get(&key).copied().filter(|d| docs.get(*d).is_some())
    }

    /// The copy notification offering `key`, if one is waiting.
    pub fn offered_copy(&self, key: (u64, u8)) -> Option<u64> {
        self.offered.get(&key).copied()
    }

    /// What an open copy document is (its journal's `copy_of` / `copy_kind`).
    pub fn copy_key_of(&self, doc: DocId) -> Option<(u64, u8)> {
        self.docs.get(&doc).map(|j| j.copy_key).filter(|k| k.0 != 0)
    }

    /// An open copy document `doc` holds `files` (recovery data whose copy it is, found
    /// after it was opened — another start, a connect): they stay until it is decided.
    pub fn copy_holds(&mut self, doc: DocId, files: Vec<Target>) {
        let existing = self.docs.get(&doc).and_then(|j| j.copy_hold.first().copied());
        let g = match existing {
            Some(g) if self.originals.contains_key(&g) => g,
            _ => {
                let g = self.share_original(Vec::new());
                self.entry(doc).copy_hold.push(g);
                g
            }
        };
        if let Some(o) = self.originals.get_mut(&g) {
            o.files.extend(files);
            o.holders.insert(Holder::Doc(doc));
        }
    }

    /// The copy notification `token` gives way to the already-open copy `doc`: whatever
    /// it held, the document holds now. Returns whether there was one.
    pub fn copy_superseded_by(&mut self, token: u64, doc: DocId) -> bool {
        let Some(Pending::Copy { files, origin, key, .. }) = self.actions.remove(&token) else { return false };
        self.offered.remove(&key);
        if let Some(g) = origin {
            if let Some(o) = self.originals.get_mut(&g) {
                o.holders.remove(&Holder::Token(token));
                o.holders.insert(Holder::Doc(doc));
            }
            self.entry(doc).copy_hold.push(g);
        }
        if !files.is_empty() {
            self.copy_holds(doc, files);
        }
        true
    }

    /// A copy offer (shared original `origin` and / or its own `files`) whose work is
    /// already open as the copy `doc`: the document holds them instead of a notification.
    pub fn copy_attach(&mut self, doc: DocId, origin: Option<u64>, files: Vec<Target>) {
        if let Some(g) = origin
            && let Some(o) = self.originals.get_mut(&g)
        {
            o.holders.insert(Holder::Doc(doc));
            self.entry(doc).copy_hold.push(g);
        }
        if !files.is_empty() {
            self.copy_holds(doc, files);
        }
    }

    /// Holders of shared originals (dump / tests).
    pub fn shared_originals(&self) -> usize {
        self.originals.len()
    }

    /// A leftover whose file cannot be reached now: "Open Recovered Copy" reads its journal
    /// (its snapshot) without the file. Nothing is held or changed.
    pub fn hold_leftover(&mut self, l: Leftover) -> u64 {
        let t = self.next_token;
        self.next_token += 1;
        self.actions.insert(t, Pending::Leftover(Box::new(l)));
        t
    }

    /// After a scan: documents open in this window, unedited and without a journal of their
    /// own, whose file is the one a leftover's journal started from (the leftover's file is
    /// not at its path any more: the file was moved / its folder renamed): recovered on a
    /// worker against the file's bytes; the result comes back as [`ScanEvent::Moved`].
    pub fn check_moved(&mut self, docs: &DocStore) {
        let Some(root) = self.loader_root() else { return };
        for d in docs.iter() {
            let (Some(p), Some(ident)) = (d.path(), d.disk_ident) else { continue };
            if d.is_remote() || d.is_dirty() || d.is_virtual() || !d.is_ready() || self.docs.get(&d.id).is_some_and(|j| j.seg.is_some() || j.adopted) {
                continue;
            }
            let Some(dir) = moved_match(Some(&root), p, ident.len, ident.hash) else { continue };
            let (tx, waker, doc, path) = (self.scan_tx.clone(), self.waker.clone(), d.id, p.to_path_buf());
            let _ = std::thread::Builder::new().name("ferrum-journal-moved".into()).spawn(move || {
                let policy = ferrum_workspace::safe_read::ReadPolicy { max_bytes: crate::docs::MAX_FILE_BYTES, symlinks: ferrum_workspace::safe_read::Symlinks::Follow };
                let Ok(bytes) = ferrum_workspace::safe_read::read_file(&path, &policy) else { return };
                if !ident.matches(bytes.len() as u64, hash128(&bytes)) {
                    return; // changed meanwhile
                }
                let (loaded, report) = ferrum_text::decode_bytes_with_report(bytes.clone());
                let base = move || {
                    let mut b = Buffer::from_loaded_with_report(loaded, report);
                    b.set_path(Some(path));
                    b
                };
                let Some(r) = restore::recover_dir(&dir, Some(&bytes), READ_CAP, base) else { return };
                let _ = tx.send(ScanEvent::Moved { doc, r: Box::new(r) });
                if let Some(w) = waker.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    w();
                }
            });
        }
    }

    /// Journals left untouched (no copy, base gone): only an explicit Discard removes them.
    pub fn hold_kept(&mut self, files: Vec<PathBuf>) -> u64 {
        let t = self.next_token;
        self.next_token += 1;
        self.actions.insert(t, Pending::Kept { files });
        t
    }

    /// Remove recovery data now, for `reason` (writer thread; a thread of its own when the
    /// journal is off).
    pub fn remove(&mut self, files: Vec<Target>, reason: Reason) {
        if files.is_empty() {
            return;
        }
        match &self.tx {
            Some(tx) => {
                let _ = tx.send(Msg::Remove { files, reason });
            }
            None => {
                store::remove(files, &reason, &self.stats);
            }
        }
    }

    /// Remove leftovers the user discarded, unless another process holds them.
    pub fn remove_unlocked(&mut self, files: Vec<PathBuf>, reason: Reason) {
        let tag = self.next_tag;
        self.next_tag += 1;
        self.purposes.insert(tag, Purpose::Quiet);
        match &self.tx {
            Some(tx) => {
                let _ = tx.send(Msg::RemoveUnlocked { files, reason, tag });
            }
            None => {
                let stats = self.stats.clone();
                let sink = self.sink();
                let _ = std::thread::Builder::new().name("ferrum-journal-remove".into()).spawn(move || {
                    let (removed, in_use, failed) = writer::remove_unlocked_failed(files, &reason, &stats);
                    sink(writer::Event::Removed { tag, removed, in_use, failed });
                });
            }
        }
    }

    /// "Developer: Delete Recovery Data" (confirmed by the user): every journal no live
    /// session holds — always through the lock check, journaling on or off — plus the
    /// leftovers this window holds. This window's own live journals are rotated instead
    /// (their history goes, their protection never lapses). The result is reported as a
    /// notice (how many were removed, how many skipped because other windows use them).
    pub fn delete_recovery_data(&mut self, docs: &mut DocStore) {
        let reason = || Reason::User(UserProof::pressed(Choice::DeleteRecoveryData));
        // Recovery data this window holds (locked by us: never "in use by another window").
        let mut held: Vec<Target> = std::mem::take(&mut self.held);
        let mut paths: Vec<PathBuf> = Vec::new();
        let tokens: Vec<u64> = self.actions.iter().filter(|(_, p)| !matches!(p, Pending::Restored { .. })).map(|(t, _)| *t).collect();
        for t in tokens {
            match self.actions.remove(&t) {
                Some(Pending::Copy { files, key, .. }) => {
                    self.offered.remove(&key);
                    held.extend(files)
                }
                Some(Pending::Kept { files }) => paths.extend(files),
                _ => {}
            }
        }
        for j in self.docs.values_mut() {
            held.extend(std::mem::take(&mut j.held_original));
            j.damaged_origin = 0;
            j.copy_hold.clear();
        }
        for (_, o) in self.originals.drain() {
            held.extend(o.files);
        }
        for l in self.leftovers.drain(..) {
            paths.extend(l.files);
        }
        let tag = self.next_tag;
        self.next_tag += 1;
        let mut rep = DeleteReport::default();
        // This window's live journals: each continues in a fresh segment from the current
        // text (the history goes, the protection stays); each result is reported.
        let live: Vec<DocId> = self.docs.iter().filter(|(_, j)| j.seg.is_some()).map(|(id, _)| *id).collect();
        for id in live {
            if let Some(j) = self.docs.get_mut(&id) {
                j.want = Some(Want::Fresh);
            }
            rep.fresh.insert(id, docs.get(id).map(|d| d.title()).unwrap_or_default());
            self.note_edit(id);
        }
        let root = self.root.clone();
        match &self.tx {
            Some(tx) => {
                rep.parts = 2 + usize::from(!paths.is_empty());
                let _ = tx.send(Msg::RemoveHeld { files: held, reason: reason(), tag });
                if !paths.is_empty() {
                    let _ = tx.send(Msg::RemoveUnlocked { files: paths, reason: reason(), tag });
                }
                let _ = tx.send(Msg::DeleteUnlocked { root, tag });
            }
            None => {
                rep.parts = 1;
                let stats = self.stats.clone();
                let sink = self.sink();
                let _ = std::thread::Builder::new().name("ferrum-journal-remove".into()).spawn(move || {
                    let h = store::remove(held, &reason(), &stats);
                    let r0 = h.iter().filter(|x| x.1 == store::Removal::Gone).count();
                    let mut failed = writer::failed_of(h);
                    let (r1, u1, f1) = writer::remove_unlocked_failed(paths, &reason(), &stats);
                    let (r2, u2, f2) = writer::delete_unlocked_failed(&root, &[], &stats);
                    failed.extend(f1);
                    failed.extend(f2);
                    sink(writer::Event::Removed { tag, removed: r0 + r1 + r2, in_use: u1 + u2, failed });
                });
            }
        }
        self.purposes.insert(tag, Purpose::DeleteRecoveryData(Box::new(rep)));
        self.flush(docs, false);
    }

    /// "Retry" on the result of a Delete Recovery Data that partly failed: acts ONLY on the
    /// files that failed in that confirmed operation (still locked by nobody) and the
    /// documents whose history could not be dropped — the captured scope of `token`,
    /// consumed once. Anything that appeared since needs a new confirmation. Its result is
    /// reported like the first one.
    pub fn retry_delete_recovery_data(&mut self, docs: &mut DocStore, token: u64) -> bool {
        let Some((paths, history)) = self.retry_scopes.remove(&token) else { return false };
        let reason = Reason::User(UserProof::pressed(Choice::DeleteRecoveryData));
        let tag = self.next_tag;
        self.next_tag += 1;
        let mut rep = DeleteReport::default();
        for id in history {
            let Some(j) = self.docs.get_mut(&id) else { continue };
            if j.seg.is_none() {
                continue; // closed / saved since: its history went with it
            }
            j.want = Some(Want::Fresh);
            rep.fresh.insert(id, docs.get(id).map(|d| d.title()).unwrap_or_default());
            self.note_edit(id);
        }
        rep.parts = 1;
        self.purposes.insert(tag, Purpose::DeleteRecoveryData(Box::new(rep)));
        match &self.tx {
            Some(tx) => {
                let _ = tx.send(Msg::RemoveUnlocked { files: paths, reason, tag });
            }
            None => {
                let stats = self.stats.clone();
                let sink = self.sink();
                let _ = std::thread::Builder::new().name("ferrum-journal-remove".into()).spawn(move || {
                    let (removed, in_use, failed) = writer::remove_unlocked_failed(paths, &reason, &stats);
                    sink(writer::Event::Removed { tag, removed, in_use, failed });
                });
            }
        }
        self.flush(docs, false);
        true
    }

    /// The Retry token of the latest Delete Recovery Data result that partly failed.
    pub fn latest_retry_delete(&self) -> Option<u64> {
        self.retry_scopes.keys().max().copied()
    }

    /// How many of this window's documents have live journals (for the confirmation).
    pub fn live_count(&self) -> usize {
        self.docs.values().filter(|j| j.seg.is_some()).count()
    }

    /// The restored document a toast token is about.
    pub fn doc_of(&self, token: u64) -> Option<DocId> {
        match self.actions.get(&token)? {
            Pending::Restored { doc, .. } => Some(*doc),
            _ => None,
        }
    }

    /// The user answered a recovery toast. Returns what the workbench must do.
    pub fn take_action(&mut self, token: u64) -> Option<Action> {
        match self.actions.remove(&token)? {
            Pending::Restored { doc, disk } => Some(Action::Restored { doc, disk }),
            Pending::Copy { text, files, title, untitled, origin, key } => Some(Action::Copy { token, text, files, title, untitled, origin, key }),
            Pending::Kept { files } => Some(Action::Kept { files }),
            Pending::Leftover(l) => Some(Action::Leftover(l)),
        }
    }

    pub fn dump(&self, docs: &DocStore) -> Value {
        let s = &self.stats;
        // Only journals the writer confirmed and that are being written (= `protected`).
        let segs: Vec<Value> = self
            .docs
            .iter()
            .filter(|(id, _)| self.protected(**id))
            .filter_map(|(id, j)| {
                j.seg.as_ref().filter(|g| g.confirmed).map(|g| json!({"doc": id, "title": docs.get(*id).map(|d| d.title()), "file": g.path.to_string_lossy(), "bytes": g.bytes, "ops": g.ops}))
            })
            .collect();
        let off: Vec<Value> = self.docs.iter().filter_map(|(id, j)| j.off.as_ref().map(|(c, d)| json!({"doc": id, "title": docs.get(*id).map(|d| d.title()), "cause": format!("{c:?}"), "detail": d}))).collect();
        let mut undecided: Vec<DocId> = self.undecided.keys().copied().collect();
        undecided.sort_unstable();
        json!({
            "enabled": self.enabled() && self.cfg.enabled,
            "dir": self.root.to_string_lossy(),
            "intervalMs": self.cfg.interval.as_millis() as u64,
            "timerArmed": self.timer_armed,
            "pending": self.pending.len(),
            "segments": segs,
            "invariant": self.invariant_violations(),
            "heldOriginals": self.docs.values().map(|j| j.held_original.len()).sum::<usize>(),
            "sharedOriginals": self.originals.values().map(|o| json!({"files": o.files.len(), "holders": o.holders.len()})).collect::<Vec<_>>(),
            "protectionOff": off,
            "undecided": undecided,
            "leftovers": self.leftovers.len(),
            "leftoverTitles": self.leftovers.iter().map(|l| l.title.clone()).collect::<Vec<_>>(),
            "scanDone": self.scan_done,
            "fsyncs": s.fsyncs.load(Ordering::Relaxed),
            "batches": s.batches.load(Ordering::Relaxed),
            "durable": s.durable.load(Ordering::Relaxed),
            "bytes": s.bytes.load(Ordering::Relaxed),
            "writerWakes": s.wakes.load(Ordering::Relaxed),
            "errors": s.errors.load(Ordering::Relaxed),
            "started": s.segments_started.load(Ordering::Relaxed),
            "deleted": s.segments_deleted.load(Ordering::Relaxed),
            "rotations": s.rotations.load(Ordering::Relaxed),
            "rotationFailures": s.rotation_failures.load(Ordering::Relaxed),
            "peakBatch": s.peak_batch.load(Ordering::Relaxed),
            "uiNanos": self.ui_nanos,
            "scanUiNanos": self.scan_ui_nanos,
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
    Copy { token: u64, text: String, files: Vec<Target>, title: String, untitled: u32, origin: Option<u64>, key: (u64, u8) },
    Kept { files: Vec<PathBuf> },
    /// "Open Recovered Copy" of a leftover (read on a worker).
    Leftover(Box<Leftover>),
}

/// The header (and snapshot) of a document's next journal.
fn start_segment(root: &Path, j: &mut DocJ, d: &Document, base: Base, predecessor: u64, link: LinkKind, remote_key: Option<&str>) -> (Seg, SegStart) {
    let replica = d.buffer.replica();
    // A remote document: its directory and header path are its remote key (`wsl+...`).
    let (dir_key, path_s, raw, untitled) = match (remote_key, d.path()) {
        (Some(k), _) => (dir_key_for_remote(k), k.to_string(), None, 0),
        (None, Some(p)) => (dir_key_for_path(p), p.to_string_lossy().into_owned(), Some(RawPath::of(p)), 0),
        (None, None) => (dir_key_untitled(d.buffer.document_id()), String::new(), None, d.untitled.unwrap_or(1)),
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
        predecessor,
        link,
        path_raw: raw,
        damaged_origin: j.damaged_origin,
        copy_of: j.copy_key.0,
        copy_kind: j.copy_key.1,
    };
    let enc = OpEncoder::new(&header);
    let dir = root.join(dir_key);
    let name = format!("{:016x}-{segment:04}.fjl", replica.0);
    let path = dir.join(&name);
    let seg = Seg { enc, salt: header.salt, bytes: 256 + snapshot.as_ref().map_or(0, |r| r.len_bytes() as u64), ops: 0, path, confirmed: false, self_contained: source != BaseSource::Disk };
    let write_snapshot = snapshot.is_some();
    let base_rope = (source != BaseSource::Empty).then_some(base.rope);
    (seg, SegStart { dir, name, header: Box::new(header), base: base_rope, snapshot: write_snapshot })
}

fn random_salt() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.finish() | 1
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

// ---------------------------------------------------------------- reachability

/// Can a file be looked at now?
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// It exists.
    Present,
    /// It does not exist, but its folder does (deleted, renamed away).
    Missing,
    /// It cannot be reached: its folder is missing (not mounted, renamed), permission is
    /// denied, the file system does not answer.
    Unreachable(String),
}

/// Classify (pure): `path` = the error of looking at the file itself (None: it exists),
/// `parent` = looking at its folder (Ok(is a directory)).
pub fn classify_reach(path: Option<std::io::ErrorKind>, parent: Result<bool, std::io::ErrorKind>) -> Reach {
    use std::io::ErrorKind as K;
    match path {
        None => Reach::Present,
        Some(K::NotFound) => match parent {
            Ok(true) => Reach::Missing,
            Ok(false) => Reach::Unreachable("its folder is not a folder".into()),
            Err(K::NotFound) => Reach::Unreachable("its folder is missing or not mounted".into()),
            Err(K::PermissionDenied) => Reach::Unreachable("permission denied".into()),
            Err(k) => Reach::Unreachable(format!("{k}")),
        },
        Some(K::PermissionDenied) => Reach::Unreachable("permission denied".into()),
        Some(k) => Reach::Unreachable(format!("{k}")),
    }
}

/// [`classify_reach`] of `p` on the real file system (two stats).
pub fn restore_reach(p: &Path) -> Reach {
    restore_reach_on(&ferrum_platform::vfs::OsFs, p)
}

/// [`restore_reach`] on the file system `fs` (the store's effects seam).
pub fn restore_reach_on(fs: &dyn ferrum_platform::vfs::Vfs, p: &Path) -> Reach {
    let path = fs.metadata(p).err().map(|e| e.kind());
    if path.is_none() {
        return Reach::Present;
    }
    let parent = match p.parent() {
        Some(par) if !par.as_os_str().is_empty() => fs.metadata(par).map(|m| m.is_dir()).map_err(|e| e.kind()),
        _ => Ok(true),
    };
    classify_reach(path, parent)
}

// ---------------------------------------------------------------- the scan

struct DirInfo {
    dir: PathBuf,
    path: Option<PathBuf>,
    /// A remote document's journal: its key (`wsl+<distro>:<path>`; `path` is None).
    remote: Option<String>,
    untitled: u32,
    process: u64,
    mtime: u64,
    /// The identity (raw length, raw hash) of the file the journal started from.
    disk: Option<(u64, u128)>,
}

/// Leftovers whose file is MISSING (deleted / renamed away, its folder still there — never
/// merely unreachable: a folder not mounted says nothing about where the file is), by the
/// identity of the file their journal started from — (raw length,
/// raw hash) -> journal folders. Rebuilt by every scan (one entry per leftover folder: the
/// headers were read anyway), consulted by the loader of every opened file that has no
/// journal of its own: work stays reachable when paths change.
type MovedIndex = HashMap<(u64, u128), Vec<PathBuf>>;
static MOVED: Mutex<Option<MovedIndex>> = Mutex::new(None);

/// The journal folder of a leftover whose file moved to `path` (its bytes are the ones the
/// journal started from, and exactly one such leftover exists), taken out of the index.
pub fn moved_match(root: Option<&Path>, path: &Path, len: u64, hash: u128) -> Option<PathBuf> {
    let root = root?;
    if len == 0 {
        return None; // an empty file matches anything
    }
    let own = dir_key_for_path(path);
    let mut g = MOVED.lock().unwrap_or_else(|e| e.into_inner());
    let dirs = g.as_mut()?.get_mut(&(len, hash))?;
    let c: Vec<usize> = (0..dirs.len()).filter(|&k| dirs[k].starts_with(root) && dirs[k].file_name().is_none_or(|n| n.to_string_lossy() != own)).collect();
    (c.len() == 1).then(|| dirs.remove(c[0]))
}

/// Is any leftover of that raw length indexed? (Cheap: the loader hashes a file it opens
/// again only then.)
pub fn moved_len_indexed(len: u64) -> bool {
    MOVED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.keys().any(|k| k.0 == len))
}

/// Build the index from one scan's folders: LOCAL leftovers only (a remote journal's base
/// is a file on another host: never matched against a local file, nor the other way round —
/// remote documents are loaded by `load_bytes` without consulting it).
fn index_moved(infos: &[DirInfo]) {
    let mut idx: HashMap<(u64, u128), Vec<PathBuf>> = HashMap::new();
    for i in infos {
        if i.remote.is_some() {
            continue;
        }
        if let (Some(p), Some(k)) = (&i.path, i.disk)
            && k.0 > 0
            && restore_reach(p) == Reach::Missing
        {
            idx.entry(k).or_default().push(i.dir.clone());
        }
    }
    *MOVED.lock().unwrap_or_else(|e| e.into_inner()) = Some(idx);
}

/// A segment that never finished starting (`*.fjl.part`, left by a crash during its start):
/// removed once nobody holds it and it is older than [`STALE_PART`] (a window creating one
/// locks it right away and renames it within milliseconds).
fn clean_stale_part(p: &Path, stats: &Stats) {
    let Ok(f) = ferrum_platform::private::open_private_read(p) else { return };
    let old = f.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok()).is_some_and(|age| age >= STALE_PART);
    if old && f.try_lock().is_ok() {
        // Only with the evidence that it holds no text (else: recovery data, offered).
        writer::remove_part_without_text(p, Some(f), stats);
    }
}

/// A `*.fjl.part` older than this, that nobody holds, never becomes a journal.
const STALE_PART: Duration = Duration::from_secs(600);

/// A quick look at one journal directory (headers and times, no recovery). None: nothing
/// usable (empty: removed; live elsewhere; planted).
fn peek(dir: &Path, name: &str, stats: &Stats) -> Option<DirInfo> {
    // A loader of this process is recovering it (the file was just opened): its business.
    let _claim = restore::claim(dir, false)?;
    let rd = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(u64, JournalHeader)> = None;
    let mut any = false;
    // Journal files without a readable header (damaged): still listed, never assumed empty.
    let mut headerless: Option<u64> = None;
    for e in rd.flatten().take(restore::MAX_FILES_PER_DIR) {
        let p = e.path();
        any = true;
        let part = p.extension().is_some_and(|x| x == writer::PART_EXT);
        if !part && p.extension().is_none_or(|x| x != "fjl") {
            continue;
        }
        let Ok(mut f) = ferrum_platform::private::open_private_read(&p) else { continue };
        if f.try_lock_shared().is_err() {
            return None; // a live session holds a journal (or a segment it is starting)
        }
        // deleted (or replaced) by its owner between our open and our lock: not a
        // journal of this folder any more.
        if !writer::still_named(&f, &p) {
            continue;
        }
        // A `.fjl.part` is recovery data until proven otherwise: one holding no text goes
        // when it is old and unlocked; one with a header and a snapshot is a journal here.
        if part && Nothing::part_without_text(&mut f, READ_CAP).is_some() {
            let _ = f.unlock();
            drop(f);
            clean_stale_part(&p, stats);
            continue;
        }
        if part && std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(0)).is_err() {
            continue;
        }
        let mtime = f.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
        let h = ferrum_text::oplog::JournalReader::new(std::io::BufReader::new(&f), 1 << 20).header().cloned();
        if h.is_none() {
            headerless = headerless.max(Some(mtime));
        }
        if let Some(h) = h
            && best.as_ref().is_none_or(|b| mtime >= b.0)
        {
            best = Some((mtime, h));
        }
    }
    if !any {
        // (Not one another window created a moment ago: it may be starting a segment in it.)
        store::remove_dir_if_empty_and_old(dir); // Reason::Nothing(EmptyDirectory)
        let _ = stats;
        return None;
    }
    let Some((mtime, h)) = best else {
        // Only damaged journals (or empty ones, which recovery removes): listed by folder.
        return headerless.map(|mtime| DirInfo { dir: dir.to_path_buf(), path: None, remote: None, untitled: 0, process: 0, mtime, disk: None });
    };
    let untitled = name.starts_with("u-");
    // A remote document's journal: never read as a local path; kept untouched until that
    // host is connected (the scan hands its key over, nothing else touches it).
    if !untitled && is_remote_key(&h.path) {
        if dir_key_for_remote(&h.path) != name {
            return None; // planted / renamed: not ours
        }
        return Some(DirInfo { dir: dir.to_path_buf(), path: None, remote: Some(h.path.clone()), untitled: 0, process: h.process_replica.0, mtime, disk: None });
    }
    let path = (!untitled && !h.path.is_empty()).then(|| restore::header_path(&h));
    if let Some(p) = &path
        && dir_key_for_path(p) != name
    {
        return None; // a renamed / planted directory: not opened
    }
    // The identity of a file AT `path` the journal started from: a rebind successor (Save As /
    // rename) started from the document's text under its OLD name — that identity was never
    // the identity of a file at this path, so it never matches a "moved" file.
    let disk = h.disk.filter(|_| h.link != LinkKind::Rebind).map(|d| (d.len, d.hash));
    Some(DirInfo { dir: dir.to_path_buf(), path, remote: None, untitled: if untitled { h.untitled.max(1) } else { 0 }, process: h.process_replica.0, mtime, disk })
}

/// Decision records: the user's "Don't Save" at quit, made durable before the journals it
/// lets go are removed (see [`Journal::quit`]). One small file in the journals folder
/// (`decided-<pid>-<ms>.fjd`), one line per journal: `v1 <salt, 16 hex digits> <path>`.
/// Applied by the next scan: a journal still there — unlocked, at that path, with that
/// salt in its header — is removed on the user's press; anything else is left alone.
pub mod decisions {
    use super::*;

    pub const EXT: &str = "fjd";

    /// Write (and fsync) the record for `journals`. `None`: nothing to record / not written
    /// (the removal then simply happens as before).
    pub fn write(root: &Path, journals: &[(u64, PathBuf)]) -> Option<PathBuf> {
        if journals.is_empty() {
            return None;
        }
        let mut text = String::new();
        for (salt, path) in journals {
            let p = path.to_str()?;
            if p.contains('\n') {
                continue;
            }
            text.push_str(&format!("v1 {salt:016x} {p}\n"));
        }
        let path = root.join(format!("decided-{}-{}.{EXT}", std::process::id(), now_ms()));
        let r = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut f = ferrum_platform::private::create_new_private(&path)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            store::sync_dir(root);
            Ok(())
        })();
        match r {
            Ok(()) => Some(path),
            Err(e) => {
                log::warn!("journal: the quit decision could not be recorded: {e}");
                let _ = std::fs::remove_file(&path);
                None
            }
        }
    }

    /// `v1 <salt> <path>` -> (salt, path).
    pub fn parse_line(line: &str) -> Option<(u64, PathBuf)> {
        let rest = line.strip_prefix("v1 ")?;
        let (salt, path) = rest.split_once(' ')?;
        (salt.len() == 16 && !path.is_empty()).then_some(())?;
        Some((u64::from_str_radix(salt, 16).ok()?, PathBuf::from(path)))
    }

    /// Apply every decision record in `root` (a scan's first step): returns how many
    /// journals were removed.
    pub fn apply(root: &Path, stats: &Stats) -> usize {
        let Ok(rd) = std::fs::read_dir(root) else { return 0 };
        let mut removed = 0;
        for e in rd.flatten() {
            let rec = e.path();
            if rec.extension().is_none_or(|x| x != EXT) || !e.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Ok(text) = ferrum_workspace::safe_read::read_to_string(&rec, &ferrum_workspace::safe_read::ReadPolicy::config()) else { continue };
            let mut pending = false;
            for (salt, path) in text.lines().filter_map(parse_line) {
                // Only a journal file inside this journals folder.
                let inside = path.parent().and_then(Path::parent).is_some_and(|r| same_dir(r, root));
                let journal = path.extension().is_some_and(|x| x == "fjl" || x == writer::PART_EXT);
                if !inside || !journal {
                    continue;
                }
                let Ok(f) = ferrum_platform::private::open_private_read(&path) else { continue }; // gone already
                if f.try_lock().is_err() {
                    pending = true; // held by a live window (never ours to remove now)
                    continue;
                }
                if !writer::still_named(&f, &path) {
                    continue;
                }
                let h = ferrum_text::oplog::JournalReader::new(std::io::BufReader::new(&f), 1 << 20).header().cloned();
                if h.is_none_or(|h| h.salt != salt) {
                    continue; // another journal at that name: not the one decided about
                }
                let dir = path.parent().map(Path::to_path_buf);
                let r = store::remove(vec![Target { path: path.clone(), handle: Some(f) }], &Reason::User(UserProof::pressed(Choice::DontSave)), stats);
                if r.iter().all(|(_, x)| matches!(x, store::Removal::Gone | store::Removal::Missing | store::Removal::Pending)) {
                    removed += 1;
                } else {
                    pending = true;
                }
                if let Some(d) = dir {
                    store::remove_dir_if_empty(&d);
                }
            }
            if !pending {
                let _ = std::fs::remove_file(&rec);
            }
        }
        removed
    }
}

/// The scan (its own thread).
fn scan(root: &Path, tx: &Sender<ScanEvent>, stats: &Stats, startup: bool, wake: &dyn Fn()) {
    // What the user discarded at the last quit goes first (never offered again).
    let n = decisions::apply(root, stats);
    if n > 0 {
        log::info!("journal: {n} journal(s) discarded at the last quit were removed");
    }
    let Ok(rd) = std::fs::read_dir(root) else {
        let _ = tx.send(ScanEvent::Done { more: false });
        return;
    };
    let mut infos: Vec<DirInfo> = Vec::new();
    let mut more = false;
    for (k, e) in rd.flatten().enumerate() {
        if k >= SCAN_MAX_DIRS {
            more = true;
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_dir() {
            continue; // never followed: a link here is not ours
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if let Some(i) = peek(&e.path(), &name, stats) {
            infos.push(i);
        }
    }
    if infos.is_empty() {
        let _ = tx.send(ScanEvent::Done { more });
        wake();
        return;
    }
    // Leftovers whose file is not where it was, by base identity (opened elsewhere: restored).
    index_moved(&infos);
    // The last session: the process that wrote the most recent journal. Its documents (the
    // most recent first, at most AUTO_RESTORE_MAX) are restored in place; the rest listed.
    infos.sort_by_key(|i| std::cmp::Reverse(i.mtime));
    let last = infos.first().map(|i| i.process);
    let mut auto = 0;
    let mut list: Vec<Leftover> = Vec::new();
    let flush = |list: &mut Vec<Leftover>| {
        if !list.is_empty() {
            let _ = tx.send(ScanEvent::Listed(std::mem::take(list)));
            wake();
        }
    };
    for i in infos {
        // Remote leftovers: offered when that host is connected (`ui::open_remote_recoveries`),
        // never classified against the local disk, never removed here.
        if let Some(k) = &i.remote {
            let _ = tx.send(ScanEvent::OpenRemote(k.clone()));
            // Also listed (by name, "WSL: X — not connected"): its text can be opened as a copy
            // without connecting (the UI drops it from the list for the window's own host).
            list.push(remote_leftover(&i, k));
            if list.len() >= LIST_BATCH {
                flush(&mut list);
            }
            continue;
        }
        // (Only a document the journal NAMES is reopened: a folder of damaged journals whose
        // header cannot be read — local, remote or untitled, nothing says — is listed.)
        let named = i.path.is_some() || i.untitled > 0;
        if startup && named && Some(i.process) == last && auto < AUTO_RESTORE_MAX {
            auto += 1;
            match &i.path {
                Some(p) => {
                    let _ = tx.send(ScanEvent::OpenFile(p.clone()));
                }
                None => {
                    if let Some(r) = restore::recover_dir(&i.dir, None, READ_CAP, Buffer::new) {
                        let _ = tx.send(ScanEvent::Untitled(Box::new(r)));
                    }
                }
            }
            wake();
            continue;
        }
        if let Some(l) = classify_leftover(&i, stats) {
            list.push(l);
            if list.len() >= LIST_BATCH {
                flush(&mut list);
            }
        }
    }
    flush(&mut list);
    let _ = tx.send(ScanEvent::Done { more });
    wake();
}

/// A remote document's leftover for the list: from its key and folder only (nothing read,
/// classified or removed).
fn remote_leftover(i: &DirInfo, key: &str) -> Leftover {
    let path = key.split_once(':').and_then(|(_, p)| crate::host::launch::percent_decoded_path(p));
    let title = path.as_ref().and_then(|p| p.file_name().map(|n| String::from_utf8_lossy(n).into_owned())).unwrap_or_else(|| key.to_string());
    let files: Vec<PathBuf> = std::fs::read_dir(&i.dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "fjl" || x == writer::PART_EXT)).collect();
    Leftover { dir: i.dir.clone(), title, path: None, untitled: 0, when_ms: i.mtime, status: LeftoverStatus::Remote(remote_key_label(key)), files, remote: Some(key.to_string()) }
}

/// What one leftover directory holds, for the list (its text is not kept). Directories that
/// hold nothing are cleaned here (`Reason::Nothing`).
fn classify_leftover(i: &DirInfo, stats: &Stats) -> Option<Leftover> {
    let title = match &i.path {
        Some(p) => p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()),
        // Damaged recovery data whose header cannot be read: whose file it is is unknown.
        None if i.untitled == 0 => "Unknown file".to_string(),
        None => format!("Untitled-{}", i.untitled),
    };
    let mut status = None;
    let disk: Option<Vec<u8>> = match &i.path {
        Some(p) => match restore_reach(p) {
            Reach::Present => ferrum_workspace::safe_read::read_file(p, &ferrum_workspace::safe_read::ReadPolicy { max_bytes: crate::docs::MAX_FILE_BYTES, symlinks: ferrum_workspace::safe_read::Symlinks::Follow }).ok(),
            Reach::Missing => None,
            Reach::Unreachable(why) => {
                status = Some(LeftoverStatus::Unreachable(why));
                None
            }
        },
        None => None,
    };
    let files: Vec<PathBuf> = std::fs::read_dir(&i.dir).ok()?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "fjl" || x == writer::PART_EXT)).collect();
    if let Some(s) = status {
        return Some(Leftover { dir: i.dir.clone(), title, path: i.path.clone(), untitled: i.untitled, when_ms: i.mtime, status: s, files, remote: None });
    }
    let _claim = restore::claim(&i.dir, false)?;
    let mut r = restore::recover_dir_claimed(&i.dir, disk.as_deref(), READ_CAP, Buffer::new)?;
    let empty: Vec<(Target, Nothing)> = std::mem::take(&mut r.empty);
    for (t, n) in empty {
        store::remove(vec![t], &Reason::Nothing(n), stats);
    }
    for (t, by) in std::mem::take(&mut r.covered) {
        store::remove(vec![t], &Reason::Covered(store::CoverProof::verified_successor(&by)), stats);
    }
    let status = if r.buffer.is_some() {
        if r.status == RecoveryStatus::Partial { LeftoverStatus::Damaged } else { LeftoverStatus::Unsaved }
    } else if let Some(c) = r.copies.first() {
        match &c.why {
            restore::CopyWhy::Changed | restore::CopyWhy::OtherSession | restore::CopyWhy::EditedHere => LeftoverStatus::Changed,
            restore::CopyWhy::Missing => LeftoverStatus::Missing,
            restore::CopyWhy::Moved(p) => LeftoverStatus::Moved(p.clone()),
            restore::CopyWhy::Salvaged { .. } => LeftoverStatus::DamagedParts,
            restore::CopyWhy::Ambiguous => LeftoverStatus::Conflicting,
        }
    } else {
        // Nothing kept either: it held nothing (cleaned above).
        match r.kept.first()?.why {
            restore::KeptWhy::NewerVersion => LeftoverStatus::Newer,
            restore::KeptWhy::BaseGone { .. } => LeftoverStatus::NoCopy,
            restore::KeptWhy::Damaged => LeftoverStatus::Unreadable,
        }
    };
    drop(r); // (its locks)
    let files: Vec<PathBuf> = files.into_iter().filter(|p| p.exists()).collect();
    Some(Leftover { dir: i.dir.clone(), title, path: i.path.clone(), untitled: i.untitled, when_ms: i.mtime, status, files, remote: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind as K;

    #[test]
    fn reachability_is_classified_precisely() {
        assert_eq!(classify_reach(None, Ok(true)), Reach::Present);
        assert_eq!(classify_reach(Some(K::NotFound), Ok(true)), Reach::Missing, "deleted / renamed, its folder is there");
        assert!(matches!(classify_reach(Some(K::NotFound), Err(K::NotFound)), Reach::Unreachable(_)), "folder missing / not mounted");
        assert!(matches!(classify_reach(Some(K::PermissionDenied), Ok(true)), Reach::Unreachable(_)));
        assert!(matches!(classify_reach(Some(K::NotFound), Err(K::PermissionDenied)), Reach::Unreachable(_)));
        assert!(matches!(classify_reach(Some(K::Other), Ok(true)), Reach::Unreachable(_)), "an IO error is not 'deleted'");
    }

    /// OwnRun: a "private" state folder that resolves to the real one is not private.
    #[cfg(unix)]
    #[test]
    fn a_named_state_folder_that_is_the_real_one_is_not_private() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(same_dir(&real, &link), "through a link");
        assert!(same_dir(&real, &real.join(".")), "another spelling");
        let other = t.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert!(!same_dir(&real, &other));
        assert!(!same_dir(&real, &t.path().join("missing")));
    }

    #[cfg(unix)]
    #[test]
    fn dir_keys_keep_non_utf8_names_apart() {
        use std::os::unix::ffi::OsStrExt;
        let a = Path::new(std::ffi::OsStr::from_bytes(b"/w/caf\xe9.txt"));
        let b = Path::new(std::ffi::OsStr::from_bytes(b"/w/caf\xe8.txt"));
        assert_ne!(dir_key_for_path(a), dir_key_for_path(b), "lossy conversion would map both to U+FFFD");
        assert_eq!(dir_key_for_path(Path::new("/w/a.txt")), format!("{:032x}", hash128(b"/w/a.txt")), "UTF-8 paths keep their key");
    }
}

#[cfg(test)]
mod decision_tests {
    #[test]
    fn decision_lines_parse_strictly() {
        use super::decisions::parse_line;
        assert_eq!(parse_line("v1 00000000000000ff /state/journals/k/a-0000.fjl"), Some((255, std::path::PathBuf::from("/state/journals/k/a-0000.fjl"))));
        assert_eq!(parse_line("v1 ff /x"), None, "a torn / short salt");
        assert_eq!(parse_line("v2 00000000000000ff /x"), None, "another version");
        assert_eq!(parse_line("v1 00000000000000ff "), None, "no path");
        assert_eq!(parse_line(""), None);
    }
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

    /// A distribution name in another case is the same distribution (its journals are
    /// found, never orphaned); the path compares exactly; not-connected leftovers say so.
    #[test]
    fn remote_keys_match_the_host_case_insensitively() {
        assert!(remote_key_matches("wsl+ubuntu:/home/a.rs", "wsl+Ubuntu"));
        assert!(remote_key_matches("wsl+Ubuntu:/home/a.rs", "wsl+Ubuntu"));
        assert!(!remote_key_matches("wsl+Ubuntu-22.04:/home/a.rs", "wsl+Ubuntu"), "another distribution");
        assert!(!remote_key_matches("wsl+Ubuntu", "wsl+Ubuntu"));
        assert_eq!(remote_key_label("wsl+Debian:/x"), "WSL: Debian");
        assert_eq!(LeftoverStatus::Remote("WSL: Debian".into()).label(), "WSL: Debian — not connected");
        assert!(LeftoverStatus::Remote(String::new()).can_copy() && !LeftoverStatus::Remote(String::new()).can_restore());
    }
}
