//! Workspace services on the window's host. Each type is an enum over the local service
//! (`ferrum_workspace`) and its remote proxy (`ferrum_remote`), with the same command /
//! poll shape and `HostPath` everywhere a path appears. Views use only these types; they
//! never learn which host they are on.

use super::path::HostPath;
use crate::workbench::Waker;
use ferrum_remote::{Connection, RemotePath, RemoteFsEvent};
use ferrum_workspace::git::{BranchEntry, BranchInfo, GitStatusKind, RepoState};
use ferrum_workspace::search::{FileStamp, SearchQuery};
use ferrum_workspace::tree::{FileOp, FileTreeConfig};
use ferrum_workspace::{EntryId, EntryKind, FileFinder, FileTree, FsEvent, GitService, Row, Watcher};
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

// ------------------------------------------------------------------------------- tree

/// One explorer entry, host-neutral.
#[derive(Clone, Debug)]
pub struct HostEntry {
    pub name: String,
    pub path: HostPath,
    pub kind: EntryKind,
    pub is_dir: bool,
    pub is_ignored: bool,
    pub hidden: bool,
}

#[derive(Clone, Debug)]
pub struct HostOpOutcome {
    pub id: u64,
    pub op: FileOp,
    pub path: HostPath,
    pub dest: Option<HostPath>,
    pub result: Result<(), String>,
    pub trashed: bool,
    pub skipped: Vec<HostPath>,
}

pub enum HostTree {
    Local(FileTree),
    Remote(ferrum_remote::RemoteFileTree),
    /// Agent Mode: owns no thread, no watch, no listing; every
    /// query answers empty and every operation is a no-op.
    Dormant,
}

fn l(p: &HostPath) -> Option<&std::path::Path> {
    p.as_local()
}
fn r(p: &HostPath) -> Option<&RemotePath> {
    p.as_remote()
}

impl HostTree {
    /// The Agent Mode variant (owns nothing).
    pub fn is_dormant(&self) -> bool {
        matches!(self, HostTree::Dormant)
    }

    pub fn local(root: PathBuf, cfg: FileTreeConfig, waker: Waker, watcher: Option<&Watcher>) -> HostTree {
        let mut t = FileTree::new(root, cfg, waker);
        // Its own watches: dropped with the tree (a folder switch leaves none behind).
        if let Some(w) = watcher {
            t.set_watcher(w.scoped());
        }
        HostTree::Local(t)
    }

    /// A watcher became available after the folder was opened (it could not be created
    /// then): the explorer of a local folder starts using it.
    pub fn set_local_watcher(&mut self, w: &Watcher) {
        if let HostTree::Local(t) = self {
            t.set_watcher(w.scoped());
        }
    }

    pub fn remote(conn: &Connection, root: RemotePath, cfg: FileTreeConfig, waker: Waker, watcher: Option<&ferrum_remote::RemoteWatcher>) -> HostTree {
        let mut t = ferrum_remote::RemoteFileTree::new(conn, root, cfg, waker);
        if let Some(w) = watcher {
            t.set_watcher(w.clone());
        }
        HostTree::Remote(t)
    }

    pub fn visible_rows(&self) -> &[Row] {
        match self {
            HostTree::Local(t) => t.visible_rows(),
            HostTree::Remote(t) => t.visible_rows(),
            HostTree::Dormant => &[],
        }
    }

    pub fn revision(&self) -> u64 {
        match self {
            HostTree::Local(t) => t.revision(),
            HostTree::Remote(t) => t.revision(),
            HostTree::Dormant => 0,
        }
    }

    pub fn entry(&self, id: EntryId) -> HostEntry {
        match self {
            HostTree::Local(t) => {
                let e = t.entry(id);
                HostEntry { name: e.name.clone(), path: HostPath::Local(e.path.clone()), kind: e.kind, is_dir: e.is_dir, is_ignored: e.is_ignored, hidden: e.hidden }
            }
            HostTree::Remote(t) => {
                let e = t.entry(id);
                HostEntry { name: e.name.clone(), path: HostPath::Remote(e.path.clone()), kind: e.kind, is_dir: e.is_dir, is_ignored: e.is_ignored, hidden: e.hidden }
            }
            // (No rows: no id can name an entry.)
            HostTree::Dormant => HostEntry { name: String::new(), path: HostPath::Local(PathBuf::new()), kind: EntryKind::File, is_dir: false, is_ignored: false, hidden: false },
        }
    }

