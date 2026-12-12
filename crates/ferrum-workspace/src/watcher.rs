//! Debounced, non-recursive filesystem watcher built on `notify`.
//!
//! Only directories registered with [`Watcher::watch_dir`] and files registered
//! with [`Watcher::watch_file`] are observed; there is never a recursive watch.
//! Events are coalesced for ~100 ms, then pushed to a channel and the waker is
//! called. The UI drains them with [`Watcher::poll`].
//!
//! Lifetime: the OS watcher (an inotify instance on Linux) and the debounce thread live as
//! long as any handle of the watcher; when the last one is dropped the OS watcher is closed,
//! which ends the thread. A [`Watcher::scoped`] handle shares them but owns its own watches:
//! when its last clone is dropped, exactly the paths it registered (and no other handle's)
//! are unwatched — a folder's services drop theirs when the folder is closed or switched.

use crate::Waker;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsEventKind {
    Created,
    Modified,
    Removed,
    /// Reported for the *destination* path of a rename; the source path gets a
    /// `Removed` event.
    Renamed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEvent {
    pub path: PathBuf,
    pub kind: FsEventKind,
}

/// The desired watches, each with the handles ([`Watcher::scoped`]) that registered it.
#[derive(Default)]
struct Filter {
    dirs: HashMap<PathBuf, HashSet<u64>>,
    files: HashMap<PathBuf, HashSet<u64>>,
}

impl Filter {
    fn accepts(&self, p: &Path) -> bool {
        self.files.contains_key(p)
            || self.dirs.contains_key(p)
            || p.parent().is_some_and(|par| self.dirs.contains_key(par))
    }

    fn add(set: &mut HashMap<PathBuf, HashSet<u64>>, p: &Path, owner: u64) {
        set.entry(p.to_path_buf()).or_default().insert(owner);
    }

    fn remove(set: &mut HashMap<PathBuf, HashSet<u64>>, p: &Path, owner: u64) {
        if let Some(o) = set.get_mut(p) {
            o.remove(&owner);
            if o.is_empty() {
                set.remove(p);
            }
        }
    }

    /// Forget everything `owner` registered.
    fn drop_owner(&mut self, owner: u64) {
        for set in [&mut self.dirs, &mut self.files] {
            set.retain(|_, o| {
                o.remove(&owner);
                !o.is_empty()
            });
        }
    }

    /// The directories that must be watched in the OS.
    fn needed(&self) -> HashSet<PathBuf> {
        self.dirs.keys().cloned().chain(self.files.keys().filter_map(|p| p.parent().map(Path::to_path_buf))).collect()
    }
}

/// OS-level state. `watched` is the *active* set (watches that really exist in
/// the kernel); the *desired* set lives in [`Filter`] (`dirs` and the parents
/// of `files`). [`reconcile`] drives active towards desired.
struct Os {
    /// `None` once the last handle is gone: dropping it closes the OS instance, and its event
    /// callback — which holds the debounce thread's sender — goes with it, so the thread ends.
    watcher: Option<RecommendedWatcher>,
    watched: HashSet<PathBuf>,
}

/// Shared by every handle of one watcher.
struct Core {
    filter: Arc<Mutex<Filter>>,
    os: Arc<Mutex<Os>>,
    rx: Receiver<Vec<FsEvent>>,
    next_owner: AtomicU64,
}

impl Drop for Core {
    fn drop(&mut self) {
        // The debounce thread holds `os` too (an Arc), so the OS watcher is taken out here:
        // otherwise the thread waits for events forever and the instance is never closed.
        let w = self.os.lock().ok().and_then(|mut o| {
            o.watched.clear();
            o.watcher.take()
        });
        drop(w);
    }
}

/// One owner of watches (see the module docs).
struct Scope {
    core: Arc<Core>,
    owner: u64,
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Ok(mut f) = self.core.filter.lock() {
            f.drop_owner(self.owner);
        }
        reconcile(&self.core.filter, &self.core.os);
    }
}

/// Cheaply cloneable handle (clones share their watches; see [`Watcher::scoped`]).
#[derive(Clone)]
pub struct Watcher {
    inner: Arc<Scope>,
}

fn merge(old: FsEventKind, new: FsEventKind) -> FsEventKind {
    use FsEventKind::*;
    match (old, new) {
        (Created, Modified) => Created,
        // Remove + create inside one debounce window: for a file this is an
        // in-place replace (Modified); `Pending::take` upgrades it back to
        // `Created` for directories, which consumers must re-list.
        (Removed, Created) => Modified,
        (Renamed, Modified) => Renamed,
        (_, n) => n,
    }
}

