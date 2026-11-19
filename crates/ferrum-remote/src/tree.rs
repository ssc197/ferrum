//! `RemoteFileTree`: the explorer model of `ferrum_workspace::FileTree`, kept in the client,
//! fed by directory listings from the server (one `ListDir` round trip per expansion).
//!
//! Same API shape (rows, revision, expand / collapse / toggle / reveal / load_more,
//! refresh, apply_events, file operations returning an op id, `take_outcomes`) and the
//! same `Row` / `EntryId` / `EntryKind` types; paths are [`RemotePath`]s. A listing that
//! times out or fails shows the directory empty, as a failed local listing does.

use crate::conn::{Chan, Connection};
use crate::watch::{RemoteFsEvent, RemoteWatcher};
use crate::Waker;
use ferrum_remote_proto::msg::{self, EntryKindW, FileOpKind, Msg};
use ferrum_remote_proto::RemotePath;
use ferrum_workspace::tree::{DIR_CHUNK, FileOp, FileTreeConfig};
use ferrum_workspace::{EntryId, EntryKind, FsEventKind, Row};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub path: RemotePath,
    pub kind: EntryKind,
    pub is_dir: bool,
    pub is_ignored: bool,
    pub hidden: bool,
}

#[derive(Debug, Clone)]
pub struct RemoteOpOutcome {
    pub id: u64,
    pub op: FileOp,
    pub path: RemotePath,
    pub dest: Option<RemotePath>,
    pub result: Result<(), String>,
    pub trashed: bool,
    pub skipped: Vec<RemotePath>,
}

struct Node {
    entry: RemoteEntry,
    limit: usize,
    more: usize,
    parent: Option<u32>,
    children: Vec<u32>,
    expanded: bool,
    loaded: bool,
    in_flight: bool,
    stale: bool,
    alive: bool,
}

pub struct RemoteFileTree {
    chan: Chan,
    root: RemotePath,
    nodes: Vec<Node>,
    free: Vec<u32>,
    by_path: HashMap<RemotePath, u32>,
    rows: Vec<Row>,
    revision: u64,
    watcher: Option<RemoteWatcher>,
    config: FileTreeConfig,
    pending_reveals: Vec<RemotePath>,
    outcomes: Vec<RemoteOpOutcome>,
    /// Request id -> node id of an outstanding listing.
    listings: HashMap<u64, u32>,
    ops: HashMap<u64, FileOp>,
}

fn op_in(k: FileOpKind) -> FileOp {
    match k {
        FileOpKind::CreateFile => FileOp::CreateFile,
        FileOpKind::CreateDir => FileOp::CreateDir,
        FileOpKind::Rename => FileOp::Rename,
        FileOpKind::Delete => FileOp::Delete,
        FileOpKind::Copy => FileOp::Copy,
        FileOpKind::Move => FileOp::Move,
    }
}

fn kind_in(k: EntryKindW) -> EntryKind {
    match k {
        EntryKindW::File => EntryKind::File,
        EntryKindW::Dir => EntryKind::Dir,
        EntryKindW::Symlink => EntryKind::Symlink,
    }
}

impl RemoteFileTree {
    pub fn new(conn: &Connection, root: RemotePath, config: FileTreeConfig, waker: Waker) -> RemoteFileTree {
        let chan = Chan::open(
            conn,
            Msg::OpenTree(msg::OpenTree { root: root.clone(), excludes: config.exclude_globs.clone(), use_trash: config.use_trash }),
            waker,
            None,
        );
        let name = root.file_name().map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_else(|| root.display().into_owned());
        let root_node = Node {
            entry: RemoteEntry { name, path: root.clone(), kind: EntryKind::Dir, is_dir: true, is_ignored: false, hidden: false },
            limit: DIR_CHUNK,
            more: 0,
            parent: None,
            children: vec![],
            expanded: true,
            loaded: false,
            in_flight: false,
            stale: false,
            alive: true,
        };
        let mut by_path = HashMap::new();
        by_path.insert(root.clone(), 0);
        let mut t = RemoteFileTree {
            chan,
            root,
            nodes: vec![root_node],
            free: vec![],
            by_path,
            rows: vec![],
            revision: 0,
            watcher: None,
            config,
            pending_reveals: vec![],
            outcomes: vec![],
            listings: HashMap::new(),
            ops: HashMap::new(),
        };
        t.request_load(0);
        t
    }

