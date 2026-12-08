//! Source control: Source Control sidebar view, editor git gutter, explorer decorations,
//! branch status item / picker and the inline diff view. Workspace trust (Git hooks /
//! repository filters) is the core service in `crate::trust`; this module only reads it.
//!
//! Everything is wired from one call, [`install`], made from `Workbench::register_builtin_views`.
//! UI-thread state lives in [`ScmShared`] (an `Rc<RefCell<..>>` shared by the sidebar view, the
//! editor extension and the explorer decoration provider). The repository state comes from
//! the host's git service (`host::services::HostGit`: local, or the server's inside WSL) as a
//! host-neutral `HostRepoState`. User operations go through [`run_op`]: locally they run
//! git on worker threads ([`jobs`]); on a remote host the server runs them (same hardening,
//! the same trust flag) and the results come back on the git channel. Either way they
//! report through the workbench wake.

pub mod diffdoc;
pub mod gitlog;
pub mod gutter;
pub mod jobs;
pub mod sync;
pub mod view;
pub mod worktrees;
pub mod worktrees_view;

use crate::commands::Command;
use crate::docs::bus::{DocEvent, DocSubscriber};
use crate::docs::{DocId, DocStore, Document};
use crate::host::HostPath;
use crate::host::services::{HostGitResult, HostRepoState};
use crate::editor::ext::{EditorExtension, GutterDecoration, GutterLane, GutterMark, InlineDecoration, InlineStyle, OverviewMark};
use crate::notify::Level;
use crate::quick_input::{self, QuickItem};
use crate::workbench::Workbench;
use crate::workbench::views::{FileDecoration, FileDecorationProvider};
use ferrum_gfx::{Color, Cx};
use ferrum_workspace::git::{GitStatusKind, Hunk};
use jobs::{GutterReq, JobResult, Jobs, OpKind};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

pub const SCM_VIEW_ID: &str = "workbench.view.scm";

/// Theme colors the extension / provider need without a `&Workbench`.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub added: Color,
    pub modified: Color,
    pub deleted: Color,
    pub untracked: Color,
    pub ignored: Color,
    pub conflict: Color,
}

impl Colors {
    pub fn of(wb: &Workbench) -> Colors {
        let t = &wb.theme;
        Colors {
            added: t.git_added,
            modified: t.git_modified,
            deleted: t.git_deleted,
            untracked: t.git_untracked,
            ignored: t.git_ignored,
            conflict: t.get("gitDecoration.conflictingResourceForeground", Color::rgb(0xe4676b)),
        }
    }
    pub fn of_kind(&self, k: GitStatusKind) -> Color {
        match k {
            GitStatusKind::Modified => self.modified,
            GitStatusKind::Added | GitStatusKind::Renamed => self.added,
            GitStatusKind::Deleted => self.deleted,
            GitStatusKind::Untracked => self.untracked,
            GitStatusKind::Ignored => self.ignored,
            GitStatusKind::Conflicted => self.conflict,
        }
    }
}

pub fn letter(k: GitStatusKind) -> &'static str {
    match k {
        GitStatusKind::Modified => "M",
        GitStatusKind::Added => "A",
        GitStatusKind::Deleted => "D",
        GitStatusKind::Renamed => "R",
        GitStatusKind::Untracked => "U",
        GitStatusKind::Ignored => "I",
        GitStatusKind::Conflicted => "C",
    }
}

fn severity(k: GitStatusKind) -> u8 {
    match k {
        GitStatusKind::Conflicted => 6,
        GitStatusKind::Deleted => 5,
        GitStatusKind::Modified => 4,
        GitStatusKind::Added | GitStatusKind::Renamed => 3,
        GitStatusKind::Untracked => 2,
        GitStatusKind::Ignored => 1,
    }
}

/// Hunks of one open document against HEAD.
#[derive(Clone)]
pub struct DocGit {
    pub path: HostPath,
    pub hunks: Vec<Hunk>,
    /// Buffer version the hunks were computed for.
    pub version: u64,
    pub head: Option<Arc<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRow {
    Added,
    Removed,
}

pub struct ScmShared {
    pub root: Option<HostPath>,
    pub state: Option<Arc<HostRepoState>>,
    pub is_repo: Option<bool>,
    /// Bumped whenever the repository state changes (HEAD content may differ).
    pub epoch: u64,
    /// Path (canonical spelling) -> (strongest status, aggregated-from-children).
    pub deco: HashMap<HostPath, (GitStatusKind, bool)>,
    pub docs: HashMap<DocId, DocGit>,
    pub diffs: HashMap<DocId, Vec<(u32, DiffRow)>>,
    pub jobs: Jobs,
    pub colors: Colors,
    pub trusted: bool,
    pub trust_note_shown: bool,
    /// The workspace services' connection generation the state belongs to.
    pub generation: Option<u64>,
    /// Set after a successful commit so the view clears its message box.
    pub commit_ok_seq: u64,
    pub error: Option<String>,
    /// Remote: a commit waiting for the staging it asked for ("Stage N and Commit").
    pub remote_commit_after_stage: Option<String>,
    /// Remote: "Open Changes" waiting for HEAD's text and the working text.
    pub remote_diff: Option<RemoteDiff>,
    /// Remote gutter: HEAD text per file (with the commit it was read at), fetched through
    /// `RemoteGit::head_content`; documents waiting for one; requests in flight.
    pub remote_heads: HashMap<ferrum_remote::RemotePath, (Option<String>, Option<Arc<String>>)>,
    pub remote_heads_wanted: std::cell::RefCell<Vec<ferrum_remote::RemotePath>>,
    pub remote_heads_pending: std::collections::HashSet<ferrum_remote::RemotePath>,
    /// The window's host is unreachable (`Host::offline`): views show nothing that looks live.
    pub offline: bool,
    /// Fetch / pull / push / sync / publish ([`sync`]).
    pub net: sync::NetState,
    /// The Worktrees section ([`worktrees`]).
    pub wt: worktrees::WtState,
    /// The folder is open through a server (remote window): the problem's fix is on that host.
    pub remote: bool,
    /// Why git could not read the repository (the view says so instead of loading for ever).
    pub problem: Option<ferrum_workspace::git::RepoProblem>,
    /// The first read of the repository is taking long (a slow share).
    pub slow: bool,
}

/// The two halves of a remote diff view (`None` = not here yet; `Some(None)` = absent).
#[derive(Clone, Debug, Default)]
pub struct RemoteDiff {
    pub path: Option<HostPath>,
    pub head: Option<Option<String>>,
    pub work: Option<Option<String>>,
}

pub type Shared = Rc<RefCell<ScmShared>>;

impl ScmShared {
    /// The local repository root and trust flag (`None` on a remote host: operations go to
    /// the server instead).
    pub fn root_and_trust(&self) -> Option<(PathBuf, bool)> {
        let r = self.state.as_ref().map(|s| s.root.clone()).or_else(|| self.root.clone())?;
        Some((r.as_local()?.to_path_buf(), self.trusted))
    }

