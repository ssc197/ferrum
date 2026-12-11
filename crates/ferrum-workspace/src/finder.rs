//! Ctrl+P file finder: a streaming background index of all project files
//! (gitignore-aware) with `nucleo` fuzzy matching.
//!
//! Paths are stored relative to the root in one arena of raw bytes (the real
//! OS file-name bytes, so non-UTF-8 names keep a usable path) with `u32` end
//! offsets (no per-file allocation); display strings are built lossily.
//! Incremental fs events are kept in a small overlay (added files, removed
//! files, removed directories); a full re-walk replaces the index when the
//! overlay grows large.

use crate::watcher::{FsEvent, FsEventKind};
use crate::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ignore::{WalkBuilder, WalkState};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Max results retained per query (the cap for `results(limit)`).
const KEEP: usize = 500;
const OVERLAY_LIMIT: usize = 2000;
const MIN_RECOMPUTE: Duration = Duration::from_millis(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    /// Absolute path.
    pub path: PathBuf,
    /// Path relative to the project root, `/`-separated.
    pub rel_path: String,
    pub score: u32,
    /// Byte offsets into `rel_path` of matched characters (sorted, unique).
    pub match_indices: Vec<u32>,
}

#[derive(Default)]
struct Index {
    arena: Vec<u8>,
    ends: Vec<u32>,
    added: HashSet<Vec<u8>>,
    /// Individual indexed files hidden from the arena.
    removed: HashSet<Vec<u8>>,
    /// Removed *directories* (no trailing slash). A path is hidden when any of
    /// its ancestors is in here; lookup is O(path depth), independent of how
    /// many directories were removed.
    removed_dirs: HashSet<Vec<u8>>,
}

impl Index {
    fn push(&mut self, p: &[u8]) {
        self.arena.extend_from_slice(p);
        self.ends.push(self.arena.len() as u32);
    }
    fn len(&self) -> usize {
        self.ends.len()
    }
    fn get(&self, i: usize) -> &[u8] {
        let s = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        &self.arena[s..self.ends[i] as usize]
    }
    fn is_removed(&self, p: &[u8]) -> bool {
        if !self.removed.is_empty() && self.removed.contains(p) {
            return true;
        }
        !self.removed_dirs.is_empty()
            && p.iter().enumerate().any(|(i, &c)| c == b'/' && self.removed_dirs.contains(&p[..i]))
    }
    fn overlay_size(&self) -> usize {
        self.added.len() + self.removed.len() + self.removed_dirs.len()
    }
}

/// Of the `rels`, which are indexed files and which are directories that have
/// indexed files below them. One pass over the arena for the whole batch.
fn classify_in_index(idx: &Index, rels: &HashSet<Vec<u8>>) -> (HashSet<Vec<u8>>, HashSet<Vec<u8>>) {
    let (mut files, mut dirs) = (HashSet::new(), HashSet::new());
    if rels.is_empty() {
        return (files, dirs);
    }
    for i in 0..idx.len() {
        let p = idx.get(i);
        if rels.contains(p) {
            files.insert(p.to_vec());
        }
        for (j, &c) in p.iter().enumerate() {
            if c == b'/' && rels.contains(&p[..j]) && !dirs.contains(&p[..j]) {
                dirs.insert(p[..j].to_vec());
            }
        }
    }
    (files, dirs)
}

fn lossy(b: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(b)
}

fn bytes_to_path(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(b).into_owned())
    }
}

struct Results {
    query: String,
    matches: Vec<Match>,
}

struct Inner {
    root: PathBuf,
    index: RwLock<Index>,
    results: Mutex<Results>,
    latest_seq: AtomicU64,
    version: AtomicU64,
    walk_gen: AtomicU64,
    indexing: AtomicBool,
    shutdown: AtomicBool,
    waker: Waker,
}

enum MCmd {
    Query(String),
    IndexChanged,
    Stop,
}

enum UCmd {
    Reindex,
    Events(Vec<FsEvent>),
    Stop,
}

pub struct FileFinder {
    inner: Arc<Inner>,
    mtx: Sender<MCmd>,
    utx: Sender<UCmd>,
}

/// Relative path as raw bytes, `/`-separated. On unix these are the real
/// OS-string bytes (identity); elsewhere the lossy UTF-8 form.
fn rel_bytes(root: &Path, p: &Path) -> Option<Vec<u8>> {
    let rel = p.strip_prefix(root).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(rel.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        Some(rel.to_string_lossy().replace('\\', "/").into_bytes())
    }
}

