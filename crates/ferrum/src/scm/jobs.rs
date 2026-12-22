//! Background work for source control: user git operations (blocking `ferrum_workspace::git`
//! functions run on short-lived threads) and the debounced gutter-diff worker.

use crate::docs::DocId;
use crate::workbench::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_text::Rope;
use ferrum_workspace::git::{self, BranchEntry, Hunk, UntrackedPolicy};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Files larger than this get no gutter diff.
pub const GUTTER_MAX_BYTES: usize = 2 * 1024 * 1024;
const GUTTER_DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Stage,
    Unstage,
    Discard,
    Commit,
    Checkout,
    CreateBranch,
    Init,
    /// "Trust this repository for Git": `git config --global --add safe.directory`.
    SafeDirectory,
}

pub enum JobResult {
    Op { kind: OpKind, result: Result<(), String> },
    Branches(Result<Vec<BranchEntry>, String>),
    /// `staged`: `work` is the index's text (a Staged Changes row: VS Code's "(Index)").
    Diff { path: crate::host::HostPath, head: Option<String>, work: Option<String>, staged: bool },
    /// A network operation (`scm::sync`) ended.
    Net { id: u64, outcome: git::net::NetOutcome },
    /// A worktree request (`scm::worktrees`) was answered.
    Worktrees { id: u64, resp: git::worktrees::ops::Response },
}

pub enum GutterMsg {
    Req(GutterReq),
    /// The document closed: drop what the worker cached for it.
    Forget(DocId),
}

pub struct GutterReq {
    /// HEAD commit the diff is against (`None`: unborn branch).
    pub commit: Option<String>,
    pub doc: DocId,
    pub path: crate::host::HostPath,
    /// The local repository root (`None` for a remote document: `head` is given).
    pub root: Option<PathBuf>,
    pub rope: Rope,
    pub version: u64,
    pub epoch: u64,
    /// HEAD's text when the caller already has it (remote: `RemoteGit::head_content`):
    /// `Some(None)` = not in HEAD. `None`: resolve it locally with git.
    pub head: Option<Option<Arc<String>>>,
}

pub struct GutterRes {
    pub doc: DocId,
    pub path: crate::host::HostPath,
    pub version: u64,
    pub epoch: u64,
    pub hunks: Vec<Hunk>,
    pub head: Option<Arc<String>>,
}

pub struct Jobs {
    tx: Sender<JobResult>,
    pub rx: Receiver<JobResult>,
    gtx: Sender<GutterMsg>,
    pub grx: Receiver<GutterRes>,
    waker: Waker,
    pub in_flight: u32,
    /// Documents the gutter worker holds HEAD state for (dump-state `/scm/gutterWorkerDocs`;
    /// drops when documents close).
    pub worker_docs: Arc<std::sync::atomic::AtomicUsize>,
    /// The gutter worker's ends until its first request: the thread starts then (a window
    /// that never shows a diff gutter, Agent Mode included, has no gutter thread).
    idle_worker: std::sync::Mutex<Option<(Receiver<GutterMsg>, Sender<GutterRes>)>>,
}

impl Jobs {
    pub fn new(waker: Waker) -> Jobs {
        let (tx, rx) = unbounded();
        let (gtx, greq_rx) = unbounded();
        let (gres_tx, grx) = unbounded();
        let worker_docs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Jobs { tx, rx, gtx, grx, waker, in_flight: 0, worker_docs, idle_worker: std::sync::Mutex::new(Some((greq_rx, gres_tx))) }
    }

    /// Run `f` on a new thread; its result arrives on `rx` (then the waker runs). Returns
    /// false when the thread could not be started (`f` is dropped and never runs).
    pub fn spawn(&mut self, name: &str, f: impl FnOnce() -> JobResult + Send + 'static) -> bool {
        let tx = self.tx.clone();
        let w = self.waker.clone();
        self.in_flight += 1;
        let r = std::thread::Builder::new().name(format!("ferrum-git-{name}")).spawn(move || {
            let res = f();
            let _ = tx.send(res);
            w();
        });
        if r.is_err() {
            self.in_flight -= 1;
        }
        r.is_ok()
    }

    /// End the gutter worker (Agent Mode: no editor shows a gutter); the next request
    /// starts a new one.
    pub fn stop_gutter(&mut self) {
        let (gtx, greq_rx) = unbounded();
        let (gres_tx, grx) = unbounded();
        // dropping the old sender ends the worker's receive loop
        self.gtx = gtx;
        self.grx = grx;
        self.worker_docs.store(0, std::sync::atomic::Ordering::Relaxed);
        if let Ok(mut g) = self.idle_worker.lock() {
            *g = Some((greq_rx, gres_tx));
        }
    }