    pub fn set_watcher(&mut self, w: RemoteWatcher) {
        self.watcher = Some(w);
        self.watch_subtree(0);
    }

    pub fn root(&self) -> &RemotePath {
        &self.root
    }
    pub fn root_entry(&self) -> &RemoteEntry {
        &self.nodes[0].entry
    }
    pub fn visible_rows(&self) -> &[Row] {
        &self.rows
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn entry(&self, id: EntryId) -> &RemoteEntry {
        &self.nodes[id.0 as usize].entry
    }
    pub fn entry_id(&self, path: &RemotePath) -> Option<EntryId> {
        self.by_path.get(path).map(|&i| EntryId(i))
    }
    pub fn row_index(&self, path: &RemotePath) -> Option<usize> {
        let id = self.entry_id(path)?;
        self.rows.iter().position(|r| r.entry_id == id)
    }
    pub fn is_expanded(&self, path: &RemotePath) -> bool {
        self.by_path.get(path).is_some_and(|&i| self.nodes[i as usize].expanded)
    }
    pub fn expanded_paths(&self) -> Vec<RemotePath> {
        self.nodes.iter().skip(1).filter(|n| n.alive && n.expanded && n.entry.is_dir).map(|n| n.entry.path.clone()).collect()
    }
    pub fn set_exclude_globs(&mut self, globs: Vec<String>) {
        self.config.exclude_globs = globs.clone();
        self.chan.send(msg::SetExcludes { globs });
        self.refresh_all();
    }
    pub fn set_use_trash(&mut self, v: bool) {
        self.config.use_trash = v;
        self.chan.send(msg::SetUseTrash { on: v });
    }
    /// Listings or file operations still outstanding.
    pub fn has_pending_ops(&self) -> bool {
        !self.ops.is_empty()
    }
    pub fn is_loading(&self) -> bool {
        !self.listings.is_empty()
    }
    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }

    pub fn expand(&mut self, path: &RemotePath) {
        let Some(&id) = self.by_path.get(path) else { return };
        if !self.nodes[id as usize].entry.is_dir {
            return;
        }
        self.nodes[id as usize].expanded = true;
        self.request_load(id);
        self.watch_subtree(id);
        self.rebuild_rows();
    }

    pub fn collapse(&mut self, path: &RemotePath) {
        let Some(&id) = self.by_path.get(path) else { return };
        if id == 0 {
            return;
        }
        self.nodes[id as usize].expanded = false;
        self.unwatch_subtree(id);
        self.rebuild_rows();
    }

    pub fn toggle(&mut self, path: &RemotePath) {
        if self.is_expanded(path) {
            self.collapse(path)
        } else {
            self.expand(path)
        }
    }

    pub fn reveal(&mut self, path: &RemotePath) -> Option<EntryId> {
        if !self.step_reveal(path) && !self.pending_reveals.iter().any(|p| p == path) {
            self.pending_reveals.push(path.clone());
        }
        self.rebuild_rows();
        self.entry_id(path)
    }

    fn step_reveal(&mut self, target: &RemotePath) -> bool {
        let Some(rel) = target.strip_prefix(&self.root) else { return true };
        let comps: Vec<Vec<u8>> = rel.split(|&c| c == b'/').filter(|c| !c.is_empty()).map(|c| c.to_vec()).collect();
        let mut cur = 0u32;
        let mut path = self.root.clone();
        for (i, c) in comps.iter().enumerate() {
            if !self.nodes[cur as usize].entry.is_dir {
                return true;
            }
            if cur != 0 && !self.nodes[cur as usize].expanded {
                self.nodes[cur as usize].expanded = true;
                self.watch_subtree(cur);
            }
            let n = &self.nodes[cur as usize];
            if !n.loaded {
                if !n.in_flight {
                    self.request_load(cur);
                }
                return false;
            }
            if n.in_flight && i == comps.len() - 1 {
                return false;
            }
            path = path.join(c);
            match self.by_path.get(&path) {
                Some(&ch) => cur = ch,
                None => return true,
            }
        }
        true
    }

    fn request_load(&mut self, id: u32) {
        let n = &mut self.nodes[id as usize];
        if n.in_flight {
            n.stale = true;
            return;
        }
        n.in_flight = true;
        let (dir, limit, pi) = (n.entry.path.clone(), n.limit, n.entry.is_ignored);
        let rid = self.chan.conn.next_id();
        self.listings.insert(rid, id);
        self.chan.request(rid, msg::ListDir { id: rid, dir, parent_ignored: pi, limit: limit.min(u32::MAX as usize) as u32 });
    }

