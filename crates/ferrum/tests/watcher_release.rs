//! A dropped file watcher gives back its inotify instance and its thread, and a folder
//! switch leaves no watches of the old folder behind. Linux only: the
//! counts are read from /proc.
#![cfg(target_os = "linux")]

use ferrum::host::HostPath;
use ferrum_workspace::Watcher;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn inotify_fds() -> usize {
    std::fs::read_dir("/proc/self/fd")
        .map(|d| {
            d.flatten()
                .filter(|e| std::fs::read_link(e.path()).is_ok_and(|l| l.to_string_lossy().contains("inotify")))
                .count()
        })
        .unwrap_or(0)
}

fn threads() -> usize {
    std::fs::read_dir("/proc/self/task").map(|d| d.count()).unwrap_or(0)
}

/// `f` becomes true within `secs` (spins with yields: the watcher threads end on their own).
fn soon(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::yield_now();
    }
    f()
}

#[test]
fn watchers_are_released_and_folder_switch_keeps_watches_bounded() {
    // One test (not two): the /proc counts are per process and tests run in parallel.
    let base_fds = inotify_fds();
    let base_threads = threads();
    for _ in 0..200 {
        let w = Watcher::new(Arc::new(|| {})).expect("watcher");
        drop(w.clone());
        drop(w);
    }
    assert!(
        soon(10, || inotify_fds() <= base_fds),
        "200 created and dropped watchers: inotify instances {} -> {}",
        base_fds,
        inotify_fds()
    );
    assert!(
        soon(10, || threads() <= base_threads),
        "200 created and dropped watchers: threads {} -> {}",
        base_threads,
        threads()
    );

    // Folder switch: the app's one watcher, 50 folders opened one after the other.
    let waker: ferrum_workspace::Waker = Arc::new(|| {});
    let w = Watcher::new(waker.clone()).expect("watcher");
    let settings = ferrum_workspace::Settings::load_default(None);
    let tmp = tempfile::tempdir().unwrap();
    let mut ws = None;
    for i in 0..50 {
        let root = tmp.path().join(format!("f{i}"));
        std::fs::create_dir_all(root.join("sub").join("deep")).unwrap();
        let root = ferrum_platform::paths::canonicalize(&root).unwrap();
        let mut next = ferrum::workbench::make_workspace(&root, &waker, Some(&w), &settings, false);
        // The root is listed (and watched) at once; expand "sub" once it is listed.
        let sub = HostPath::Local(root.join("sub"));
        assert!(soon(10, || {
            next.tree.poll();
            next.tree.expand(&sub);
            !next.tree.expanded_paths().is_empty()
        }));
        ws = Some(next); // the old workspace is dropped here, as on a folder switch
    }
    // (A git service drops its handle on its own thread when it stops.)
    soon(10, || w.watch_count() <= 8);
    let n = w.watch_count();
    assert!(n <= 8, "after 50 folder switches the watcher holds {n} watches (only the last folder's are needed)");
    drop(ws);
    assert!(soon(10, || w.watch_count() == 0), "no workspace open: {} watches left", w.watch_count());
}
