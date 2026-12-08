//! `RemoteGit`: the server's `GitService` (hardened git, the client's trust flag).

use crate::conn::{Chan, Connection};
use crate::watch::{RemoteFsEvent, events_out};
use crate::Waker;
use ferrum_remote_proto::msg::{self, GitKindW, GitOpKind, Msg};
use ferrum_remote_proto::RemotePath;
use ferrum_workspace::git::net::{NetError, NetErrorKind, NetOp, NetOutcome};
use ferrum_workspace::git::{BranchEntry, BranchInfo, GitOp, GitStatusKind, RepoProblem, UntrackedPolicy};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRepoInfo {
    pub root: RemotePath,
    pub git_dir: RemotePath,
    pub opened_root: Option<RemotePath>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteGitStatus {
    pub kind: GitStatusKind,
    pub staged: bool,
    pub index: Option<GitStatusKind>,
    pub worktree: Option<GitStatusKind>,
    pub renamed_from: Option<RemotePath>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteRepoState {
    pub root: RemotePath,
    pub opened_root: Option<RemotePath>,
    pub branch: BranchInfo,
    pub statuses: HashMap<RemotePath, RemoteGitStatus>,
}

impl RemoteRepoState {
    /// Path spelled under the opened root -> the canonical root's spelling.
    pub fn canonical_path(&self, path: &RemotePath) -> RemotePath {
        if let Some(o) = &self.opened_root
            && let Some(rest) = path.strip_prefix(o)
        {
            return self.root.join(rest);
        }
        path.clone()
    }

    /// Status of a file, including "inside an untracked / ignored directory".
    pub fn status_of(&self, path: &RemotePath) -> Option<RemoteGitStatus> {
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

#[derive(Debug, Clone)]
pub enum RemoteGitEvent {
    Repo(Option<RemoteRepoInfo>),
    State(Arc<RemoteRepoState>),
    Branches(Vec<BranchEntry>),
    HeadContent { path: RemotePath, content: Option<String> },
    OpDone { op: GitOp, result: Result<(), String> },
    /// `git init` finished (protocol 3, [`RemoteGit::init`]).
    InitDone { result: Result<(), String> },
    /// A network operation ended (protocol 7, [`RemoteGit::net`]).
    NetDone { id: u64, outcome: NetOutcome },
    /// Why the repository could not be read (protocol 18, capability `git-problem`); `None`
    /// when it can be read again. Texts are one short line without URL credentials.
    Problem(Option<RepoProblem>),
    /// The first read of the repository is slow (`true`) or ended (`false`; protocol 18).
    Slow(bool),
    /// A worktree request ended (protocol 16, [`RemoteGit::worktrees`]): `json` is the
    /// server's `ferrum_workspace::git::worktrees::ops::Response`.
    WorktreesDone { id: u64, json: String },
}

/// Longest problem text the client keeps (a line of the view; the wire allows 32 MiB).
const MAX_PROBLEM_TEXT: usize = 300;

/// `text` as one short, printable line: the first line, control characters dropped, capped on
/// a char boundary.
fn one_line(text: &str) -> String {
    text.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).take(MAX_PROBLEM_TEXT).collect()
}

/// The problem as the client shows it. Whatever the server sends is untrusted text: a failure
/// shows its first line without credentials in URLs, without control characters, capped; an
/// ownership refusal keeps its path only when it is a plain absolute path (the view prints a
/// command with it), else it is a plain failure.
fn problem_in(p: msg::RepoProblemW) -> RepoProblem {
    let strip = ferrum_workspace::git::net::strip_credentials;
    match p.kind {
        msg::GitProblemKindW::Unsafe => {
            let t = &p.text;
            if t.starts_with('/') && t != "*" && t.chars().count() <= MAX_PROBLEM_TEXT && !t.chars().any(char::is_control) {
                RepoProblem::Unsafe { path: p.text }
            } else {
                RepoProblem::Failed { message: "Git refused to open this repository (folder owned by someone else)".into() }
            }
        }
        msg::GitProblemKindW::GitMissing => RepoProblem::GitMissing,
        msg::GitProblemKindW::Cancelled => RepoProblem::Cancelled,
        // First line, then credentials out of it, only then the cap (a cut could split a URL).
        msg::GitProblemKindW::Failed => RepoProblem::Failed { message: one_line(&strip(p.text.lines().next().unwrap_or(""))) },
    }
}

/// The wire form of a network operation.
pub fn net_op_out(op: &NetOp) -> (msg::GitNetOpW, bool, String) {
    match op {
        NetOp::Fetch => (msg::GitNetOpW::Fetch, false, String::new()),
        NetOp::Pull { rebase } => (msg::GitNetOpW::Pull, *rebase, String::new()),
        NetOp::Push => (msg::GitNetOpW::Push, false, String::new()),
        NetOp::Sync { rebase } => (msg::GitNetOpW::Sync, *rebase, String::new()),
        NetOp::Publish { remote } => (msg::GitNetOpW::Publish, false, remote.clone()),
    }
}

fn net_err_in(k: msg::GitNetErrW) -> NetErrorKind {
    match k {
        msg::GitNetErrW::Auth => NetErrorKind::Auth,
        msg::GitNetErrW::Conflict => NetErrorKind::Conflict,
        msg::GitNetErrW::DirtyWorkTree => NetErrorKind::DirtyWorkTree,
        msg::GitNetErrW::PushRejected => NetErrorKind::PushRejected,
        msg::GitNetErrW::NoUpstream => NetErrorKind::NoUpstream,
        msg::GitNetErrW::Cancelled => NetErrorKind::Cancelled,
        msg::GitNetErrW::Restricted => NetErrorKind::Restricted,
        msg::GitNetErrW::Other => NetErrorKind::Other,
    }
}

fn net_done_in(d: msg::GitNetDone) -> (u64, NetOutcome) {
    // Defence in depth: whatever the server sends is shown without credentials.
    let strip = ferrum_workspace::git::net::strip_credentials;
    let result = match d.error {
        None => Ok(()),
        Some(k) => Err(NetError { kind: net_err_in(k), message: strip(&d.message), url: d.url.as_deref().map(strip) }),
    };
    (d.id, NetOutcome { result, log: d.log.iter().map(|l| strip(l)).collect() })
}

fn kind_in(k: GitKindW) -> GitStatusKind {
    match k {
        GitKindW::Modified => GitStatusKind::Modified,
        GitKindW::Added => GitStatusKind::Added,
        GitKindW::Deleted => GitStatusKind::Deleted,
        GitKindW::Renamed => GitStatusKind::Renamed,
        GitKindW::Untracked => GitStatusKind::Untracked,
        GitKindW::Ignored => GitStatusKind::Ignored,
        GitKindW::Conflicted => GitStatusKind::Conflicted,
    }
}

fn op_in(k: GitOpKind) -> Option<GitOp> {
    Some(match k {
        GitOpKind::Stage => GitOp::Stage,
        GitOpKind::Unstage => GitOp::Unstage,
        GitOpKind::Discard => GitOp::Discard,
        GitOpKind::Commit => GitOp::Commit,
        GitOpKind::Checkout => GitOp::Checkout,
        GitOpKind::CreateBranch => GitOp::CreateBranch,
        GitOpKind::Init => return None,
    })
}

/// Mirrors `GitService`. `watch` asks the server to watch `.git` itself (the local
/// service takes an optional `Watcher` for the same purpose).
pub struct RemoteGit {
    chan: Chan,
    trusted: bool,
    state: Option<Arc<RemoteRepoState>>,
    repo: Option<RemoteRepoInfo>,
    /// The server reports problems and honours `GitCancelLoad` (capability `git-problem`).
    problems: bool,
    server_events: bool,
}

impl RemoteGit {
    pub fn new(conn: &Connection, dir: RemotePath, waker: Waker, watch: bool) -> RemoteGit {
        Self::open(conn, dir, waker, watch, false)
    }

    /// Like [`RemoteGit::new`], but the server feeds the repository's status refresh the fs
    /// events of every [`RemoteWatcher`](crate::RemoteWatcher) of this connection itself:
    /// [`RemoteGit::handle_fs_events`] becomes a no-op. `watch` keeps its meaning (the
    /// server also watches `.git` itself). Needs a server with the `fs-subscriptions`
    /// capability and a connected [`Connection`]; otherwise this is `new` and
    /// `handle_fs_events` forwards as before: check [`RemoteGit::server_events`].
    pub fn with_server_events(conn: &Connection, dir: RemotePath, waker: Waker, watch: bool) -> RemoteGit {
        let on = conn.server_has(ferrum_remote_proto::version::CAP_FS_SUBSCRIPTIONS);
        Self::open(conn, dir, waker, watch, on)
    }

    fn open(conn: &Connection, dir: RemotePath, waker: Waker, watch: bool, server_events: bool) -> RemoteGit {
        let chan = Chan::open(conn, Msg::OpenGit(msg::OpenGit { dir, trusted: false, watch, server_events }), waker, None);
        RemoteGit { chan, trusted: false, state: None, repo: None, problems: conn.server_has(ferrum_remote_proto::version::CAP_GIT_PROBLEM), server_events }
    }

    /// The server reports why a repository cannot be read, slow reads and honours
    /// [`RemoteGit::cancel_load`] (protocol 18). An older server does none of it: the view
    /// of that window behaves as it always did.
    pub fn reports_problems(&self) -> bool {
        self.problems
    }

    /// End the first read of the repository now (the view's Cancel). A no-op on a server
    /// without `git-problem` (it never reports a slow read, so there is nothing to cancel).
    pub fn cancel_load(&self) {
        if self.problems {
            self.chan.send(msg::GitCancelLoad {});
        }
    }

    /// The server feeds this repository its watcher events (see
    /// [`RemoteGit::with_server_events`]).
    pub fn server_events(&self) -> bool {
        self.server_events
    }

    /// Messages this proxy sent to the server after opening (tests, diagnostics).
    pub fn sent_messages(&self) -> u64 {
        self.chan.sent()
    }

    pub fn set_trusted(&mut self, trusted: bool) {
        self.trusted = trusted;
        self.chan.send(msg::GitSetTrusted { trusted });
    }
    pub fn is_trusted(&self) -> bool {
        self.trusted
    }
    pub fn opened_root(&self) -> Option<&RemotePath> {
        self.repo.as_ref().and_then(|r| r.opened_root.as_ref())
    }
    pub fn repo(&self) -> Option<&RemoteRepoInfo> {
        self.repo.as_ref()
    }
    pub fn state(&self) -> Option<&Arc<RemoteRepoState>> {
        self.state.as_ref()
    }
    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }

    pub fn poll(&mut self) -> Vec<RemoteGitEvent> {
        let mut v = Vec::new();
        for m in self.chan.drain() {
            match m {
                Msg::GitRepo(r) => {
                    let repo = r.repo.map(|r| RemoteRepoInfo { root: r.root, git_dir: r.git_dir, opened_root: r.opened_root });
                    self.repo = repo.clone();
                    v.push(RemoteGitEvent::Repo(repo));
                }
                Msg::GitState(s) => {
                    let st = RemoteRepoState {
                        root: s.root,
                        opened_root: s.opened_root,
                        branch: BranchInfo {
                            name: s.branch.name,
                            detached: s.branch.detached,
                            oid: s.branch.oid,
                            upstream: s.branch.upstream,
                            ahead: s.branch.ahead,
                            behind: s.branch.behind,
                            remotes: s.branch.remotes,
                        },
                        statuses: s
                            .statuses
                            .into_iter()
                            .map(|w| {
                                (
                                    w.path,
                                    RemoteGitStatus {
                                        kind: kind_in(w.kind),
                                        staged: w.staged,
                                        index: w.index.map(kind_in),
                                        worktree: w.worktree.map(kind_in),
                                        renamed_from: w.renamed_from,
                                    },
                                )
                            })
                            .collect(),
                    };
                    if self.state.as_deref() == Some(&st) {
                        continue;
                    }
                    let st = Arc::new(st);
                    self.state = Some(st.clone());
                    v.push(RemoteGitEvent::State(st));
                }
                Msg::GitBranches(b) => v.push(RemoteGitEvent::Branches(
                    b.list.into_iter().map(|e| BranchEntry { name: e.name, is_current: e.is_current, is_remote: e.is_remote }).collect(),
                )),
                Msg::GitHeadContent(h) => v.push(RemoteGitEvent::HeadContent { path: h.path, content: h.content }),
                Msg::GitNetDone(d) => {
                    let (id, outcome) = net_done_in(d);
                    v.push(RemoteGitEvent::NetDone { id, outcome });
                }
                Msg::GitProblem(p) => v.push(RemoteGitEvent::Problem(p.problem.map(problem_in))),
                Msg::GitSlow(s) => v.push(RemoteGitEvent::Slow(s.slow)),
                Msg::GitWorktreesDone(d) => v.push(RemoteGitEvent::WorktreesDone { id: d.id, json: d.json }),
                Msg::GitOpDone(d) => {
                    let result = d.error.map_or(Ok(()), Err);
                    v.push(match op_in(d.op) {
                        Some(op) => RemoteGitEvent::OpDone { op, result },
                        None => RemoteGitEvent::InitDone { result },
                    })
                }
                _ => {}
            }
        }
        v
    }

    fn op(&self, op: GitOpKind, paths: Vec<RemotePath>, arg: &str, untracked: Option<msg::UntrackedW>) {
        self.chan.send(msg::GitOpReq { op, paths, arg: arg.to_string(), untracked });
    }

    pub fn refresh(&self) {
        self.chan.send(msg::GitRefresh {});
    }
    pub fn stage(&self, paths: Vec<RemotePath>) {
        self.op(GitOpKind::Stage, paths, "", None)
    }
    pub fn unstage(&self, paths: Vec<RemotePath>) {
        self.op(GitOpKind::Unstage, paths, "", None)
    }
    pub fn discard(&self, paths: Vec<RemotePath>) {
        self.op(GitOpKind::Discard, paths, "", None)
    }
    pub fn discard_with(&self, paths: Vec<RemotePath>, untracked: UntrackedPolicy) {
        let u = match untracked {
            UntrackedPolicy::Skip => msg::UntrackedW::Skip,
            UntrackedPolicy::Trash => msg::UntrackedW::Trash,
            UntrackedPolicy::Delete => msg::UntrackedW::Delete,
        };
        self.op(GitOpKind::Discard, paths, "", Some(u))
    }
    pub fn commit(&self, message: &str) {
        self.op(GitOpKind::Commit, vec![], message, None)
    }
    pub fn checkout(&self, branch: &str) {
        self.op(GitOpKind::Checkout, vec![], branch, None)
    }
    pub fn create_branch(&self, branch: &str) {
        self.op(GitOpKind::CreateBranch, vec![], branch, None)
    }
    /// `git init` in the channel's directory (the hardened helper, server-side). Needs the
    /// `git-init` capability (`Connection::server_has`). Result: [`RemoteGitEvent::InitDone`].
    pub fn init(&self) {
        self.op(GitOpKind::Init, vec![], "", None)
    }
    /// Run a network operation on the server (needs the `git-sync` capability). Result:
    /// [`RemoteGitEvent::NetDone`] with `id`.
    pub fn net(&self, id: u64, op: &NetOp) {
        let (op, rebase, remote) = net_op_out(op);
        self.chan.send(msg::GitNetReq { id, op, rebase, remote });
    }
    /// Cancel network operation `id` (the server kills its git process tree).
    pub fn cancel_net(&self, id: u64) {
        self.chan.send(msg::GitNetCancel { id });
    }
    /// Run a worktree request (`ferrum_workspace::git::worktrees::ops::Request` as JSON) on
    /// the server, with the channel's folder protected (needs the `git-worktrees`
    /// capability). Requests run one at a time, in order. Result:
    /// [`RemoteGitEvent::WorktreesDone`] with `id`. A request refused at once (`Busy`: 16 are
    /// already waiting; the worker could not start) is answered immediately, possibly ahead of
    /// earlier requests' answers: match answers by `id`.
    pub fn worktrees(&self, id: u64, json: String) {
        self.chan.send(msg::GitWorktrees { id, json });
    }
    pub fn list_branches(&self) {
        self.chan.send(msg::GitListBranches {});
    }
    pub fn head_content(&self, path: &RemotePath) {
        self.chan.send(msg::GitHead { path: path.clone() });
    }
    /// Forward watcher events (`GitFsEvents`). A no-op when the server feeds the repository
    /// itself ([`RemoteGit::server_events`]).
    pub fn handle_fs_events(&self, events: &[RemoteFsEvent]) {
        if !self.server_events && !events.is_empty() {
            self.chan.send(msg::GitFsEvents { events: events_out(events) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(kind: msg::GitProblemKindW, text: &str) -> msg::RepoProblemW {
        msg::RepoProblemW { kind, text: text.to_string() }
    }

    fn refused() -> RepoProblem {
        RepoProblem::Failed { message: "Git refused to open this repository (folder owned by someone else)".into() }
    }

    #[test]
    fn a_huge_failure_text_is_one_short_line() {
        let big = format!("fatal: first line\n{}", "x ".repeat(5_000_000));
        assert_eq!(problem_in(w(msg::GitProblemKindW::Failed, &big)), RepoProblem::Failed { message: "fatal: first line".into() });
        let long_line = "word ".repeat(100_000);
        match problem_in(w(msg::GitProblemKindW::Failed, &long_line)) {
            RepoProblem::Failed { message } => assert!(message.chars().count() <= 300, "{}", message.len()),
            other => panic!("{other:?}"),
        }
        // the cap falls on a char boundary
        match problem_in(w(msg::GitProblemKindW::Failed, &"\u{e9}".repeat(1000))) {
            RepoProblem::Failed { message } => assert_eq!(message.chars().count(), 300),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn control_characters_are_dropped_from_a_failure_text() {
        let p = problem_in(w(msg::GitProblemKindW::Failed, "fatal:\u{1b}[31m bad\u{7} thing\r\nsecond"));
        assert_eq!(p, RepoProblem::Failed { message: "fatal:[31m bad thing".into() });
    }

    #[test]
    fn credentials_are_cut_before_the_cap() {
        let url = format!("fatal: unable to read 'https://alice:{}@example.com/r.git'", "s3cret".repeat(100));
        match problem_in(w(msg::GitProblemKindW::Failed, &url)) {
            RepoProblem::Failed { message } => assert!(!message.contains("s3cret") && message.contains("example.com"), "{message}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_bad_ownership_path_shows_no_command() {
        for bad in ["", "*", "/srv/a\nb", "/srv/a\u{1b}b", "relative/dir", "-x", &format!("/{}", "a".repeat(400))] {
            assert_eq!(problem_in(w(msg::GitProblemKindW::Unsafe, bad)), refused(), "{bad:?}");
        }
        assert_eq!(problem_in(w(msg::GitProblemKindW::Unsafe, "/srv/my repo")), RepoProblem::Unsafe { path: "/srv/my repo".into() });
    }
}
