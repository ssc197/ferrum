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

use super::store::{Nothing, Target};
use ferrum_text::oplog::{
    BaseSource, CloseReason, EditContext, GroupId, JournalHeader, JournalReader, LinkKind, LossKind, OpKind, RecoverOptions, Recovery, RecoveryBase,
    RecoveryStatus, recover_with,
};
use ferrum_text::{Buffer, Rope};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Most journal files looked at in one directory.
pub const MAX_FILES_PER_DIR: usize = 1000;

thread_local! {
    /// Tests (the damage harness): every journal file this thread reads fails with EIO from
    /// this byte offset on. Never set by the app.
    static READ_FAULT_AT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Tests only: inject a read error (EIO) at `offset` into every journal read of this thread.
#[doc(hidden)]
pub fn inject_read_error_at(offset: Option<u64>) {
    READ_FAULT_AT.with(|c| c.set(offset));
}

/// A journal file read from its start (with the test fault, when one is injected).
struct JournalRead<'a> {
    f: &'a File,
    pos: u64,
    fault: Option<u64>,
}

impl std::io::Read for JournalRead<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = buf.len();
        if let Some(at) = self.fault {
            if self.pos >= at {
                return Err(std::io::Error::from_raw_os_error(5));
            }
            n = n.min((at - self.pos) as usize);
        }
        let k = (&mut &*self.f).read(&mut buf[..n])?;
        self.pos += k as u64;
        Ok(k)
    }
}

fn journal_read(f: &File) -> JournalRead<'_> {
    JournalRead { f, pos: 0, fault: READ_FAULT_AT.with(|c| c.get()) }
}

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
        let part = p.extension().is_some_and(|x| x == super::writer::PART_EXT);
        if !part && p.extension().is_none_or(|x| x != "fjl") {
            continue;
        }
        let Ok(mut f) = ferrum_platform::private::open_private_read(&p) else { continue };
        if f.try_lock().is_err() {
            locked += 1;
            continue; // a live session (this process or another) holds it
        }
        // Opened, then locked — in between another window may have deleted
        // (or replaced) the journal it held: what we locked is then no journal of this
        // folder any more. Only a file the path still names is recovery data here.
        if !super::writer::still_named(&f, &p) {
            continue;
        }
        // An unlocked `.fjl.part` (a start killed before its rename) holding a header and
        // text is recovery data like any journal; one holding no text is left to the scan's
        // cleanup (never classified or removed here).
        if part && Nothing::part_without_text(&mut f, super::READ_CAP).is_some() {
            continue;
        }
        if part && f.seek(SeekFrom::Start(0)).is_err() {
            continue;
        }
        let h = JournalReader::new(std::io::BufReader::new(journal_read(&f)), 1 << 20).header().cloned();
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
    /// The document open here was edited before the changes (found for a file with the same
    /// contents) could be applied: they are not mixed into those edits.
    EditedHere,
    /// The document was renamed / saved under another path (shown) while it was edited.
    Moved(PathBuf),
    /// Damaged recovery data: `records` intact records after the damage could not be
    /// applied; the copy is what they show — a whole later version of the text (`whole`, from
    /// a snapshot record) or the inserted text fragments. Never applied in place.
    Salvaged { records: u64, whole: bool },
    /// The journals' history links are inconsistent (two successors, a cycle, mismatched
    /// links): no chain is trusted, each journal is offered by itself (newest work first).
    Ambiguous,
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
    /// The original recovery data this copy is derived from, when other copies are
    /// derived from it too: an index into [`Restored::originals`] (`files` is then empty).
    /// The original goes only when EVERY copy derived from it is decided.
    pub origin: Option<usize>,
    /// What this copy is, so the same work is never offered twice: (the original's id —
    /// its journal's salt, or an id of a header-less file —, kind: 1 the chain's text, 2 a
    /// salvaged whole version, 3 salvaged fragments). Carried by the copy's own journal once
    /// it is opened (`JournalHeader::copy_of` / `copy_kind`).
    pub key: (u64, u8),
}

