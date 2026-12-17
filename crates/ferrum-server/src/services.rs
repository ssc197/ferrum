//! Channel opening, and the smaller hosted services: watcher, finder, search, replace, git.

use crate::conv::{self, events_in, np, rp};
use crate::host::{Cx, FsBatch, Outbox, Service};
use crossbeam_channel::Receiver;
use ferrum_remote_proto::msg::{self, FsEventW, Msg, code};
use ferrum_workspace::git::{GitEvent, GitService, UntrackedPolicy};
use ferrum_workspace::search::SearchEvent;
use ferrum_workspace::{FileFinder, FsEventKind, Search, SearchHandle, Watcher};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

pub fn is_open(m: &Msg) -> bool {
    matches!(
        m,
        Msg::OpenFs(_)
            | Msg::OpenTree(_)
            | Msg::OpenWatcher(_)
            | Msg::OpenFinder(_)
            | Msg::OpenSearch(_)
            | Msg::OpenReplace(_)
            | Msg::OpenGit(_)
            | Msg::OpenLsp(_)
            | Msg::OpenLspStore(_)
            | Msg::OpenTerminal(_)
            | Msg::OpenAgentHost(_)
            | Msg::OpenAgentChild(_)
    )
}

pub type OpenResult = Result<Box<dyn Service>, (u16, String)>;

pub fn open(cx: &Cx, m: Msg) -> OpenResult {
    let (svc, pid): (Box<dyn Service>, u32) = match m {
        Msg::OpenFs(_) => (Box::new(crate::fs::Fs::default()), 0),
        Msg::OpenTree(o) => (Box::new(crate::tree::Tree::open(cx, o)?), 0),
        Msg::OpenWatcher(o) => (Box::new(WatchSvc::open(cx, o)?), 0),
        Msg::OpenFinder(o) => (Box::new(FinderSvc::open(cx, o)?), 0),
        Msg::OpenSearch(o) => (Box::new(SearchSvc::open(cx, o)?), 0),
        Msg::OpenReplace(o) => (Box::new(ReplaceSvc::open(cx, o)), 0),
        Msg::OpenGit(o) => (Box::new(GitSvc::open(cx, o)), 0),
        Msg::OpenLsp(_) => (Box::new(crate::lsp::LspSvc::open(cx)), 0),
        Msg::OpenLspStore(_) if crate::switches::without_cap(ferrum_remote_proto::version::CAP_LSP_INSTALL) => {
            return Err((code::UNSUPPORTED, "this server keeps no language servers".into()));
        }
        Msg::OpenLspStore(_) => (Box::new(crate::lspstore::StoreSvc::open(cx)), 0),
        Msg::OpenTerminal(o) => {
            // `Opened.info`: a terminal agent's real program (empty for an ordinary terminal)
            let t = crate::term::TermSvc::open(cx, o)?;
            cx.send(msg::Opened { pid: t.pid(), info: t.info().to_string() });
            return Ok(Box::new(t));
        }
        Msg::OpenAgentHost(_) | Msg::OpenAgentChild(_) if crate::switches::without_cap("agents") => {
            return Err((code::UNSUPPORTED, "this server does not host agents".into()));
        }
        Msg::OpenAgentHost(o) => (Box::new(crate::agent::AgentHost::open(cx, o)?), 0),
        // Answers `AgentStarted` / `AgentRefused` itself (the spawn is the open).
        Msg::OpenAgentChild(o) => return Ok(Box::new(crate::agent::AgentChild::open(cx, o)?)),
        _ => return Err((code::INVALID, "not an open message".into())),
    };
    cx.send(msg::Opened { pid, info: String::new() });
    Ok(svc)
}

// ---- watcher ------------------------------------------------------------------------------

/// Pending events above this many paths collapse into "re-list the directory" events.
const WATCH_COALESCE_LIMIT: usize = 20_000;
const WATCH_BATCH: usize = 4096;

pub struct WatchSvc {
    w: Watcher,
    order: Vec<PathBuf>,
    kinds: HashMap<PathBuf, FsEventKind>,
    overflowed: bool,
}