    pub fn request_gutter(&self, req: GutterReq) {
        if let Some((greq_rx, gres_tx)) = self.idle_worker.lock().ok().and_then(|mut g| g.take()) {
            let (w, wd) = (self.waker.clone(), self.worker_docs.clone());
            let _ = std::thread::Builder::new().name("ferrum-gutter".into()).spawn(move || gutter_worker(greq_rx, gres_tx, w, wd));
        }
        let _ = self.gtx.send(GutterMsg::Req(req));
    }

    /// Wake the UI (a remote gutter needs HEAD text that only the UI thread can ask for).
    pub fn wake(&self) {
        (self.waker)();
    }

    pub fn forget_gutter(&self, doc: DocId) {
        let _ = self.gtx.send(GutterMsg::Forget(doc));
    }
}

fn op(kind: OpKind, result: Result<(), String>) -> JobResult {
    JobResult::Op { kind, result }
}

pub fn stage(root: PathBuf, paths: Vec<PathBuf>, trusted: bool) -> JobResult {
    op(OpKind::Stage, git::stage_with(&root, &paths, trusted))
}

pub fn unstage(root: PathBuf, paths: Vec<PathBuf>, trusted: bool) -> JobResult {
    op(OpKind::Unstage, git::unstage_with(&root, &paths, trusted))
}

/// Discard unstaged changes ("Changes" section): tracked files are restored from the
/// index (staged content is kept), only untracked files are removed, to the trash.
pub fn discard(root: PathBuf, paths: Vec<PathBuf>, trusted: bool) -> JobResult {
    op(OpKind::Discard, git::discard_worktree_with(&root, &paths, trusted, UntrackedPolicy::Trash))
}

/// Optionally stage `stage_first`, then commit the index with `message`.
pub fn commit(root: PathBuf, message: String, stage_first: Vec<PathBuf>, trusted: bool) -> JobResult {
    if !stage_first.is_empty()
        && let Err(e) = git::stage_with(&root, &stage_first, trusted)
    {
        return op(OpKind::Commit, Err(e));
    }
    op(OpKind::Commit, git::commit_with(&root, &message, trusted))
}

pub fn checkout(root: PathBuf, branch: String, trusted: bool) -> JobResult {
    op(OpKind::Checkout, git::checkout_with(&root, &branch, trusted))
}

pub fn create_branch(root: PathBuf, branch: String, trusted: bool) -> JobResult {
    op(OpKind::CreateBranch, git::create_branch_with(&root, &branch, trusted))
}

pub fn branches(root: PathBuf) -> JobResult {
    JobResult::Branches(git::list_branches(&root))
}

/// `git init` through the workspace crate's hardened git invocation path.
pub fn init(root: PathBuf) -> JobResult {
    op(OpKind::Init, git::init(&root))
}

/// The user's confirmed "Trust this repository for Git" (see `git::add_safe_directory`).
pub fn safe_directory(path: String) -> JobResult {
    op(OpKind::SafeDirectory, git::add_safe_directory(&path))
}

/// HEAD and working-tree contents for the diff view.
pub fn diff_inputs(root: PathBuf, path: PathBuf) -> JobResult {
    let head = git::head_content(&root, &path);
    let policy = ferrum_workspace::safe_read::ReadPolicy::config().with_max(GUTTER_MAX_BYTES as u64);
    let work = ferrum_workspace::safe_read::read_file(&path, &policy).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
    JobResult::Diff { path: crate::host::HostPath::Local(path), head, work, staged: false }
}

/// HEAD and index contents for the diff view of a staged change.
pub fn diff_staged_inputs(root: PathBuf, path: PathBuf) -> JobResult {
    let head = git::head_content(&root, &path);
    let index = git::index_content(&root, &path);
    JobResult::Diff { path: crate::host::HostPath::Local(path), head, work: index, staged: true }
}

pub(crate) fn norm(s: &str) -> String {
    if s.contains('\r') { s.replace("\r\n", "\n") } else { s.to_string() }
}

/// [`norm`] of a text we own: no copy when there is nothing to replace.
fn norm_owned(s: String) -> String {
    if s.contains('\r') { norm(&s) } else { s }
}

/// The gutter's hunks of `rope` against the HEAD text. An unchanged file (every file just
/// opened) is compared where it is: a copy of a large one stays in the worker's heap.
fn gutter_hunks(head: &str, rope: &Rope) -> Vec<Hunk> {
    if rope.len_bytes() > GUTTER_MAX_BYTES || head.len() > GUTTER_MAX_BYTES || *rope == head {
        return Vec::new();
    }
    git::diff_hunks(head, &rope.to_string())
}