fn walker(dir: &Path, max_depth: Option<usize>) -> WalkBuilder {
    let mut b = WalkBuilder::new(dir);
    b.hidden(false)
        .require_git(false)
        .max_depth(max_depth)
        .filter_entry(|e| e.file_name() != ".git" && crate::safe_read::ignore_entry_ok(e));
    crate::safe_read::guard_walk(&mut b, dir, dir);
    b
}

/// Files and folders of a tree as a bounded list (the chat's `@` list): the finder's own
/// ignore-aware walker (`.gitignore` files are read by the walker itself, Git is never run, so
/// a folder Git refuses lists as any other), one thread, at most `max` entries and until
/// `deadline`; `truncated` says the walk stopped early. Never follows links; `.git` is skipped.
pub struct Tree {
    pub files: Vec<PathBuf>,
    pub dirs: Vec<PathBuf>,
    pub truncated: bool,
}

pub fn list_tree(dir: &Path, max: usize, deadline: std::time::Instant, cancelled: &dyn Fn() -> bool) -> Tree {
    list_tree_progress(dir, max, deadline, cancelled, &mut |_| {})
}

/// Entries of the first batch `list_tree_progress` reports; each later report comes at four times
/// the entries of the one before (the copies cost the walk twice its size at most).
pub const FIRST_BATCH: usize = 1_000;

/// [`list_tree`] that also hands `progress` the entries so far (`truncated` set) at
/// [`FIRST_BATCH`] entries and then at every fourfold: a slow folder (a network share) shows
/// its first rows while the walk goes on.
pub fn list_tree_progress(dir: &Path, max: usize, deadline: std::time::Instant, cancelled: &dyn Fn() -> bool, progress: &mut dyn FnMut(&Tree)) -> Tree {
    let mut t = Tree { files: Vec::new(), dirs: Vec::new(), truncated: false };
    let mut next = FIRST_BATCH;
    for e in walker(dir, None).build() {
        if cancelled() {
            t.truncated = true;
            break;
        }
        if t.files.len() + t.dirs.len() >= next {
            next *= 4;
            t.truncated = true;
            progress(&t);
            t.truncated = false;
        }
        let Ok(e) = e else { continue };
        if e.depth() == 0 {
            continue;
        }
        if t.files.len() + t.dirs.len() >= max || std::time::Instant::now() >= deadline {
            t.truncated = true;
            break;
        }
        match e.file_type() {
            Some(ft) if ft.is_dir() => t.dirs.push(e.into_path()),
            Some(ft) if ft.is_file() => t.files.push(e.into_path()),
            _ => {}
        }
    }
    t
}

struct BatchSender {
    root: PathBuf,
    batch: Vec<Vec<u8>>,
    sink: Arc<dyn Fn(Vec<Vec<u8>>) + Send + Sync>,
}

impl BatchSender {
    fn flush(&mut self) {
        if !self.batch.is_empty() {
            (self.sink)(std::mem::take(&mut self.batch));
        }
    }
}
impl Drop for BatchSender {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Parallel walk; calls `sink` with batches of relative file paths. Stops early
/// when `cancelled()` is true.
fn run_walk(
    dir: &Path,
    root: &Path,
    max_depth: Option<usize>,
    sink: Arc<dyn Fn(Vec<Vec<u8>>) + Send + Sync>,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
) {
    let threads = std::thread::available_parallelism().map(|n| n.get().min(8)).unwrap_or(4);
    walker(dir, max_depth).threads(threads).build_parallel().run(|| {
        let mut bs = BatchSender { root: root.to_path_buf(), batch: Vec::with_capacity(512), sink: sink.clone() };
        let cancelled = cancelled.clone();
        Box::new(move |res| {
            if cancelled() {
                return WalkState::Quit;
            }
            if let Ok(e) = res
                && e.depth() > 0 && e.file_type().is_some_and(|t| !t.is_dir())
                    && let Some(r) = rel_bytes(&bs.root, e.path()) {
                        bs.batch.push(r);
                        if bs.batch.len() >= 512 {
                            bs.flush();
                        }
                    }
            WalkState::Continue
        })
    });
}

impl FileFinder {
    pub fn new(root: PathBuf, waker: Waker) -> FileFinder {
        let inner = Arc::new(Inner {
            root,
            index: RwLock::new(Index::default()),
            results: Mutex::new(Results { query: String::new(), matches: vec![] }),
            latest_seq: AtomicU64::new(0),
            version: AtomicU64::new(0),
            walk_gen: AtomicU64::new(0),
            indexing: AtomicBool::new(true),
            shutdown: AtomicBool::new(false),
            waker,
        });
        let (mtx, mrx) = unbounded();
        let (utx, urx) = unbounded();
        {
            let inner = inner.clone();
            let _ = std::thread::Builder::new()
                .name("ferrum-finder-match".into())
                .spawn(move || matcher_loop(inner, mrx));
        }
        {
            let (inner, mtx) = (inner.clone(), mtx.clone());
            let _ = std::thread::Builder::new()
                .name("ferrum-finder-index".into())
                .spawn(move || updater_loop(inner, urx, mtx));
        }
        let _ = utx.send(UCmd::Reindex);
        FileFinder { inner, mtx, utx }
    }