struct Pending {
    order: Vec<PathBuf>,
    kinds: HashMap<PathBuf, FsEventKind>,
    /// Paths that saw Removed followed by Created in this window.
    recreated: HashSet<PathBuf>,
    /// macOS: paths that saw any Created in this window (see [`Pending::take`]).
    #[cfg(target_os = "macos")]
    saw_created: HashSet<PathBuf>,
    /// macOS: the (device, inode) last seen at each reported path that still exists. Kept
    /// across windows; bounded by [`MAX_KNOWN_IDS`].
    #[cfg(target_os = "macos")]
    ids: HashMap<PathBuf, (u64, u64)>,
}

/// macOS: more remembered file ids than this and they are all forgotten (a path then counts
/// as unknown once, see [`Pending::take`]).
#[cfg(target_os = "macos")]
const MAX_KNOWN_IDS: usize = 100_000;

impl Pending {
    fn new() -> Pending {
        Pending {
            order: Vec::new(),
            kinds: HashMap::new(),
            recreated: HashSet::new(),
            #[cfg(target_os = "macos")]
            saw_created: HashSet::new(),
            #[cfg(target_os = "macos")]
            ids: HashMap::new(),
        }
    }

    fn add(&mut self, p: PathBuf, k: FsEventKind) {
        #[cfg(target_os = "macos")]
        if k == FsEventKind::Created {
            self.saw_created.insert(p.clone());
        }
        match self.kinds.get_mut(&p) {
            Some(old) => {
                if *old == FsEventKind::Removed && k == FsEventKind::Created {
                    self.recreated.insert(p);
                }
                *old = merge(*old, k)
            }
            None => {
                self.order.push(p.clone());
                self.kinds.insert(p, k);
            }
        }
    }
    /// macOS: FSEvents coalesces the flags of everything that happened to a path within its
    /// latency, in no order, and keeps reporting "created" for a while after a file was
    /// created. So the kind comes from the path's state now, against the file id last seen
    /// there: gone → Removed; same id → Modified; another id (replaced) → Created for a
    /// directory (consumers re-list it), Modified for a file; never seen → Created when the
    /// window had a create, else Modified. Same results as the Linux merge rules.
    #[cfg(target_os = "macos")]
    fn take(&mut self) -> Vec<FsEvent> {
        use std::os::unix::fs::MetadataExt;
        let kinds = std::mem::take(&mut self.kinds);
        let saw_created = std::mem::take(&mut self.saw_created);
        self.recreated.clear();
        if self.ids.len() > MAX_KNOWN_IDS {
            self.ids.clear();
        }
        let ids = &mut self.ids;
        std::mem::take(&mut self.order)
            .into_iter()
            .filter_map(|p| {
                kinds.get(&p)?;
                let kind = match std::fs::symlink_metadata(&p) {
                    Err(_) => {
                        ids.remove(&p);
                        FsEventKind::Removed
                    }
                    Ok(m) => {
                        let id = (m.dev(), m.ino());
                        match ids.insert(p.clone(), id) {
                            Some(old) if old == id => FsEventKind::Modified,
                            Some(_) if m.is_dir() => FsEventKind::Created,
                            Some(_) => FsEventKind::Modified,
                            None if saw_created.contains(&p) => FsEventKind::Created,
                            None => FsEventKind::Modified,
                        }
                    }
                };
                Some(FsEvent { path: p, kind })
            })
            .collect()
    }

    #[cfg(not(target_os = "macos"))]
    fn take(&mut self) -> Vec<FsEvent> {
        let kinds = std::mem::take(&mut self.kinds);
        let recreated = std::mem::take(&mut self.recreated);
        std::mem::take(&mut self.order)
            .into_iter()
            .filter_map(|p| {
                let mut k = *kinds.get(&p)?;
                if k == FsEventKind::Modified
                    && recreated.contains(&p)
                    && std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir())
                {
                    k = FsEventKind::Created;
                }
                Some(FsEvent { path: p, kind: k })
            })
            .collect()
    }
}

impl Watcher {
    pub fn new(waker: Waker) -> anyhow::Result<Watcher> {
        Self::with_debounce(waker, Duration::from_millis(100))
    }