/// The kinds of [`CopyOffer::key`].
pub const COPY_TEXT: u8 = 1;
pub const COPY_WHOLE: u8 = 2;
pub const COPY_FRAGMENTS: u8 = 3;

/// Why journals are left exactly as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeptWhy {
    /// Written by a newer Ferrum.
    NewerVersion,
    /// The ops apply to a version of the file that is not on disk (changed or missing) and
    /// the journal holds no copy of the text: it is restored if that version comes back.
    BaseGone { missing: bool },
    /// Damaged recovery data of which nothing can be read (an unreadable header, a read
    /// error): never deleted without the user's Discard.
    Damaged,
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
    /// `Reason::Covered` (the successor, verified by [`successor_state`]).
    pub covered: Vec<(Target, VerifiedSuccessor)>,
    /// Journals of this file held by another live Ferrum session.
    pub live_elsewhere: usize,
    /// The file could not be reached (folder not mounted, permission denied): nothing was
    /// recovered, every journal was left alone.
    pub unreachable: Option<String>,
    /// The file's path (for messages; raw bytes preserved).
    pub path: Option<PathBuf>,
    /// The in-place restore is from DAMAGED recovery data (or re-journals one the user has
    /// not decided about): the salt the new journal carries in `damaged_origin` (0: not).
    pub damaged_origin: u64,
    /// The damaged original journals that restore came from: kept (locked) until the user
    /// chooses Keep or Discard — they may hold more than was recovered.
    pub held_original: Vec<Target>,
    /// Original recovery data shared by several copies (see [`CopyOffer::origin`]).
    pub originals: Vec<Vec<Target>>,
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
            damaged_origin: 0,
            held_original: Vec::new(),
            originals: Vec::new(),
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

/// A journal in another directory that recovery READ and verified to hold the whole text of a
/// superseded journal (it links back to it, its base snapshot read in full, its own
/// successors a simple chain): the evidence behind `store::CoverProof::verified_successor`.
/// Only [`successor_state`] makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSuccessor(PathBuf);

