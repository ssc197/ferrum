//! Recovery of leftover journals (runs on the loader thread for files, on the scan thread at
//! startup; never on the UI thread). Journal files are hostile input: opened without
//! following links, regular files only, read streaming and bounded, and recovery only ever
//! produces TEXT (nothing is executed, no setting or command is taken from a journal).
//!
//! **Chains.** A directory may hold several journals of one file: segments of one editing
//! session (rotation), the journal of a session that restored an earlier one (adoption),
//! and journals of independent sessions (two windows, two crashes). Journals are linked by
//! their headers (`predecessor` = the salt of the journal they continue) and by the close
//! record of a superseded journal (its successor). Each connected group is one CHAIN; a
//! chain is recovered from its newest journal that is intact for what it continues (a
//! rotation successor's snapshot verified, an adoption successor's first batch present),
//! else from the journal before it, which is complete up to its close. Creation times never
//! decide anything. Independent chains are all offered: the one matching the file on disk
//! is restored in place, every other one with recoverable text becomes a recovered copy.
//! Nothing is deleted here: the caller removes files only under `store::Reason`.

use super::store::Target;
use ferrum_text::oplog::{
    BaseSource, CloseReason, EditContext, GroupId, JournalHeader, JournalReader, LinkKind, LossKind, OpKind, RecoverOptions, Recovery, RecoveryBase,
    RecoveryStatus, recover_with,
};
use ferrum_text::{Buffer, Rope};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Most journal files looked at in one directory.
pub const MAX_FILES_PER_DIR: usize = 1000;

/// Journal directories this process is looking at right now (the loader of an opened file,
/// the startup scan): file locks keep OTHER processes out; this keeps two threads of this
/// one from mistaking each other for a live window.
static BUSY: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
static BUSY_CV: std::sync::Condvar = std::sync::Condvar::new();

/// This process's claim on a journal directory (released on drop).
pub struct Claim(PathBuf);

impl Drop for Claim {
    fn drop(&mut self) {
        let mut b = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        b.retain(|d| *d != self.0);
        BUSY_CV.notify_all();
    }
}

/// Claim `dir` for this thread. `wait`: wait (bounded) for another thread of this process to
/// finish with it; otherwise None when it is busy.
pub fn claim(dir: &Path, wait: bool) -> Option<Claim> {
    let mut b = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while b.iter().any(|d| d == dir) {
        let now = std::time::Instant::now();
        if !wait || now >= deadline {
            return None;
        }
        b = BUSY_CV.wait_timeout(b, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
    b.push(dir.to_path_buf());
    Some(Claim(dir.to_path_buf()))
}

/// One journal file this process holds (opened link-free, exclusively locked: no other
/// window can recover, adopt or delete it while we decide).
pub struct SegFile {
    pub path: PathBuf,
    pub header: Option<JournalHeader>,
    pub file: File,
    /// Last modification time (ms since the epoch; display and "last session" only).
    pub mtime_ms: u64,
}

/// The journal files of `dir` no live session holds, each locked by us (a journal another
/// process holds — a live window, or a window recovering it right now — is skipped and
/// counted), with their headers.
pub fn segments(dir: &Path) -> (Vec<SegFile>, usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return (Vec::new(), 0) };
    let mut out = Vec::new();
    let mut locked = 0;
    for e in rd.flatten().take(MAX_FILES_PER_DIR) {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "fjl") {
            continue;
        }
        let Ok(f) = ferrum_platform::private::open_private_read(&p) else { continue };
        if f.try_lock().is_err() {
            locked += 1;
            continue; // a live session (this process or another) holds it
        }
        let h = JournalReader::new(std::io::BufReader::new(&f), 1 << 20).header().cloned();
        let mtime_ms = f.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64);
        out.push(SegFile { path: p, header: h, file: f, mtime_ms });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    (out, locked)
}

/// Why a copy is offered instead of an in-place restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyWhy {
    /// The file on disk is not the version the changes were made to.
    Changed,
    /// The file does not exist any more (its folder does).
    Missing,
    /// Another, independent session also had unsaved changes to this file.
    OtherSession,
    /// The document was renamed / saved under another path (shown) while it was edited.
    Moved(PathBuf),
}