    pub fn status_count(&self) -> usize {
        // Disconnected from the remote host: no badge (the count would look live).
        if self.offline {
            return 0;
        }
        self.state
            .as_ref()
            .map(|s| s.statuses.values().filter(|st| st.kind != GitStatusKind::Ignored).count())
            .unwrap_or(0)
    }
}

/// Register the Source Control view, the git extension, decorations and commands.
pub fn install(wb: &mut Workbench) {
    let shared: Shared = Rc::new(RefCell::new(ScmShared {
        root: None,
        state: None,
        is_repo: None,
        epoch: 0,
        deco: HashMap::new(),
        docs: HashMap::new(),
        diffs: HashMap::new(),
        jobs: Jobs::new(wb.waker.clone()),
        colors: Colors::of(wb),
        trusted: false,
        trust_note_shown: false,
        generation: None,
        commit_ok_seq: 0,
        error: None,
        remote_commit_after_stage: None,
        remote_diff: None,
        remote_heads: HashMap::new(),
        remote_heads_wanted: Default::default(),
        remote_heads_pending: Default::default(),
        offline: false,
        net: sync::NetState::default(),
        wt: worktrees::WtState::default(),
        remote: false,
        problem: None,
        slow: false,
    }));
    wb.register_sidebar_view(Box::new(view::ScmView::new(shared.clone())));
    wb.add_extension(Box::new(Controller { s: shared.clone() }));
    wb.subscribe(Rc::new(GutterSync { s: shared.clone() }));
    wb.file_decorations.push(Box::new(Provider { s: shared.clone() }));
    register_commands(wb, &shared);
    sync::register_commands(wb, &shared);
    worktrees::register_commands(wb, &shared);
}

/// The Source Control view's shared state (F2: for callers that only have the workbench).
pub fn shared(wb: &mut Workbench) -> Option<Shared> {
    crate::workbench::views::with_sidebar_of::<view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.shared())
}

// ---------------------------------------------------------------------------------- provider

struct Provider {
    s: Shared,
}

impl FileDecorationProvider for Provider {
    fn decoration(&self, path: &HostPath) -> Option<FileDecoration> {
        let sh = self.s.borrow();
        let st = sh.state.as_ref()?;
        let p = st.canonical_path(path);
        let (kind, agg) = match sh.deco.get(&p) {
            Some(e) => *e,
            None => {
                // Inside an untracked directory.
                let s = st.status_of(&p)?;
                (s.kind, false)
            }
        };
        if kind == GitStatusKind::Ignored {
            return Some(FileDecoration { color: None, badge: None, faded: true });
        }
        Some(FileDecoration {
            color: Some(sh.colors.of_kind(kind)),
            badge: Some(if agg { "\u{2022}".to_string() } else { letter(kind).to_string() }),
            faded: false,
        })
    }
}

fn rebuild_deco(sh: &mut ScmShared) {
    sh.deco.clear();
    let Some(st) = sh.state.clone() else { return };
    for (p, s) in &st.statuses {
        sh.deco.insert(p.clone(), (s.kind, false));
        if s.kind == GitStatusKind::Ignored {
            continue;
        }
        let mut cur = p.parent();
        while let Some(d) = cur {
            if d == st.root || !d.starts_with(&st.root) {
                break;
            }
            let e = sh.deco.entry(d.clone()).or_insert((s.kind, true));
            if e.1 && severity(s.kind) > severity(e.0) {
                e.0 = s.kind;
            }
            cur = d.parent();
        }
    }
}

// ---------------------------------------------------------------------------------- extension

struct Controller {
    s: Shared,
}