impl VerifiedSuccessor {
    pub fn path(&self) -> &Path {
        &self.0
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
    covered_by: Option<VerifiedSuccessor>,
    /// The journal `rec` was read from (index into the segments).
    read_idx: usize,
    /// That successor elsewhere is held by a live window: the chain is live (nothing is
    /// offered, nothing removed).
    live: bool,
    /// The chain's links contradict each other (a close record naming another successor
    /// than the header links say): not trusted.
    inconsistent: bool,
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
            None => drop_idx.push(i), // no readable header: looked at below (never assumed empty)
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
    // Only a SIMPLE, consistent chain is trusted (one root, at most one successor each, the
    // same document, monotonic segments of one replica for rotations, close records that
    // agree with the headers). Anything else: no journal of the group is classified covered
    // or empty, none is restored in place; each is offered by itself (`loose`).
    let mut loose: Vec<usize> = Vec::new();
    let mut results: Vec<ChainResult> = Vec::new();
    for g in groups {
        if !chain_is_simple(&segs, &g) {
            loose.extend(g);
            continue;
        }
        if let Some(r) = recover_chain(&mut segs, &g, dir, disk, max_bytes) {
            if r.inconsistent {
                loose.extend(g);
                continue;
            }
            results.push(r);
        }
    }
    // Damaged originals: the chain an undecided restore from damaged recovery data was
    // rebuilt from (named by the restore's journal header): held, never offered twice.
    let salt_of = |segs: &[SegFile], i: usize| segs[i].header.as_ref().map_or(0, |h| h.salt);
    let flags: Vec<u64> = results.iter().filter_map(|r| r.rec.header.as_ref().map(|h| h.damaged_origin)).filter(|f| *f != 0).collect();
    let mut held: Vec<(u64, ChainResult)> = Vec::new();
    let mut rest: Vec<ChainResult> = Vec::new();
    for r in results {
        let own = r.rec.header.as_ref().map_or(0, |h| h.damaged_origin);
        match flags.iter().copied().find(|f| *f != own && r.files.iter().any(|&i| salt_of(&segs, i) == *f)) {
            Some(f) => held.push((f, r)),
            None => rest.push(r),
        }
    }
    // Sort the outcomes.
    let mut in_place: Vec<ChainResult> = Vec::new();
    // (files, what becomes of them, the source they come from: a chain's read index or a
    // header-less file's index — every copy of one source shares its files)
    let mut take: Vec<(Vec<usize>, Disposition, usize)> = Vec::new();
    // (source they come from, the offer)
    let mut salvaged: Vec<(usize, CopyOffer)> = Vec::new();
    for r in rest {
        if r.live {
            take.push((r.files.clone(), Disposition::Untouched, r.read_idx));
            continue;
        }
        if let Some(by) = &r.covered_by {
            take.push((r.files.clone(), Disposition::Covered(by.clone()), r.read_idx));
            continue;
        }
        // Intact records after the damage: say so, and offer what they show as a copy.
        for c in salvage_offers(&mut segs[r.read_idx], &r.rec, max_bytes, r.tail_salt) {
            salvaged.push((r.read_idx, c));
        }
        let lossless = is_lossless(&r.rec);
        let copy = |why: CopyWhy, text: String| Disposition::Copy { text, why, damaged: is_damaged(&r.rec), when: r.when_ms, tail: r.tail_salt, untitled: r.rec.header.as_ref().map_or(0, |h| h.untitled) };
        // No op at all in the journal, read completely and without damage: no unsaved work.
        let no_work = r.rec.ops_after_base == 0 && lossless;
        let nothing = Nothing::from_recovery(&r.rec);
        // An Untitled document that was typed into and emptied again has no
        // unsaved TEXT (its result equals an empty document), but it has history: restored
        // in place — empty, its ops replayed, so the text is one Undo away as it was before
        // the crash. (Read completely and without damage; never one that was closed.)
        let emptied_untitled = r.rec.status == RecoveryStatus::NothingToRecover
            && r.rebound_to.is_none()
            && lossless
            && r.rec.report.clean_close.is_none()
            && !r.rec.ops.is_empty()
            && r.rec.base.is_some()
            && r.rec.header.as_ref().is_some_and(|h| h.untitled != 0 && h.path.is_empty() && h.copy_of == 0);
        if emptied_untitled {
            in_place.push(r);
            continue;
        }
        let d = match (&r.rebound_to, r.rec.status) {
            (_, RecoveryStatus::NothingToRecover) => match nothing {
                Some(n) => Disposition::Empty(n),
                None => Disposition::Kept(KeptWhy::Damaged),
            },
            (Some(to), _) => match (r.rec.text.clone(), nothing) {
                (Some(text), _) => copy(CopyWhy::Moved(to.clone()), text),
                (None, Some(n)) if no_work => Disposition::Empty(n),
                (None, _) if is_damaged(&r.rec) => Disposition::Kept(KeptWhy::Damaged),
                (None, _) => Disposition::Kept(KeptWhy::BaseGone { missing: true }),
            },
            (None, RecoveryStatus::Exact | RecoveryStatus::Partial) => {
                in_place.push(r);
                continue;
            }
            (None, RecoveryStatus::StaleOrForeign) => match (r.rec.text.clone(), nothing) {
                (Some(text), _) => copy(if disk.is_none() { CopyWhy::Missing } else { CopyWhy::Changed }, text),
                (None, Some(n)) if no_work => Disposition::Empty(n),
                (None, _) if is_damaged(&r.rec) => Disposition::Kept(KeptWhy::Damaged),
                (None, _) => Disposition::Kept(KeptWhy::BaseGone { missing: disk.is_none() }),
            },
            (None, RecoveryStatus::Unreadable) => {
                let future = matches!(r.rec.lost.as_ref().map(|l| &l.kind), Some(LossKind::UnknownFutureVersion { .. }));
                // Never "not a journal": it has a valid header (only a newer reader, or the
                // damage, keeps it from being read).
                if future { Disposition::Kept(KeptWhy::NewerVersion) } else { Disposition::Kept(KeptWhy::Damaged) }
            }
        };
        take.push((r.files.clone(), d, r.read_idx));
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
            take.push((r.files.clone(), Disposition::Copy { text, why: CopyWhy::OtherSession, damaged: is_damaged(&r.rec), when: r.when_ms, tail: r.tail_salt, untitled }, r.read_idx));
        }
    }
    // Files without a readable header: "not a journal" only when there is nothing in them at
    // all (empty, or zeros only, read completely); otherwise damaged recovery data: what its
    // intact records show is offered as a copy, or it is kept.
    for &i in &drop_idx {
        let d = if let Some(n) = Nothing::blank_file(&mut segs[i].file, max_bytes) {
            Disposition::Empty(n)
        } else {
            let sv = read_salvage(&mut segs[i].file, max_bytes, 0);
            let offers = sv.offers();
            // Every offer (the best version first, the fragments after it) holds the file
            // (it goes only when all of them are decided).
            let id = headerless_id(&segs[i].path);
            for (text, whole) in offers.iter().cloned() {
                salvaged.push((i, CopyOffer { text, why: CopyWhy::Salvaged { records: sv.records, whole }, damaged: true, when_ms: segs[i].mtime_ms, files: Vec::new(), tail_salt: 0, untitled: 0, origin: None, key: (id, if whole { COPY_WHOLE } else { COPY_FRAGMENTS }) }));
            }
            if offers.is_empty() { Disposition::Kept(KeptWhy::Damaged) } else { Disposition::Original }
        };
        take.push((vec![i], d, i));
    }
    // Journals of a group whose links are not a simple chain: each by itself, newest work
    // first; never empty, never covered, never in place.
    let mut loose_recs: Vec<(usize, Recovery)> = loose.iter().filter_map(|&i| read(&mut segs[i].file, disk, max_bytes).map(|r| (i, r))).collect();
    loose_recs.sort_by_key(|(i, r)| std::cmp::Reverse((last_op_ms(r), segs[*i].mtime_ms)));
    for (i, rec) in loose_recs {
        let untitled = rec.header.as_ref().map_or(0, |h| h.untitled);
        let d = match rec.text.clone() {
            Some(text) => Disposition::Copy { text, why: CopyWhy::Ambiguous, damaged: is_damaged(&rec), when: segs[i].mtime_ms, tail: salt_of(&segs, i), untitled },
            None => Disposition::Kept(KeptWhy::Damaged),
        };
        take.push((vec![i], d, i));
    }
    // The damaged original a re-journaled restore names (held): what its intact records after
    // the damage show is offered again (after a restart the copies of it are still
    // undecided), held by those copies.
    let mut held_sources: Vec<usize> = Vec::new();
    if let Some(r) = &primary {
        let flag = r.rec.header.as_ref().map_or(0, |h| h.damaged_origin);
        if is_damaged(&r.rec) {
            held_sources.push(r.read_idx);
        }
        if flag != 0
            && let Some((_, o)) = held.iter().find(|(f, _)| *f == flag)
        {
            held_sources.push(o.read_idx);
            for c in salvage_offers(&mut segs[o.read_idx], &o.rec, max_bytes, flag) {
                salvaged.push((o.read_idx, c));
            }
        }
    }
    // Hand out the file handles.
    let mut handles: Vec<Option<SegFile>> = segs.into_iter().map(Some).collect();
    let mut grab = |idx: &[usize]| -> Vec<Target> { idx.iter().filter_map(|&i| handles[i].take()).map(|s| Target { path: s.path, handle: Some(s.file) }).collect() };
    let primary_idx = primary.as_ref().map(|r| r.read_idx);
    if let Some(r) = primary {
        let b = base();
        out.start_rope = Some(b.rope().clone());
        out.buffer = Some(rebuild(b, &r.rec));
        out.status = r.rec.status;
        out.lost_records = r.rec.report.lost_records + r.rec.ops_not_applied;
        out.header = r.rec.header.clone();
        out.tail_salt = r.tail_salt;
        out.old_files = grab(&r.files);
        let flag = r.rec.header.as_ref().map_or(0, |h| h.damaged_origin);
        if flag != 0
            && let Some(k) = held.iter().position(|(f, _)| *f == flag)
        {
            let (_, o) = held.remove(k);
            out.lost_records += o.rec.report.lost_records + o.rec.ops_not_applied;
            out.held_original = grab(&o.files);
        }
        if is_damaged(&r.rec) {
            // Damaged itself: these journals are the original, kept until the user decides
            // (the new journal does not cover them: no adoption link).
            out.damaged_origin = r.tail_salt;
            let own = std::mem::take(&mut out.old_files);
            out.held_original.extend(own);
            out.tail_salt = 0;
        } else if flag != 0 {
            out.damaged_origin = flag;
        }
        if out.damaged_origin != 0 {
            out.status = RecoveryStatus::Partial;
        }
        out.recovery = Some(r.rec);
    }
    // Damaged originals no restore of this directory uses now: left exactly as they are.
    drop(held);
    // A source several copies are derived from: its files are ONE original, held by every
    // copy of it (`CopyOffer::origin`), removed only when all of them are decided.
    let salvage_sources: HashSet<usize> = salvaged.iter().map(|x| x.0).collect();
    let mut group_of: HashMap<usize, usize> = HashMap::new();
    // What the damaged original of the in-place restore still shows (a later whole version,
    // fragments) is offered; that original then goes only with a decision about ALL those
    // copies — never with a Keep / Discard of the partial restore alone, which never showed
    // that text.
    if held_sources.iter().any(|s| salvage_sources.contains(s)) && !out.held_original.is_empty() {
        out.originals.push(std::mem::take(&mut out.held_original));
        for s in &held_sources {
            group_of.insert(*s, out.originals.len() - 1);
        }
    }
    for (files, d, src) in take {
        let shared = salvage_sources.contains(&src);
        match d {
            Disposition::Copy { text, why, damaged, when, tail, untitled } => {
                let mut c = CopyOffer { text, why, damaged, when_ms: when, files: grab(&files), tail_salt: tail, untitled, origin: None, key: (tail, COPY_TEXT) };
                if shared {
                    out.originals.push(std::mem::take(&mut c.files));
                    group_of.insert(src, out.originals.len() - 1);
                    c.origin = Some(out.originals.len() - 1);
                }
                out.copies.push(c);
            }
            Disposition::Kept(_) | Disposition::Original if shared => {
                // (Damaged with intact records after the damage: the copies of what they show
                // hold it; a Discard of all of them removes it.)
                out.originals.push(grab(&files));
                group_of.insert(src, out.originals.len() - 1);
            }
            Disposition::Kept(why) => {
                let paths = grab(&files).into_iter().map(|t| t.path).collect();
                out.kept.push(Kept { why, files: paths });
            }
            Disposition::Original => {}
            Disposition::Empty(n) => out.empty.extend(grab(&files).into_iter().map(|t| (t, n))),
            Disposition::Covered(by) => out.covered.extend(grab(&files).into_iter().map(|t| (t, by.clone()))),
            Disposition::Untouched => {}
        }
    }
    for (from, mut c) in salvaged {
        c.origin = group_of.get(&from).copied();
        if Some(from) == primary_idx && c.key.0 == 0 {
            c.key.0 = out.damaged_origin;
        }
        out.copies.push(c);
    }
    if out.buffer.is_none() && (!out.copies.is_empty() || !out.kept.is_empty()) {
        out.status = RecoveryStatus::StaleOrForeign;
    }
    // Every file of a usable header not in any group (planted / foreign) stays untouched:
    // its handle is dropped here.
    Some(out)
}