    pub fn with_debounce(waker: Waker, debounce: Duration) -> anyhow::Result<Watcher> {
        let (raw_tx, raw_rx) = unbounded::<notify::Result<notify::Event>>();
        let watcher = notify::recommended_watcher(move |res| {
            let _ = raw_tx.send(res);
        })?;
        let filter = Arc::new(Mutex::new(Filter::default()));
        let (out_tx, out_rx) = unbounded();
        let os = Arc::new(Mutex::new(Os { watcher: Some(watcher), watched: HashSet::new() }));
        let (f2, o2) = (filter.clone(), os.clone());
        std::thread::Builder::new()
            .name("ferrum-watcher".into())
            .spawn(move || debounce_loop(raw_rx, out_tx, f2, o2, waker, debounce))?;
        let core = Arc::new(Core { filter, os, rx: out_rx, next_owner: AtomicU64::new(1) });
        Ok(Watcher { inner: Arc::new(Scope { core, owner: 0 }) })
    }

    /// A handle on the same watcher (same OS instance, same events) that owns its own
    /// watches: when its last clone is dropped, the paths it registered are unwatched
    /// (unless another handle registered them too).
    pub fn scoped(&self) -> Watcher {
        let core = self.inner.core.clone();
        let owner = core.next_owner.fetch_add(1, Ordering::Relaxed);
        Watcher { inner: Arc::new(Scope { core, owner }) }
    }

    /// Watch the direct children of `dir` (non-recursive).
    pub fn watch_dir(&self, dir: &Path) {
        if let Ok(mut f) = self.inner.core.filter.lock() {
            Filter::add(&mut f.dirs, dir, self.inner.owner);
        }
        self.reconcile();
    }

    pub fn unwatch_dir(&self, dir: &Path) {
        if let Ok(mut f) = self.inner.core.filter.lock() {
            Filter::remove(&mut f.dirs, dir, self.inner.owner);
        }
        self.reconcile();
    }

    /// Watch a single file (implemented by watching its parent directory so
    /// that atomic-replace saves are still seen).
    pub fn watch_file(&self, file: &Path) {
        if let Ok(mut f) = self.inner.core.filter.lock() {
            Filter::add(&mut f.files, file, self.inner.owner);
        }
        self.reconcile();
    }

    pub fn unwatch_file(&self, file: &Path) {
        if let Ok(mut f) = self.inner.core.filter.lock() {
            Filter::remove(&mut f.files, file, self.inner.owner);
        }
        self.reconcile();
    }

    /// Drain all pending debounced events.
    pub fn poll(&self) -> Vec<FsEvent> {
        let mut out = Vec::new();
        while let Ok(mut batch) = self.inner.core.rx.try_recv() {
            out.append(&mut batch);
        }
        out
    }

    /// Number of OS-level watches currently registered.
    pub fn watch_count(&self) -> usize {
        self.inner.core.os.lock().map(|o| o.watched.len()).unwrap_or(0)
    }

    /// Whether the existing file or folder `p` is being watched (it is registered, directly
    /// or through its parent, and the OS accepted the watch). False after the OS refused
    /// (the per-user watch limit, a removed mount): its changes are not seen.
    pub fn is_watched(&self, p: &Path) -> bool {
        let Ok(o) = self.inner.core.os.lock() else { return false };
        o.watched.contains(p) || p.parent().is_some_and(|d| o.watched.contains(d))
    }

    fn reconcile(&self) {
        reconcile(&self.inner.core.filter, &self.inner.core.os);
    }
}

/// Make the active OS watches equal the desired set (best effort: a desired
/// path that does not exist yet stays desired and is retried on the next
/// reconcile, which runs on every watch/unwatch call, whenever a watched
/// directory is removed, and whenever a desired path is (re)created).
fn reconcile(filter: &Mutex<Filter>, os: &Mutex<Os>) {
    let needed = match filter.lock() {
        Ok(f) => f.needed(),
        Err(_) => return,
    };
    let Ok(mut os) = os.lock() else {
        return;
    };
    let Os { watcher, watched } = &mut *os;
    let Some(watcher) = watcher.as_mut() else { return };
    let stale: Vec<PathBuf> = watched.difference(&needed).cloned().collect();
    for p in stale {
        let _ = watcher.unwatch(&p);
        watched.remove(&p);
    }
    for p in needed {
        if !watched.contains(&p) {
            match watcher.watch(&p, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    watched.insert(p);
                }
                Err(e) => log::debug!("watch {} failed: {e}", p.display()),
            }
        }
    }
}