    /// Set the query; stale in-flight matching is abandoned.
    pub fn set_query(&self, q: &str) {
        self.inner.latest_seq.fetch_add(1, Ordering::SeqCst);
        let _ = self.mtx.send(MCmd::Query(q.to_string()));
    }

    /// Best matches for the most recent completed query (up to `limit`, max 500).
    pub fn results(&self, limit: usize) -> Vec<Match> {
        match self.inner.results.lock() {
            Ok(r) => r.matches.iter().take(limit).cloned().collect(),
            Err(_) => vec![],
        }
    }

    /// Like `results`, also returning the query these results were computed
    /// for (they lag `set_query` until the background match completes).
    pub fn results_with_query(&self, limit: usize) -> (String, Vec<Match>) {
        match self.inner.results.lock() {
            Ok(r) => (r.query.clone(), r.matches.iter().take(limit).cloned().collect()),
            Err(_) => (String::new(), vec![]),
        }
    }

    /// Increases whenever `results` may have changed.
    pub fn results_version(&self) -> u64 {
        self.inner.version.load(Ordering::SeqCst)
    }

    pub fn is_indexing(&self) -> bool {
        self.inner.indexing.load(Ordering::SeqCst)
    }

    /// Number of files currently indexed (including incremental additions).
    pub fn file_count(&self) -> usize {
        self.inner
            .index
            .read()
            .map(|i| i.len().saturating_sub(i.removed.len()) + i.added.len())
            .unwrap_or(0)
    }

    /// Approximate heap bytes used by the path index.
    pub fn index_bytes(&self) -> usize {
        self.inner
            .index
            .read()
            .map(|i| i.arena.capacity() + i.ends.capacity() * 4)
            .unwrap_or(0)
    }

    /// Feed watcher events; the index is updated incrementally in the background.
    pub fn apply_events(&self, events: &[FsEvent]) {
        let rel: Vec<FsEvent> = events
            .iter()
            .filter(|e| e.kind != FsEventKind::Modified && e.path.starts_with(&self.inner.root))
            .cloned()
            .collect();
        if !rel.is_empty() {
            let _ = self.utx.send(UCmd::Events(rel));
        }
    }

    /// Force a full re-index (results keep showing the old index until done).
    pub fn refresh(&self) {
        let _ = self.utx.send(UCmd::Reindex);
    }
}

impl Drop for FileFinder {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.inner.walk_gen.fetch_add(1, Ordering::SeqCst);
        let _ = self.mtx.send(MCmd::Stop);
        let _ = self.utx.send(UCmd::Stop);
    }
}

fn updater_loop(inner: Arc<Inner>, rx: Receiver<UCmd>, mtx: Sender<MCmd>) {
    let mut first = true;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            UCmd::Stop => return,
            UCmd::Reindex => {
                // Coalesce queued reindex requests.
                while let Ok(c) = rx.try_recv() {
                    if matches!(c, UCmd::Stop) {
                        return;
                    }
                }
                let gen_ = inner.walk_gen.fetch_add(1, Ordering::SeqCst) + 1;
                inner.indexing.store(true, Ordering::SeqCst);
                let cancelled: Arc<dyn Fn() -> bool + Send + Sync> = {
                    let inner = inner.clone();
                    Arc::new(move || inner.walk_gen.load(Ordering::SeqCst) != gen_)
                };
                if first {
                    // Initial walk streams straight into the live index.
                    first = false;
                    let (i2, m2) = (inner.clone(), mtx.clone());
                    let sink: Arc<dyn Fn(Vec<Vec<u8>>) + Send + Sync> = Arc::new(move |batch| {
                        if let Ok(mut idx) = i2.index.write() {
                            for p in &batch {
                                idx.push(p);
                            }
                        }
                        let _ = m2.send(MCmd::IndexChanged);
                    });
                    run_walk(&inner.root, &inner.root, None, sink, cancelled);
                } else {
                    rebuild(&inner, cancelled);
                }
                inner.indexing.store(false, Ordering::SeqCst);
                let _ = mtx.send(MCmd::IndexChanged);
            }
            UCmd::Events(mut evs) => {
                let mut reindex = false;
                while let Ok(c) = rx.try_recv() {
                    match c {
                        UCmd::Events(mut more) => evs.append(&mut more),
                        UCmd::Stop => return,
                        UCmd::Reindex => reindex = true,
                    }
                }
                process_events(&inner, &evs);
                let big = inner.index.read().map(|i| i.overlay_size() > OVERLAY_LIMIT).unwrap_or(false);
                let _ = mtx.send(MCmd::IndexChanged);
                if big || reindex {
                    let inner2 = inner.clone();
                    rebuild(&inner, Arc::new(move || inner2.shutdown.load(Ordering::SeqCst)));
                    let _ = mtx.send(MCmd::IndexChanged);
                }
            }
        }
    }
}