    pub fn load_more(&mut self, path: &RemotePath) {
        if let Some(&id) = self.by_path.get(path) {
            let n = &mut self.nodes[id as usize];
            if n.more > 0 {
                n.limit = n.limit.saturating_add(DIR_CHUNK);
                self.request_load(id);
            }
        }
    }

    pub fn refresh_all(&mut self) {
        let ids: Vec<u32> = (0..self.nodes.len() as u32).filter(|&i| self.nodes[i as usize].alive && self.nodes[i as usize].loaded).collect();
        for id in ids {
            self.request_load(id);
        }
    }

    pub fn refresh_dir(&mut self, path: &RemotePath) {
        if let Some(&id) = self.by_path.get(path)
            && (self.nodes[id as usize].loaded || self.nodes[id as usize].in_flight)
        {
            self.request_load(id);
        }
    }

    pub fn apply_events(&mut self, events: &[RemoteFsEvent]) {
        let mut dirs: HashSet<RemotePath> = HashSet::new();
        for ev in events {
            let known_dir = self.by_path.get(&ev.path).is_some_and(|&i| self.nodes[i as usize].entry.is_dir);
            if ev.kind == FsEventKind::Modified && !known_dir {
                continue;
            }
            if let Some(p) = ev.path.parent() {
                dirs.insert(p);
            }
            if known_dir {
                dirs.insert(ev.path.clone());
                if let (Some(w), Some(&i)) = (&self.watcher, self.by_path.get(&ev.path))
                    && self.nodes[i as usize].expanded
                {
                    // The server re-creates the kernel watch if the directory exists again.
                    w.unwatch_dir(&ev.path);
                    w.watch_dir(&ev.path);
                }
            }
        }
        for d in dirs {
            self.refresh_dir(&d);
        }
    }

    /// Drain listings and operation results. Returns true if the visible rows changed.
    pub fn poll(&mut self) -> bool {
        let before = self.revision;
        let mut changed = false;
        for m in self.chan.drain() {
            changed = true;
            match m {
                Msg::Listing(l) => {
                    self.chan.done(l.id);
                    if let Some(id) = self.listings.remove(&l.id) {
                        self.apply_loaded(id, l);
                    }
                }
                Msg::FileOpDone(o) => {
                    self.chan.done(o.id);
                    self.ops.remove(&o.id);
                    self.finish_op(RemoteOpOutcome {
                        id: o.id,
                        op: op_in(o.op),
                        path: o.path,
                        dest: o.dest,
                        result: o.error.map_or(Ok(()), Err),
                        trashed: o.trashed,
                        skipped: o.skipped,
                    });
                }
                Msg::Error(e) => {
                    self.chan.done(e.id);
                    if let Some(id) = self.listings.remove(&e.id) {
                        let dir = self.nodes[id as usize].entry.path.clone();
                        self.apply_loaded(id, msg::Listing { id: e.id, dir, entries: vec![], more: 0, error: Some(e.message) });
                    } else if let Some(op) = self.ops.remove(&e.id) {
                        self.finish_op(RemoteOpOutcome {
                            id: e.id,
                            op,
                            path: RemotePath::default(),
                            dest: None,
                            result: Err(e.message),
                            trashed: false,
                            skipped: vec![],
                        });
                    }
                }
                _ => {}
            }
        }
        if self.chan.dead().is_some() && (!self.listings.is_empty() || !self.ops.is_empty()) {
            changed = true;
            let reason = self.chan.dead().unwrap_or_default();
            for (_, id) in std::mem::take(&mut self.listings) {
                self.nodes[id as usize].in_flight = false;
                self.nodes[id as usize].loaded = true;
            }
            for (rid, op) in std::mem::take(&mut self.ops) {
                self.outcomes.push(RemoteOpOutcome {
                    id: rid,
                    op,
                    path: RemotePath::default(),
                    dest: None,
                    result: Err(reason.clone()),
                    trashed: false,
                    skipped: vec![],
                });
            }
        }
        if changed {
            let pend = std::mem::take(&mut self.pending_reveals);
            for p in pend {
                if !self.step_reveal(&p) {
                    self.pending_reveals.push(p);
                }
            }
            self.rebuild_rows();
        }
        self.revision != before
    }

