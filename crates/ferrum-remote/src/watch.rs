//! `RemoteWatcher`: the server's non-recursive, debounced `Watcher`.

use crate::conn::{Chan, Connection, lock};
use crate::Waker;
use ferrum_remote_proto::msg::{self, FsKind, Msg};
use ferrum_remote_proto::RemotePath;
use ferrum_workspace::FsEventKind;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFsEvent {
    pub path: RemotePath,
    pub kind: FsEventKind,
}

pub fn kind_in(k: FsKind) -> FsEventKind {
    match k {
        FsKind::Created => FsEventKind::Created,
        FsKind::Modified => FsEventKind::Modified,
        FsKind::Removed => FsEventKind::Removed,
        FsKind::Renamed => FsEventKind::Renamed,
    }
}

pub fn kind_out(k: FsEventKind) -> FsKind {
    match k {
        FsEventKind::Created => FsKind::Created,
        FsEventKind::Modified => FsKind::Modified,
        FsEventKind::Removed => FsKind::Removed,
        FsEventKind::Renamed => FsKind::Renamed,
    }
}

pub fn events_out(ev: &[RemoteFsEvent]) -> Vec<msg::FsEventW> {
    ev.iter().map(|e| msg::FsEventW { path: e.path.clone(), kind: kind_out(e.kind) }).collect()
}

struct Inner {
    chan: Chan,
    desired: Mutex<(HashSet<RemotePath>, HashSet<RemotePath>)>,
    overflowed: Mutex<bool>,
}

/// Cheaply cloneable handle, like the local `Watcher`.
#[derive(Clone)]
pub struct RemoteWatcher {
    inner: Arc<Inner>,
}

impl RemoteWatcher {
    pub fn new(conn: &Connection, waker: Waker) -> RemoteWatcher {
        Self::with_debounce(conn, waker, std::time::Duration::from_millis(100))
    }

    pub fn with_debounce(conn: &Connection, waker: Waker, debounce: std::time::Duration) -> RemoteWatcher {
        let chan = Chan::open(conn, Msg::OpenWatcher(msg::OpenWatcher { debounce_ms: debounce.as_millis() as u32 }), waker, None);
        RemoteWatcher { inner: Arc::new(Inner { chan, desired: Mutex::new(Default::default()), overflowed: Mutex::new(false) }) }
    }

    fn set(&self, target: u8, on: bool, p: &RemotePath) {
        {
            let mut d = lock(&self.inner.desired);
            let set = if target == 0 { &mut d.0 } else { &mut d.1 };
            let changed = if on { set.insert(p.clone()) } else { set.remove(p) };
            if !changed {
                return;
            }
        }
        self.inner.chan.send(msg::Watch { target, on, path: p.clone() });
    }

    pub fn watch_dir(&self, dir: &RemotePath) {
        self.set(0, true, dir)
    }
    pub fn unwatch_dir(&self, dir: &RemotePath) {
        self.set(0, false, dir)
    }
    pub fn watch_file(&self, f: &RemotePath) {
        self.set(1, true, f)
    }
    pub fn unwatch_file(&self, f: &RemotePath) {
        self.set(1, false, f)
    }

    /// Drain pending events.
    pub fn poll(&self) -> Vec<RemoteFsEvent> {
        let mut out = Vec::new();
        for m in self.inner.chan.drain() {
            if let Msg::FsEvents(e) = m {
                if e.overflowed {
                    *lock(&self.inner.overflowed) = true;
                }
                out.extend(e.events.into_iter().map(|e| RemoteFsEvent { path: e.path, kind: kind_in(e.kind) }));
            }
        }
        out
    }

    /// Whether the server collapsed a flood into per-directory events since the last call.
    pub fn take_overflowed(&self) -> bool {
        std::mem::take(&mut *lock(&self.inner.overflowed))
    }

    /// Paths the client asked to watch (the server's kernel watch count is not mirrored).
    pub fn watch_count(&self) -> usize {
        let d = lock(&self.inner.desired);
        d.0.len() + d.1.len()
    }

    pub fn dead(&self) -> Option<String> {
        self.inner.chan.dead()
    }
}