fn request_gutter(sh: &ScmShared, doc: &Document) {
    if sh.diffs.contains_key(&doc.id) || !doc.is_ready() || doc.untitled.is_some() {
        return;
    }
    let (Some(path), Some(st)) = (doc.host_path(), sh.state.as_ref()) else { return };
    if doc.buffer.len_bytes() > jobs::GUTTER_MAX_BYTES || !path.starts_with(&st.root) {
        return;
    }
    // A remote document: HEAD's text comes from the server (cached per commit); the
    // worker only diffs.
    let head = match path.as_remote() {
        Some(rp) => match sh.remote_heads.get(rp) {
            Some((commit, text)) if *commit == st.branch.oid => Some(text.clone()),
            _ => {
                sh.remote_heads_wanted.borrow_mut().push(rp.clone());
                sh.jobs.wake();
                return;
            }
        },
        None => None,
    };
    sh.jobs.request_gutter(GutterReq {
        doc: doc.id,
        path,
        root: st.root.as_local().map(|r| r.to_path_buf()),
        rope: doc.buffer.rope().clone(),
        version: doc.buffer.version(),
        epoch: sh.epoch,
        commit: st.branch.oid.clone(),
        head,
    });
}

/// Keeps the gutter diff of every open document current (bus subscriber: every edit,
/// whoever made it, reaches it).
struct GutterSync {
    s: Shared,
}

impl DocSubscriber for GutterSync {
    fn id(&self) -> &'static str {
        "scm"
    }
    fn on_event(&self, docs: &DocStore, ev: &DocEvent) -> bool {
        let Ok(mut sh) = self.s.try_borrow_mut() else { return false };
        match ev {
            DocEvent::Opened(id) | DocEvent::Saved(id) => {
                if let Some(d) = docs.get(*id) {
                    request_gutter(&sh, d);
                }
            }
            DocEvent::Changed(ch) => {
                // An empty change is a version bump with the same text.
                if !ch.edits.is_empty()
                    && let Some(d) = docs.get(ch.doc)
                {
                    request_gutter(&sh, d);
                }
            }
            DocEvent::Renamed { doc, .. } => {
                sh.docs.remove(doc);
                if let Some(d) = docs.get(*doc) {
                    request_gutter(&sh, d);
                }
            }
            DocEvent::Closed { doc, .. } => {
                sh.docs.remove(doc);
                sh.diffs.remove(doc);
                sh.jobs.forget_gutter(*doc);
            }
            DocEvent::Deleted { doc, .. } => {
                sh.docs.remove(doc);
                sh.diffs.remove(doc);
            }
        }
        true
    }
}

impl EditorExtension for Controller {
    fn id(&self) -> &'static str {
        "scm"
    }

    fn gutter(&self, doc: &Document, rows: Range<u32>, out: &mut Vec<GutterDecoration>) {
        let sh = self.s.borrow();
        if let Some(marks) = sh.diffs.get(&doc.id) {
            for (row, kind) in marks.iter().filter(|(r, _)| rows.contains(r)) {
                let c = match kind {
                    DiffRow::Added => sh.colors.added,
                    DiffRow::Removed => sh.colors.deleted,
                };
                out.push(GutterDecoration { row: *row, lane: GutterLane::Change, mark: GutterMark::Bar(c) });
            }
            return;
        }
        let Some(g) = sh.docs.get(&doc.id) else { return };
        let last = doc.buffer.max_row();
        for h in &g.hunks {
            match h.kind {
                ferrum_workspace::HunkKind::Deleted => {
                    let row = (h.new_start as u32).min(last);
                    if rows.contains(&row) {
                        out.push(GutterDecoration {
                            row,
                            lane: GutterLane::Change,
                            mark: GutterMark::DeletedMarker(sh.colors.deleted),
                        });
                    }
                }
                k => {
                    let c = if k == ferrum_workspace::HunkKind::Added { sh.colors.added } else { sh.colors.modified };
                    let (a, b) = (h.new_start as u32, (h.new_start + h.new_lines) as u32);
                    for row in a.max(rows.start)..b.min(rows.end) {
                        out.push(GutterDecoration { row, lane: GutterLane::Change, mark: GutterMark::Bar(c) });
                    }
                }
            }
        }
    }

    fn inline(&self, doc: &Document, range: Range<usize>, out: &mut Vec<InlineDecoration>) {
        let sh = self.s.borrow();
        let Some(marks) = sh.diffs.get(&doc.id) else { return };
        let b = &doc.buffer;
        let (r0, r1) = (b.row_of(range.start), b.row_of(range.end.min(b.len_bytes())));
        for (row, kind) in marks.iter().filter(|(r, _)| *r >= r0 && *r <= r1) {
            let c = match kind {
                DiffRow::Added => sh.colors.added.with_alpha(0.22),
                DiffRow::Removed => sh.colors.deleted.with_alpha(0.22),
            };
            let (s, e) = (b.line_start(*row), b.line_end(*row));
            // Include the line break so empty lines are tinted too.
            out.push(InlineDecoration { range: s..(e + 1).min(b.len_bytes()).max(e), style: InlineStyle::Background(c) });
        }
    }

    fn overview(&self, doc: &Document, out: &mut Vec<OverviewMark>) {
        let sh = self.s.borrow();
        let c = &sh.colors;
        if let Some(marks) = sh.diffs.get(&doc.id) {
            for (row, kind) in marks.iter().take(4000) {
                let color = if *kind == DiffRow::Added { c.added } else { c.deleted };
                out.push(OverviewMark { row: *row, color });
            }
            return;
        }
        let Some(g) = sh.docs.get(&doc.id) else { return };
        for h in &g.hunks {
            let color = match h.kind {
                ferrum_workspace::HunkKind::Added => c.added,
                ferrum_workspace::HunkKind::Modified => c.modified,
                ferrum_workspace::HunkKind::Deleted => c.deleted,
            };
            let n = h.new_lines.clamp(1, 200);
            for i in 0..n {
                out.push(OverviewMark { row: (h.new_start + i) as u32, color });
            }
        }
    }

    fn on_wake(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        let sh_rc = self.s.clone();
        sync(wb, cx, &sh_rc)
    }
}