impl WatchSvc {
    fn open(cx: &Cx, o: msg::OpenWatcher) -> Result<WatchSvc, (u16, String)> {
        let d = Duration::from_millis(o.debounce_ms.clamp(10, 5000) as u64);
        let w = Watcher::with_debounce(cx.waker.clone(), d).map_err(|e| (code::IO, e.to_string()))?;
        Ok(WatchSvc { w, order: Vec::new(), kinds: HashMap::new(), overflowed: false })
    }

    fn add(&mut self, path: PathBuf, k: FsEventKind) {
        use FsEventKind::*;
        match self.kinds.get_mut(&path) {
            Some(old) => {
                // Same merge rule as the watcher's own debouncer.
                *old = match (*old, k) {
                    (Created, Modified) => Created,
                    (Removed, Created) => Modified,
                    (Renamed, Modified) => Renamed,
                    (_, n) => n,
                }
            }
            None => {
                self.order.push(path.clone());
                self.kinds.insert(path, k);
            }
        }
        if self.order.len() > WATCH_COALESCE_LIMIT {
            // Flood: keep one "changed" per parent directory (consumers re-list it).
            let mut dirs: Vec<PathBuf> = self.order.drain(..).filter_map(|p| p.parent().map(|d| d.to_path_buf())).collect();
            dirs.sort();
            dirs.dedup();
            self.kinds.clear();
            for d in dirs {
                self.kinds.insert(d.clone(), Modified);
                self.order.push(d);
            }
            self.overflowed = true;
        }
    }
}

impl Service for WatchSvc {
    fn on_msg(&mut self, _cx: &Cx, m: Msg) {
        if let Msg::Watch(w) = m {
            let p = np(&w.path);
            match (w.target, w.on) {
                (0, true) => self.w.watch_dir(&p),
                (0, false) => self.w.unwatch_dir(&p),
                (_, true) => self.w.watch_file(&p),
                (_, false) => self.w.unwatch_file(&p),
            }
        }
    }

    fn on_wake(&mut self, cx: &Cx) {
        let evs = self.w.poll();
        // Server-side subscribers (finder / git with `server_events`) get every batch as the
        // watcher reported it, before the per-client coalescing below.
        cx.host.publish_fs(&evs);
        for e in evs {
            self.add(e.path, e.kind);
        }
        // Coalesce while the client has not taken the previous batch.
        while !self.order.is_empty() && cx.link.queued(cx.chan) == 0 {
            let n = self.order.len().min(WATCH_BATCH);
            let events: Vec<FsEventW> = self
                .order
                .drain(..n)
                .filter_map(|p| {
                    let k = self.kinds.remove(&p)?;
                    Some(FsEventW { path: rp(&p), kind: conv::fs_kind(k) })
                })
                .collect();
            let overflowed = std::mem::take(&mut self.overflowed);
            cx.send(msg::FsEvents { events, overflowed });
        }
    }
}

// ---- finder ---------------------------------------------------------------------------------

pub struct FinderSvc {
    f: FileFinder,
    limit: usize,
    sent: Option<(u64, bool, usize)>,
    /// Watcher events of this connection, when opened with `server_events`.
    subs: Option<Receiver<FsBatch>>,
}

impl FinderSvc {
    fn open(cx: &Cx, o: msg::OpenFinder) -> Result<FinderSvc, (u16, String)> {
        let root = np(&o.root);
        if !root.is_dir() {
            return Err((code::NOT_FOUND, format!("{} is not a folder", o.root.display())));
        }
        let subs = o.server_events.then(|| cx.host.subscribe_fs(cx.chan, cx.waker.clone()));
        Ok(FinderSvc { f: FileFinder::new(root, cx.waker.clone()), limit: (o.limit as usize).clamp(1, 500), sent: None, subs })
    }
}