fn classify(ev: &notify::Event, out: &mut Vec<(PathBuf, FsEventKind)>) {
    use FsEventKind::*;
    match &ev.kind {
        EventKind::Create(_) => out.extend(ev.paths.iter().map(|p| (p.clone(), Created))),
        EventKind::Remove(_) => out.extend(ev.paths.iter().map(|p| (p.clone(), Removed))),
        EventKind::Modify(ModifyKind::Name(mode)) => match mode {
            RenameMode::From => out.extend(ev.paths.iter().map(|p| (p.clone(), Removed))),
            RenameMode::To => out.extend(ev.paths.iter().map(|p| (p.clone(), Created))),
            RenameMode::Both if ev.paths.len() == 2 => {
                out.push((ev.paths[0].clone(), Removed));
                out.push((ev.paths[1].clone(), Renamed));
            }
            _ => {
                for p in &ev.paths {
                    out.push((p.clone(), if p.exists() { Created } else { Removed }));
                }
            }
        },
        EventKind::Modify(_) | EventKind::Any => {
            out.extend(ev.paths.iter().map(|p| (p.clone(), Modified)))
        }
        EventKind::Access(_) | EventKind::Other => {}
    }
}

/// Forget the OS watch of `p` (the kernel dropped it, or it must be re-established).
fn forget(o: &mut Os, p: &Path) -> bool {
    if !o.watched.remove(p) {
        return false;
    }
    if let Some(w) = o.watcher.as_mut() {
        let _ = w.unwatch(p);
    }
    true
}

fn debounce_loop(
    raw: Receiver<notify::Result<notify::Event>>,
    out: Sender<Vec<FsEvent>>,
    filter: Arc<Mutex<Filter>>,
    os: Arc<Mutex<Os>>,
    waker: Waker,
    debounce: Duration,
) {
    let max_delay = debounce * 10;
    let mut pending = Pending::new();
    // Set when the active watch set may be behind the desired one.
    let mut dirty = false;
    let mut first = Instant::now();
    let mut last = Instant::now();
    let mut scratch = Vec::new();
    loop {
        let msg = if pending.order.is_empty() {
            raw.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            let until_quiet = debounce.saturating_sub(last.elapsed());
            let until_max = max_delay.saturating_sub(first.elapsed());
            raw.recv_timeout(until_quiet.min(until_max))
        };
        match msg {
            Ok(Ok(ev)) => {
                scratch.clear();
                classify(&ev, &mut scratch);
                // The kernel silently drops the watch of a deleted/moved
                // directory. Forget it so a recreated directory can be watched
                // again (reconcile runs at the next flush).
                if scratch.iter().any(|(_, k)| *k == FsEventKind::Removed)
                    && let Ok(mut o) = os.lock()
                {
                    for (p, k) in &scratch {
                        if *k == FsEventKind::Removed && forget(&mut o, p) {
                            dirty = true;
                        }
                    }
                }
                let f = match filter.lock() {
                    Ok(f) => f,
                    Err(_) => return,
                };
                let mut any = false;
                // Windows: a watched directory that is deleted reports no event of its own
                // (ReadDirectoryChangesW just fails and notify drops the watch silently), so
                // when it is seen (re)created in a watched parent its old watch is dropped
                // here and re-established by `reconcile`.
                let mut rewatch: Vec<PathBuf> = Vec::new();
                for (p, k) in scratch.drain(..) {
                    if k == FsEventKind::Created && f.dirs.contains_key(&p) {
                        dirty = true;
                        if cfg!(windows) {
                            rewatch.push(p.clone());
                        }
                    }
                    if f.accepts(&p) {
                        if pending.order.is_empty() {
                            first = Instant::now();
                        }
                        pending.add(p, k);
                        any = true;
                    }
                }
                drop(f);
                if !rewatch.is_empty()
                    && let Ok(mut o) = os.lock()
                {
                    for p in &rewatch {
                        forget(&mut o, p);
                    }
                }
                if any {
                    last = Instant::now();
                }
                if !pending.order.is_empty() && first.elapsed() >= max_delay {
                    flush(&mut pending, &out, &waker);
                    if std::mem::take(&mut dirty) {
                        reconcile(&filter, &os);
                    }
                }
            }
            Ok(Err(e)) => log::debug!("notify error: {e}"),
            Err(RecvTimeoutError::Timeout) => {
                if std::mem::take(&mut dirty) {
                    reconcile(&filter, &os);
                }
                flush(&mut pending, &out, &waker)
            }
            Err(RecvTimeoutError::Disconnected) => {
                flush(&mut pending, &out, &waker);
                return;
            }
        }
    }
}