    /// Path and directory flag of an entry (cheaper than [`HostTree::entry`]).
    pub fn entry_path(&self, id: EntryId) -> HostPath {
        match self {
            HostTree::Local(t) => HostPath::Local(t.entry(id).path.clone()),
            HostTree::Remote(t) => HostPath::Remote(t.entry(id).path.clone()),
            HostTree::Dormant => HostPath::Local(PathBuf::new()),
        }
    }

    pub fn entry_is_dir(&self, path: &HostPath) -> Option<bool> {
        let id = self.entry_id(path)?;
        Some(match self {
            HostTree::Local(t) => t.entry(id).is_dir,
            HostTree::Remote(t) => t.entry(id).is_dir,
            HostTree::Dormant => return None,
        })
    }

    pub fn entry_id(&self, path: &HostPath) -> Option<EntryId> {
        match self {
            HostTree::Local(t) => t.entry_id(l(path)?),
            HostTree::Remote(t) => t.entry_id(r(path)?),
            HostTree::Dormant => None,
        }
    }

    pub fn row_index(&self, path: &HostPath) -> Option<usize> {
        match self {
            HostTree::Local(t) => t.row_index(l(path)?),
            HostTree::Remote(t) => t.row_index(r(path)?),
            HostTree::Dormant => None,
        }
    }

    pub fn is_expanded(&self, path: &HostPath) -> bool {
        match self {
            HostTree::Local(t) => l(path).is_some_and(|p| t.is_expanded(p)),
            HostTree::Remote(t) => r(path).is_some_and(|p| t.is_expanded(p)),
            HostTree::Dormant => false,
        }
    }

    pub fn expanded_paths(&self) -> Vec<HostPath> {
        match self {
            HostTree::Local(t) => t.expanded_paths().into_iter().map(HostPath::Local).collect(),
            HostTree::Remote(t) => t.expanded_paths().into_iter().map(HostPath::Remote).collect(),
            HostTree::Dormant => Vec::new(),
        }
    }

    pub fn set_exclude_globs(&mut self, globs: Vec<String>) {
        match self {
            HostTree::Local(t) => t.set_exclude_globs(globs),
            HostTree::Remote(t) => t.set_exclude_globs(globs),
            HostTree::Dormant => {}
        }
    }

    pub fn set_use_trash(&mut self, v: bool) {
        match self {
            HostTree::Local(t) => t.set_use_trash(v),
            HostTree::Remote(t) => t.set_use_trash(v),
            HostTree::Dormant => {}
        }
    }

    pub fn has_pending_ops(&self) -> bool {
        match self {
            HostTree::Local(t) => t.has_pending_ops(),
            HostTree::Remote(t) => t.has_pending_ops() || t.is_loading(),
            HostTree::Dormant => false,
        }
    }

    pub fn expand(&mut self, p: &HostPath) {
        match self {
            HostTree::Dormant => {}
            HostTree::Local(t) => {
                if let Some(p) = l(p) {
                    t.expand(p)
                }
            }
            HostTree::Remote(t) => {
                if let Some(p) = r(p) {
                    t.expand(p)
                }
            }
        }
    }

    pub fn collapse(&mut self, p: &HostPath) {
        match self {
            HostTree::Dormant => {}
            HostTree::Local(t) => {
                if let Some(p) = l(p) {
                    t.collapse(p)
                }
            }
            HostTree::Remote(t) => {
                if let Some(p) = r(p) {
                    t.collapse(p)
                }
            }
        }
    }

