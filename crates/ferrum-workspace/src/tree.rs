//! Explorer model: a lazily loaded file tree with a cached flattened row list.
//!
//! Directory listing and all file operations happen on background threads; the
//! UI calls [`FileTree::poll`] after being woken. Directories are only listed
//! when expanded (nothing is ever auto-expanded, including `node_modules`).

use crate::util::natural_cmp;
use crate::watcher::{FsEvent, FsEventKind, Watcher};
use crate::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
    /// True for directories and for symlinks pointing at directories.
    pub is_dir: bool,
    /// Matched by .gitignore/.ignore (the UI should dim it).
    pub is_ignored: bool,
    /// Name starts with `.`.
    pub hidden: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub depth: usize,
    pub entry_id: EntryId,
    pub expanded: bool,
    pub is_dir: bool,
    /// Expanded but children not yet available.
    pub loading: bool,
    /// `> 0`: this is not an entry but the "N more…" row after the listed children of the
    /// directory `entry_id` (a directory is listed in chunks of [`DIR_CHUNK`] entries;
    /// [`FileTree::load_more`] lists the next chunk).
    pub more: usize,
}

/// Entries listed per chunk of one directory (a 10⁶-entry directory is never held whole).
pub const DIR_CHUNK: usize = 5000;

#[derive(Debug, Clone)]
pub struct FileTreeConfig {
    /// Globs (relative to the root, `files.exclude` style) of entries that are
    /// not shown at all.
    pub exclude_globs: Vec<String>,
    /// Move to the trash on delete when possible.
    pub use_trash: bool,
}

impl Default for FileTreeConfig {
    fn default() -> Self {
        FileTreeConfig {
            exclude_globs: vec![
                "**/.git".into(),
                "**/.svn".into(),
                "**/.hg".into(),
                "**/.DS_Store".into(),
                "**/Thumbs.db".into(),
            ],
            use_trash: true,
        }
    }
}

fn build_globs(globs: &[String]) -> GlobSet {
    let mut b = GlobSetBuilder::new();
    for g in globs {
        match Glob::new(g) {
            Ok(g) => {
                b.add(g);
            }
            Err(e) => log::warn!("bad exclude glob {g:?}: {e}"),
        }
    }
    b.build().unwrap_or_else(|_| GlobSet::empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOp {
    CreateFile,
    CreateDir,
    Rename,
    Delete,
    Copy,
    Move,
}

/// Completion notice for an asynchronous file operation.
#[derive(Debug, Clone)]
pub struct OpOutcome {
    pub id: u64,
    pub op: FileOp,
    /// Source (or the created path for create ops).
    pub path: PathBuf,
    /// Destination for rename/copy/move.
    pub dest: Option<PathBuf>,
    pub result: Result<(), String>,
    /// For `Delete`: whether the item went to the trash (false = permanent).
    pub trashed: bool,
    /// For `Copy` / `Move`: entries that were not copied because they are not regular
    /// files, directories or symlinks (FIFOs, sockets, devices — copying a FIFO would block).
    pub skipped: Vec<PathBuf>,
}

struct RawEntry {
    /// Real file name; the identity of the entry (paths are built from this).
    os_name: std::ffi::OsString,
    /// Lossy name for display and sorting only.
    name: String,
    kind: EntryKind,
    is_dir: bool,
    ignored: bool,
}

enum Req {
    Load { id: u32, path: PathBuf, parent_ignored: bool, limit: usize },
    SetExclude(Arc<GlobSet>),
}

enum Msg {
    Loaded { id: u32, path: PathBuf, result: Result<Listing, String> },
    Op(OpOutcome),
}

/// One (possibly partial) directory listing.
struct Listing {
    entries: Vec<RawEntry>,
    /// Entries beyond the limit (counted, not held).
    more: usize,
}

struct Node {
    entry: Entry,
    /// Entries to list (grows by [`DIR_CHUNK`] with each [`FileTree::load_more`]).
    limit: usize,
    /// Entries not listed (the "N more…" row).
    more: usize,
    parent: Option<u32>,
    children: Vec<u32>,
    expanded: bool,
    loaded: bool,
    in_flight: bool,
    stale: bool,
    alive: bool,
}

pub struct FileTree {
    root: PathBuf,
    nodes: Vec<Node>,
    free: Vec<u32>,
    by_path: HashMap<PathBuf, u32>,
    rows: Vec<Row>,
    revision: u64,
    req_tx: Sender<Req>,
    msg_rx: Receiver<Msg>,
    msg_tx: Sender<Msg>,
    waker: Waker,
    watcher: Option<Watcher>,
    config: FileTreeConfig,
    pending_reveals: Vec<PathBuf>,
    outcomes: Vec<OpOutcome>,
    next_op: Arc<AtomicU64>,
    /// Operations spawned and not yet finished (`has_pending_ops`).
    ops_pending: usize,
}

fn load_dir(
    root: &Path,
    dir: &Path,
    excludes: &GlobSet,
    parent_ignored: bool,
    limit: usize,
) -> Result<Listing, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut all = Vec::new();
    let mut more = 0usize;
    for e in rd.flatten() {
        if all.len() >= limit {
            // Count the rest without holding it.
            more += 1;
            continue;
        }
        let os_name = e.file_name();
        let name = os_name.to_string_lossy().into_owned();
        let path = e.path();
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if excludes.is_match(rel) {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        let (kind, is_dir) = if ft.is_symlink() {
            let d = std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false);
            (EntryKind::Symlink, d)
        } else if ft.is_dir() {
            (EntryKind::Dir, true)
        } else {
            (EntryKind::File, false)
        };
        all.push(RawEntry { os_name, name, kind, is_dir, ignored: parent_ignored });
    }
    // A FIFO / device ignore file would block the loader thread that opens it.
    let ignore_safe = dir.ancestors().take_while(|a| a.starts_with(root)).all(crate::safe_read::ignore_files_ok);
    if !parent_ignored && !all.is_empty() && ignore_safe {
        // Anything the ignore-aware walker skips is ignored.
        let mut visible: HashSet<std::ffi::OsString> = HashSet::new();
        let walker = ignore::WalkBuilder::new(dir)
            .max_depth(Some(1))
            .hidden(false)
            .require_git(false)
            .build();
        let listed: HashSet<&std::ffi::OsStr> = all.iter().map(|r| r.os_name.as_os_str()).collect();
        for ent in walker.flatten() {
            if ent.depth() == 1 && listed.contains(ent.file_name()) {
                visible.insert(ent.file_name().to_os_string());
            }
        }
        for r in &mut all {
            r.ignored = !visible.contains(&r.os_name);
        }
    }
    all.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| natural_cmp(&a.name, &b.name))
            .then_with(|| a.os_name.cmp(&b.os_name))
    });
    Ok(Listing { entries: all, more })
}