/// Walk into a fresh index and swap it in (results stay valid meanwhile).
fn rebuild(inner: &Arc<Inner>, cancelled: Arc<dyn Fn() -> bool + Send + Sync>) {
    let fresh = Arc::new(Mutex::new(Index::default()));
    let f2 = fresh.clone();
    let sink: Arc<dyn Fn(Vec<Vec<u8>>) + Send + Sync> = Arc::new(move |batch| {
        if let Ok(mut idx) = f2.lock() {
            for p in &batch {
                idx.push(p);
            }
        }
    });
    run_walk(&inner.root, &inner.root, None, sink, cancelled.clone());
    if !cancelled()
        && let (Ok(mut live), Ok(mut new)) = (inner.index.write(), fresh.lock()) {
            *live = std::mem::take(&mut *new);
        }
}

fn process_events(inner: &Arc<Inner>, evs: &[FsEvent]) {
    let rel_of = |ev: &FsEvent| -> Option<Vec<u8>> {
        let rel = rel_bytes(&inner.root, &ev.path)?;
        (!(rel.is_empty() || rel == b".git" || rel.starts_with(b".git/"))).then_some(rel)
    };
    // A removed path no longer exists, so whether it was a file or a directory
    // is decided from the index: one pass for the whole batch.
    let removed_rels: HashSet<Vec<u8>> =
        evs.iter().filter(|e| e.kind == FsEventKind::Removed).filter_map(rel_of).collect();
    let (removed_files, removed_dirs): (HashSet<Vec<u8>>, HashSet<Vec<u8>>) = match inner.index.read() {
        Ok(idx) => classify_in_index(&idx, &removed_rels),
        Err(_) => return,
    };
    for ev in evs {
        let Some(rel) = rel_of(ev) else { continue };
        match ev.kind {
            FsEventKind::Removed => {
                if let Ok(mut idx) = inner.index.write() {
                    idx.added.remove(&rel);
                    let mut pre = rel.clone();
                    pre.push(b'/');
                    idx.added.retain(|p| !p.starts_with(&pre));
                    // Only paths that actually hide arena entries count; a
                    // directory is one prefix entry (not one per file).
                    if removed_dirs.contains(&rel) {
                        idx.removed_dirs.insert(rel.clone());
                    }
                    if removed_files.contains(&rel) {
                        idx.removed.insert(rel);
                    }
                }
            }
            FsEventKind::Created | FsEventKind::Renamed => {
                // Ask the ignore-aware walker whether (and what) to add.
                let Some(parent) = ev.path.parent() else { continue };
                let target = ev.path.clone();
                let mut found_is_dir = None;
                for e in walker(parent, Some(1)).build().flatten() {
                    if e.path() == target {
                        found_is_dir = Some(e.file_type().is_some_and(|t| t.is_dir()));
                    }
                }
                let mut to_add: Vec<Vec<u8>> = vec![];
                match found_is_dir {
                    Some(false) => to_add.push(rel.clone()),
                    Some(true) => {
                        let sink = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
                        let s2 = sink.clone();
                        run_walk(
                            &ev.path,
                            &inner.root,
                            None,
                            Arc::new(move |b| {
                                if let Ok(mut v) = s2.lock() {
                                    v.extend(b);
                                }
                            }),
                            Arc::new(|| false),
                        );
                        if let Ok(mut v) = sink.lock() {
                            to_add.append(&mut v);
                        }
                    }
                    None => {}
                }
                if let Ok(mut idx) = inner.index.write() {
                    for p in to_add {
                        // Hide any stale arena copy; the overlay copy is authoritative.
                        idx.removed.insert(p.clone());
                        idx.added.insert(p);
                    }
                }
            }
            FsEventKind::Modified => {}
        }
    }
}