/// The id of a header-less journal file (its salt cannot be read): its name.
fn headerless_id(p: &Path) -> u64 {
    let n = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (ferrum_text::hash::hash128(n.as_bytes()) as u64) | 1
}

enum Disposition {
    /// Header-less damaged data whose intact records are offered as copies (they hold it).
    Original,
    Copy { text: String, why: CopyWhy, damaged: bool, when: u64, tail: u64, untitled: u32 },
    Kept(KeptWhy),
    Empty(Nothing),
    Covered(VerifiedSuccessor),
    /// Live elsewhere / held: nothing offered, nothing removed.
    Untouched,
}

fn is_damaged(r: &Recovery) -> bool {
    r.lost.as_ref().is_some_and(|l| !l.is_torn_tail())
}

/// Read completely with no loss but a torn tail after the last complete batch, and no
/// intact record after a loss: only then can "nothing to recover" be concluded.
pub(super) fn is_lossless(r: &Recovery) -> bool {
    !is_damaged(r) && r.report.lost_records == 0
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

/// A file that holds nothing at all: empty or zeros only, read completely without error.
pub(super) fn is_blank(f: &mut File, max_bytes: u64) -> bool {
    use std::io::Read;
    if f.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut buf = vec![0u8; 64 << 10];
    let mut r = journal_read(f);
    let mut seen = 0u64;
    loop {
        match r.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                if buf[..n].iter().any(|&b| b != 0) {
                    return false;
                }
                seen += n as u64;
                if seen >= max_bytes {
                    return false;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false, // never "empty" on a read error
        }
    }
}

/// The header of a journal file (read from its start), if it is readable.
pub(super) fn read_header(f: &mut File) -> Option<JournalHeader> {
    f.seek(SeekFrom::Start(0)).ok()?;
    JournalReader::new(std::io::BufReader::new(journal_read(f)), 1 << 20).header().cloned()
}

pub(super) fn read_salvage_from(f: &mut File, max_bytes: u64, after: u64) -> ferrum_text::oplog::Salvage {
    read_salvage(f, max_bytes, after)
}

fn read_salvage(f: &mut File, max_bytes: u64, after: u64) -> ferrum_text::oplog::Salvage {
    if f.seek(SeekFrom::Start(0)).is_err() {
        return ferrum_text::oplog::Salvage { incomplete: true, ..Default::default() };
    }
    ferrum_text::oplog::salvage(std::io::BufReader::new(journal_read(f)), max_bytes.min(SALVAGE_MAX), after)
}

/// [`salvage`](ferrum_text::oplog::salvage) reads at most this much of a damaged journal.
const SALVAGE_MAX: u64 = 256 << 20;

/// The copy offers of what a damaged journal's intact records after its first loss show:
/// the whole later version (if any) first, then the fragments after it.
fn salvage_offers(s: &mut SegFile, rec: &Recovery, max_bytes: u64, id: u64) -> Vec<CopyOffer> {
    let Some(loss) = rec.report.first_loss.as_ref() else { return Vec::new() };
    if rec.report.lost_records == 0 {
        return Vec::new();
    }
    let sv = read_salvage(&mut s.file, max_bytes, loss.offset);
    sv.offers()
        .into_iter()
        .map(|(text, whole)| CopyOffer {
            text,
            why: CopyWhy::Salvaged { records: rec.report.lost_records, whole },
            damaged: true,
            when_ms: s.mtime_ms,
            files: Vec::new(),
            tail_salt: 0,
            untitled: rec.header.as_ref().map_or(0, |h| h.untitled),
            origin: None,
            key: (id, if whole { COPY_WHOLE } else { COPY_FRAGMENTS }),
        })
        .collect()
}

/// Is the group a simple, consistent chain? (Header links only; close records are checked
/// while it is read.)
fn chain_is_simple(segs: &[SegFile], g: &[usize]) -> bool {
    if g.len() <= 1 {
        return true;
    }
    let hs: Vec<&JournalHeader> = g.iter().filter_map(|&i| segs[i].header.as_ref()).collect();
    if hs.len() != g.len() {
        return false;
    }
    let mut salts: Vec<u64> = hs.iter().map(|h| h.salt).collect();
    salts.sort_unstable();
    salts.dedup();
    if salts.len() != hs.len() {
        return false; // two journals with one salt
    }
    let mut roots = 0;
    for h in &hs {
        if hs.iter().filter(|x| x.predecessor == h.salt).count() > 1 {
            return false; // two successors
        }
        match hs.iter().find(|x| h.predecessor != 0 && x.salt == h.predecessor) {
            None => roots += 1,
            Some(p) => {
                if h.link == LinkKind::None {
                    return false;
                }
                // A rotation continues its own document's, own replica's earlier segment (an
                // adoption is a new session: another replica, segments from 0).
                if matches!(h.link, LinkKind::Rotation | LinkKind::Rebind) && (p.document != h.document || p.replica != h.replica || p.segment >= h.segment) {
                    return false;
                }
            }
        }
    }
    // Connected (one union-find group), n - 1 links, one root, at most one successor each:
    // a simple path (no cycle, no fork).
    roots == 1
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
    let mk = |rec: Recovery, read_idx: usize, inconsistent: bool| ChainResult { files: g.to_vec(), rec, tail_salt, when_ms, rebound_to: None, covered_by: None, read_idx, live: false, inconsistent };
    let mut fallback: Option<(usize, Recovery)> = None;
    let mut inconsistent = false;
    for (k, &i) in order.iter().enumerate().rev() {
        let link = segs[i].header.as_ref().map_or(LinkKind::None, |h| h.link);
        let Some(rec) = read(&mut segs[i].file, disk, max_bytes) else { continue };
        // A close record naming a successor in this directory must name the next journal.
        if let Some(next) = rec.successor()
            && salts.contains(&next.salt)
            && order.get(k + 1).map(|&j| salt_of(j)) != Some(next.salt)
        {
            inconsistent = true;
        }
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
        // when that successor is there, links back to this one and holds its text, it holds
        // this work; held by a live window, the chain is live.
        if Some(i) == order.last().copied()
            && rec.closed() == Some(CloseReason::Superseded)
            && rec.lost.is_none()
            && let Some(next) = rec.successor().cloned()
            && !all_salts.contains(&next.salt)
            && let Some(root) = dir.parent()
        {
            match successor_state(root, &next, salt_of(i), max_bytes) {
                SuccessorState::Intact(by) => {
                    let mut r = mk(rec, i, inconsistent);
                    r.covered_by = Some(by);
                    return Some(r);
                }
                SuccessorState::Live => {
                    let mut r = mk(rec, i, inconsistent);
                    r.live = true;
                    return Some(r);
                }
                SuccessorState::Broken => {}
            }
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
            let mut r = mk(rec, i, inconsistent);
            r.rebound_to = rebound_to;
            return Some(r);
        }
        if fallback.is_none() {
            fallback = Some((i, rec));
        }
    }
    fallback.map(|(i, rec)| mk(rec, i, inconsistent))
}

/// What a superseded journal's successor in another directory amounts to.
enum SuccessorState {
    /// It links back to the superseded journal, holds its whole text, and its own
    /// successors (if any) form a simple chain: it covers the superseded one.
    Intact(VerifiedSuccessor),
    /// A live window holds it (locked): the chain is live — nothing is offered or removed.
    Live,
    /// Missing, damaged, not linking back, part of a cycle: it covers nothing.
    Broken,
}

/// Follow at most this many successor hops across directories.
const MAX_SUCCESSOR_HOPS: usize = 64;

/// Is `name` (from a close record: hostile input) `<directory key>/<file>.fjl`?
fn successor_name_ok(name: &str) -> bool {
    let mut parts = name.split('/');
    let (Some(d), Some(f), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    let ok = |s: &str| !s.is_empty() && s != "." && s != ".." && !s.contains(['\\', ':', '\0']);
    ok(d) && ok(f) && f.ends_with(".fjl")
}

/// Classify a failed read of a successor (pure: unit-tested on every platform): a Windows
/// lock violation means another window holds it (live), anything else is damage.
pub fn read_failure_is_live(raw: Option<i32>, windows: bool) -> bool {
    const ERROR_LOCK_VIOLATION: i32 = 33;
    windows && raw == Some(ERROR_LOCK_VIOLATION)
}

/// Look at the successor `first` of the journal with salt `pred` (read link-free, never
/// kept locked), and at its own successors: see [`SuccessorState`].
fn successor_state(root: &Path, first: &ferrum_text::oplog::Successor, pred: u64, max_bytes: u64) -> SuccessorState {
    use std::io::Read;
    let mut visited = vec![pred];
    let (mut name, mut salt, mut pred) = (first.name.clone(), first.salt, pred);
    let mut covering = None;
    for hop in 0..MAX_SUCCESSOR_HOPS {
        if visited.contains(&salt) || !successor_name_ok(&name) {
            return SuccessorState::Broken; // a cycle / a name outside the journals root
        }
        visited.push(salt);
        let p = root.join(&name);
        let f = match ferrum_platform::private::open_private_read(&p) {
            Ok(f) => f,
            // A later hop gone: the one before it holds the work (complete up to its close).
            Err(_) if hop > 0 => break,
            Err(_) => return SuccessorState::Broken,
        };
        // A live window holds it: the chain is live.
        if f.try_lock_shared().is_err() {
            return SuccessorState::Live;
        }
        // Deleted (or replaced) between the open and the lock: like one that is not there.
        if !super::writer::still_named(&f, &p) {
            let _ = f.unlock();
            if hop > 0 {
                break;
            }
            return SuccessorState::Broken;
        }
        let mut probe = [0u8; 1];
        if let Err(e) = (&f).read(&mut probe) {
            let _ = f.unlock();
            return if read_failure_is_live(e.raw_os_error(), cfg!(windows)) { SuccessorState::Live } else { SuccessorState::Broken };
        }
        let rec = recover_with(std::io::BufReader::new(&f), None, RecoverOptions { max_bytes });
        let _ = f.unlock();
        let Some(h) = rec.header.as_ref() else { return SuccessorState::Broken };
        if h.salt != salt || h.predecessor != pred || !matches!(h.link, LinkKind::Rotation | LinkKind::Rebind) {
            return SuccessorState::Broken;
        }
        if hop == 0 {
            if !(rec.text.is_some() || matches!(rec.closed(), Some(CloseReason::Clean | CloseReason::Discarded))) {
                return SuccessorState::Broken;
            }
            covering = Some(p.clone());
        }
        match (rec.closed(), rec.successor()) {
            (Some(CloseReason::Superseded), Some(n)) if rec.lost.is_none() => {
                pred = salt;
                salt = n.salt;
                name = n.name.clone();
            }
            _ => break,
        }
        if hop + 1 == MAX_SUCCESSOR_HOPS {
            return SuccessorState::Broken;
        }
    }
    covering.map_or(SuccessorState::Broken, |p| SuccessorState::Intact(VerifiedSuccessor(p)))
}

fn read(f: &mut File, disk: Option<&[u8]>, max_bytes: u64) -> Option<Recovery> {
    f.seek(SeekFrom::Start(0)).ok()?;
    Some(recover_with(std::io::BufReader::with_capacity(256 << 10, journal_read(f)), disk, RecoverOptions { max_bytes }))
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

#[cfg(test)]
mod f6_tests {
    /// A journal opened by a scan, then deleted (or replaced) by the window
    /// that held it, then locked by the scan: the lock succeeds on a file the path no longer
    /// names — it is not recovery data of that folder. `segments` skips it.
    #[test]
    fn a_journal_deleted_between_open_and_lock_is_not_a_segment() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("0000000000000001-0000.fjl");
        std::fs::write(&p, b"old journal").unwrap();
        let f = ferrum_platform::private::open_private_read(&p).unwrap();
        assert!(crate::journal::writer::still_named(&f, &p), "the path names the opened file");
        // The owner deletes it and another journal takes the name.
        std::fs::remove_file(&p).unwrap();
        assert!(f.try_lock().is_ok(), "the lock on the deleted file succeeds");
        assert!(!crate::journal::writer::still_named(&f, &p), "deleted: no longer named");
        std::fs::write(&p, b"another journal").unwrap();
        assert!(!crate::journal::writer::still_named(&f, &p), "replaced: the path names another file");
    }
}