    pub fn toggle(&mut self, p: &HostPath) {
        match self {
            HostTree::Dormant => {}
            HostTree::Local(t) => {
                if let Some(p) = l(p) {
                    t.toggle(p)
                }
            }
            HostTree::Remote(t) => {
                if let Some(p) = r(p) {
                    t.toggle(p)
                }
            }
        }
    }

    pub fn reveal(&mut self, p: &HostPath) {
        match self {
            HostTree::Dormant => {}
            HostTree::Local(t) => {
                if let Some(p) = l(p) {
                    t.reveal(p);
                }
            }
            HostTree::Remote(t) => {
                if let Some(p) = r(p) {
                    t.reveal(p);
                }
            }
        }
    }

    pub fn load_more(&mut self, p: &HostPath) {
        match self {
            HostTree::Dormant => {}
            HostTree::Local(t) => {
                if let Some(p) = l(p) {
                    t.load_more(p)
                }
            }
            HostTree::Remote(t) => {
                if let Some(p) = r(p) {
                    t.load_more(p)
                }
            }
        }
    }

    pub fn refresh_all(&mut self) {
        match self {
            HostTree::Local(t) => t.refresh_all(),
            HostTree::Remote(t) => t.refresh_all(),
            HostTree::Dormant => {}
        }
    }

    pub fn apply_local_events(&mut self, ev: &[FsEvent]) {
        if let HostTree::Local(t) = self {
            t.apply_events(ev)
        }
    }

    pub fn apply_remote_events(&mut self, ev: &[RemoteFsEvent]) {
        if let HostTree::Remote(t) = self {
            t.apply_events(ev)
        }
    }

    pub fn poll(&mut self) -> bool {
        match self {
            HostTree::Local(t) => t.poll(),
            HostTree::Remote(t) => t.poll(),
            HostTree::Dormant => false,
        }
    }

    pub fn take_outcomes(&mut self) -> Vec<HostOpOutcome> {
        match self {
            HostTree::Local(t) => t
                .take_outcomes()
                .into_iter()
                .map(|o| HostOpOutcome {
                    id: o.id,
                    op: o.op,
                    path: HostPath::Local(o.path),
                    dest: o.dest.map(HostPath::Local),
                    result: o.result,
                    trashed: o.trashed,
                    skipped: o.skipped.into_iter().map(HostPath::Local).collect(),
                })
                .collect(),
            HostTree::Remote(t) => t
                .take_outcomes()
                .into_iter()
                .map(|o| HostOpOutcome {
                    id: o.id,
                    op: o.op,
                    path: HostPath::Remote(o.path),
                    dest: o.dest.map(HostPath::Remote),
                    result: o.result,
                    trashed: o.trashed,
                    skipped: o.skipped.into_iter().map(HostPath::Remote).collect(),
                })
                .collect(),
            HostTree::Dormant => Vec::new(),
        }
    }

    /// Run a file operation; a path of the other host (cannot happen through the UI) is a
    /// no-op returning 0.
    fn op(&mut self, p: &HostPath, lf: impl FnOnce(&mut FileTree, &std::path::Path) -> u64, rf: impl FnOnce(&mut ferrum_remote::RemoteFileTree, &RemotePath) -> u64) -> u64 {
        match self {
            HostTree::Local(t) => l(p).map_or(0, |p| lf(t, p)),
            HostTree::Remote(t) => r(p).map_or(0, |p| rf(t, p)),
            HostTree::Dormant => 0,
        }
    }