/// Map nucleo match indices to byte offsets in `s`. The haystack is always
/// handed to nucleo as one `char` per Unicode scalar (see [`haystack`]), so an
/// index is a char index for non-ASCII text and a byte index for ASCII.
fn byte_offsets(s: &str, char_idx: &[u32]) -> Vec<u32> {
    if s.is_ascii() {
        return char_idx.to_vec();
    }
    let offs: Vec<u32> = s.char_indices().map(|(b, _)| b as u32).collect();
    char_idx.iter().filter_map(|&c| offs.get(c as usize).copied()).collect()
}

/// Build the nucleo haystack. `Utf32Str::new` collapses grapheme clusters to
/// their first char (and may reinterpret the string as bytes), which makes the
/// reported indices unmappable for names with combining marks; one char per
/// scalar keeps indices equal to `char_indices` positions.
fn haystack<'a>(s: &'a str, buf: &'a mut Vec<char>) -> Utf32Str<'a> {
    if s.is_ascii() {
        Utf32Str::Ascii(s.as_bytes())
    } else {
        buf.clear();
        buf.extend(s.chars());
        Utf32Str::Unicode(buf)
    }
}

fn matcher_loop(inner: Arc<Inner>, rx: Receiver<MCmd>) {
    let mut query = String::new();
    let mut last = Instant::now() - MIN_RECOMPUTE;
    let mut matcher = Matcher::new(Config::DEFAULT.match_paths());
    loop {
        let Ok(first) = rx.recv() else { return };
        let mut query_changed = false;
        // Returns false on Stop.
        fn apply(c: MCmd, query: &mut String, changed: &mut bool) -> bool {
            match c {
                MCmd::Stop => return false,
                MCmd::Query(q) => {
                    *query = q;
                    *changed = true;
                }
                MCmd::IndexChanged => {}
            }
            true
        }
        if !apply(first, &mut query, &mut query_changed) {
            return;
        }
        loop {
            match rx.try_recv() {
                Ok(c) => {
                    if !apply(c, &mut query, &mut query_changed) {
                        return;
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(_) => return,
            }
        }
        if !query_changed {
            // Throttle index-driven recomputation while indexing streams in.
            let deadline = last + MIN_RECOMPUTE;
            loop {
                let now = Instant::now();
                if now >= deadline || query_changed {
                    break;
                }
                match rx.recv_timeout(deadline - now) {
                    Ok(c) => {
                        if !apply(c, &mut query, &mut query_changed) {
                            return;
                        }
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => break,
                    Err(_) => return,
                }
            }
        }
        if inner.shutdown.load(Ordering::SeqCst) {
            return;
        }
        recompute(&inner, &query, &mut matcher);
        last = Instant::now();
    }
}

enum Src {
    Arena(usize),
    Overlay(usize),
}

fn recompute(inner: &Inner, query: &str, matcher: &mut Matcher) {
    let seq = inner.latest_seq.load(Ordering::SeqCst);
    let stale = || inner.latest_seq.load(Ordering::SeqCst) != seq || inner.shutdown.load(Ordering::SeqCst);
    let Ok(idx) = inner.index.read() else { return };
    let overlay: Vec<&Vec<u8>> = idx.added.iter().collect();
    let idx_ref: &Index = &idx;
    fn path_at<'a>(idx: &'a Index, overlay: &[&'a Vec<u8>], s: &Src) -> &'a [u8] {
        match s {
            Src::Arena(i) => idx.get(*i),
            Src::Overlay(i) => overlay[*i].as_slice(),
        }
    }
    let q = query.trim();
    let mut cands: Vec<(u32, Src)> = Vec::new();
    let mut buf = Vec::new();
    let mut buf2 = Vec::new();
    let pattern = Pattern::parse(q, CaseMatching::Smart, Normalization::Smart);
    let empty = q.is_empty();

    let mut score_of = |pb: &[u8], matcher: &mut Matcher| -> Option<u32> {
        if empty {
            return Some(0);
        }
        let p = lossy(pb);
        let s = pattern.score(haystack(&p, &mut buf), matcher)?;
        let name = p.rsplit('/').next().unwrap_or(&p);
        let bonus = pattern.score(haystack(name, &mut buf2), matcher).unwrap_or(0);
        Some(s + bonus)
    };
    let trim = |c: &mut Vec<(u32, Src)>| {
        c.sort_by(|a, b| {
            let (pa, pb) = (path_at(idx_ref, &overlay, &a.1), path_at(idx_ref, &overlay, &b.1));
            b.0.cmp(&a.0).then_with(|| pa.len().cmp(&pb.len())).then_with(|| pa.cmp(pb))
        });
        c.truncate(KEEP);
    };
    let n = idx.len();
    for i in 0..n {
        if i % 2048 == 0 && stale() {
            return;
        }
        if empty && cands.len() >= KEEP {
            break;
        }
        let p = idx.get(i);
        if idx.is_removed(p) {
            continue;
        }
        if let Some(s) = score_of(p, matcher) {
            cands.push((s, Src::Arena(i)));
            if cands.len() >= KEEP * 8 {
                trim(&mut cands);
            }
        }
    }
    for (i, p) in overlay.iter().enumerate() {
        if let Some(s) = score_of(p, matcher) {
            cands.push((s, Src::Overlay(i)));
        }
    }
    trim(&mut cands);
    if stale() {
        return;
    }
    let mut out = Vec::with_capacity(cands.len());
    let mut ibuf = Vec::new();
    let mut idxs: Vec<u32> = Vec::new();
    for (score, src) in &cands {
        let pb = path_at(idx_ref, &overlay, src);
        let p = lossy(pb);
        let mut mi = Vec::new();
        if !empty {
            idxs.clear();
            let _ = pattern.indices(haystack(&p, &mut ibuf), matcher, &mut idxs);
            idxs.sort_unstable();
            idxs.dedup();
            mi = byte_offsets(&p, &idxs);
        }
        out.push(Match { path: inner.root.join(bytes_to_path(pb)), rel_path: p.into_owned(), score: *score, match_indices: mi });
    }
    drop(overlay);
    if let Ok(mut r) = inner.results.lock() {
        r.query = query.to_string();
        r.matches = out;
    }
    inner.version.fetch_add(1, Ordering::SeqCst);
    (inner.waker)();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::fs;

    fn project() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::write(r.join(".gitignore"), "target/\n*.log\n").unwrap();
        for f in [
            "src/main.rs",
            "src/domain/model.rs",
            "src/lib.rs",
            "README.md",
            "docs/main_notes.md",
            "target/debug/main.o",
            "debug.log",
            ".github/workflows/ci.yml",
            ".git/config",
        ] {
            let p = r.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "").unwrap();
        }
        (d, r)
    }

    fn find(f: &FileFinder, q: &str, want: impl Fn(&[Match]) -> bool) -> Vec<Match> {
        f.set_query(q);
        let mut last = vec![];
        assert!(
            wait_until(5, || {
                let (rq, m) = f.results_with_query(50);
                last = m;
                rq == q && want(&last)
            }),
            "query {q:?} got {:?}",
            last.iter().map(|m| &m.rel_path).collect::<Vec<_>>()
        );
        last
    }

    #[test]
    fn indexes_honoring_gitignore_and_ranks() {
        let (_d, r) = project();
        let f = FileFinder::new(r.clone(), noop_waker());
        assert!(wait_until(5, || !f.is_indexing() && f.file_count() == 7));
        let all = find(&f, "", |m| m.len() == 7);
        let names: Vec<_> = all.iter().map(|m| m.rel_path.as_str()).collect();
        assert!(!names.iter().any(|n| n.starts_with("target/") || n.ends_with(".log") || n.starts_with(".git/")));
        assert!(names.contains(&".github/workflows/ci.yml"));

        let m = find(&f, "main", |m| m.len() >= 2);
        assert_eq!(m[0].rel_path, "src/main.rs");
        assert_eq!(m[0].path, r.join("src/main.rs"));
        assert!(m.iter().any(|x| x.rel_path == "docs/main_notes.md"));
        assert_eq!(m[0].match_indices, vec![4, 5, 6, 7]);

        let m = find(&f, "model", |m| !m.is_empty());
        assert_eq!(m[0].rel_path, "src/domain/model.rs");
        let m = find(&f, "zzzzqq", |m| m.is_empty());
        assert!(m.is_empty());
    }

    #[test]
    fn incremental_events() {
        let (_d, r) = project();
        let f = FileFinder::new(r.clone(), noop_waker());
        assert!(wait_until(5, || !f.is_indexing() && f.file_count() == 7));
        fs::write(r.join("src/newfile.rs"), "").unwrap();
        fs::write(r.join("ignored.log"), "").unwrap();
        f.apply_events(&[
            FsEvent { path: r.join("src/newfile.rs"), kind: FsEventKind::Created },
            FsEvent { path: r.join("ignored.log"), kind: FsEventKind::Created },
        ]);
        find(&f, "newfile", |m| m.len() == 1);
        find(&f, "ignored", |m| m.is_empty());
        fs::remove_file(r.join("src/lib.rs")).unwrap();
        f.apply_events(&[FsEvent { path: r.join("src/lib.rs"), kind: FsEventKind::Removed }]);
        find(&f, "lib.rs", |m| m.is_empty());
        // Removing a directory hides everything below it.
        fs::remove_dir_all(r.join("src/domain")).unwrap();
        f.apply_events(&[FsEvent { path: r.join("src/domain"), kind: FsEventKind::Removed }]);
        find(&f, "model", |m| m.is_empty());
        f.refresh();
        assert!(wait_until(5, || !f.is_indexing()));
        find(&f, "newfile", |m| m.len() == 1);
    }

    #[test]
    fn streaming_and_memory() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        for i in 0..40 {
            let dir = r.join(format!("pkg{i}/src/module"));
            fs::create_dir_all(&dir).unwrap();
            for j in 0..50 {
                fs::write(dir.join(format!("file_{j}.rs")), "").unwrap();
            }
        }
        let f = FileFinder::new(r, noop_waker());
        assert!(wait_until(10, || f.file_count() == 2000));
        let m = find(&f, "pkg7 file_42", |m| !m.is_empty());
        assert!(m[0].rel_path.starts_with("pkg7/"));
        // ~40 bytes/path + 4 bytes offset; far below one PathBuf per file.
        assert!(f.index_bytes() < 2000 * 100);
    }

    /// Manual smoke test: `FERRUM_BIG_DIR=/some/tree cargo test big_tree -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn big_tree_smoke() {
        let Some(dir) = std::env::var_os("FERRUM_BIG_DIR") else { return };
        let t = Instant::now();
        let f = FileFinder::new(PathBuf::from(dir), noop_waker());
        assert!(wait_until(120, || !f.is_indexing()));
        println!("indexed {} files in {:?}, {} bytes", f.file_count(), t.elapsed(), f.index_bytes());
        let t = Instant::now();
        f.set_query("mainrs");
        wait_until(30, || f.results_with_query(1).0 == "mainrs");
        println!("query in {:?}", t.elapsed());
    }

    #[test]
    fn highlight_indices_with_non_ascii_names() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        for n in ["cafe\u{301}main.rs", "\u{e9}\u{e9}main.rs", "\u{65e5}\u{672c}\u{8a9e}_main.rs"] {
            fs::write(r.join(n), "").unwrap();
        }
        let f = FileFinder::new(r, noop_waker());
        assert!(wait_until(5, || !f.is_indexing() && f.file_count() == 3));
        let m = find(&f, "main", |m| m.len() == 3);
        for x in &m {
            let hl: String = x.match_indices.iter().map(|&i| x.rel_path[i as usize..].chars().next().unwrap()).collect();
            assert_eq!(hl, "main", "{:?} indices {:?}", x.rel_path, x.match_indices);
            assert!(x.match_indices.iter().all(|&i| x.rel_path.is_char_boundary(i as usize)));
        }
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "APFS refuses file names that are not UTF-8 (EILSEQ)")]
    fn non_utf8_names_keep_real_paths() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let b1 = r.join(std::ffi::OsStr::from_bytes(b"bad\xffname.txt"));
        let b2 = r.join(std::ffi::OsStr::from_bytes(b"bad\xfename.txt"));
        fs::write(&b1, "").unwrap();
        fs::write(&b2, "").unwrap();
        let f = FileFinder::new(r.clone(), noop_waker());
        assert!(wait_until(5, || !f.is_indexing() && f.file_count() == 2));
        let m = find(&f, "badname", |m| m.len() == 2);
        let paths: HashSet<_> = m.iter().map(|x| x.path.clone()).collect();
        assert_eq!(paths, HashSet::from([b1.clone(), b2.clone()]));
        assert!(m.iter().all(|x| x.path.exists()));
        // Incremental removal of one of them hides exactly that one.
        fs::remove_file(&b1).unwrap();
        f.apply_events(&[FsEvent { path: b1.clone(), kind: FsEventKind::Removed }]);
        let m = find(&f, "badname", |m| m.len() == 1);
        assert_eq!(m[0].path, b2);
    }

    #[test]
    fn removed_directories_are_prefix_entries_and_count_toward_overlay() {
        let mut idx = Index::default();
        for i in 0..20_000 {
            idx.push(format!("d{i}/sub/file.rs").as_bytes());
        }
        let rels: HashSet<Vec<u8>> = (0..5000).map(|i| format!("d{i}").into_bytes()).chain([b"d19999/sub/file.rs".to_vec()]).collect();
        let (files, dirs) = classify_in_index(&idx, &rels);
        assert_eq!((files.len(), dirs.len()), (1, 5000));
        idx.removed_dirs = dirs;
        idx.removed = files;
        assert_eq!(idx.overlay_size(), 5001);
        assert!(idx.is_removed(b"d42/sub/file.rs") && idx.is_removed(b"d19999/sub/file.rs"));
        assert!(!idx.is_removed(b"d5000/sub/file.rs") && idx.is_removed(b"d4/x"));
        assert!(!idx.is_removed(b"d4x/sub/file.rs"));
        // Lookup cost is independent of the number of removed directories.
        // Measured against the cost of merely formatting the probe paths (same process, same
        // load): a lookup that scanned the removed directories would cost thousands of times
        // more per probe, not a small multiple.
        let probes = || (0..20_000).filter(|&i| format!("d{i}/sub/file.rs").len() > 3).count();
        let lookups = || (0..20_000).filter(|&i| idx.is_removed(format!("d{i}/sub/file.rs").as_bytes())).count();
        assert_eq!(lookups(), 5001);
        let best = |f: &dyn Fn() -> usize| (0..5).map(|_| { let t = Instant::now(); f(); t.elapsed() }).min().unwrap();
        let (base, with) = (best(&probes), best(&lookups));
        assert!(with <= base * 25 + Duration::from_millis(5), "lookup {with:?} vs probe-only {base:?}");
    }

    #[test]
    fn many_removed_directories_trigger_reindex() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let n = OVERLAY_LIMIT + 50;
        for i in 0..n {
            fs::create_dir(r.join(format!("d{i}"))).unwrap();
            fs::write(r.join(format!("d{i}/f.txt")), "").unwrap();
        }
        let f = FileFinder::new(r.clone(), noop_waker());
        assert!(wait_until(10, || !f.is_indexing() && f.file_count() == n));
        let evs: Vec<FsEvent> = (0..n)
            .map(|i| {
                fs::remove_dir_all(r.join(format!("d{i}"))).unwrap();
                FsEvent { path: r.join(format!("d{i}")), kind: FsEventKind::Removed }
            })
            .collect();
        f.apply_events(&evs);
        // Overlay exceeded the limit -> full re-walk swaps in a clean index.
        assert!(wait_until(10, || {
            f.inner.index.read().map(|i| i.overlay_size() == 0 && i.len() == 0).unwrap_or(false)
        }));
        assert_eq!(f.file_count(), 0);
    }

    /// A walk reports its first rows early (at [`FIRST_BATCH`] entries, then at every fourfold) and
    /// stops at once when cancelled: a slow folder shows rows while it is still listed, and a closed
    /// popup stops its walk.
    #[test]
    fn list_tree_progress_reports_early_batches_and_stops_when_cancelled() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        for i in 0..(FIRST_BATCH * 4 + 300) {
            fs::write(r.join(format!("f{i:05}.txt")), "").unwrap();
        }
        let far = Instant::now() + Duration::from_secs(60);
        let mut seen = Vec::new();
        let whole = list_tree_progress(&r, 1_000_000, far, &|| false, &mut |t| seen.push((t.files.len() + t.dirs.len(), t.truncated)));
        assert_eq!(whole.files.len(), FIRST_BATCH * 4 + 300);
        assert!(!whole.truncated);
        assert_eq!(seen.len(), 2, "at 1 000 and at 4 000 entries: {seen:?}");
        assert!(seen.iter().all(|(n, partial)| *partial && *n >= FIRST_BATCH), "{seen:?}");
        assert!(seen[0].0 < seen[1].0);
        // cancelled after the first batch: the walk stops there, marked cut
        let calls = std::cell::Cell::new(0);
        let cut = list_tree_progress(
            &r,
            1_000_000,
            far,
            &|| {
            calls.set(calls.get() + 1);
            calls.get() > FIRST_BATCH + 10
        }, &mut |_| {});
        assert!(cut.truncated && cut.files.len() < FIRST_BATCH * 2, "{}", cut.files.len());
    }
}