/// Blob contents the gutter worker keeps (keyed by blob id, so a commit that leaves a
/// file's blob alone costs no content read). Bounded by total bytes; the oldest go first.
const BLOB_CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct BlobCache {
    map: HashMap<String, Arc<String>>,
    order: std::collections::VecDeque<String>,
    bytes: usize,
}

impl BlobCache {
    fn get(&self, oid: &str) -> Option<Arc<String>> {
        self.map.get(oid).cloned()
    }
    fn put(&mut self, oid: String, text: Arc<String>) {
        if self.map.contains_key(&oid) || text.len() > BLOB_CACHE_BYTES {
            return;
        }
        self.bytes += text.len();
        self.order.push_back(oid.clone());
        self.map.insert(oid, text);
        while self.bytes > BLOB_CACHE_BYTES {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(t) = self.map.remove(&old) {
                self.bytes -= t.len();
            }
        }
    }
}

/// What the worker knows about one document's HEAD side.
struct HeadEntry {
    path: crate::host::HostPath,
    /// The commit the entry was resolved at.
    commit: Option<String>,
    head: Option<Arc<String>>,
}

/// Coalesces edit bursts (150 ms) and diffs the newest text of each document against HEAD.
/// HEAD text is resolved per (document, commit): unchanged commit = no git call at all; a
/// new commit costs one `rev-parse` and a content read only for a blob not seen before.
fn gutter_worker(rx: Receiver<GutterMsg>, tx: Sender<GutterRes>, waker: Waker, cached: Arc<std::sync::atomic::AtomicUsize>) {
    let mut heads: HashMap<DocId, HeadEntry> = HashMap::new();
    let mut blobs = BlobCache::default();
    while let Ok(first) = rx.recv() {
        let mut latest: HashMap<DocId, GutterReq> = HashMap::new();
        let apply = |m: GutterMsg, latest: &mut HashMap<DocId, GutterReq>, heads: &mut HashMap<DocId, HeadEntry>| match m {
            GutterMsg::Req(r) => {
                latest.insert(r.doc, r);
            }
            GutterMsg::Forget(d) => {
                latest.remove(&d);
                heads.remove(&d);
            }
        };
        apply(first, &mut latest, &mut heads);
        let deadline = Instant::now() + GUTTER_DEBOUNCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(m) => apply(m, &mut latest, &mut heads),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => break,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return,
            }
        }
        for (doc, req) in latest {
            let fresh = req.head.is_none() && matches!(heads.get(&doc), Some(h) if h.path == req.path && h.commit == req.commit);
            if let Some(given) = req.head.clone() {
                heads.insert(doc, HeadEntry { path: req.path.clone(), commit: req.commit.clone(), head: given });
            } else if !fresh
                && let (Some(root), Some(local)) = (req.root.as_ref(), req.path.as_local())
            {
                let head = match git::head_blob_oid(root, local) {
                    None => None,
                    Some(oid) => match blobs.get(&oid) {
                        Some(t) => Some(t),
                        None => git::blob_content(root, &oid).map(|h| {
                            let t = Arc::new(norm_owned(h));
                            blobs.put(oid, t.clone());
                            t
                        }),
                    },
                };
                heads.insert(doc, HeadEntry { path: req.path.clone(), commit: req.commit.clone(), head });
            }
            let head = heads.get(&doc).and_then(|h| h.head.clone());
            let hunks = head.as_deref().map_or_else(Vec::new, |h| gutter_hunks(h, &req.rope));
            let _ = tx.send(GutterRes { doc, path: req.path.clone(), version: req.version, epoch: req.epoch, hunks, head });
        }
        cached.store(heads.len(), std::sync::atomic::Ordering::SeqCst);
        waker();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutter_hunks_are_empty_for_an_unchanged_file_and_found_for_a_changed_one() {
        // Long enough that the rope has several chunks.
        let head = "a line of text\n".repeat(2000);
        assert!(gutter_hunks(&head, &Rope::from_str(&head)).is_empty());
        let changed = format!("{head}one more\n");
        let hunks = gutter_hunks(&head, &Rope::from_str(&changed));
        assert_eq!(hunks.len(), 1);
        assert_eq!((hunks[0].new_start, hunks[0].new_lines), (2000, 1));
        let big = "x\n".repeat(GUTTER_MAX_BYTES / 2 + 1);
        assert!(gutter_hunks(&big, &Rope::from_str("y\n")).is_empty(), "over the size limit");
    }

    #[test]
    fn an_owned_head_loses_its_carriage_returns_and_is_otherwise_kept() {
        assert_eq!(norm_owned("a\r\nb\n".to_string()), "a\nb\n");
        let lf = "a\nb\n".to_string();
        let at = lf.as_ptr();
        let kept = norm_owned(lf);
        assert_eq!((kept.as_str(), kept.as_ptr()), ("a\nb\n", at), "not copied");
    }
}