/// Recoverable text that may not be applied to the file.
pub struct CopyOffer {
    pub text: String,
    pub why: CopyWhy,
    /// The recovery data was damaged (some of the last changes are missing).
    pub damaged: bool,
    /// When the session last wrote it (ms since the epoch).
    pub when_ms: u64,
    pub files: Vec<Target>,
    pub tail_salt: u64,
    pub untitled: u32,
}

/// Why journals are left exactly as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeptWhy {
    /// Written by a newer Ferrum.
    NewerVersion,
    /// The ops apply to a version of the file that is not on disk (changed or missing) and
    /// the journal holds no copy of the text: it is restored if that version comes back.
    BaseGone { missing: bool },
}

pub struct Kept {
    pub why: KeptWhy,
    pub files: Vec<PathBuf>,
}

/// What recovering one document's leftovers produced.
pub struct Restored {
    /// The in-place restore's status (Exact / Partial), else what the directory amounted to
    /// (StaleOrForeign: only copies / kept journals; NothingToRecover).
    pub status: RecoveryStatus,
    /// The rebuilt document (Exact / Partial): the base text plus every recovered op,
    /// applied with its recorded author and group (attribution survives); dirty.
    pub buffer: Option<Buffer>,
    /// The text `buffer` was rebuilt on (the file on disk, or "" for untitled): the base of
    /// the document's new journal, and what "Discard" goes back to.
    pub start_rope: Option<Rope>,
    pub header: Option<JournalHeader>,
    pub recovery: Option<Recovery>,
    /// Records / ops that could not be used (after damage).
    pub lost_records: u64,
    /// The in-place restore's chain: removed once the restored document's own journal is
    /// durable (or the user decided).
    pub old_files: Vec<Target>,
    /// Salt of the newest journal of that chain (the new journal names it as predecessor).
    pub tail_salt: u64,
    /// Every other chain with recoverable text.
    pub copies: Vec<CopyOffer>,
    /// Chains left untouched.
    pub kept: Vec<Kept>,
    /// Files that hold no unsaved work (closed clean, nothing after the base, the text
    /// equals the file, not a journal): removable under `Reason::Nothing`.
    pub empty: Vec<(Target, super::store::Nothing)>,
    /// Files whose work a verified successor elsewhere holds: removable under
    /// `Reason::Covered` (the successor's path).
    pub covered: Vec<(Target, PathBuf)>,
    /// Journals of this file held by another live Ferrum session.
    pub live_elsewhere: usize,
    /// The file could not be reached (folder not mounted, permission denied): nothing was
    /// recovered, every journal was left alone.
    pub unreachable: Option<String>,
    /// The file's path (for messages; raw bytes preserved).
    pub path: Option<PathBuf>,
}

impl Restored {
    fn empty_result() -> Restored {
        Restored {
            status: RecoveryStatus::NothingToRecover,
            buffer: None,
            start_rope: None,
            header: None,
            recovery: None,
            lost_records: 0,
            old_files: Vec::new(),
            tail_salt: 0,
            copies: Vec::new(),
            kept: Vec::new(),
            empty: Vec::new(),
            covered: Vec::new(),
            live_elsewhere: 0,
            unreachable: None,
            path: None,
        }
    }

    /// A result that only says the file could not be reached (journals untouched).
    pub fn unreachable(path: &Path, why: String) -> Restored {
        Restored { unreachable: Some(why), path: Some(path.to_path_buf()), status: RecoveryStatus::StaleOrForeign, ..Restored::empty_result() }
    }

    /// The first copy's text (tests and the single-copy notification).
    pub fn copy(&self) -> Option<&str> {
        self.copies.first().map(|c| c.text.as_str())
    }

    /// Paths of the in-place chain's files.
    pub fn old_paths(&self) -> Vec<PathBuf> {
        self.old_files.iter().map(|t| t.path.clone()).collect()
    }

    /// Nothing to show and nothing kept: every file holds nothing.
    pub fn is_empty(&self) -> bool {
        self.buffer.is_none() && self.copies.is_empty() && self.kept.is_empty() && self.unreachable.is_none()
    }
}

/// One chain's outcome.
struct ChainResult {
    files: Vec<usize>,
    rec: Recovery,
    tail_salt: u64,
    when_ms: u64,
    rebound_to: Option<PathBuf>,
    /// Its newest journal was superseded by a successor elsewhere (a rebind) that exists
    /// and is intact: that successor holds the same work.
    covered_by: Option<PathBuf>,
}

