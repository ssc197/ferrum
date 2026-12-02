//! Bounded disk usage of worktrees and deletion of their build caches that refuses links.
//!
//! Sizing never follows a symlink, never leaves the file system of the folder it measures
//! (Unix `st_dev`), counts a hard-linked file once per [`Budget`], and stops at the budget's
//! entry and time limits, marking the result partial. Blocking: run on a worker.
//!
//! Deletion ([`delete_dir_inside`]) checks every path component for links before deleting,
//! but is not race-free: between its last check and `std::fs::remove_dir_all`, a parent folder
//! of a nested `rel` (`web` in `web/node_modules`) swapped for a symlink would be followed.
//! Closing that window needs `openat` / `unlinkat` relative to an opened root.

use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Limits of one sizing request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_entries: u64,
    pub max_time: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { max_entries: 4_000_000, max_time: Duration::from_secs(120) }
    }
}

/// Most `(dev, ino)` pairs of hard-linked files remembered per budget.
const SEEN_LIMIT: usize = 1_000_000;
/// Cancellation and the deadline are checked once per this many entries.
const CHECK_EVERY: u64 = 1024;

/// What is left of one request's [`Limits`]; shared by every measurement of the request, so
/// a file hard-linked into two worktrees counts once.
#[derive(Debug)]
pub struct Budget {
    entries_left: u64,
    deadline: Instant,
    timed_out: bool,
    seen: HashSet<(u64, u64)>,
}

impl Budget {
    pub fn new(l: Limits) -> Budget {
        Budget { entries_left: l.max_entries, deadline: Instant::now() + l.max_time, timed_out: false, seen: HashSet::new() }
    }