    pub fn create_file(&mut self, p: &HostPath) -> u64 {
        self.op(p, |t, p| t.create_file(p), |t, p| t.create_file(p))
    }
    pub fn create_dir(&mut self, p: &HostPath) -> u64 {
        self.op(p, |t, p| t.create_dir(p), |t, p| t.create_dir(p))
    }
    pub fn rename(&mut self, p: &HostPath, name: &str) -> u64 {
        self.op(p, |t, p| t.rename(p, name), |t, p| t.rename(p, name))
    }
    pub fn delete(&mut self, p: &HostPath) -> u64 {
        self.op(p, |t, p| t.delete(p), |t, p| t.delete(p))
    }
    pub fn delete_permanently(&mut self, p: &HostPath) -> u64 {
        self.op(p, |t, p| t.delete_permanently(p), |t, p| t.delete_permanently(p))
    }
    pub fn copy(&mut self, src: &HostPath, dest_dir: &HostPath) -> u64 {
        match (self, src, dest_dir) {
            (HostTree::Local(t), HostPath::Local(s), HostPath::Local(d)) => t.copy(s, d),
            (HostTree::Remote(t), HostPath::Remote(s), HostPath::Remote(d)) => t.copy(s, d),
            _ => 0,
        }
    }
    pub fn move_to(&mut self, src: &HostPath, dest_dir: &HostPath) -> u64 {
        match (self, src, dest_dir) {
            (HostTree::Local(t), HostPath::Local(s), HostPath::Local(d)) => t.move_to(s, d),
            (HostTree::Remote(t), HostPath::Remote(s), HostPath::Remote(d)) => t.move_to(s, d),
            _ => 0,
        }
    }
}

// ------------------------------------------------------------------------------- finder

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostMatch {
    pub path: HostPath,
    pub rel_path: String,
    pub score: u32,
    pub match_indices: Vec<u32>,
}

pub enum HostFinder {
    Local(FileFinder),
    Remote(ferrum_remote::RemoteFinder),
    /// Agent Mode: no index, no walk, no thread; no results.
    Dormant,
}

impl HostFinder {
    /// The Agent Mode variant (owns nothing).
    pub fn is_dormant(&self) -> bool {
        matches!(self, HostFinder::Dormant)
    }

    pub fn set_query(&self, q: &str) {
        match self {
            HostFinder::Local(f) => f.set_query(q),
            HostFinder::Remote(f) => f.set_query(q),
            HostFinder::Dormant => {}
        }
    }

    pub fn results_with_query(&self, limit: usize) -> (String, Vec<HostMatch>) {
        match self {
            HostFinder::Local(f) => {
                let (q, v) = f.results_with_query(limit);
                (q, v.into_iter().map(|m| HostMatch { path: HostPath::Local(m.path), rel_path: m.rel_path, score: m.score, match_indices: m.match_indices }).collect())
            }
            HostFinder::Remote(f) => {
                let (q, v) = f.results_with_query(limit);
                (q, v.into_iter().map(|m| HostMatch { path: HostPath::Remote(m.path), rel_path: m.rel_path, score: m.score, match_indices: m.match_indices }).collect())
            }
            HostFinder::Dormant => (String::new(), Vec::new()),
        }
    }

    pub fn results(&self, limit: usize) -> Vec<HostMatch> {
        self.results_with_query(limit).1
    }

    pub fn results_version(&self) -> u64 {
        match self {
            HostFinder::Local(f) => f.results_version(),
            HostFinder::Remote(f) => f.results_version(),
            HostFinder::Dormant => 0,
        }
    }

    pub fn is_indexing(&self) -> bool {
        match self {
            HostFinder::Local(f) => f.is_indexing(),
            // A dead proxy never finishes indexing: do not keep the UI "busy" forever.
            HostFinder::Remote(f) => f.dead().is_none() && f.is_indexing(),
            HostFinder::Dormant => false,
        }
    }

    pub fn file_count(&self) -> usize {
        match self {
            HostFinder::Local(f) => f.file_count(),
            HostFinder::Remote(f) => f.file_count(),
            HostFinder::Dormant => 0,
        }
    }

    pub fn apply_local_events(&self, ev: &[FsEvent]) {
        if let HostFinder::Local(f) = self {
            f.apply_events(ev)
        }
    }

    /// Forward remote watcher events (a no-op when the server feeds the finder itself).
    pub fn apply_remote_events(&self, ev: &[RemoteFsEvent]) {
        if let HostFinder::Remote(f) = self {
            f.apply_events(ev)
        }
    }

    pub fn refresh(&self) {
        match self {
            HostFinder::Local(f) => f.refresh(),
            HostFinder::Remote(f) => f.refresh(),
            HostFinder::Dormant => {}
        }
    }
}