/// Poll workspace / git state and background results (called on every UI wake).
fn sync(wb: &mut Workbench, cx: &mut Cx, shared: &Shared) -> bool {
    let mut redraw = false;
    let mut state_changed = false;
    let mut folder_changed = false;
    let mut remote_results: Vec<HostGitResult> = Vec::new();
    {
        let mut sh = shared.borrow_mut();
        sh.colors = Colors::of(wb);
        let offline = wb.host.offline().is_some();
        if sh.offline != offline {
            sh.offline = offline;
            redraw = true;
        }
        let root = wb.workspace.as_ref().map(|w| w.root.clone());
        let generation = wb.workspace.as_ref().map(|w| w.generation);
        if root != sh.root || generation != sh.generation {
            sh.root = root.clone();
            sh.generation = generation;
            sh.state = None;
            sh.docs.clear();
            sh.deco.clear();
            sh.trust_note_shown = false;
            sh.remote_commit_after_stage = None;
            sh.remote_diff = None;
            sh.remote_heads.clear();
            sh.remote_heads_pending.clear();
            sh.problem = None;
            sh.slow = false;
            sh.remote = false;
            // An operation of the previous folder / connection: its answer is ignored.
            if let Some(r) = sh.net.running.take()
                && let Some(c) = &r.cancel
            {
                c.cancel();
            }
            // Locally a `.git` up the tree says "repository"; remotely the server's first
            // answer decides (no local disk call for a remote path).
            sh.is_repo = root.as_ref().and_then(HostPath::as_local).map(|r| r.ancestors().any(|a| a.join(".git").exists()));
            sh.trusted = wb.is_trusted();
            folder_changed = true;
            redraw = true;
        }
        if let Some(ws) = wb.workspace.as_mut() {
            for r in ws.git.take_results() {
                remote_results.push(r);
            }
            let new = ws.git.state().cloned();
            let changed = match (&sh.state, &new) {
                (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                (None, None) => false,
                _ => true,
            };
            if changed {
                // Only a different HEAD commit (or a repository appearing / vanishing) can
                // change what a gutter diffs against; staging, status and branch-name
                // changes cannot, so they never re-run the per-document git work.
                let old_commit = sh.state.as_ref().map(|s| (s.root.clone(), s.branch.oid.clone()));
                let new_commit = new.as_ref().map(|s| (s.root.clone(), s.branch.oid.clone()));
                state_changed = old_commit != new_commit;
                sh.state = new;
                rebuild_deco(&mut sh);
                if state_changed {
                    sh.epoch += 1;
                }
                redraw = true;
            }
            if sh.state.is_some() && sh.is_repo != Some(true) {
                sh.is_repo = Some(true);
                redraw = true;
            }
            let (problem, slow, remote) = (ws.git.problem().cloned(), ws.git.is_slow(), ws.git.is_remote());
            if sh.problem != problem || sh.slow != slow || sh.remote != remote {
                sh.problem = problem;
                sh.slow = slow;
                sh.remote = remote;
                redraw = true;
            }
            // A folder that is not a repository: the git service says so (remote: it answered
            // without a repository, or the repository vanished; local: git said "not a git
            // repository" although a `.git` up the tree made the view expect one).
            if sh.state.is_none() && ws.git.known_no_repo() && sh.is_repo != Some(false) {
                sh.is_repo = Some(false);
                redraw = true;
            }
            sh.trusted = ws.git.is_trusted();
        }
        if state_changed {
            for d in wb.docs.iter() {
                request_gutter(&sh, d);
            }
        }
    }
    if folder_changed {
        worktrees::on_generation(wb, shared);
    }
    if wb.workspace.as_ref().is_some_and(|w| w.git.is_dormant()) {
        worktrees::on_dormant(wb, shared);
    }
    if worktrees::first_state(wb, shared) {
        worktrees::on_repo_open(wb, shared);
    }
    // Remote gutter: ask the server for the HEAD text the documents need (once per file
    // and commit).
    let wanted: Vec<ferrum_remote::RemotePath> = shared.borrow().remote_heads_wanted.borrow_mut().drain(..).collect();
    if !wanted.is_empty()
        && let Some(g) = wb.workspace.as_ref().and_then(|w| w.git.remote_service())
    {
        let mut sh = shared.borrow_mut();
        for p in wanted {
            if sh.remote_heads_pending.insert(p.clone()) {
                g.head_content(&p);
            }
        }
    }
    // Gutter results.
    {
        let mut sh = shared.borrow_mut();
        while let Ok(r) = sh.jobs.grx.try_recv() {
            // A result for a document that closed meanwhile is dropped (it would re-insert
            // up to 2 MB of HEAD text for a document nobody can see).
            if wb.docs.get(r.doc).is_none() {
                continue;
            }
            if r.epoch != sh.epoch && sh.docs.get(&r.doc).is_some_and(|d| d.version > r.version) {
                continue;
            }
            let same = sh.docs.get(&r.doc).is_some_and(|d| d.version == r.version && d.hunks == r.hunks);
            sh.docs.insert(r.doc, DocGit { path: r.path, hunks: r.hunks, version: r.version, head: r.head });
            if !same {
                redraw = true;
            }
        }
    }
    // Job results (local worker threads), and the remote service's answers.
    let mut results: Vec<JobResult> = {
        let mut sh = shared.borrow_mut();
        let v: Vec<JobResult> = sh.jobs.rx.try_iter().collect();
        sh.jobs.in_flight = sh.jobs.in_flight.saturating_sub(v.len() as u32);
        v
    };
    for r in remote_results {
        match r {
            HostGitResult::Op { op, result } => {
                let kind = op_kind(op);
                {
                    let mut sh = shared.borrow_mut();
                    sh.jobs.in_flight = sh.jobs.in_flight.saturating_sub(1);
                }
                // "Stage N and Commit": the commit follows a successful staging.
                if kind == OpKind::Stage {
                    let pending = shared.borrow_mut().remote_commit_after_stage.take();
                    if let Some(msg) = pending {
                        match &result {
                            Ok(()) => {
                                if let Some(g) = wb.workspace.as_ref().and_then(|w| w.git.remote_service()) {
                                    g.commit(&msg);
                                    shared.borrow_mut().jobs.in_flight += 1;
                                }
                                continue;
                            }
                            Err(_) => {
                                results.push(JobResult::Op { kind: OpKind::Commit, result });
                                continue;
                            }
                        }
                    }
                }
                results.push(JobResult::Op { kind, result });
            }
            HostGitResult::Branches(b) => {
                {
                    let mut sh = shared.borrow_mut();
                    sh.jobs.in_flight = sh.jobs.in_flight.saturating_sub(1);
                }
                results.push(JobResult::Branches(Ok(b)));
            }
            HostGitResult::Net { id, outcome } => results.push(JobResult::Net { id, outcome }),
            // Matched to its request by id in `worktrees::on_response`; an answer that cannot be
            // read still answers its request (as Failed).
            HostGitResult::Worktrees { id, json } => {
                let resp = ferrum_workspace::git::worktrees::ops::Response::from_json(&json).unwrap_or_else(|e| {
                    ferrum_workspace::git::worktrees::ops::Response::Failed { message: format!("Git: the server's answer could not be read: {e}") }
                });
                results.push(JobResult::Worktrees { id, resp });
            }
            HostGitResult::Init(result) => {
                {
                    let mut sh = shared.borrow_mut();
                    sh.jobs.in_flight = sh.jobs.in_flight.saturating_sub(1);
                }
                match &result {
                    // Discover the new repository with a fresh git channel (as a local init
                    // reopens the folder's services).
                    Ok(()) => {
                        let conn = wb.host.conn().cloned();
                        let waker = wb.waker.clone();
                        let trusted = wb.is_trusted();
                        if let (Some(conn), Some(ws)) = (conn, wb.workspace.as_mut())
                            && let Some(root) = ws.root.as_remote().cloned()
                        {
                            let mut g = crate::host::services::HostGit::remote(crate::host::services::remote_git(&conn, &root, &waker));
                            g.set_trusted(trusted);
                            ws.git = g;
                        }
                        wb.notify(Level::Info, "Initialized a Git repository.");
                    }
                    Err(e) => {
                        let msg = e.trim().to_string();
                        shared.borrow_mut().error = Some(msg.clone());
                        wb.notify(Level::Error, &format!("Git: {msg}"));
                    }
                }
            }
            HostGitResult::HeadContent { path, content } => {
                let mut sh = shared.borrow_mut();
                // The remote gutter's HEAD text.
                if let Some(rp) = path.as_remote()
                    && sh.remote_heads_pending.remove(rp)
                {
                    let commit = sh.state.as_ref().and_then(|s| s.branch.oid.clone());
                    sh.remote_heads.insert(rp.clone(), (commit, content.as_deref().map(|t| Arc::new(jobs::norm(t)))));
                    for d in wb.docs.iter().filter(|d| d.remote.as_ref() == Some(rp)) {
                        request_gutter(&sh, d);
                    }
                }
                if let Some(d) = sh.remote_diff.as_mut()
                    && d.path.as_ref() == Some(&path)
                {
                    d.head = Some(content);
                }
            }
        }
    }
    // A remote diff whose two halves are here.
    let ready = {
        let sh = shared.borrow();
        sh.remote_diff.as_ref().is_some_and(|d| d.head.is_some() && d.work.is_some())
    };
    if ready && let Some(d) = shared.borrow_mut().remote_diff.take() {
        results.push(JobResult::Diff { path: d.path.unwrap_or(HostPath::Local(PathBuf::new())), head: d.head.flatten(), work: d.work.flatten(), staged: false });
    }
    for r in results {
        redraw = true;
        match r {
            JobResult::Op { kind, result } => {
                if let Some(ws) = wb.workspace.as_ref() {
                    ws.git.refresh();
                }
                if matches!(kind, OpKind::Discard | OpKind::Checkout)
                    && let Some(root) = wb.workspace.as_ref().and_then(|w| w.local_root())
                {
                    // Files the operation removed stay open as unsaved buffers.
                    wb.files_deleted(&root);
                }
                match result {
                    Ok(()) => {
                        if kind == OpKind::Commit {
                            shared.borrow_mut().commit_ok_seq += 1;
                            wb.notify(Level::Info, "Committed.");
                        }
                        if kind == OpKind::Init {
                            // Re-discover the repository by reopening the folder's services.
                            if let Some(root) = wb.workspace.as_ref().and_then(|w| w.local_root()) {
                                wb.workspace = None;
                                wb.open_folder(cx, &root, false);
                            }
                        }
                    }
                    Err(e) => {
                        let msg = e.trim().to_string();
                        shared.borrow_mut().error = Some(msg.clone());
                        wb.notify(Level::Error, &format!("Git: {msg}"));
                    }
                }
            }
            JobResult::Branches(Ok(list)) => open_branch_picker(wb, shared, list),
            JobResult::Branches(Err(e)) => wb.notify(Level::Error, &format!("Git: {e}")),
            JobResult::Diff { path, head, work, staged } => diffdoc::open_diff(wb, cx, shared, &path, head, work, staged),
            JobResult::Net { id, outcome } => sync::finished(wb, cx, shared, id, outcome),
            JobResult::Worktrees { id, resp } => worktrees::on_response(wb, shared, id, resp),
        }
    }
    redraw |= sync::tick(wb, cx, shared);
    redraw
}

/// Workspace trust changed (core service): Git operations started from now on use it.
pub fn trust_changed(wb: &mut Workbench, trusted: bool) {
    if let Some(sh) = crate::workbench::views::with_sidebar_of::<view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.shared()) {
        sh.borrow_mut().trusted = trusted;
    }
}