    pub fn take_outcomes(&mut self) -> Vec<RemoteOpOutcome> {
        std::mem::take(&mut self.outcomes)
    }

    fn apply_loaded(&mut self, id: u32, l: msg::Listing) {
        let idx = id as usize;
        if idx >= self.nodes.len() || !self.nodes[idx].alive || self.nodes[idx].entry.path != l.dir {
            return;
        }
        self.nodes[idx].in_flight = false;
        if let Some(e) = &l.error {
            log::debug!("list {} failed: {e}", l.dir.display());
        }
        self.nodes[idx].more = usize::try_from(l.more).unwrap_or(usize::MAX);
        let old: Vec<u32> = std::mem::take(&mut self.nodes[idx].children);
        let mut by_name: HashMap<Vec<u8>, u32> =
            old.iter().filter_map(|&c| Some((self.nodes[c as usize].entry.path.file_name()?.to_vec(), c))).collect();
        let mut children = Vec::with_capacity(l.entries.len());
        for r in l.entries {
            let kind = kind_in(r.kind);
            if let Some(c) = by_name.remove(&r.name.0) {
                let n = &mut self.nodes[c as usize];
                if n.entry.kind == kind && n.entry.is_dir == r.is_dir {
                    n.entry.is_ignored = r.ignored;
                    children.push(c);
                    continue;
                }
                self.remove_subtree(c);
            }
            // A name with a `/` or NUL cannot come from a real listing: skip it.
            if r.name.0.is_empty() || r.name.0.contains(&b'/') || r.name.0.contains(&0) || r.name.0 == b"." || r.name.0 == b".." {
                continue;
            }
            let name = String::from_utf8_lossy(&r.name.0).into_owned();
            let hidden = name.starts_with('.');
            let node = Node {
                entry: RemoteEntry { name, path: l.dir.join(&r.name.0), kind, is_dir: r.is_dir, is_ignored: r.ignored, hidden },
                limit: DIR_CHUNK,
                more: 0,
                parent: Some(id),
                children: vec![],
                expanded: false,
                loaded: false,
                in_flight: false,
                stale: false,
                alive: true,
            };
            children.push(self.alloc(node));
        }
        for (_, c) in by_name {
            self.remove_subtree(c);
        }
        self.nodes[idx].children = children;
        self.nodes[idx].loaded = true;
        if self.nodes[idx].expanded
            && let Some(w) = &self.watcher
            && self.is_visible_chain(id)
        {
            w.watch_dir(&l.dir);
        }
        if self.nodes[idx].stale {
            self.nodes[idx].stale = false;
            self.request_load(id);
        }
        let kids = self.nodes[idx].children.clone();
        for c in kids {
            let n = &self.nodes[c as usize];
            if n.expanded && !n.loaded && !n.in_flight {
                self.request_load(c);
            }
        }
    }

    fn is_visible_chain(&self, mut id: u32) -> bool {
        loop {
            let n = &self.nodes[id as usize];
            if id != 0 && !n.expanded {
                return false;
            }
            match n.parent {
                Some(p) => id = p,
                None => return true,
            }
        }
    }

    fn alloc(&mut self, node: Node) -> u32 {
        let path = node.entry.path.clone();
        let id = if let Some(i) = self.free.pop() {
            self.nodes[i as usize] = node;
            i
        } else {
            self.nodes.push(node);
            (self.nodes.len() - 1) as u32
        };
        self.by_path.insert(path, id);
        id
    }