fn loader_thread(root: PathBuf, rx: Receiver<Req>, tx: Sender<Msg>, waker: Waker, mut excludes: Arc<GlobSet>) {
    while let Ok(req) = rx.recv() {
        match req {
            Req::SetExclude(g) => excludes = g,
            Req::Load { id, path, parent_ignored, limit } => {
                let result = load_dir(&root, &path, &excludes, parent_ignored, limit);
                if tx.send(Msg::Loaded { id, path, result }).is_err() {
                    return;
                }
                waker();
            }
        }
    }
}

impl FileTree {
    pub fn new(root: PathBuf, config: FileTreeConfig, waker: Waker) -> FileTree {
        let (req_tx, req_rx) = unbounded();
        let (msg_tx, msg_rx) = unbounded();
        let excludes = Arc::new(build_globs(&config.exclude_globs));
        {
            let (root, tx, waker) = (root.clone(), msg_tx.clone(), waker.clone());
            let spawned = std::thread::Builder::new()
                .name("ferrum-tree-loader".into())
                .spawn(move || loader_thread(root, req_rx, tx, waker, excludes));
            if let Err(e) = spawned {
                log::error!("cannot spawn tree loader: {e}");
            }
        }
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());
        let root_node = Node {
            entry: Entry {
                name,
                path: root.clone(),
                kind: EntryKind::Dir,
                is_dir: true,
                is_ignored: false,
                hidden: false,
            },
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
        let mut t = FileTree {
            root,
            nodes: vec![root_node],
            free: vec![],
            by_path,
            rows: vec![],
            revision: 0,
            req_tx,
            msg_rx,
            msg_tx,
            waker,
            watcher: None,
            config,
            pending_reveals: vec![],
            outcomes: vec![],
            next_op: Arc::new(AtomicU64::new(1)),
            ops_pending: 0,
        };
        t.request_load(0);
        t
    }

    /// Attach a watcher: expanded directories are (un)watched automatically.
    pub fn set_watcher(&mut self, w: Watcher) {
        self.watcher = Some(w);
        self.watch_subtree(0);
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn root_entry(&self) -> &Entry {
        &self.nodes[0].entry
    }

    /// Flattened visible rows (root excluded). Rebuilt only when the tree changes.
    pub fn visible_rows(&self) -> &[Row] {
        &self.rows
    }

    /// Bumped whenever `visible_rows` changes.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn entry(&self, id: EntryId) -> &Entry {
        &self.nodes[id.0 as usize].entry
    }

    pub fn entry_id(&self, path: &Path) -> Option<EntryId> {
        self.by_path.get(path).map(|&i| EntryId(i))
    }