/// Gutter state for scripted tests (`dump-state` → `/scm`): per open document its hunks,
/// the buffer version they were computed for and whether that is the current version.
/// Agent Mode: the gutter worker thread ends (its HEAD cache goes with it) and the
/// documents' gutters are forgotten (recomputed when an editor shows them again).
pub fn stop_gutter(wb: &mut Workbench) {
    if let Some(sh) = crate::workbench::views::with_sidebar_of::<view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.shared()) {
        let mut sh = sh.borrow_mut();
        sh.jobs.stop_gutter();
    }
}

pub fn dump(wb: &mut Workbench) -> Value {
    let Some(sh) = crate::workbench::views::with_sidebar_of::<view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.shared()) else {
        return Value::Null;
    };
    let sh = sh.borrow();
    // Only documents that are still open (a late result for a closed one is not a gutter).
    let mut docs: Vec<Value> = sh
        .docs
        .iter()
        .filter(|(id, _)| wb.docs.get(**id).is_some())
        .map(|(id, g)| {
            let cur = wb.docs.get(*id).map(|d| d.buffer.version());
            serde_json::json!({
                "path": g.path.display(),
                "fresh": cur == Some(g.version),
                "hunks": g.hunks.iter().map(|h| serde_json::json!({
                    "kind": format!("{:?}", h.kind), "newStart": h.new_start, "newLines": h.new_lines,
                    "oldStart": h.old_start, "oldLines": h.old_lines,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    docs.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    let all_fresh = docs.iter().all(|d| d["fresh"] == true);
    serde_json::json!({
        "gutter": docs, "allFresh": all_fresh, "diffDocs": sh.diffs.len(),
        "gitContentReads": ferrum_workspace::git::content_reads(),
        "gutterEntries": sh.docs.len(),
        "gutterWorkerDocs": sh.jobs.worker_docs.load(std::sync::atomic::Ordering::SeqCst),
        "sync": sync::dump(&sh),
        "worktrees": worktrees::dump(&sh),
    })
}

// ---------------------------------------------------------------------------------- status bar

/// Called from `Workbench::update_builtin_status`: makes the branch item clickable, and sets
/// the Synchronize Changes / Publish Branch item next to it ([`sync`]; VS Code shows the
/// ahead / behind counts there, not on the branch item). The "Restricted Mode" item belongs
/// to `crate::trust`.
pub fn decorate_status(wb: &mut Workbench) {
    sync::decorate_status(wb);
    if wb.workspace.is_none() || wb.host.offline().is_some() {
        return;
    }
    if let Some(item) = wb.status.get("status.scm.branch").cloned() {
        let mut it = item;
        it.command = Some("git.checkout".into());
        it.tooltip = "Checkout branch/tag...".into();
        wb.status.set(it);
    }
}

// ---------------------------------------------------------------------------------- branches

fn open_branch_picker(wb: &mut Workbench, shared: &Shared, list: Vec<ferrum_workspace::git::BranchEntry>) {
    let mut items = vec![QuickItem { label: "+ Create new branch...".into(), id: "\u{0}new".into(), ..Default::default() }];
    for b in list.iter().filter(|b| !b.is_remote).chain(list.iter().filter(|b| b.is_remote)) {
        items.push(QuickItem {
            label: b.name.clone(),
            description: if b.is_current {
                "current".into()
            } else if b.is_remote {
                "remote".into()
            } else {
                String::new()
            },
            id: b.name.clone(),
            icon: Some(crate::icons::Icon::Branch),
            ..Default::default()
        });
    }
    let sh = shared.clone();
    quick_input::open_pick(wb, "Select a branch or create a new branch", items, move |wb, cx, it| {
        if it.id == "\u{0}new" {
            create_branch_prompt(wb, &sh);
        } else if !it.description.eq("current") {
            run_op(wb, &sh, Op::Checkout(it.id.clone()));
        }
        cx.request_redraw();
    });
}

fn create_branch_prompt(wb: &mut Workbench, shared: &Shared) {
    let sh = shared.clone();
    quick_input::open_prompt(wb, "Branch name", "", None, move |wb, _cx, name| {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        run_op(wb, &sh, Op::CreateBranch(name));
    });
}

// ---------------------------------------------------------------------------------- commands

fn register_commands(wb: &mut Workbench, shared: &Shared) {
    wb.commands.register(Command::new("workbench.view.scm", "Show Source Control", |wb, cx, _| {
        if let Some(i) = wb.sidebar.index_of(SCM_VIEW_ID) {
            wb.sidebar.active = i;
            wb.focus_sidebar(cx);
        }
        crate::workbench::views::with_sidebar_of::<view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.focus_input());
    }).category("View"));
    let sh = shared.clone();
    wb.commands.register(Command::new("git.checkout", "Checkout to...", move |wb, _cx, _| {
        if sh.borrow().state.is_some() {
            run_op(wb, &sh, Op::Branches);
        } else {
            wb.notify(Level::Info, "The open folder is not a Git repository.");
        }
    }).category("Git"));
    let sh = shared.clone();
    wb.commands.register(Command::new("git.branch", "Create Branch...", move |wb, _cx, _| create_branch_prompt(wb, &sh)).category("Git"));
    let sh = shared.clone();
    wb.commands.register(Command::new("git.refresh", "Refresh", move |wb, _cx, _| {
        if let Some(ws) = wb.workspace.as_ref() {
            ws.git.refresh();
        }
        let _ = &sh;
    }).category("Git"));
    let sh = shared.clone();
    wb.commands.register(Command::new("git.init", "Initialize Repository", move |wb, _cx, _| run_op(wb, &sh, Op::Init)).category("Git"));
    // Per-path commands: args {"path": "..."} (default: the active editor's file).
    for (id, title, which) in [("git.stage", "Stage Changes", 0u8), ("git.unstage", "Unstage Changes", 1), ("git.clean", "Discard Changes", 2)] {
        let sh = shared.clone();
        wb.commands.register(
            Command::new(id, title, move |wb, _cx, a| {
                let path = a
                    .get("path")
                    .and_then(Value::as_str)
                    .and_then(|p| wb.host_path_arg(p))
                    .or_else(|| wb.active_doc_view().and_then(|(d, _)| d.path().map(|p| HostPath::Local(p.to_path_buf()))));
                let Some(p) = path else { return };
                match which {
                    0 => view::spawn_stage(wb, &sh, vec![p]),
                    1 => view::spawn_unstage(wb, &sh, vec![p]),
                    _ => {
                        let untracked = sh.borrow().state.as_ref().and_then(|s| s.status_of(&p)).is_some_and(|s| s.kind == GitStatusKind::Untracked);
                        let name = p.file_name().unwrap_or_default();
                        // Like the "Changes" section: unstaged changes only.
                        view::confirm_discard(wb, &sh, &format!("Are you sure you want to discard changes in '{name}'?"), vec![p], untracked)
                    }
                }
            })
            .category("Git"),
        );
    }
    let sh = shared.clone();
    wb.commands.register(Command::new("git.stageAll", "Stage All Changes", move |wb, cx, _| view::stage_all(wb, cx, &sh)).category("Git"));
    let sh = shared.clone();
    wb.commands.register(Command::new("git.unstageAll", "Unstage All Changes", move |wb, cx, _| view::unstage_all(wb, cx, &sh)).category("Git"));
    let sh = shared.clone();
    wb.commands.register(Command::new("git.commit", "Commit", move |wb, cx, _| view::commit_from_command(wb, cx, &sh)).category("Git"));
    let sh = shared.clone();
    wb.commands.register(
        Command::new("editor.action.dirtydiff.next", "Go to Next Change", move |wb, cx, _| gutter::goto_change(wb, cx, &sh, true))
            .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("editor.action.dirtydiff.previous", "Go to Previous Change", move |wb, cx, _| {
            gutter::goto_change(wb, cx, &sh, false)
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.revertSelectedRanges", "Revert Selected Ranges", move |wb, cx, _| {
            gutter::revert_selected(wb, cx, &sh)
        })
        .category("Git"),
    );
    let sh = shared.clone();
    wb.commands.register(
        Command::new("git.openChange", "Open Changes", move |wb, _cx, a| {
            if let Some(p) = a.get("path").and_then(Value::as_str).and_then(|p| wb.host_path_arg(p)) {
                // `{"staged": true}`: the staged change (HEAD against the index)
                if a.get("staged").and_then(Value::as_bool) == Some(true) {
                    run_op(wb, &sh, Op::DiffStaged(p));
                } else {
                    view::request_diff(wb, &sh, &p);
                }
            } else if let Some(p) = wb.active_doc_view().and_then(|(d, _)| d.path().map(|p| HostPath::Local(p.to_path_buf()))) {
                view::request_diff(wb, &sh, &p);
            }
        })
        .category("Git"),
    );
}

// ---------------------------------------------------------------------------------- operations

/// A user git operation, on whichever host the workspace is.
#[derive(Clone, Debug)]
pub enum Op {
    Stage(Vec<HostPath>),
    Unstage(Vec<HostPath>),
    Discard(Vec<HostPath>),
    /// Optionally stage `stage_first`, then commit the index.
    Commit { message: String, stage_first: Vec<HostPath> },
    Checkout(String),
    CreateBranch(String),
    Branches,
    Diff(HostPath),
    /// A Staged Changes row: HEAD against the index.
    DiffStaged(HostPath),
    Init,
}

fn op_kind(op: ferrum_workspace::git::GitOp) -> OpKind {
    use ferrum_workspace::git::GitOp;
    match op {
        GitOp::Stage => OpKind::Stage,
        GitOp::Unstage => OpKind::Unstage,
        GitOp::Discard => OpKind::Discard,
        GitOp::Commit => OpKind::Commit,
        GitOp::Checkout => OpKind::Checkout,
        GitOp::CreateBranch => OpKind::CreateBranch,
    }
}

/// Run `op`: locally on a worker thread (hardened git, the trust flag), remotely on the
/// server's git service (the same hardening there; the trust flag was sent with
/// `set_trusted`). Results arrive in [`sync`].
pub fn run_op(wb: &mut Workbench, shared: &Shared, op: Op) {
    if let Some(g) = wb.workspace.as_ref().and_then(|w| w.git.remote_service()) {
        use crate::host::services::remote_paths;
        let mut s = shared.borrow_mut();
        match op {
            Op::Stage(p) if !p.is_empty() => g.stage(remote_paths(&p)),
            Op::Unstage(p) if !p.is_empty() => g.unstage(remote_paths(&p)),
            // Like the local "Changes" discard: untracked files go to the trash.
            Op::Discard(p) if !p.is_empty() => g.discard_with(remote_paths(&p), ferrum_workspace::UntrackedPolicy::Trash),
            Op::Commit { message, stage_first } => {
                if stage_first.is_empty() {
                    g.commit(&message);
                } else {
                    s.remote_commit_after_stage = Some(message);
                    g.stage(remote_paths(&stage_first));
                }
            }
            Op::Checkout(b) => g.checkout(&b),
            Op::CreateBranch(b) => g.create_branch(&b),
            Op::Branches => g.list_branches(),
            // (a staged row in a WSL window: the server's git service has no index read
            // yet, so it shows the working-tree diff)
            Op::Diff(p) | Op::DiffStaged(p) => {
                let Some(rp) = p.as_remote().cloned() else { return };
                g.head_content(&rp);
                s.remote_diff = Some(RemoteDiff { path: Some(p), head: None, work: None });
                drop(s);
                crate::host::preview::load_for_diff(wb, &rp);
                return;
            }
            Op::Init => {
                if !wb.host.conn().is_some_and(|c| c.server_has("git-init")) {
                    drop(s);
                    wb.notify(Level::Info, "The Ferrum server in WSL is too old to initialize a repository: reconnect to update it, or run `git init` in the terminal.");
                    return;
                }
                g.init();
            }
            _ => return,
        }
        s.jobs.in_flight += 1;
        return;
    }
    use crate::host::services::local_paths;
    let mut s = shared.borrow_mut();
    let local_root = s.root.as_ref().and_then(HostPath::as_local).map(|p| p.to_path_buf());
    let Some((root, trusted)) = s.root_and_trust() else {
        if let (Op::Init, Some(root)) = (&op, local_root) {
            s.jobs.spawn("init", move || jobs::init(root));
        }
        return;
    };
    match op {
        Op::Stage(p) if !p.is_empty() => {
            s.jobs.spawn("stage", move || jobs::stage(root, local_paths(&p), trusted));
        }
        Op::Unstage(p) if !p.is_empty() => {
            s.jobs.spawn("unstage", move || jobs::unstage(root, local_paths(&p), trusted));
        }
        Op::Discard(p) if !p.is_empty() => {
            s.jobs.spawn("discard", move || jobs::discard(root, local_paths(&p), trusted));
        }
        Op::Commit { message, stage_first } => {
            s.jobs.spawn("commit", move || jobs::commit(root, message, local_paths(&stage_first), trusted));
        }
        Op::Checkout(b) => {
            s.jobs.spawn("checkout", move || jobs::checkout(root, b, trusted));
        }
        Op::CreateBranch(b) => {
            s.jobs.spawn("branch", move || jobs::create_branch(root, b, trusted));
        }
        Op::Branches => {
            s.jobs.spawn("branches", move || jobs::branches(root));
        }
        Op::Diff(p) => {
            if let Some(p) = p.as_local().map(|p| p.to_path_buf()) {
                s.jobs.spawn("diff", move || jobs::diff_inputs(root, p));
            }
        }
        Op::DiffStaged(p) => {
            if let Some(p) = p.as_local().map(|p| p.to_path_buf()) {
                s.jobs.spawn("diff", move || jobs::diff_staged_inputs(root, p));
            }
        }
        Op::Init => {
            let r = local_root.unwrap_or(root);
            s.jobs.spawn("init", move || jobs::init(r));
        }
        _ => {}
    }
}

/// The working text of a remote diff arrived (`preview::load_for_diff`).
pub fn remote_diff_work(wb: &mut Workbench, path: &ferrum_remote::RemotePath, text: Option<String>) {
    let Some(sh) = crate::workbench::views::with_sidebar_of::<view::ScmView, _>(wb, SCM_VIEW_ID, |v, _| v.shared()) else { return };
    let mut s = sh.borrow_mut();
    if let Some(d) = s.remote_diff.as_mut()
        && d.path.as_ref().and_then(HostPath::as_remote) == Some(path)
    {
        d.work = Some(text);
    }
}