impl Service for FinderSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::FinderQuery(q) => {
                // Test hook (debug builds only, with the test switch set): a service panic must
                // close this channel with an error and leave the others running.
                if q.query == "\u{0}panic" && crate::switches::hooks() {
                    panic!("test hook: finder panic");
                }
                self.f.set_query(&q.query)
            }
            Msg::FinderRefresh(_) => self.f.refresh(),
            Msg::FinderApply(a) => self.f.apply_events(&events_in(&a.events)),
            Msg::FinderLimit(l) => {
                self.limit = (l.limit as usize).clamp(1, 500);
                self.sent = None;
                self.on_wake(cx);
            }
            _ => {}
        }
    }

    fn on_wake(&mut self, cx: &Cx) {
        if let Some(rx) = &self.subs {
            // As the client's `apply_events` does: content changes do not change the index.
            let evs: Vec<_> = rx.try_iter().flat_map(|b| b.to_vec()).filter(|e| e.kind != FsEventKind::Modified).collect();
            if !evs.is_empty() {
                self.f.apply_events(&evs);
            }
        }
        let now = (self.f.results_version(), self.f.is_indexing(), self.f.file_count());
        if self.sent == Some(now) || cx.link.queued(cx.chan) > 0 {
            return;
        }
        let (query, matches) = self.f.results_with_query(self.limit);
        cx.send(msg::FinderResults {
            version: now.0,
            query,
            matches: matches
                .iter()
                .map(|m| msg::MatchW { path: rp(&m.path), rel_path: m.rel_path.clone(), score: m.score, indices: m.match_indices.clone() })
                .collect(),
            indexing: now.1,
            file_count: now.2 as u64,
            index_bytes: self.f.index_bytes() as u64,
        });
        self.sent = Some(now);
    }
}

// ---- search / replace ------------------------------------------------------------------------

pub struct SearchSvc {
    h: SearchHandle,
    out: Outbox,
}

/// Results per message (a batch of the search's own batches, split to stay small).
const SEARCH_MSG_BYTES: usize = 256 * 1024;

impl SearchSvc {
    fn open(cx: &Cx, o: msg::OpenSearch) -> Result<SearchSvc, (u16, String)> {
        let root = np(&o.root);
        if !root.is_dir() {
            return Err((code::NOT_FOUND, format!("{} is not a folder", o.root.display())));
        }
        Ok(SearchSvc { h: Search::start(root, conv::query(&o.query), cx.waker.clone()), out: Outbox::default() })
    }
}

impl Service for SearchSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        if matches!(m, Msg::SearchCancel(_) | Msg::Cancel(_)) {
            self.h.cancel();
        }
        self.out.flush(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        for ev in self.h.poll() {
            match ev {
                SearchEvent::Files(files) => {
                    let mut batch = Vec::new();
                    let mut bytes = 0;
                    for f in files {
                        let w = msg::FileMatchesW {
                            path: rp(&f.path),
                            matches: f
                                .matches
                                .iter()
                                .map(|m| msg::LineMatchW {
                                    line_number: m.line_number,
                                    text: m.line_text.clone(),
                                    ranges: m.ranges.iter().map(|r| (r.start as u32, r.end as u32)).collect(),
                                    offset: m.offset as u32,
                                })
                                .collect(),
                            stamp: f.stamp.map(|s| msg::Stamp {
                                mtime: s.mtime.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| (d.as_secs() as i64, d.subsec_nanos())),
                                len: s.len,
                                id: None,
                            }),
                        };
                        bytes += 64 + w.matches.iter().map(|m| m.text.len() + 32).sum::<usize>();
                        batch.push(w);
                        if bytes >= SEARCH_MSG_BYTES {
                            self.out.push(msg::SearchFiles { files: std::mem::take(&mut batch) });
                            bytes = 0;
                        }
                    }
                    if !batch.is_empty() {
                        self.out.push(msg::SearchFiles { files: batch });
                    }
                }
                SearchEvent::Done { total_matches, files_with_matches, truncated, cancelled } => self.out.push(msg::SearchDone {
                    total_matches: total_matches as u64,
                    files_with_matches: files_with_matches as u64,
                    truncated,
                    cancelled,
                }),
                SearchEvent::Error(e) => self.out.push(msg::SearchFailed { message: e }),
            }
        }
        self.out.flush(cx);
    }

    fn shutdown(&mut self, _cx: &Cx) {
        self.h.cancel();
    }
}

pub struct ReplaceSvc;