    /// Index of `path` in `visible_rows()` if currently visible.
    pub fn row_index(&self, path: &Path) -> Option<usize> {
        let id = self.entry_id(path)?;
        self.rows.iter().position(|r| r.entry_id == id)
    }

    pub fn is_expanded(&self, path: &Path) -> bool {
        self.by_path.get(path).is_some_and(|&i| self.nodes[i as usize].expanded)
    }

    pub fn expanded_paths(&self) -> Vec<PathBuf> {
        self.nodes
            .iter()
            .skip(1)
            .filter(|n| n.alive && n.expanded && n.entry.is_dir)
            .map(|n| n.entry.path.clone())
            .collect()
    }

    pub fn set_exclude_globs(&mut self, globs: Vec<String>) {
        self.config.exclude_globs = globs;
        let _ = self.req_tx.send(Req::SetExclude(Arc::new(build_globs(&self.config.exclude_globs))));
        self.refresh_all();
    }

    pub fn set_use_trash(&mut self, v: bool) {
        self.config.use_trash = v;
    }

    // ---- expansion -------------------------------------------------------

    pub fn expand(&mut self, path: &Path) {
        let Some(&id) = self.by_path.get(path) else { return };
        if !self.nodes[id as usize].entry.is_dir {
            return;
        }
        self.nodes[id as usize].expanded = true;
        // Always refresh on (re)expansion: events were not watched while collapsed.
        self.request_load(id);
        self.watch_subtree(id);
        self.rebuild_rows();
    }

    pub fn collapse(&mut self, path: &Path) {
        let Some(&id) = self.by_path.get(path) else { return };
        if id == 0 {
            return;
        }
        self.nodes[id as usize].expanded = false;
        self.unwatch_subtree(id);
        self.rebuild_rows();
    }

    pub fn toggle(&mut self, path: &Path) {
        if self.is_expanded(path) {
            self.collapse(path);
        } else {
            self.expand(path);
        }
    }

    /// Expand all ancestors of `path` (loading them as needed). Returns the
    /// entry id if it is already known; otherwise the reveal completes after
    /// the directory listings arrive via `poll`.
    pub fn reveal(&mut self, path: &Path) -> Option<EntryId> {
        if !self.step_reveal(path) && !self.pending_reveals.iter().any(|p| p == path) {
            self.pending_reveals.push(path.to_path_buf());
        }
        self.rebuild_rows();
        self.entry_id(path)
    }