    fn remove_subtree(&mut self, id: u32) {
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            let n = &mut self.nodes[i as usize];
            n.alive = false;
            stack.extend(std::mem::take(&mut n.children));
            let path = std::mem::take(&mut n.entry.path);
            if n.expanded
                && let Some(w) = &self.watcher
            {
                w.unwatch_dir(&path);
            }
            n.expanded = false;
            self.by_path.remove(&path);
            self.free.push(i);
        }
    }

    fn watch_subtree(&self, id: u32) {
        let Some(w) = &self.watcher else { return };
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i as usize];
            if n.expanded && n.entry.is_dir {
                w.watch_dir(&n.entry.path);
                stack.extend(n.children.iter().copied());
            }
        }
    }

    fn unwatch_subtree(&self, id: u32) {
        let Some(w) = &self.watcher else { return };
        let mut stack = vec![id];
        while let Some(i) = stack.pop() {
            let n = &self.nodes[i as usize];
            if n.expanded && n.entry.is_dir {
                w.unwatch_dir(&n.entry.path);
                stack.extend(n.children.iter().copied());
            }
        }
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::with_capacity(self.rows.len());
        let more_row = |id: u32, depth: usize, n: &Node| (n.more > 0).then_some((id, depth, true));
        let mut stack: Vec<(u32, usize, bool)> = more_row(0, 0, &self.nodes[0]).into_iter().collect();
        stack.extend(self.nodes[0].children.iter().rev().map(|&c| (c, 0, false)));
        while let Some((id, depth, is_more)) = stack.pop() {
            let n = &self.nodes[id as usize];
            if is_more {
                rows.push(Row { depth, entry_id: EntryId(id), expanded: false, is_dir: false, loading: false, more: n.more });
                continue;
            }
            rows.push(Row {
                depth,
                entry_id: EntryId(id),
                expanded: n.expanded && n.entry.is_dir,
                is_dir: n.entry.is_dir,
                loading: n.expanded && n.entry.is_dir && !n.loaded,
                more: 0,
            });
            if n.expanded && n.entry.is_dir {
                stack.extend(more_row(id, depth + 1, n));
                stack.extend(n.children.iter().rev().map(|&c| (c, depth + 1, false)));
            }
        }
        if rows != self.rows {
            self.rows = rows;
            self.revision += 1;
        }
    }

    // ---- file operations -------------------------------------------------------------------

    fn op(&mut self, op: FileOp, kind: FileOpKind, path: &RemotePath, dest: Option<RemotePath>, new_name: Option<String>, permanent: bool) -> u64 {
        let id = self.chan.conn.next_id();
        self.ops.insert(id, op);
        self.chan.request(id, msg::FileOp { id, op: kind, path: path.clone(), dest, new_name, permanent });
        id
    }

    fn finish_op(&mut self, o: RemoteOpOutcome) {
        if o.result.is_ok() {
            let mut touched = vec![];
            if let Some(p) = o.path.parent() {
                touched.push(p);
            }
            if let Some(d) = &o.dest
                && let Some(p) = d.parent()
            {
                touched.push(p);
            }
            if (o.op == FileOp::Copy || o.op == FileOp::Move)
                && let Some(d) = &o.dest
            {
                touched.push(d.clone());
            }
            for t in touched {
                self.refresh_dir(&t);
            }
            match o.op {
                FileOp::Delete => {}
                FileOp::CreateFile | FileOp::CreateDir => self.pending_reveals.push(o.path.clone()),
                _ => {
                    if let Some(d) = &o.dest {
                        self.pending_reveals.push(d.clone());
                    }
                }
            }
        }
        self.outcomes.push(o);
    }

    pub fn create_file(&mut self, path: &RemotePath) -> u64 {
        self.op(FileOp::CreateFile, FileOpKind::CreateFile, path, None, None, false)
    }
    pub fn create_dir(&mut self, path: &RemotePath) -> u64 {
        self.op(FileOp::CreateDir, FileOpKind::CreateDir, path, None, None, false)
    }
    /// Rename within the same directory; `new_name` must be a plain file name (checked by
    /// the server exactly as locally).
    pub fn rename(&mut self, path: &RemotePath, new_name: &str) -> u64 {
        self.op(FileOp::Rename, FileOpKind::Rename, path, None, Some(new_name.to_string()), false)
    }
    pub fn delete(&mut self, path: &RemotePath) -> u64 {
        self.op(FileOp::Delete, FileOpKind::Delete, path, None, None, false)
    }
    pub fn delete_permanently(&mut self, path: &RemotePath) -> u64 {
        self.op(FileOp::Delete, FileOpKind::Delete, path, None, None, true)
    }
    pub fn copy(&mut self, src: &RemotePath, dest_dir: &RemotePath) -> u64 {
        self.op(FileOp::Copy, FileOpKind::Copy, src, Some(dest_dir.clone()), None, false)
    }
    pub fn move_to(&mut self, src: &RemotePath, dest_dir: &RemotePath) -> u64 {
        self.op(FileOp::Move, FileOpKind::Move, src, Some(dest_dir.clone()), None, false)
    }
}