impl ReplaceSvc {
    fn open(cx: &Cx, o: msg::OpenReplace) -> ReplaceSvc {
        let (link, chan) = (cx.link.clone(), cx.chan);
        let _ = std::thread::Builder::new().name("ferrum-replace".into()).spawn(move || {
            let files: Vec<PathBuf> = o.files.iter().map(np).collect();
            let out = ferrum_workspace::search::replace_in_files(&conv::query(&o.query), &o.replacement, &files);
            let outcomes = out
                .into_iter()
                .map(|r| match r.result {
                    Ok(n) => msg::ReplaceOutcomeW { path: rp(&r.path), count: n as u64, error: None },
                    Err(e) => msg::ReplaceOutcomeW { path: rp(&r.path), count: 0, error: Some(e) },
                })
                .collect();
            link.send(chan, &Msg::ReplaceDone(msg::ReplaceDone { outcomes }));
        });
        ReplaceSvc
    }
}

impl Service for ReplaceSvc {
    fn on_msg(&mut self, _cx: &Cx, _m: Msg) {}
    fn on_wake(&mut self, _cx: &Cx) {}
}

// ---- git -------------------------------------------------------------------------------------

pub struct GitSvc {
    g: GitService,
    /// Server-side watcher of `.git` (HEAD, index, refs) when the client asked for one.
    w: Option<Watcher>,
    out: Outbox,
    /// Latest state not yet sent (replaced, never queued twice).
    state: Option<msg::GitState>,
    /// Watcher events of this connection, when opened with `server_events`.
    subs: Option<Receiver<FsBatch>>,
    /// The login-shell environment was still being captured at open: apply it (and
    /// refresh) on the wake that follows the capture.
    env_pending: bool,
    /// The channel's directory (`git init` runs there).
    dir: PathBuf,
    /// A running `git init` (worker thread; result polled on wake).
    init: Option<Receiver<Result<(), String>>>,
    /// Running network operations (protocol 7): id -> its cancel handle. Each runs on a
    /// thread of its own (no timeout: cancellable instead) and reports on `net_rx`.
    net: std::collections::HashMap<u64, ferrum_workspace::git::net::Cancel>,
    net_tx: crossbeam_channel::Sender<(u64, ferrum_workspace::git::net::NetOutcome)>,
    net_rx: Receiver<(u64, ferrum_workspace::git::net::NetOutcome)>,
    /// Report problems and slow reads, honour `GitCancelLoad` (`git-problem`; off only for a
    /// test server that answers like an older build).
    problems: bool,
    /// The worktree requests' worker (protocol 16), started by the first request.
    wt: Option<Worktrees>,
}

/// Most worktree requests waiting behind the running one; a further one is answered `Busy`.
const WT_WAITING_MAX: usize = 16;

/// One worktree request as the channel received it.
struct WtJob {
    id: u64,
    json: String,
    /// The channel's trust when the request arrived.
    trusted: bool,
}

/// The channel's worktree worker: thread `ferrum-git-worktrees` runs the requests one at a
/// time in arrival order, blocking on `tx`'s channel in between (no polling); it ends when
/// the channel closes or `cancel` is set.
struct Worktrees {
    tx: crossbeam_channel::Sender<WtJob>,
    /// (id, the `Response` as JSON, whether it acted on the repository).
    rx: Receiver<(u64, String, bool)>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Sent to the worker and not answered yet (the running request included).
    outstanding: usize,
}

impl Worktrees {
    fn start(dir: PathBuf, waker: crate::host::Waker) -> std::io::Result<Worktrees> {
        let (tx, jobs) = crossbeam_channel::unbounded::<WtJob>();
        let (done, rx) = crossbeam_channel::unbounded();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c = cancel.clone();
        std::thread::Builder::new().name("ferrum-git-worktrees".into()).spawn(move || {
            for job in jobs.iter() {
                if c.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let (json, acted) = guarded(|| run_worktrees(&dir, &job, &c));
                if done.send((job.id, json, acted)).is_err() {
                    break;
                }
                waker();
            }
        })?;
        Ok(Worktrees { tx, rx, cancel, outstanding: 0 })
    }
}