// ------------------------------------------------------------------------------- git

/// Host-neutral status of one path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostGitStatus {
    pub kind: GitStatusKind,
    pub staged: bool,
    pub index: Option<GitStatusKind>,
    pub worktree: Option<GitStatusKind>,
    pub renamed_from: Option<HostPath>,
}

/// Host-neutral repository state (what the SCM view, decorations and gutter read).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRepoState {
    pub root: HostPath,
    pub opened_root: Option<HostPath>,
    pub branch: BranchInfo,
    pub statuses: HashMap<HostPath, HostGitStatus>,
}

impl HostRepoState {
    pub fn from_local(s: &RepoState) -> HostRepoState {
        HostRepoState {
            root: HostPath::Local(s.root.clone()),
            opened_root: s.opened_root.clone().map(HostPath::Local),
            branch: s.branch.clone(),
            statuses: s
                .statuses
                .iter()
                .map(|(p, st)| {
                    (
                        HostPath::Local(p.clone()),
                        HostGitStatus {
                            kind: st.kind,
                            staged: st.staged,
                            index: st.index,
                            worktree: st.worktree,
                            renamed_from: st.renamed_from.clone().map(HostPath::Local),
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn from_remote(s: &ferrum_remote::RemoteRepoState) -> HostRepoState {
        HostRepoState {
            root: HostPath::Remote(s.root.clone()),
            opened_root: s.opened_root.clone().map(HostPath::Remote),
            branch: s.branch.clone(),
            statuses: s
                .statuses
                .iter()
                .map(|(p, st)| {
                    (
                        HostPath::Remote(p.clone()),
                        HostGitStatus {
                            kind: st.kind,
                            staged: st.staged,
                            index: st.index,
                            worktree: st.worktree,
                            renamed_from: st.renamed_from.clone().map(HostPath::Remote),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Path spelled under the opened root -> the canonical root's spelling.
    pub fn canonical_path(&self, path: &HostPath) -> HostPath {
        if let Some(o) = &self.opened_root
            && let Some(rest) = path.relative_to(o)
        {
            return if rest.is_empty() { self.root.clone() } else { self.root.join(&rest) };
        }
        path.clone()
    }

    /// Status of a file, including "inside an untracked / ignored directory".
    pub fn status_of(&self, path: &HostPath) -> Option<HostGitStatus> {
        let p = self.canonical_path(path);
        if let Some(s) = self.statuses.get(&p) {
            return Some(s.clone());
        }
        let mut cur = p.parent();
        while let Some(d) = cur {
            if !d.starts_with(&self.root) {
                break;
            }
            if let Some(s) = self.statuses.get(&d)
                && matches!(s.kind, GitStatusKind::Untracked | GitStatusKind::Ignored)
            {
                return Some(s.clone());
            }
            cur = d.parent();
        }
        None
    }
}

/// Results of git work done by the remote service (locally the SCM runs these on its own
/// worker threads; remotely they come back on the git channel).
#[derive(Clone, Debug)]
pub enum HostGitResult {
    Op { op: ferrum_workspace::git::GitOp, result: Result<(), String> },
    Branches(Vec<BranchEntry>),
    HeadContent { path: HostPath, content: Option<String> },
    /// Remote `git init` finished.
    Init(Result<(), String>),
    /// A remote network operation ended (`scm::sync`).
    Net { id: u64, outcome: ferrum_workspace::git::net::NetOutcome },
    /// A remote worktree request ended: `json` is its `worktrees::ops::Response`.
    Worktrees { id: u64, json: String },
}

pub enum HostGit {
    Local {
        svc: GitService,
        state: Option<Arc<HostRepoState>>,
        seen: Option<Arc<RepoState>>,
        /// Why the repository could not be read (`GitEvent::Problem`).
        problem: Option<ferrum_workspace::git::RepoProblem>,
        /// The first read is slow (`GitEvent::Slow`).
        slow: bool,
        /// Discovery found no repository (`GitEvent::Repo(None)`).
        no_repo: bool,
    },
    Remote {
        svc: ferrum_remote::RemoteGit,
        state: Option<Arc<HostRepoState>>,
        /// Why the repository could not be read (`RemoteGitEvent::Problem`, protocol 18).
        problem: Option<ferrum_workspace::git::RepoProblem>,
        /// The first read is slow (`RemoteGitEvent::Slow`, protocol 18).
        slow: bool,
        results: Vec<HostGitResult>,
        no_repo: bool,
    },
    /// Agent Mode: no repository, no watch, never a `git` process.
    Dormant,
}

impl HostGit {
    /// The Agent Mode variant (owns nothing).
    pub fn is_dormant(&self) -> bool {
        matches!(self, HostGit::Dormant)
    }

    pub fn local(root: PathBuf, waker: Waker, watcher: Option<&Watcher>) -> HostGit {
        HostGit::Local { svc: GitService::new(root, waker, watcher.map(Watcher::scoped)), state: None, seen: None, problem: None, slow: false, no_repo: false }
    }

    pub fn remote(svc: ferrum_remote::RemoteGit) -> HostGit {
        HostGit::Remote { svc, state: None, problem: None, slow: false, results: Vec::new(), no_repo: false }
    }

    pub fn set_trusted(&mut self, trusted: bool) {
        match self {
            HostGit::Local { svc, .. } => svc.set_trusted(trusted),
            HostGit::Remote { svc, .. } => svc.set_trusted(trusted),
            HostGit::Dormant => {}
        }
    }

    pub fn is_trusted(&self) -> bool {
        match self {
            HostGit::Local { svc, .. } => svc.is_trusted(),
            HostGit::Remote { svc, .. } => svc.is_trusted(),
            HostGit::Dormant => false,
        }
    }

    pub fn state(&self) -> Option<&Arc<HostRepoState>> {
        match self {
            HostGit::Local { state, .. } | HostGit::Remote { state, .. } => state.as_ref(),
            HostGit::Dormant => None,
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, HostGit::Remote { .. })
    }

    /// Drain the service. Returns true when the repository state changed (a new `Arc`).
    pub fn poll(&mut self) -> bool {
        match self {
            HostGit::Local { svc, state, seen, problem, slow, no_repo } => {
                // `poll` keeps the newest state in the service; only its identity matters.
                let mut other = false;
                for e in svc.poll() {
                    match e {
                        ferrum_workspace::git::GitEvent::Problem(p) => {
                            other |= *problem != p;
                            *problem = p;
                        }
                        ferrum_workspace::git::GitEvent::Slow(s) => {
                            other |= *slow != s;
                            *slow = s;
                        }
                        ferrum_workspace::git::GitEvent::Repo(r) => *no_repo = r.is_none(),
                        _ => {}
                    }
                }
                let now = svc.state().cloned();
                let same = match (&now, &*seen) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    *state = now.as_deref().map(|s| Arc::new(HostRepoState::from_local(s)));
                    *seen = now;
                }
                !same || other
            }
            HostGit::Remote { svc, state, problem, slow, results, no_repo } => {
                let mut changed = false;
                for ev in svc.poll() {
                    match ev {
                        ferrum_remote::RemoteGitEvent::Problem(p) => {
                            changed |= *problem != p;
                            *problem = p;
                        }
                        ferrum_remote::RemoteGitEvent::Slow(s) => {
                            changed |= *slow != s;
                            *slow = s;
                        }
                        ferrum_remote::RemoteGitEvent::State(s) => {
                            *state = Some(Arc::new(HostRepoState::from_remote(&s)));
                            changed = true;
                        }
                        ferrum_remote::RemoteGitEvent::Repo(None) => {
                            *no_repo = true;
                            if state.is_some() {
                                *state = None;
                            }
                            changed = true;
                        }
                        ferrum_remote::RemoteGitEvent::Repo(Some(_)) => *no_repo = false,
                        ferrum_remote::RemoteGitEvent::OpDone { op, result } => results.push(HostGitResult::Op { op, result }),
                        ferrum_remote::RemoteGitEvent::Branches(b) => results.push(HostGitResult::Branches(b)),
                        ferrum_remote::RemoteGitEvent::InitDone { result } => results.push(HostGitResult::Init(result)),
                        ferrum_remote::RemoteGitEvent::NetDone { id, outcome } => results.push(HostGitResult::Net { id, outcome }),
                        ferrum_remote::RemoteGitEvent::WorktreesDone { id, json } => results.push(HostGitResult::Worktrees { id, json }),
                        ferrum_remote::RemoteGitEvent::HeadContent { path, content } => {
                            results.push(HostGitResult::HeadContent { path: HostPath::Remote(path), content })
                        }
                    }
                }
                changed
            }
            HostGit::Dormant => false,
        }
    }

    /// The service said the folder is not in a repository (git answered "not a git
    /// repository": also locally, where a `.git` up the tree made the view expect one).
    pub fn known_no_repo(&self) -> bool {
        matches!(self, HostGit::Remote { no_repo: true, problem: None, .. } | HostGit::Local { no_repo: true, problem: None, state: None, .. })
    }

    /// Why the repository could not be read (`None` while fine or loading; a remote window
    /// only against a server with the `git-problem` capability).
    pub fn problem(&self) -> Option<&ferrum_workspace::git::RepoProblem> {
        match self {
            HostGit::Local { problem, .. } | HostGit::Remote { problem, .. } => problem.as_ref(),
            HostGit::Dormant => None,
        }
    }

    /// The first read of the repository is taking long.
    pub fn is_slow(&self) -> bool {
        matches!(self, HostGit::Local { slow: true, .. } | HostGit::Remote { slow: true, .. })
    }

    /// End the read in progress (the view's Cancel).
    pub fn cancel_load(&self) {
        match self {
            HostGit::Local { svc, .. } => svc.cancel_load(),
            HostGit::Remote { svc, .. } => svc.cancel_load(),
            HostGit::Dormant => {}
        }
    }

    /// Results of remote git work since the last call (always empty locally).
    pub fn take_results(&mut self) -> Vec<HostGitResult> {
        match self {
            HostGit::Local { .. } | HostGit::Dormant => Vec::new(),
            HostGit::Remote { results, .. } => std::mem::take(results),
        }
    }

    pub fn refresh(&self) {
        match self {
            HostGit::Local { svc, .. } => svc.refresh(),
            HostGit::Remote { svc, .. } => svc.refresh(),
            HostGit::Dormant => {}
        }
    }

    pub fn handle_local_events(&self, ev: &[FsEvent]) {
        if let HostGit::Local { svc, .. } = self {
            svc.handle_fs_events(ev)
        }
    }

    pub fn handle_remote_events(&self, ev: &[RemoteFsEvent]) {
        if let HostGit::Remote { svc, .. } = self {
            svc.handle_fs_events(ev)
        }
    }

    /// The remote service (operations run there; locally the SCM uses its job threads).
    pub fn remote_service(&self) -> Option<&ferrum_remote::RemoteGit> {
        match self {
            HostGit::Remote { svc, .. } => Some(svc),
            HostGit::Local { .. } | HostGit::Dormant => None,
        }
    }
}

/// The remote finder of a workspace (the server feeds it its own watcher events when it
/// supports that; otherwise the proxy forwards ours).
pub fn remote_finder(conn: &Connection, root: &RemotePath, waker: &Waker) -> ferrum_remote::RemoteFinder {
    ferrum_remote::RemoteFinder::with_server_events(conn, root.clone(), 200, waker.clone())
}

/// The remote git service of a workspace (the server watches `.git` itself).
pub fn remote_git(conn: &Connection, root: &RemotePath, waker: &Waker) -> ferrum_remote::RemoteGit {
    ferrum_remote::RemoteGit::with_server_events(conn, root.clone(), waker.clone(), true)
}

/// Remote paths of a list of host paths (the remote git / replace calls take these).
pub fn remote_paths(paths: &[HostPath]) -> Vec<RemotePath> {
    paths.iter().filter_map(|p| p.as_remote().cloned()).collect()
}

/// Local paths of a list of host paths.
pub fn local_paths(paths: &[HostPath]) -> Vec<PathBuf> {
    paths.iter().filter_map(|p| p.as_local().map(|p| p.to_path_buf())).collect()
}

// ------------------------------------------------------------------------------- search

/// What a disk search result was computed from (a replace refuses a file changed since).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostStamp {
    Local(FileStamp),
    Remote(ferrum_remote::DiskStamp),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostLineMatch {
    pub line_number: u64,
    pub line_text: String,
    pub ranges: Vec<Range<usize>>,
    pub offset: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostFileMatches {
    pub path: HostPath,
    pub matches: Vec<HostLineMatch>,
    pub stamp: Option<HostStamp>,
}

#[derive(Clone, Debug)]
pub enum HostSearchEvent {
    Files(Vec<HostFileMatches>),
    Done { truncated: bool },
    Error(String),
}

pub enum HostSearchHandle {
    Local(ferrum_workspace::SearchHandle),
    Remote(ferrum_remote::RemoteSearchHandle),
}

impl HostSearchHandle {
    pub fn start(conn: Option<&Connection>, root: &HostPath, q: SearchQuery, waker: Waker) -> Option<HostSearchHandle> {
        match (root, conn) {
            (HostPath::Local(p), _) => Some(HostSearchHandle::Local(ferrum_workspace::Search::start(p.clone(), q, waker))),
            (HostPath::Remote(p), Some(c)) => Some(HostSearchHandle::Remote(ferrum_remote::RemoteSearch::start(c, p.clone(), q, waker))),
            (HostPath::Remote(_), None) => None,
        }
    }

    pub fn poll(&mut self) -> Vec<HostSearchEvent> {
        match self {
            HostSearchHandle::Local(h) => h
                .poll()
                .into_iter()
                .map(|e| match e {
                    ferrum_workspace::search::SearchEvent::Files(fs) => HostSearchEvent::Files(
                        fs.into_iter()
                            .map(|f| HostFileMatches {
                                path: HostPath::Local(f.path),
                                stamp: f.stamp.map(HostStamp::Local),
                                matches: f
                                    .matches
                                    .into_iter()
                                    .map(|m| HostLineMatch { line_number: m.line_number, line_text: m.line_text, ranges: m.ranges, offset: m.offset })
                                    .collect(),
                            })
                            .collect(),
                    ),
                    ferrum_workspace::search::SearchEvent::Done { truncated, .. } => HostSearchEvent::Done { truncated },
                    ferrum_workspace::search::SearchEvent::Error(e) => HostSearchEvent::Error(e),
                })
                .collect(),
            HostSearchHandle::Remote(h) => h
                .poll()
                .into_iter()
                .map(|e| match e {
                    ferrum_remote::RemoteSearchEvent::Files(fs) => HostSearchEvent::Files(
                        fs.into_iter()
                            .map(|f| HostFileMatches {
                                path: HostPath::Remote(f.path),
                                stamp: f.stamp.map(HostStamp::Remote),
                                matches: f
                                    .matches
                                    .into_iter()
                                    .map(|m| HostLineMatch { line_number: m.line_number, line_text: m.line_text, ranges: m.ranges, offset: m.offset })
                                    .collect(),
                            })
                            .collect(),
                    ),
                    ferrum_remote::RemoteSearchEvent::Done { truncated, .. } => HostSearchEvent::Done { truncated },
                    ferrum_remote::RemoteSearchEvent::Error(e) => HostSearchEvent::Error(e),
                })
                .collect(),
        }
    }

    pub fn cancel(&self) {
        match self {
            HostSearchHandle::Local(h) => h.cancel(),
            HostSearchHandle::Remote(h) => h.cancel(),
        }
    }

    pub fn is_finished(&self) -> bool {
        match self {
            HostSearchHandle::Local(h) => h.is_finished(),
            HostSearchHandle::Remote(h) => h.is_finished(),
        }
    }
}