fn flush(pending: &mut Pending, out: &Sender<Vec<FsEvent>>, waker: &Waker) {
    let batch = pending.take();
    if !batch.is_empty() && out.send(batch).is_ok() {
        waker();
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    fn collect(w: &Watcher, acc: &mut Vec<FsEvent>) {
        acc.extend(w.poll());
    }

    #[test]
    fn detects_create_modify_delete() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (waker, count) = counting_waker();
        let w = Watcher::new(waker).unwrap();
        w.watch_dir(&root);
        let f = root.join("a.txt");

        std::fs::write(&f, "1").unwrap();
        let mut ev = Vec::new();
        assert!(wait_until(5, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == f)
        }));
        assert!(count.load(std::sync::atomic::Ordering::SeqCst) > 0);

        ev.clear();
        std::fs::write(&f, "22").unwrap();
        assert!(wait_until(5, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == f && e.kind == FsEventKind::Modified)
        }));

        ev.clear();
        std::fs::remove_file(&f).unwrap();
        assert!(wait_until(5, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == f && e.kind == FsEventKind::Removed)
        }));
    }

    #[test]
    fn open_file_external_modification_and_filtering() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let open = root.join("open.txt");
        let other = root.join("other.txt");
        std::fs::write(&open, "x").unwrap();
        let w = Watcher::new(noop_waker()).unwrap();
        w.watch_file(&open);
        assert_eq!(w.watch_count(), 1);
        std::fs::write(&other, "y").unwrap();
        std::fs::write(&open, "changed").unwrap();
        let mut ev = Vec::new();
        assert!(wait_until(5, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == open)
        }));
        // Unrelated siblings are filtered out.
        std::thread::sleep(Duration::from_millis(250));
        collect(&w, &mut ev);
        assert!(ev.iter().all(|e| e.path != other));
        w.unwatch_file(&open);
        assert_eq!(w.watch_count(), 0);
    }

    #[test]
    fn merge_rules() {
        use FsEventKind::*;
        assert_eq!(merge(Created, Modified), Created);
        assert_eq!(merge(Removed, Created), Modified);
        assert_eq!(merge(Modified, Removed), Removed);
    }

    #[test]
    fn recreated_watched_dir_is_watched_again() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let sub = r.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let w = Watcher::new(noop_waker()).unwrap();
        w.watch_dir(&sub);
        if cfg!(windows) {
            // Windows reports a watched directory's own deletion to nobody; its re-creation
            // is seen through the parent's watch (the explorer always watches the parent).
            w.watch_dir(&r);
        }
        std::fs::write(sub.join("a"), "").unwrap();
        assert!(wait_until(3, || w.poll().iter().any(|e| e.path == sub.join("a"))));
        std::fs::remove_dir_all(&sub).unwrap();
        std::fs::create_dir(&sub).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        w.poll();
        // Active set was pruned and re-established; the desired set is unchanged.
        assert_eq!(w.watch_count(), if cfg!(windows) { 2 } else { 1 });
        std::fs::write(sub.join("b"), "").unwrap();
        assert!(
            wait_until(3, || w.poll().iter().any(|e| e.path == sub.join("b"))),
            "events must flow after the directory was recreated"
        );
        // Explicit re-registration (what the tree does) is harmless.
        w.watch_dir(&sub);
        assert_eq!(w.watch_count(), if cfg!(windows) { 2 } else { 1 });
    }

    #[test]
    fn removed_then_created_directory_is_reported_as_created() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        std::fs::create_dir(r.join("src")).unwrap();
        let w = Watcher::new(noop_waker()).unwrap();
        w.watch_dir(&r);
        std::fs::remove_dir(r.join("src")).unwrap();
        std::fs::create_dir(r.join("src")).unwrap();
        let mut ev = Vec::new();
        assert!(wait_until(3, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == r.join("src"))
        }));
        let k = ev.iter().find(|e| e.path == r.join("src")).unwrap().kind;
        assert_eq!(k, FsEventKind::Created, "tree ignores Modified for directories");
        // A replaced *file* is still a plain Modified.
        std::fs::write(r.join("f"), "1").unwrap();
        ev.clear();
        assert!(wait_until(3, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == r.join("f"))
        }));
        std::thread::sleep(Duration::from_millis(250));
        ev.clear();
        std::fs::remove_file(r.join("f")).unwrap();
        std::fs::write(r.join("f"), "2").unwrap();
        assert!(wait_until(3, || {
            collect(&w, &mut ev);
            ev.iter().any(|e| e.path == r.join("f"))
        }));
        assert_eq!(ev.iter().find(|e| e.path == r.join("f")).unwrap().kind, FsEventKind::Modified);
    }
}