/// Recover every chain in `dir` against `disk` (the file's bytes now; None: an untitled
/// document, or the file is missing — `missing` says which for a file). `base` builds the
/// buffer the in-place chain's ops are replayed on (the freshly loaded file, or an empty
/// untitled buffer). None: no journal in `dir` at all.
pub fn recover_dir(dir: &Path, disk: Option<&[u8]>, max_bytes: u64, base: impl FnOnce() -> Buffer) -> Option<Restored> {
    let _claim = claim(dir, true);
    recover_dir_claimed(dir, disk, max_bytes, base)
}

/// [`recover_dir`] by a caller that holds the directory's [`claim`].
pub fn recover_dir_claimed(dir: &Path, disk: Option<&[u8]>, max_bytes: u64, base: impl FnOnce() -> Buffer) -> Option<Restored> {
    let (mut segs, locked) = segments(dir);
    if segs.is_empty() && locked == 0 {
        return None;
    }
    let mut out = Restored::empty_result();
    out.live_elsewhere = locked;
    let dir_name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Foreign / unreadable files first.
    let mut usable: Vec<usize> = Vec::new();
    let mut drop_idx: Vec<usize> = Vec::new();
    for (i, s) in segs.iter().enumerate() {
        match &s.header {
            None => drop_idx.push(i), // no header: not a journal (holds nothing)
            Some(h) => {
                // A journal is only used from the directory its own header names (a file
                // copied or planted elsewhere is left alone: it is not this file's).
                // (Remote journals by their exact `wsl+...` key: `home_dir_key`.)
                let home = super::home_dir_key(h);
                if home == dir_name {
                    usable.push(i);
                }
            }
        }
    }
    // Chains: union of predecessor links and superseded-successor links within `dir`.
    let by_salt: HashMap<u64, usize> = usable.iter().filter_map(|&i| segs[i].header.as_ref().map(|h| (h.salt, i))).collect();
    let mut parent: Vec<usize> = (0..segs.len()).collect();
    fn find(p: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while p[r] != r {
            r = p[r];
        }
        let mut y = x;
        while p[y] != r {
            let n = p[y];
            p[y] = r;
            y = n;
        }
        r
    }
    for &i in &usable {
        let Some(h) = &segs[i].header else { continue };
        if h.predecessor != 0
            && let Some(&j) = by_salt.get(&h.predecessor)
        {
            let (a, b) = (find(&mut parent, i), find(&mut parent, j));
            parent[a] = b;
        }
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for &i in &usable {
        let r = find(&mut parent, i);
        groups.entry(r).or_default().push(i);
    }
    let mut groups: Vec<Vec<usize>> = groups.into_values().collect();
    groups.sort();
    let mut results: Vec<ChainResult> = Vec::new();
    for g in groups {
        if let Some(r) = recover_chain(&mut segs, &g, dir, disk, max_bytes) {
            results.push(r);
        }
    }
    // Sort the outcomes.
    let mut in_place: Vec<ChainResult> = Vec::new();
    let mut take: Vec<(Vec<usize>, Disposition)> = Vec::new();
    for r in results {
        if let Some(by) = &r.covered_by {
            take.push((r.files.clone(), Disposition::Covered(by.clone())));
            continue;
        }
        let copy = |why: CopyWhy, text: String| Disposition::Copy { text, why, damaged: is_damaged(&r.rec), when: r.when_ms, tail: r.tail_salt, untitled: r.rec.header.as_ref().map_or(0, |h| h.untitled) };
        // No op at all in the journal (and nothing unreadable after it): no unsaved work.
        let no_work = r.rec.ops_after_base == 0 && r.rec.report.lost_records == 0;
        let d = match (&r.rebound_to, r.rec.status) {
            (_, RecoveryStatus::NothingToRecover) => Disposition::Empty(super::store::Nothing::NothingToRecover),
            (Some(to), _) => match r.rec.text.clone() {
                Some(text) => copy(CopyWhy::Moved(to.clone()), text),
                None if no_work => Disposition::Empty(super::store::Nothing::NothingToRecover),
                None => Disposition::Kept(KeptWhy::BaseGone { missing: true }),
            },
            (None, RecoveryStatus::Exact | RecoveryStatus::Partial) => {
                in_place.push(r);
                continue;
            }
            (None, RecoveryStatus::StaleOrForeign) => match r.rec.text.clone() {
                Some(text) => copy(if disk.is_none() { CopyWhy::Missing } else { CopyWhy::Changed }, text),
                None if no_work => Disposition::Empty(super::store::Nothing::NothingToRecover),
                None => Disposition::Kept(KeptWhy::BaseGone { missing: disk.is_none() }),
            },
            (None, RecoveryStatus::Unreadable) => {
                let future = matches!(r.rec.lost.as_ref().map(|l| &l.kind), Some(LossKind::UnknownFutureVersion { .. }));
                if future { Disposition::Kept(KeptWhy::NewerVersion) } else { Disposition::Empty(super::store::Nothing::NotAJournal) }
            }
        };
        take.push((r.files.clone(), d));
    }
    // The in-place restore: the chain edited most recently (by its own op times: this only
    // decides which one is applied, the others are offered as copies, never dropped).
    in_place.sort_by_key(|r| std::cmp::Reverse((last_op_ms(&r.rec), r.rec.ops.len())));
    let mut primary = None;
    for (k, r) in in_place.into_iter().enumerate() {
        if k == 0 {
            primary = Some(r);
        } else if let Some(text) = r.rec.text.clone() {
            let untitled = r.rec.header.as_ref().map_or(0, |h| h.untitled);
            take.push((r.files.clone(), Disposition::Copy { text, why: CopyWhy::OtherSession, damaged: is_damaged(&r.rec), when: r.when_ms, tail: r.tail_salt, untitled }));
        }
    }
    // Hand out the file handles.
    let mut handles: Vec<Option<SegFile>> = segs.into_iter().map(Some).collect();
    let mut grab = |idx: &[usize]| -> Vec<Target> { idx.iter().filter_map(|&i| handles[i].take()).map(|s| Target { path: s.path, handle: Some(s.file) }).collect() };
    for i in drop_idx.clone() {
        out.empty.extend(grab(&[i]).into_iter().map(|t| (t, super::store::Nothing::NotAJournal)));
    }
    if let Some(r) = primary {
        let b = base();
        out.start_rope = Some(b.rope().clone());
        out.buffer = Some(rebuild(b, &r.rec));
        out.status = r.rec.status;
        out.lost_records = r.rec.report.lost_records + r.rec.ops_not_applied;
        out.header = r.rec.header.clone();
        out.tail_salt = r.tail_salt;
        out.old_files = grab(&r.files);
        out.recovery = Some(r.rec);
    }
    for (files, d) in take {
        match d {
            Disposition::Copy { text, why, damaged, when, tail, untitled } => {
                out.copies.push(CopyOffer { text, why, damaged, when_ms: when, files: grab(&files), tail_salt: tail, untitled });
            }
            Disposition::Kept(why) => {
                let paths = grab(&files).into_iter().map(|t| t.path).collect();
                out.kept.push(Kept { why, files: paths });
            }
            Disposition::Empty(n) => out.empty.extend(grab(&files).into_iter().map(|t| (t, n))),
            Disposition::Covered(by) => out.covered.extend(grab(&files).into_iter().map(|t| (t, by.clone()))),
        }
    }
    if out.buffer.is_none() && (!out.copies.is_empty() || !out.kept.is_empty()) {
        out.status = RecoveryStatus::StaleOrForeign;
    }
    // Every file of a usable header not in any group (planted / foreign) stays untouched:
    // its handle is dropped here.
    Some(out)
}

enum Disposition {
    Copy { text: String, why: CopyWhy, damaged: bool, when: u64, tail: u64, untitled: u32 },
    Kept(KeptWhy),
    Empty(super::store::Nothing),
    Covered(PathBuf),
}

fn is_damaged(r: &Recovery) -> bool {
    r.lost.as_ref().is_some_and(|l| !l.is_torn_tail())
}

fn last_op_ms(r: &Recovery) -> u64 {
    r.ops.last().map_or(0, |o| o.time_ms)
}

/// The path a header names (raw bytes when recorded: non-UTF-8 names survive).
pub fn header_path(h: &JournalHeader) -> PathBuf {
    match &h.path_raw {
        Some(r) => r.to_path(),
        None => PathBuf::from(&h.path),
    }
}

/// Recover one chain (indices into `segs`): from its newest journal that is intact for
/// what it continues, else the one before it.
fn recover_chain(segs: &mut [SegFile], g: &[usize], dir: &Path, disk: Option<&[u8]>, max_bytes: u64) -> Option<ChainResult> {
    // Order: a journal comes after the one its header names as predecessor.
    let all_salts: Vec<u64> = segs.iter().map(|s| s.header.as_ref().map_or(0, |h| h.salt)).collect();
    let all_preds: Vec<u64> = segs.iter().map(|s| s.header.as_ref().map_or(0, |h| h.predecessor)).collect();
    let salt_of = |i: usize| all_salts[i];
    let pred_of = |i: usize| all_preds[i];
    let salts: Vec<u64> = g.iter().map(|&i| salt_of(i)).collect();
    let mut order: Vec<usize> = Vec::new();
    let mut left: Vec<usize> = g.to_vec();
    while !left.is_empty() {
        // The successor of the last one placed, else a root (no predecessor in the group).
        let next = order
            .last()
            .and_then(|&l| left.iter().position(|&i| pred_of(i) == salt_of(l)))
            .or_else(|| left.iter().position(|&i| pred_of(i) == 0 || !salts.contains(&pred_of(i))))
            .unwrap_or(0);
        order.push(left.remove(next));
    }
    let tail_salt = order.last().map_or(0, |&i| salt_of(i));
    let when_ms = g.iter().map(|&i| segs[i].mtime_ms).max().unwrap_or(0);
    let dir_name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut fallback: Option<Recovery> = None;
    for &i in order.iter().rev() {
        let link = segs[i].header.as_ref().map_or(LinkKind::None, |h| h.link);
        let Some(rec) = read(&mut segs[i].file, disk, max_bytes) else { continue };
        // A later session decided (saved / discarded): the whole chain holds nothing.
        let decided = matches!(rec.closed(), Some(CloseReason::Clean | CloseReason::Discarded)) && rec.lost.is_none();
        let intact = decided
            || match link {
                // Its base snapshot was read in full (it holds the predecessor's whole text).
                LinkKind::Rotation | LinkKind::Rebind => {
                    rec.header.as_ref().is_some_and(|h| h.base_source == BaseSource::Snapshot)
                        && rec.base.is_some_and(|b| !matches!(b, RecoveryBase::Empty))
                        && rec.text.is_some()
                }
                // Its first batch (the re-journaled recovered work) is complete.
                LinkKind::Adoption => rec.checkpoints > 0 && rec.status != RecoveryStatus::Unreadable,
                LinkKind::None => rec.status != RecoveryStatus::Unreadable,
            };
        // Superseded by a successor outside this chain (a rebind into another directory):
        // when that successor is there and intact, it holds this work.
        if Some(i) == order.last().copied()
            && rec.closed() == Some(CloseReason::Superseded)
            && rec.lost.is_none()
            && let Some(next) = rec.successor()
            && !all_salts.contains(&next.salt)
            && let Some(root) = dir.parent()
            && successor_intact(&root.join(&next.name), next.salt, max_bytes)
        {
            let by = root.join(&next.name);
            return Some(ChainResult { files: g.to_vec(), rec, tail_salt, when_ms, rebound_to: None, covered_by: Some(by) });
        }
        let has_pred = order.iter().any(|&j| salt_of(j) == pred_of(i));
        if intact || !has_pred {
            let rebound_to = rec.rebound.then(|| rec.path_raw.as_ref().map_or_else(|| PathBuf::from(&rec.path), |r| r.to_path())).filter(|p| {
                // (A remote document's PATH record is its remote key.)
                let s = p.to_string_lossy();
                let key = if super::is_remote_key(&s) { super::dir_key_for_remote(&s) } else { super::dir_key_for_path(p) };
                key != dir_name
            });
            let rec = match &rebound_to {
                // It belongs to another path now: only ever a copy.
                Some(_) if disk.is_some() => read(&mut segs[i].file, None, max_bytes).unwrap_or(rec),
                _ => rec,
            };
            return Some(ChainResult { files: g.to_vec(), rec, tail_salt, when_ms, rebound_to, covered_by: None });
        }
        if fallback.is_none() {
            fallback = Some(rec);
        }
    }
    fallback.map(|rec| ChainResult { files: g.to_vec(), rec, tail_salt, when_ms, rebound_to: None, covered_by: None })
}

/// Is the journal at `p` the successor with `salt`, and does it hold its base text in full
/// (or was it closed by a decision)? Read link-free, never locked: only looked at.
fn successor_intact(p: &Path, salt: u64, max_bytes: u64) -> bool {
    let Ok(f) = ferrum_platform::private::open_private_read(p) else { return false };
    let rec = recover_with(std::io::BufReader::new(f), None, RecoverOptions { max_bytes });
    rec.header.as_ref().is_some_and(|h| h.salt == salt)
        && (rec.text.is_some() || matches!(rec.closed(), Some(CloseReason::Clean | CloseReason::Discarded)))
}

fn read(f: &mut File, disk: Option<&[u8]>, max_bytes: u64) -> Option<Recovery> {
    f.seek(SeekFrom::Start(0)).ok()?;
    Some(recover_with(std::io::BufReader::with_capacity(256 << 10, &*f), disk, RecoverOptions { max_bytes }))
}

/// Replay a recovery onto `b` (whose text should be the recovery's base): each op with
/// its recorded author and group, one undo step per group.
pub fn rebuild(mut b: Buffer, r: &Recovery) -> Buffer {
    if let Some(h) = &r.header {
        b.set_document_id(h.document);
    }
    if let Some(base) = &r.base_text
        && b.text() != *base
    {
        // The journal's base is a snapshot that differs from the file (rotation): one
        // replacement first.
        let n = b.len_bytes();
        b.with_context(EditContext::new(ferrum_text::oplog::Author::Human, GroupId::fresh()), |b| b.edit(&[(0..n, base.as_str())]));
        b.break_undo_group();
    }
    // Text that an undo / redo / revert / rollback put back gets the attribution it had (as
    // in the live buffer): the inserting op's for a redo of an insert, the removed text's
    // for an undo of a delete. Base text put back cannot be "Base" again: one group for it.
    use ferrum_text::oplog::{AttrSource, Author, OpId, OpOrigin};
    let base_group = GroupId::fresh();
    let mut inserted: HashMap<OpId, (Author, GroupId)> = HashMap::new();
    let mut removed: HashMap<OpId, Vec<(usize, Author, GroupId)>> = HashMap::new();
    let mut group = None;
    for op in &r.ops {
        if group != Some(op.group) {
            b.break_undo_group();
            group = Some(op.group);
        }
        match &op.kind {
            OpKind::Insert { pos, text } => {
                let pieces: Vec<(usize, Author, GroupId)> = match op.origin {
                    OpOrigin::Redo(t) => inserted.get(&t.start).map(|&(a, g)| vec![(op.len as usize, a, g)]),
                    OpOrigin::Undo(t) | OpOrigin::Revert(t) | OpOrigin::Rollback(t) => removed.get(&t.start).cloned(),
                    OpOrigin::Edit => None,
                }
                .filter(|p| p.iter().map(|x| x.0).sum::<usize>() == op.len as usize)
                .unwrap_or_else(|| vec![(op.len as usize, op.author, op.group)]);
                let mut at_char = (*pos as usize).min(b.rope().len_chars());
                let mut rest = text.as_str();
                for (n, author, g) in &pieces {
                    let split = rest.char_indices().nth(*n).map_or(rest.len(), |(i, _)| i);
                    let (piece, tail) = rest.split_at(split);
                    let at = b.rope().char_to_byte(at_char.min(b.rope().len_chars()));
                    b.with_context(EditContext::new(*author, *g), |b| b.edit(&[(at..at, piece)]));
                    at_char += n;
                    rest = tail;
                }
                inserted.insert(op.id, pieces.first().map_or((op.author, op.group), |p| (p.1, p.2)));
            }
            OpKind::Delete { pos, .. } => {
                let rope: &Rope = b.rope();
                let s = (*pos as usize).min(rope.len_chars());
                let e = (s + op.len as usize).min(rope.len_chars());
                let (sb, eb) = (rope.char_to_byte(s), rope.char_to_byte(e));
                let runs: Vec<(usize, Author, GroupId)> = b
                    .attribution_runs(sb..eb)
                    .map(|(range, a)| {
                        let n = b.slice(range).chars().count();
                        match a {
                            AttrSource::Op { author, group, .. } => (n, author, group),
                            AttrSource::Base => (n, Author::Human, base_group),
                        }
                    })
                    .collect();
                removed.insert(op.id, runs);
                b.with_context(EditContext::new(op.author, op.group), |b| b.edit(&[(sb..eb, "")]));
            }
        }
    }
    b.break_undo_group();
    b
}