/// One request through `ops::handle`, the channel's folder always protected.
fn run_worktrees(dir: &std::path::Path, job: &WtJob, cancel: &std::sync::atomic::AtomicBool) -> (String, bool) {
    use ferrum_workspace::git::worktrees::{self, ops};
    match ops::Request::from_json(&job.json) {
        Ok(req) => {
            let acted = !req.is_scan();
            let env = ops::Env {
                repo: dir.to_path_buf(),
                trusted: job.trusted,
                own_folder: Some(dir.to_path_buf()),
                codex_home: worktrees::codex_home(),
                limits: ferrum_workspace::disk_usage::Limits::default(),
            };
            let resp = ferrum_workspace::git::with_env(crate::loginenv::git_env(), || ops::handle(&env, req, cancel));
            (resp.to_json(), acted)
        }
        Err(e) => (ops::Response::Failed { message: format!("Bad request: {e}") }.to_json(), false),
    }
}

/// A new request may queue while `outstanding` (the running request plus the waiting ones)
/// leaves room for it among the [`WT_WAITING_MAX`] waiting.
fn wt_admits(outstanding: usize) -> bool {
    outstanding <= WT_WAITING_MAX
}

/// `run` (one worktree request), a panic in it answered `Failed` so the worker still answers
/// and lives on for the next request.
fn guarded(run: impl FnOnce() -> (String, bool)) -> (String, bool) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_or_else(|_| {
        let failed = ferrum_workspace::git::worktrees::ops::Response::Failed {
            message: "Git: the worktree request failed unexpectedly.".into(),
        };
        (failed.to_json(), false)
    })
}

fn wt_failed(id: u64, message: String) -> msg::GitWorktreesDone {
    msg::GitWorktreesDone { id, json: ferrum_workspace::git::worktrees::ops::Response::Failed { message }.to_json() }
}

impl GitSvc {
    fn open(cx: &Cx, o: msg::OpenGit) -> GitSvc {
        let w = if o.watch { Watcher::new(cx.waker.clone()).ok() } else { None };
        // Git runs with the user's login-shell environment (PATH, SSH_AUTH_SOCK, credential
        // helpers) as its base. The capture runs in the background from startup; if it is
        // not done yet, git starts with the server's own environment and switches at the
        // first wake after the capture finished (one helper thread blocks on it, bounded
        // by `loginenv::WAIT`): the channel never waits for it.
        let ready = crate::loginenv::wait(Duration::ZERO).is_some();
        let g = GitService::new_with_env(np(&o.dir), cx.waker.clone(), w.clone(), crate::loginenv::git_env());
        let mut env_pending = false;
        if !ready {
            let waker = cx.waker.clone();
            env_pending = std::thread::Builder::new()
                .name("ferrum-git-env".into())
                .spawn(move || {
                    crate::loginenv::wait(crate::loginenv::WAIT);
                    waker();
                })
                .is_ok();
        }
        if o.trusted {
            g.set_trusted(true);
        }
        let subs = o.server_events.then(|| cx.host.subscribe_fs(cx.chan, cx.waker.clone()));
        let (net_tx, net_rx) = crossbeam_channel::unbounded();
        GitSvc { g, w, out: Outbox::default(), state: None, subs, env_pending, dir: np(&o.dir), init: None, net: Default::default(), net_tx, net_rx, problems: !crate::switches::without_cap(ferrum_remote_proto::version::CAP_GIT_PROBLEM), wt: None }
    }
}