    pub fn exhausted(&self) -> bool {
        self.entries_left == 0 || self.timed_out || Instant::now() >= self.deadline
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheSize {
    pub rel: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sizes {
    /// Everything outside the caches.
    pub code: u64,
    /// In the order of the `caches` argument of [`measure`].
    pub caches: Vec<CacheSize>,
    /// The walk was cut short (budget, cancellation, unreadable folders, too many hard links
    /// to remember): the numbers are lower bounds.
    pub partial: bool,
    /// Newest modification time (ms since the epoch) of a file outside the caches.
    pub newest_ms: Option<u64>,
}

impl Sizes {
    pub fn cache_total(&self) -> u64 {
        self.caches.iter().map(|c| c.bytes).sum()
    }

    pub fn total(&self) -> u64 {
        self.code + self.cache_total()
    }
}

#[cfg(unix)]
fn dev_ino(md: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((md.dev(), md.ino()))
}

#[cfg(not(unix))]
fn dev_ino(_md: &Metadata) -> Option<(u64, u64)> {
    None
}

/// The device of `md`; `None` where there is no such notion (Windows: never crosses).
fn dev(md: &Metadata) -> Option<u64> {
    dev_ino(md).map(|(d, _)| d)
}

/// A non-directory that has other names (Unix `st_nlink > 1`).
#[cfg(unix)]
fn hard_linked(md: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    md.nlink() > 1
}

#[cfg(not(unix))]
fn hard_linked(_md: &Metadata) -> bool {
    false
}

/// Bytes on disk (Unix: allocated blocks; elsewhere the length).
#[cfg(unix)]
fn bytes_of(md: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    md.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn bytes_of(md: &Metadata) -> u64 {
    md.len()
}

fn mtime_ms(md: &Metadata) -> Option<u64> {
    md.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_millis() as u64)
}

/// `rel` ('/'-separated) as plain path components, or `None` when it is empty, absolute,
/// has an empty, `.` or `..` component, a backslash, a NUL, or anything else that is not
/// a plain name.
fn plain_components(rel: &str) -> Option<Vec<&str>> {
    if rel.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    for p in &parts {
        if p.is_empty() || *p == "." || *p == ".." || p.contains('\\') || p.contains('\0') {
            return None;
        }
        let mut c = Path::new(p).components();
        if !matches!((c.next(), c.next()), (Some(Component::Normal(n)), None) if n == std::ffi::OsStr::new(p)) {
            return None;
        }
    }
    Some(parts)
}

/// What one walk found besides the sizes.
struct Walk {
    sizes: Sizes,
    /// A folder on another file system was seen (and neither counted nor entered).
    other_device: bool,
}

/// Walk `root` without following links and without leaving root's device; `caches` are relative dirs ('/');
/// `skip` are absolute dirs not counted (other worktrees). `newest_ms`: newest mtime of a file outside caches.
pub fn measure(root: &Path, caches: &[String], skip: &[PathBuf], budget: &mut Budget, cancel: &AtomicBool) -> Sizes {
    walk(root, caches, skip, budget, cancel).sizes
}

fn walk(root: &Path, caches: &[String], skip: &[PathBuf], budget: &mut Budget, cancel: &AtomicBool) -> Walk {
    let mut sizes =
        Sizes { caches: caches.iter().map(|r| CacheSize { rel: r.clone(), bytes: 0 }).collect(), ..Sizes::default() };
    let mut other_device = false;
    // A symlinked or unreadable root is not walked at all.
    let root_md = match std::fs::symlink_metadata(root) {
        Ok(md) if md.is_dir() => md,
        _ => {
            sizes.partial = true;
            return Walk { sizes, other_device };
        }
    };
    let root_dev = dev(&root_md);
    let cache_at: HashMap<PathBuf, usize> = caches
        .iter()
        .enumerate()
        .filter_map(|(i, r)| plain_components(r).map(|p| (p.iter().collect::<PathBuf>(), i)))
        .collect();
    // Skipped folders as paths relative to root (compared after canonicalisation).
    let croot = ferrum_platform::paths::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let skip_rel: HashSet<PathBuf> = skip
        .iter()
        .filter_map(|s| {
            let cs = ferrum_platform::paths::canonicalize(s).unwrap_or_else(|_| s.clone());
            ferrum_platform::paths::strip_prefix(&cs, &croot)
        })
        .collect();
    if skip_rel.contains(Path::new("")) {
        return Walk { sizes, other_device };
    }

    if Instant::now() >= budget.deadline {
        budget.timed_out = true;
    }
    if cancel.load(Ordering::Relaxed) || budget.timed_out || budget.entries_left == 0 {
        sizes.partial = true;
        return Walk { sizes, other_device };
    }
    let mut seen_entries: u64 = 0;
    // (absolute dir, its path relative to root, the cache it belongs to)
    let mut stack: Vec<(PathBuf, PathBuf, Option<usize>)> = vec![(root.to_path_buf(), PathBuf::new(), None)];
    'walk: while let Some((dir, rel_dir, cache)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            sizes.partial = true;
            continue;
        };
        for entry in rd {
            seen_entries += 1;
            if seen_entries.is_multiple_of(CHECK_EVERY) {
                if cancel.load(Ordering::Relaxed) {
                    sizes.partial = true;
                    break 'walk;
                }
                if Instant::now() >= budget.deadline {
                    budget.timed_out = true;
                }
            }
            if budget.entries_left == 0 || budget.timed_out {
                sizes.partial = true;
                break 'walk;
            }
            budget.entries_left -= 1;
            let Ok(entry) = entry else {
                sizes.partial = true;
                continue;
            };
            let path = entry.path();
            let rel = rel_dir.join(entry.file_name());
            if skip_rel.contains(&rel) {
                continue;
            }
            // Never `metadata`: a link is counted as itself and never followed.
            let Ok(md) = std::fs::symlink_metadata(&path) else {
                sizes.partial = true;
                continue;
            };
            if md.is_dir() {
                if dev(&md) != root_dev {
                    other_device = true;
                    continue;
                }
                let c = cache.or_else(|| cache_at.get(&rel).copied());
                stack.push((path, rel, c));
                continue;
            }
            if hard_linked(&md)
                && let Some(key) = dev_ino(&md)
            {
                if budget.seen.contains(&key) {
                    continue;
                }
                if budget.seen.len() < SEEN_LIMIT {
                    budget.seen.insert(key);
                } else {
                    // Cannot remember it: it may be counted twice.
                    sizes.partial = true;
                }
            }
            let n = bytes_of(&md);
            match cache {
                Some(i) => sizes.caches[i].bytes += n,
                None => {
                    sizes.code += n;
                    if md.is_file()
                        && let Some(t) = mtime_ms(&md)
                    {
                        sizes.newest_ms = Some(sizes.newest_ms.map_or(t, |o| o.max(t)));
                    }
                }
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        sizes.partial = true;
    }
    Walk { sizes, other_device }
}

fn link_err(rel: &str) -> String {
    format!("'{rel}' is a link, left alone")
}

fn outside_err(rel: &str) -> String {
    format!("'{rel}' is outside the worktree")
}

fn not_folder_err(rel: &str) -> String {
    format!("'{rel}' is not a folder")
}

/// lstat `root` and every component of `parts` below it: each must be a real directory (not a
/// link) on root's device. Returns the metadata of the last one.
fn real_dirs(root: &Path, parts: &[&str], rel: &str) -> Result<Metadata, String> {
    let check = |md: std::io::Result<Metadata>| -> Result<Metadata, String> {
        let md = md.map_err(|_| not_folder_err(rel))?;
        if md.file_type().is_symlink() {
            return Err(link_err(rel));
        }
        if !md.is_dir() {
            return Err(not_folder_err(rel));
        }
        Ok(md)
    };
    let root_md = check(std::fs::symlink_metadata(root))?;
    let mut cur = root.to_path_buf();
    let mut last = root_md.clone();
    for p in parts {
        cur.push(p);
        last = check(std::fs::symlink_metadata(&cur))?;
        if dev(&last) != dev(&root_md) {
            return Err(outside_err(rel));
        }
    }
    Ok(last)
}

/// Delete `root/rel`: `rel` relative without `..`, its last component `is_cache_name`; every component from
/// root down lstat-ed as a real directory, the last one lstat-ed again right before `std::fs::remove_dir_all`.
/// Returns the bytes measured before deleting (against `budget`): a lower bound, since a file
/// hard-linked from a place already measured with the same budget is not counted again.
///
/// Not race-free: a parent component swapped for a symlink after the last check and before
/// `remove_dir_all` would be followed (see the module docs; `openat` / `unlinkat` would close it).
///
/// The name check alone does not make a folder a cache: `build`, `out`, `dist` and `coverage`
/// are caches only when git ignores them. Callers must pass only rels returned by a fresh
/// [`crate::git::worktrees::cache_dirs`] of `root`, listed at action time.
///
/// Also refused: a cache on another file system than `root`, or one with a folder on another
/// file system inside it (`remove_dir_all` would descend into that mount), and one whose walk
/// was incomplete (budget exhausted, unreadable folders), which cannot rule that out.
pub fn delete_dir_inside(root: &Path, rel: &str, budget: &mut Budget) -> Result<u64, String> {
    let parts = plain_components(rel).ok_or_else(|| outside_err(rel))?;
    let last = parts.last().copied().unwrap_or("");
    if !crate::git::worktrees::is_cache_name(last) {
        return Err(format!("'{rel}' is not a build cache"));
    }
    let first = real_dirs(root, &parts, rel)?;
    let target: PathBuf = parts.iter().fold(root.to_path_buf(), |p, c| p.join(c));
    let w = walk(&target, &[], &[], budget, &AtomicBool::new(false));
    if w.other_device {
        return Err(outside_err(rel));
    }
    // An incomplete walk (budget, unreadable folders) cannot rule out a mount below.
    if w.sizes.partial {
        return Err(format!("'{rel}' could not be checked completely, left alone"));
    }
    // Right before deleting: the whole chain again, and the same folder as measured.
    let again = real_dirs(root, &parts, rel)?;
    if dev_ino(&again) != dev_ino(&first) {
        return Err(link_err(rel));
    }
    std::fs::remove_dir_all(&target).map_err(|e| format!("'{rel}' could not be deleted: {e}"))?;
    Ok(w.sizes.total())
}

/// Decimal, one decimal place from KB up; the unit is chosen after rounding.
pub fn human_bytes(n: u64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }
    const UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];
    let mut div: u128 = 1;
    for (i, u) in UNITS.iter().enumerate() {
        div *= 1000;
        let tenths = (n as u128 * 10 + div / 2) / div;
        if tenths < 10_000 || i == UNITS.len() - 1 {
            return format!("{}.{} {u}", tenths / 10, tenths % 10);
        }
    }
    unreachable!()
}