    /// Returns true when the reveal is finished (or impossible).
    fn step_reveal(&mut self, target: &Path) -> bool {
        let Ok(rel) = target.strip_prefix(&self.root) else { return true };
        let comps: Vec<_> = rel.components().map(|c| c.as_os_str().to_os_string()).collect();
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
            path.push(c);
            match self.by_path.get(&path) {
                Some(&ch) => cur = ch,
                None => return true,
            }
        }
        true
    }

    // ---- loading ---------------------------------------------------------

    fn parent_ignored(&self, id: u32) -> bool {
        self.nodes[id as usize].entry.is_ignored
    }

    fn request_load(&mut self, id: u32) {
        let n = &mut self.nodes[id as usize];
        if n.in_flight {
            n.stale = true;
            return;
        }
        n.in_flight = true;
        let path = n.entry.path.clone();
        let limit = n.limit;
        let pi = self.parent_ignored(id);
        let _ = self.req_tx.send(Req::Load { id, path, parent_ignored: pi, limit });
    }

    /// List the next [`DIR_CHUNK`] entries of directory `path` (the "N more…" row).
    pub fn load_more(&mut self, path: &Path) {
        if let Some(&id) = self.by_path.get(path) {
            let n = &mut self.nodes[id as usize];
            if n.more > 0 {
                n.limit = n.limit.saturating_add(DIR_CHUNK);
                self.request_load(id);
            }
        }
    }

    /// Re-list every loaded directory.
    pub fn refresh_all(&mut self) {
        let ids: Vec<u32> = (0..self.nodes.len() as u32)
            .filter(|&i| self.nodes[i as usize].alive && self.nodes[i as usize].loaded)
            .collect();
        for id in ids {
            self.request_load(id);
        }
    }

    pub fn refresh_dir(&mut self, path: &Path) {
        if let Some(&id) = self.by_path.get(path)
            && (self.nodes[id as usize].loaded || self.nodes[id as usize].in_flight) {
                self.request_load(id);
            }
    }

    /// Consume watcher events; affected, already-loaded directories are re-listed.
    pub fn apply_events(&mut self, events: &[FsEvent]) {
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        for ev in events {
            let known_dir = self.by_path.get(&ev.path).is_some_and(|&i| self.nodes[i as usize].entry.is_dir);
            if ev.kind == FsEventKind::Modified && !known_dir {
                continue;
            }
            if let Some(p) = ev.path.parent() {
                dirs.insert(p.to_path_buf());
            }
            if known_dir {
                // A directory we show was removed/replaced/renamed: re-list it
                // and make sure it is watched again (the kernel dropped the old watch).
                dirs.insert(ev.path.clone());
                if let (Some(w), Some(&i)) = (&self.watcher, self.by_path.get(&ev.path))
                    && self.nodes[i as usize].expanded
                    && ev.path.is_dir()
                {
                    w.watch_dir(&ev.path);
                }
            }
        }
        for d in dirs {
            self.refresh_dir(&d);
        }
    }

    /// Drain background results. Returns true if the visible rows changed.
    pub fn poll(&mut self) -> bool {
        let before = self.revision;
        let mut changed = false;
        while let Ok(msg) = self.msg_rx.try_recv() {
            changed = true;
            match msg {
                Msg::Loaded { id, path, result } => self.apply_loaded(id, path, result),
                Msg::Op(o) => self.finish_op(o),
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

    pub fn take_outcomes(&mut self) -> Vec<OpOutcome> {
        std::mem::take(&mut self.outcomes)
    }

    fn apply_loaded(&mut self, id: u32, path: PathBuf, result: Result<Listing, String>) {
        let idx = id as usize;
        if idx >= self.nodes.len() || !self.nodes[idx].alive || self.nodes[idx].entry.path != path {
            return;
        }
        self.nodes[idx].in_flight = false;
        let (raws, more) = match result {
            Ok(r) => (r.entries, r.more),
            Err(e) => {
                log::debug!("list {} failed: {e}", path.display());
                (Vec::new(), 0)
            }
        };
        self.nodes[idx].more = more;
        let old: Vec<u32> = std::mem::take(&mut self.nodes[idx].children);
        // Identity is the real OS file name, never the lossy display name.
        let mut by_name: HashMap<std::ffi::OsString, u32> = old
            .iter()
            .filter_map(|&c| {
                let n = self.nodes[c as usize].entry.path.file_name()?.to_os_string();
                Some((n, c))
            })
            .collect();
        let mut children = Vec::with_capacity(raws.len());
        for r in raws {
            if let Some(c) = by_name.remove(&r.os_name) {
                let n = &mut self.nodes[c as usize];
                if n.entry.kind == r.kind && n.entry.is_dir == r.is_dir {
                    n.entry.is_ignored = r.ignored;
                    children.push(c);
                    continue;
                }
                self.remove_subtree(c);
            }
            let p = path.join(&r.os_name);
            let hidden = r.name.starts_with('.');
            let node = Node {
                entry: Entry {
                    name: r.name,
                    path: p,
                    kind: r.kind,
                    is_dir: r.is_dir,
                    is_ignored: r.ignored,
                    hidden,
                },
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
                && self.is_visible_chain(id) {
                    w.watch_dir(&path);
                }
        if self.nodes[idx].stale {
            self.nodes[idx].stale = false;
            self.request_load(id);
        }
        // Expanded children that survived a refresh and were never loaded.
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
                && let Some(w) = &self.watcher {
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
        // Stack items: (node, depth, is the "N more…" row of that node).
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

    // ---- file operations (asynchronous) -----------------------------------

    fn spawn_op(
        &mut self,
        op: FileOp,
        path: PathBuf,
        dest: Option<PathBuf>,
        work: impl FnOnce() -> Result<(bool, Vec<PathBuf>), String> + Send + 'static,
    ) -> u64 {
        let id = self.next_op.fetch_add(1, Ordering::SeqCst);
        self.ops_pending += 1;
        let tx = self.msg_tx.clone();
        let waker = self.waker.clone();
        std::thread::spawn(move || {
            let r = work();
            let (result, trashed, skipped) = match r {
                Ok((t, s)) => (Ok(()), t, s),
                Err(e) => (Err(e), false, Vec::new()),
            };
            let _ = tx.send(Msg::Op(OpOutcome { id, op, path, dest, result, trashed, skipped }));
            waker();
        });
        id
    }

    /// File operations (create / rename / delete / copy / move) still running.
    pub fn has_pending_ops(&self) -> bool {
        self.ops_pending > 0
    }

    fn finish_op(&mut self, o: OpOutcome) {
        self.ops_pending = self.ops_pending.saturating_sub(1);
        if o.result.is_ok() {
            let mut touched = vec![];
            if let Some(p) = o.path.parent() {
                touched.push(p.to_path_buf());
            }
            if let Some(d) = &o.dest
                && let Some(p) = d.parent() {
                    touched.push(p.to_path_buf());
                }
            if (o.op == FileOp::Copy || o.op == FileOp::Move)
                && let Some(d) = &o.dest {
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

    pub fn create_file(&mut self, path: &Path) -> u64 {
        let p = path.to_path_buf();
        self.spawn_op(FileOp::CreateFile, p.clone(), None, move || {
            // Windows: `nul`, `com1.txt`, `a:stream` are devices / streams, not files.
            if let Some(why) = ferrum_platform::paths::io_refusal(&p) {
                return Err(why);
            }
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
                .map(|_| (false, Vec::new()))
                .map_err(|e| e.to_string())
        })
    }

    pub fn create_dir(&mut self, path: &Path) -> u64 {
        let p = path.to_path_buf();
        self.spawn_op(FileOp::CreateDir, p.clone(), None, move || {
            if let Some(why) = ferrum_platform::paths::io_refusal(&p) {
                return Err(why);
            }
            if p.exists() {
                return Err("already exists".into());
            }
            std::fs::create_dir_all(&p).map(|_| (false, Vec::new())).map_err(|e| e.to_string())
        })
    }

    /// Rename within the same directory; `new_name` must be a plain file name.
    pub fn rename(&mut self, path: &Path, new_name: &str) -> u64 {
        let from = path.to_path_buf();
        let to = from.with_file_name(new_name);
        let bad = new_name.is_empty()
            || new_name.contains(['/', '\\'])
            || new_name == "."
            || new_name == ".."
            || (cfg!(windows) && ferrum_platform::winpath::invalid_file_name(new_name).is_some());
        let to2 = to.clone();
        self.spawn_op(FileOp::Rename, from.clone(), Some(to), move || {
            if bad {
                return Err("invalid file name".into());
            }
            // `paths::eq`: on Windows a case-only rename names the same file.
            if to2.exists() && !ferrum_platform::paths::eq(&to2, &from) {
                return Err("a file with that name already exists".into());
            }
            std::fs::rename(&from, &to2).map(|_| (false, Vec::new())).map_err(|e| e.to_string())
        })
    }

    /// Delete (to the trash when configured and possible; the outcome's
    /// `trashed` flag reports which happened).
    pub fn delete(&mut self, path: &Path) -> u64 {
        let use_trash = self.config.use_trash;
        self.delete_impl(path, !use_trash)
    }

    pub fn delete_permanently(&mut self, path: &Path) -> u64 {
        self.delete_impl(path, true)
    }

    fn delete_impl(&mut self, path: &Path, permanent: bool) -> u64 {
        let p = path.to_path_buf();
        self.spawn_op(FileOp::Delete, p.clone(), None, move || {
            if !permanent {
                return trash::delete(&p).map(|_| (true, Vec::new())).map_err(|e| e.to_string());
            }
            let md = std::fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
            let r = if md.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            r.map(|_| (false, Vec::new())).map_err(|e| e.to_string())
        })
    }

    /// Copy `src` into directory `dest_dir` (a " copy" suffix is added on name clash).
    pub fn copy(&mut self, src: &Path, dest_dir: &Path) -> u64 {
        let (src, dd) = (src.to_path_buf(), dest_dir.to_path_buf());
        let dest = dd.join(src.file_name().unwrap_or_default());
        self.spawn_op(FileOp::Copy, src.clone(), Some(dest), move || {
            copy_into(&src, &dd).map(|skipped| (false, skipped))
        })
    }

    /// Move `src` into directory `dest_dir`.
    pub fn move_to(&mut self, src: &Path, dest_dir: &Path) -> u64 {
        let (src, dd) = (src.to_path_buf(), dest_dir.to_path_buf());
        let dest = dd.join(src.file_name().unwrap_or_default());
        self.spawn_op(FileOp::Move, src.clone(), Some(dest.clone()), move || {
            move_into(&src, &dest).map(|_| (false, Vec::new()))
        })
    }
}

fn unique_dest(dir: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    for n in 1.. {
        let suffix = if n == 1 { " copy".to_string() } else { format!(" copy {n}") };
        let cand = dir.join(format!("{stem}{suffix}{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

/// Copy one regular file without ever blocking on a special file: the source is opened
/// `O_NONBLOCK` and must still be a regular file once open. `Ok(false)` = not regular
/// (skipped).
fn copy_regular(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if ferrum_platform::paths::io_refusal(src).is_some() {
        return Ok(false);
    }
    let mut f = ferrum_platform::fsx::open_read(src, true)?;
    let md = f.metadata()?;
    if !md.is_file() || !ferrum_platform::fsid::is_disk_file(&f)? {
        return Ok(false);
    }
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    std::io::copy(&mut f, &mut out)?;
    let _ = out.set_permissions(md.permissions());
    Ok(true)
}

/// Copy `src` to `dst` recursively. Symlinks are recreated (never followed); entries that
/// are not regular files / directories / symlinks (FIFO, socket, device) are skipped and
/// collected in `skipped`.
fn copy_recursive(src: &Path, dst: &Path, skipped: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let md = std::fs::symlink_metadata(src)?;
    if md.file_type().is_symlink() {
        // Recreated, never followed. Windows: creating a link needs Developer Mode or the
        // symlink privilege; without it the link is skipped (never copied through).
        return match ferrum_platform::fsx::copy_link(src, dst) {
            Err(e) if cfg!(windows) => {
                log::info!("cannot recreate link {}: {e}", src.display());
                skipped.push(src.to_path_buf());
                Ok(())
            }
            r => r,
        };
    }
    if md.is_dir() {
        std::fs::create_dir(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_recursive(&e.path(), &dst.join(e.file_name()), skipped)?;
        }
        Ok(())
    } else if md.is_file() {
        if !copy_regular(src, dst)? {
            skipped.push(src.to_path_buf());
        }
        Ok(())
    } else {
        skipped.push(src.to_path_buf());
        Ok(())
    }
}

fn copy_into(src: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let name = src.file_name().ok_or("invalid source")?;
    if ferrum_platform::paths::starts_with(dest_dir, src) && src.is_dir() {
        return Err("cannot copy a folder into itself".into());
    }
    let dst = unique_dest(dest_dir, name);
    let mut skipped = Vec::new();
    copy_recursive(src, &dst, &mut skipped).map_err(|e| e.to_string())?;
    Ok(skipped)
}

fn move_into(src: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        return Err("destination already exists".into());
    }
    if ferrum_platform::paths::starts_with(dest, src) {
        return Err("cannot move a folder into itself".into());
    }
    if std::fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    // Cross-device: copy then remove (never remove a source with entries left behind).
    let mut skipped = Vec::new();
    copy_recursive(src, dest, &mut skipped).map_err(|e| e.to_string())?;
    if !skipped.is_empty() {
        return Err(format!(
            "copied, but {} special file(s) (FIFO / socket / device) could not be moved; the source was kept: {}",
            skipped.len(),
            skipped.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    let md = std::fs::symlink_metadata(src).map_err(|e| e.to_string())?;
    let r = if md.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
    r.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use std::fs;
    use std::time::Duration;

    fn names(t: &FileTree) -> Vec<(usize, String)> {
        t.visible_rows().iter().map(|r| (r.depth, t.entry(r.entry_id).name.clone())).collect()
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    fn wait_op(t: &mut FileTree, id: u64) -> OpOutcome {
        let mut out = None;
        assert!(wait_until(5, || {
            t.poll();
            for o in t.take_outcomes() {
                if o.id == id {
                    out = Some(o);
                }
            }
            out.is_some()
        }));
        out.unwrap()
    }

    fn mk(dir: &Path) -> FileTree {
        FileTree::new(dir.to_path_buf(), FileTreeConfig::default(), noop_waker())
    }

    fn settle(t: &mut FileTree, f: impl Fn(&FileTree) -> bool) {
        assert!(wait_until(5, || {
            t.poll();
            f(t)
        }), "tree did not settle: {:?}", names(t));
    }

    #[test]
    fn lazy_loading_and_ordering() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        for f in ["b.txt", "A.txt", "file10", "file2", ".hidden"] {
            fs::write(r.join(f), "").unwrap();
        }
        fs::create_dir(r.join("zdir")).unwrap();
        fs::create_dir(r.join("Adir")).unwrap();
        fs::create_dir(r.join(".git")).unwrap();
        fs::write(r.join("zdir/inner.txt"), "").unwrap();
        fs::write(r.join("zdir/deep.txt"), "").unwrap();
        let mut t = mk(&r);
        settle(&mut t, |t| !t.visible_rows().is_empty());
        let n: Vec<String> = names(&t).into_iter().map(|x| x.1).collect();
        assert_eq!(n, ["Adir", "zdir", ".hidden", "A.txt", "b.txt", "file2", "file10"]);
        // zdir not loaded yet.
        assert!(t.visible_rows().iter().all(|r| r.depth == 0));
        let hidden = t.entry_id(&r.join(".hidden")).unwrap();
        assert!(t.entry(hidden).hidden);

        let rev = t.revision();
        t.expand(&r.join("zdir"));
        settle(&mut t, |t| t.visible_rows().len() == 9);
        assert!(t.revision() > rev);
        let n = names(&t);
        assert_eq!(n[2], (1, "deep.txt".into()));
        assert_eq!(n[3], (1, "inner.txt".into()));
        t.collapse(&r.join("zdir"));
        assert_eq!(t.visible_rows().len(), 7);
        t.toggle(&r.join("zdir"));
        assert!(t.is_expanded(&r.join("zdir")));
    }

    #[test]
    fn ignored_flag_and_reveal() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::write(r.join(".gitignore"), "*.log\nbuild/\n").unwrap();
        fs::write(r.join("a.log"), "").unwrap();
        fs::write(r.join("b.rs"), "").unwrap();
        fs::create_dir_all(r.join("build/sub")).unwrap();
        fs::write(r.join("build/sub/x.o"), "").unwrap();
        fs::create_dir_all(r.join("src/a/b")).unwrap();
        fs::write(r.join("src/a/b/c.rs"), "").unwrap();
        let mut t = mk(&r);
        settle(&mut t, |t| !t.visible_rows().is_empty());
        let ig = |t: &FileTree, p: &str| t.entry(t.entry_id(&r.join(p)).unwrap()).is_ignored;
        assert!(ig(&t, "a.log"));
        assert!(ig(&t, "build"));
        assert!(!ig(&t, "b.rs"));
        assert!(!ig(&t, "src"));

        let target = r.join("src/a/b/c.rs");
        t.reveal(&target);
        settle(&mut t, |t| t.row_index(&target).is_some());
        assert_eq!(t.visible_rows()[t.row_index(&target).unwrap()].depth, 3);

        // Children of ignored directories inherit the flag.
        t.expand(&r.join("build"));
        settle(&mut t, |t| t.entry_id(&r.join("build/sub")).is_some());
        assert!(ig(&t, "build/sub"));
    }

    #[test]
    fn fs_events_refresh() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::write(r.join("a.txt"), "").unwrap();
        let w = Watcher::new(noop_waker()).unwrap();
        let mut t = mk(&r);
        t.set_watcher(w.clone());
        settle(&mut t, |t| t.visible_rows().len() == 1);
        fs::write(r.join("new.txt"), "").unwrap();
        assert!(wait_until(5, || {
            let ev = w.poll();
            t.apply_events(&ev);
            t.poll();
            t.visible_rows().len() == 2
        }));
        fs::remove_file(r.join("a.txt")).unwrap();
        assert!(wait_until(5, || {
            let ev = w.poll();
            t.apply_events(&ev);
            t.poll();
            t.visible_rows().len() == 1
        }));
        // Excluded .git never shows up.
        fs::create_dir(r.join(".git")).unwrap();
        t.refresh_dir(&r);
        std::thread::sleep(std::time::Duration::from_millis(100));
        settle(&mut t, |t| t.visible_rows().len() == 1);
    }

    #[test]
    fn file_operations() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::create_dir(r.join("dir")).unwrap();
        fs::write(r.join("a.txt"), "hello").unwrap();
        let mut t = mk(&r);
        t.set_use_trash(false);
        settle(&mut t, |t| t.visible_rows().len() == 2);

        let done = |t: &mut FileTree, id: u64| -> OpOutcome {
            let mut out = None;
            assert!(wait_until(5, || {
                t.poll();
                for o in t.take_outcomes() {
                    if o.id == id {
                        out = Some(o);
                    }
                }
                out.is_some()
            }));
            out.unwrap()
        };

        let id = t.create_file(&r.join("dir/new.txt"));
        assert!(done(&mut t, id).result.is_ok());
        assert!(r.join("dir/new.txt").exists());
        // Newly created file is revealed.
        settle(&mut t, |t| t.row_index(&r.join("dir/new.txt")).is_some());

        let id = t.rename(&r.join("a.txt"), "b.txt");
        assert!(done(&mut t, id).result.is_ok());
        settle(&mut t, |t| t.entry_id(&r.join("b.txt")).is_some() && t.entry_id(&r.join("a.txt")).is_none());
        let id = t.rename(&r.join("b.txt"), "x/y");
        assert!(done(&mut t, id).result.is_err());

        let id = t.copy(&r.join("b.txt"), &r);
        assert!(done(&mut t, id).result.is_ok());
        assert_eq!(fs::read_to_string(r.join("b copy.txt")).unwrap(), "hello");

        let id = t.move_to(&r.join("b copy.txt"), &r.join("dir"));
        assert!(done(&mut t, id).result.is_ok());
        assert!(r.join("dir/b copy.txt").exists() && !r.join("b copy.txt").exists());

        let id = t.create_dir(&r.join("dir/sub"));
        assert!(done(&mut t, id).result.is_ok());
        let id = t.copy(&r.join("dir"), &r.join("dir/sub"));
        assert!(done(&mut t, id).result.is_err());

        let id = t.delete(&r.join("dir"));
        let o = done(&mut t, id);
        assert!(o.result.is_ok() && !o.trashed);
        assert!(!r.join("dir").exists());
        settle(&mut t, |t| t.entry_id(&r.join("dir")).is_none());
    }

    #[cfg(unix)]
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "APFS refuses file names that are not UTF-8 (EILSEQ)")]
    fn non_utf8_names_keep_real_path_identity() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let bad1 = r.join(std::ffi::OsStr::from_bytes(b"bad\xffname"));
        let bad2 = r.join(std::ffi::OsStr::from_bytes(b"bad\xfename"));
        fs::write(&bad1, "").unwrap();
        fs::write(&bad2, "").unwrap();
        let mut t = mk(&r);
        t.set_use_trash(false);
        settle(&mut t, |t| t.visible_rows().len() == 2);
        // Two distinct invalid names stay two distinct nodes with real paths.
        assert!(t.entry_id(&bad1).is_some() && t.entry_id(&bad2).is_some());
        for row in t.visible_rows() {
            let e = t.entry(row.entry_id);
            assert!(e.path.exists(), "{:?} must exist", e.path);
            assert!(!e.is_ignored);
        }
        let id = t.delete_permanently(&bad1);
        assert!(wait_op(&mut t, id).result.is_ok());
        assert!(!bad1.exists() && bad2.exists());
        settle(&mut t, |t| t.entry_id(&bad1).is_none() && t.entry_id(&bad2).is_some());
    }

    #[test]
    fn directory_recreated_is_relisted_and_rewatched() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::create_dir(r.join("src")).unwrap();
        fs::write(r.join("src/a.rs"), "").unwrap();
        let w = Watcher::new(noop_waker()).unwrap();
        let mut t = mk(&r);
        t.set_watcher(w.clone());
        settle(&mut t, |t| t.entry_id(&r.join("src")).is_some());
        t.expand(&r.join("src"));
        settle(&mut t, |t| t.entry_id(&r.join("src/a.rs")).is_some());
        // Like a branch switch: the directory is removed and recreated.
        fs::remove_dir_all(r.join("src")).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        fs::create_dir(r.join("src")).unwrap();
        fs::write(r.join("src/b.rs"), "").unwrap();
        let pump = |t: &mut FileTree| {
            let ev = w.poll();
            t.apply_events(&ev);
            t.poll();
        };
        assert!(wait_until(5, || {
            pump(&mut t);
            t.entry_id(&r.join("src/b.rs")).is_some() && t.entry_id(&r.join("src/a.rs")).is_none()
        }));
        fs::write(r.join("src/new.rs"), "").unwrap();
        assert!(
            wait_until(5, || {
                pump(&mut t);
                t.entry_id(&r.join("src/new.rs")).is_some()
            }),
            "files created after the directory was recreated must appear"
        );
    }

    /// Copying a directory that contains a FIFO must not block the
    /// worker — the FIFO is skipped and reported, everything else is copied.
    #[cfg(unix)]
    #[test]
    fn copy_skips_special_files_without_blocking() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        fs::create_dir_all(r.join("src/inner")).unwrap();
        fs::create_dir_all(r.join("dest")).unwrap();
        fs::write(r.join("src/a.txt"), "a").unwrap();
        fs::write(r.join("src/inner/b.txt"), "b").unwrap();
        let fifo = r.join("src/inner/pipe");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        let mut t = mk(&r);
        let id = t.copy(&r.join("src"), &r.join("dest"));
        let o = wait_op(&mut t, id);
        assert_eq!(o.result, Ok(()));
        assert_eq!(o.skipped, vec![fifo]);
        assert_eq!(fs::read_to_string(r.join("dest/src/a.txt")).unwrap(), "a");
        assert_eq!(fs::read_to_string(r.join("dest/src/inner/b.txt")).unwrap(), "b");
        assert!(!r.join("dest/src/inner/pipe").exists());
    }

    /// A huge directory is listed in chunks of DIR_CHUNK with an "N more…" row;
    /// `load_more` lists the next chunk.
    #[test]
    fn huge_directories_are_listed_in_chunks() {
        let d = tempfile::tempdir().unwrap();
        let r = ferrum_platform::paths::canonicalize(d.path()).unwrap();
        let total = DIR_CHUNK + 7;
        for i in 0..total {
            fs::write(r.join(format!("f{i}")), "").unwrap();
        }
        let mut t = mk(&r);
        settle(&mut t, |t| t.visible_rows().len() == DIR_CHUNK + 1);
        let last = *t.visible_rows().last().unwrap();
        assert_eq!(last.more, 7, "the last row is the N more… row");
        assert_eq!(t.visible_rows().iter().filter(|r| r.more > 0).count(), 1);
        t.load_more(&r);
        settle(&mut t, |t| t.visible_rows().len() == total);
        assert!(t.visible_rows().iter().all(|r| r.more == 0));
    }
}