impl Drop for GitSvc {
    /// The channel closed (window closed, connection gone): its network operations stop, the
    /// running worktree request is cancelled and the waiting ones are dropped.
    fn drop(&mut self) {
        for c in self.net.values() {
            c.cancel();
        }
        if let Some(w) = &self.wt {
            w.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

fn untracked(u: msg::UntrackedW) -> UntrackedPolicy {
    match u {
        msg::UntrackedW::Skip => UntrackedPolicy::Skip,
        msg::UntrackedW::Trash => UntrackedPolicy::Trash,
        msg::UntrackedW::Delete => UntrackedPolicy::Delete,
    }
}

impl GitSvc {
    /// Queue a worktree request (protocol 16) on the channel's worker, starting it first.
    fn worktrees(&mut self, cx: &Cx, r: msg::GitWorktrees) {
        if self.wt.as_ref().is_some_and(|w| !wt_admits(w.outstanding)) {
            self.out.push(wt_failed(r.id, "Busy: too many worktree operations are waiting.".into()));
            return;
        }
        if self.wt.is_none() {
            match Worktrees::start(self.dir.clone(), cx.waker.clone()) {
                Ok(w) => self.wt = Some(w),
                Err(e) => {
                    self.out.push(wt_failed(r.id, format!("Git: {e}")));
                    return;
                }
            }
        }
        let Some(w) = self.wt.as_mut() else { return };
        match w.tx.send(WtJob { id: r.id, json: r.json, trusted: self.g.is_trusted() }) {
            Ok(()) => w.outstanding += 1,
            Err(_) => self.out.push(wt_failed(r.id, "Git: the worktree worker stopped.".into())),
        }
    }

    /// Switch to the login environment once its capture is done (checked before every
    /// message and wake, so whatever the client sends after the capture finished uses it).
    fn apply_login_env(&mut self) {
        if self.env_pending && crate::loginenv::wait(Duration::ZERO).is_some() {
            self.env_pending = false;
            if let Some(env) = crate::loginenv::git_env() {
                self.g.set_env(Some(env));
                self.g.refresh();
            }
        }
    }
}

impl Service for GitSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        self.apply_login_env();
        match m {
            Msg::GitSetTrusted(t) => self.g.set_trusted(t.trusted),
            Msg::GitRefresh(_) => self.g.refresh(),
            // The view's Cancel of the first read (answered by `GitProblem(Cancelled)`).
            Msg::GitCancelLoad(_) if self.problems => self.g.cancel_load(),
            Msg::GitListBranches(_) => self.g.list_branches(),
            Msg::GitHead(h) => self.g.head_content(&np(&h.path)),
            Msg::GitFsEvents(e) => self.g.handle_fs_events(&events_in(&e.events)),
            Msg::GitNetReq(r) => {
                use ferrum_workspace::git::net;
                // The trust flag is the channel's (the client's decision, `GitSetTrusted`):
                // `net::run` refuses untrusted work itself.
                let op = conv::net_op(r.op, r.rebase, r.remote);
                let cancel = net::Cancel::new();
                let (dir, waker, tx, trusted, id) = (self.dir.clone(), cx.waker.clone(), self.net_tx.clone(), self.g.is_trusted(), r.id);
                let c2 = cancel.clone();
                let spawned = std::thread::Builder::new().name("ferrum-git-net".into()).spawn(move || {
                    let out = ferrum_workspace::git::with_env(crate::loginenv::git_env(), || net::run(&dir, &op, trusted, &c2));
                    let _ = tx.send((id, out));
                    waker();
                });
                match spawned {
                    Ok(_) => {
                        self.net.insert(id, cancel);
                    }
                    Err(e) => {
                        let out = net::NetOutcome {
                            result: Err(net::NetError { kind: net::NetErrorKind::Other, message: format!("Git: {e}"), url: None }),
                            log: Vec::new(),
                        };
                        self.out.push(conv::net_done(id, &out));
                    }
                }
            }
            Msg::GitWorktrees(r) => self.worktrees(cx, r),
            Msg::GitNetCancel(c) => {
                if let Some(h) = self.net.get(&c.id) {
                    h.cancel();
                }
            }
            Msg::GitOpReq(o) => {
                let paths: Vec<PathBuf> = o.paths.iter().map(np).collect();
                match o.op {
                    msg::GitOpKind::Stage => self.g.stage(paths),
                    msg::GitOpKind::Unstage => self.g.unstage(paths),
                    msg::GitOpKind::Discard => match o.untracked {
                        Some(u) => self.g.discard_with(paths, untracked(u)),
                        None => self.g.discard(paths),
                    },
                    msg::GitOpKind::Commit => self.g.commit(&o.arg),
                    msg::GitOpKind::Checkout => self.g.checkout(&o.arg),
                    msg::GitOpKind::CreateBranch => self.g.create_branch(&o.arg),
                    msg::GitOpKind::Init => {
                        // The hardened `git init` (no hooks, no prompts) on a worker.
                        let (tx, rx) = crossbeam_channel::bounded(1);
                        let (dir, waker) = (self.dir.clone(), cx.waker.clone());
                        match std::thread::Builder::new().name("ferrum-git-init".into()).spawn(move || {
                            let _ = tx.send(ferrum_workspace::git::init(&dir));
                            waker();
                        }) {
                            Ok(_) => self.init = Some(rx),
                            Err(e) => self.out.push(msg::GitOpDone { op: msg::GitOpKind::Init, error: Some(e.to_string()) }),
                        }
                    }
                }
            }
            _ => {}
        }
        self.out.flush(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        self.apply_login_env();
        if let Some(r) = self.init.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.init = None;
            self.out.push(msg::GitOpDone { op: msg::GitOpKind::Init, error: r.err() });
            self.g.refresh();
        }
        while let Ok((id, out)) = self.net_rx.try_recv() {
            self.net.remove(&id);
            self.out.push(conv::net_done(id, &out));
            self.g.refresh();
        }
        if let Some(w) = self.wt.as_mut() {
            let mut acted = false;
            while let Ok((id, json, a)) = w.rx.try_recv() {
                w.outstanding = w.outstanding.saturating_sub(1);
                acted |= a;
                self.out.push(msg::GitWorktreesDone { id, json });
            }
            if acted {
                self.g.refresh();
            }
        }
        if let Some(w) = &self.w {
            let evs = w.poll();
            if !evs.is_empty() {
                self.g.handle_fs_events(&evs);
            }
        }
        if let Some(rx) = &self.subs {
            let evs: Vec<_> = rx.try_iter().flat_map(|b| b.to_vec()).collect();
            if !evs.is_empty() {
                self.g.handle_fs_events(&evs);
            }
        }
        for e in self.g.poll() {
            match e {
                GitEvent::Repo(r) => self.out.push(msg::GitRepo { repo: r.as_ref().map(conv::repo) }),
                GitEvent::State(s) => self.state = Some(conv::state(&s)),
                GitEvent::Branches(b) => self.out.push(msg::GitBranches { list: b.iter().map(conv::branch_entry).collect(), error: None }),
                GitEvent::HeadContent { path, content } => self.out.push(msg::GitHeadContent { path: rp(&path), content }),
                GitEvent::OpDone { op, result } => self.out.push(msg::GitOpDone { op: conv::git_op(op), error: result.err() }),
                // Why the repository cannot be read and that its first read is slow (protocol 18,
                // capability `git-problem`): the client's view shows a notice with Retry /
                // Cancel instead of "Loading repository..." for ever. An older client skips both.
                GitEvent::Problem(p) if self.problems => self.out.push(msg::GitProblem { problem: p.as_ref().map(conv::problem) }),
                GitEvent::Slow(slow) if self.problems => self.out.push(msg::GitSlow { slow }),
                GitEvent::Problem(_) | GitEvent::Slow(_) => {}
            }
        }
        self.out.flush(cx);
        if self.out.len() == 0 && cx.room()
            && let Some(s) = self.state.take()
        {
            cx.send(s);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_workspace::git::worktrees::ops::Response;

    #[test]
    fn a_panicking_worktree_request_is_answered_failed() {
        let (json, acted) = guarded(|| panic!("boom"));
        assert!(!acted);
        assert_eq!(
            Response::from_json(&json).unwrap(),
            Response::Failed { message: "Git: the worktree request failed unexpectedly.".into() }
        );
        assert_eq!(guarded(|| ("x".into(), true)), ("x".into(), true));
    }

    #[test]
    fn sixteen_requests_wait_behind_the_running_one() {
        assert!(wt_admits(0));
        // 1 running + 15 waiting: the new one becomes the 16th waiting.
        assert!(wt_admits(16));
        // 1 running + 16 waiting: Busy.
        assert!(!wt_admits(17));
    }
}
