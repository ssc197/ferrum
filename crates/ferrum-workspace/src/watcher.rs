//! Debounced, non-recursive filesystem watcher built on `notify`.
//!
//! Only directories registered with [`Watcher::watch_dir`] and files registered
//! with [`Watcher::watch_file`] are observed; there is never a recursive watch.
//! Events are coalesced for ~100 ms, then pushed to a channel and the waker is
//! called. The UI drains them with [`Watcher::poll`].

use crate::Waker;
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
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

#[derive(Default)]
struct Filter {
    dirs: HashSet<PathBuf>,
    files: HashSet<PathBuf>,
}

impl Filter {
    fn accepts(&self, p: &Path) -> bool {
        self.files.contains(p)
            || self.dirs.contains(p)
            || p.parent().is_some_and(|par| self.dirs.contains(par))
    }
}

/// OS-level state. `watched` is the *active* set (watches that really exist in
/// the kernel); the *desired* set lives in [`Filter`] (`dirs` and the parents
/// of `files`). [`reconcile`] drives active towards desired.
struct Os {
    watcher: RecommendedWatcher,
    watched: HashSet<PathBuf>,
}

struct Inner {
    filter: Arc<Mutex<Filter>>,
    os: Arc<Mutex<Os>>,
    rx: Receiver<Vec<FsEvent>>,
}

/// Cheaply cloneable handle.
#[derive(Clone)]
pub struct Watcher {
    inner: Arc<Inner>,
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
}

impl Pending {
    fn add(&mut self, p: PathBuf, k: FsEventKind) {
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
        let os = Arc::new(Mutex::new(Os { watcher, watched: HashSet::new() }));
        let (f2, o2) = (filter.clone(), os.clone());
        std::thread::Builder::new()
            .name("ferrum-watcher".into())
            .spawn(move || debounce_loop(raw_rx, out_tx, f2, o2, waker, debounce))?;
        Ok(Watcher { inner: Arc::new(Inner { filter, os, rx: out_rx }) })
    }

    /// Watch the direct children of `dir` (non-recursive).
    pub fn watch_dir(&self, dir: &Path) {
        if let Ok(mut f) = self.inner.filter.lock() {
            f.dirs.insert(dir.to_path_buf());
        }
        self.reconcile();
    }

    pub fn unwatch_dir(&self, dir: &Path) {
        if let Ok(mut f) = self.inner.filter.lock() {
            f.dirs.remove(dir);
        }
        self.reconcile();
    }

    /// Watch a single file (implemented by watching its parent directory so
    /// that atomic-replace saves are still seen).
    pub fn watch_file(&self, file: &Path) {
        if let Ok(mut f) = self.inner.filter.lock() {
            f.files.insert(file.to_path_buf());
        }
        self.reconcile();
    }

    pub fn unwatch_file(&self, file: &Path) {
        if let Ok(mut f) = self.inner.filter.lock() {
            f.files.remove(file);
        }
        self.reconcile();
    }

    /// Drain all pending debounced events.
    pub fn poll(&self) -> Vec<FsEvent> {
        let mut out = Vec::new();
        while let Ok(mut batch) = self.inner.rx.try_recv() {
            out.append(&mut batch);
        }
        out
    }

    /// Number of OS-level watches currently registered.
    pub fn watch_count(&self) -> usize {
        self.inner.os.lock().map(|o| o.watched.len()).unwrap_or(0)
    }

    fn reconcile(&self) {
        reconcile(&self.inner.filter, &self.inner.os);
    }
}

/// Make the active OS watches equal the desired set (best effort: a desired
/// path that does not exist yet stays desired and is retried on the next
/// reconcile, which runs on every watch/unwatch call, whenever a watched
/// directory is removed, and whenever a desired path is (re)created).
fn reconcile(filter: &Mutex<Filter>, os: &Mutex<Os>) {
    let needed: HashSet<PathBuf> = match filter.lock() {
        Ok(f) => f
            .dirs
            .iter()
            .cloned()
            .chain(f.files.iter().filter_map(|p| p.parent().map(Path::to_path_buf)))
            .collect(),
        Err(_) => return,
    };
    let Ok(mut os) = os.lock() else {
        return;
    };
    let stale: Vec<PathBuf> = os.watched.difference(&needed).cloned().collect();
    for p in stale {
        let _ = os.watcher.unwatch(&p);
        os.watched.remove(&p);
    }
    for p in needed {
        if !os.watched.contains(&p) {
            match os.watcher.watch(&p, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    os.watched.insert(p);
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

fn debounce_loop(
    raw: Receiver<notify::Result<notify::Event>>,
    out: Sender<Vec<FsEvent>>,
    filter: Arc<Mutex<Filter>>,
    os: Arc<Mutex<Os>>,
    waker: Waker,
    debounce: Duration,
) {
    let max_delay = debounce * 10;
    let mut pending = Pending {
        order: Vec::new(),
        kinds: HashMap::new(),
        recreated: HashSet::new(),
    };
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
                        if *k == FsEventKind::Removed && o.watched.remove(p) {
                            let _ = o.watcher.unwatch(p);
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
                    if k == FsEventKind::Created && f.dirs.contains(&p) {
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
                        if o.watched.remove(p) {
                            let _ = o.watcher.unwatch(p);
                        }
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
