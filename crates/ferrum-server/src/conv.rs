//! Service types <-> wire types (server side).

use ferrum_remote_proto::msg::*;
use ferrum_remote_proto::RemotePath;
use ferrum_workspace::git::{BranchEntry, BranchInfo, GitOp, GitStatus, GitStatusKind, RepoInfo, RepoState};
use ferrum_workspace::{FsEvent, FsEventKind, SearchQuery};
use std::path::{Path, PathBuf};

pub fn rp(p: &Path) -> RemotePath {
    RemotePath::from_native(p)
}

pub fn np(p: &RemotePath) -> PathBuf {
    p.to_native()
}

pub fn stamp_of(md: &std::fs::Metadata) -> Stamp {
    let mtime = md.modified().ok().map(|t| match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            (-(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0), (1_000_000_000 - d.subsec_nanos()) % 1_000_000_000)
        }
    });
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        Some((md.dev(), md.ino()))
    };
    #[cfg(not(unix))]
    let id = None;
    Stamp { mtime, len: md.len(), id }
}

/// The wire form of a save's file stamp.
pub fn stamp_of_file(s: &ferrum_text::FileStamp) -> Stamp {
    let mtime = s.mtime.map(|t| match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            (-(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0), (1_000_000_000 - d.subsec_nanos()) % 1_000_000_000)
        }
    });
    Stamp { mtime, len: s.len, id: s.id }
}

/// A stamp the client sent (what its document believes), as the save's guard compares it.
pub fn file_stamp_in(s: &Stamp) -> ferrum_text::FileStamp {
    let mtime = s.mtime.and_then(|(secs, nanos)| {
        let d = std::time::Duration::new(secs.unsigned_abs(), nanos.min(999_999_999));
        if secs >= 0 { std::time::UNIX_EPOCH.checked_add(d) } else { std::time::UNIX_EPOCH.checked_sub(d) }
    });
    ferrum_text::FileStamp { id: s.id, len: s.len, mtime }
}

pub fn fs_kind(k: FsEventKind) -> FsKind {
    match k {
        FsEventKind::Created => FsKind::Created,
        FsEventKind::Modified => FsKind::Modified,
        FsEventKind::Removed => FsKind::Removed,
        FsEventKind::Renamed => FsKind::Renamed,
    }
}

pub fn fs_event_kind(k: FsKind) -> FsEventKind {
    match k {
        FsKind::Created => FsEventKind::Created,
        FsKind::Modified => FsEventKind::Modified,
        FsKind::Removed => FsEventKind::Removed,
        FsKind::Renamed => FsEventKind::Renamed,
    }
}

pub fn events_in(ev: &[FsEventW]) -> Vec<FsEvent> {
    ev.iter().map(|e| FsEvent { path: np(&e.path), kind: fs_event_kind(e.kind) }).collect()
}

pub fn query(q: &SearchQueryW) -> SearchQuery {
    SearchQuery {
        pattern: q.pattern.clone(),
        regex: q.regex,
        case_sensitive: q.case_sensitive,
        whole_word: q.whole_word,
        include_globs: q.include_globs.clone(),
        exclude_globs: q.exclude_globs.clone(),
        max_results: usize::try_from(q.max_results).unwrap_or(usize::MAX).min(1_000_000),
    }
}

fn git_kind(k: GitStatusKind) -> GitKindW {
    match k {
        GitStatusKind::Modified => GitKindW::Modified,
        GitStatusKind::Added => GitKindW::Added,
        GitStatusKind::Deleted => GitKindW::Deleted,
        GitStatusKind::Renamed => GitKindW::Renamed,
        GitStatusKind::Untracked => GitKindW::Untracked,
        GitStatusKind::Ignored => GitKindW::Ignored,
        GitStatusKind::Conflicted => GitKindW::Conflicted,
    }
}

pub fn status(path: &Path, s: &GitStatus) -> StatusW {
    StatusW {
        path: rp(path),
        kind: git_kind(s.kind),
        staged: s.staged,
        index: s.index.map(git_kind),
        worktree: s.worktree.map(git_kind),
        renamed_from: s.renamed_from.as_deref().map(rp),
    }
}

pub fn branch(b: &BranchInfo) -> BranchW {
    BranchW {
        name: b.name.clone(),
        detached: b.detached,
        oid: b.oid.clone(),
        upstream: b.upstream.clone(),
        ahead: b.ahead,
        behind: b.behind,
        remotes: b.remotes.clone(),
    }
}

/// A network operation from the wire.
pub fn net_op(op: ferrum_remote_proto::msg::GitNetOpW, rebase: bool, remote: String) -> ferrum_workspace::git::net::NetOp {
    use ferrum_remote_proto::msg::GitNetOpW as W;
    use ferrum_workspace::git::net::NetOp;
    match op {
        W::Fetch => NetOp::Fetch,
        W::Pull => NetOp::Pull { rebase },
        W::Push => NetOp::Push,
        W::Sync => NetOp::Sync { rebase },
        W::Publish => NetOp::Publish { remote },
    }
}

/// The wire answer for `outcome` of network operation `id`.
pub fn net_done(id: u64, outcome: &ferrum_workspace::git::net::NetOutcome) -> ferrum_remote_proto::msg::GitNetDone {
    use ferrum_remote_proto::msg::GitNetErrW as W;
    use ferrum_workspace::git::net::NetErrorKind as K;
    let (error, message, url) = match &outcome.result {
        Ok(()) => (None, String::new(), None),
        Err(e) => {
            let k = match e.kind {
                K::Auth => W::Auth,
                K::Conflict => W::Conflict,
                K::DirtyWorkTree => W::DirtyWorkTree,
                K::PushRejected => W::PushRejected,
                K::NoUpstream => W::NoUpstream,
                K::Cancelled => W::Cancelled,
                K::Restricted => W::Restricted,
                K::Other => W::Other,
            };
            (Some(k), e.message.clone(), e.url.clone())
        }
    };
    ferrum_remote_proto::msg::GitNetDone { id, error, message, url, log: outcome.log.clone() }
}

/// The problem on the wire: the texts are already free of URL credentials (`RepoProblem`).
pub fn problem(p: &ferrum_workspace::git::RepoProblem) -> RepoProblemW {
    use ferrum_workspace::git::RepoProblem as P;
    match p {
        P::Unsafe { path } => RepoProblemW { kind: GitProblemKindW::Unsafe, text: path.clone() },
        P::GitMissing => RepoProblemW { kind: GitProblemKindW::GitMissing, text: String::new() },
        P::Cancelled => RepoProblemW { kind: GitProblemKindW::Cancelled, text: String::new() },
        P::Failed { message } => RepoProblemW { kind: GitProblemKindW::Failed, text: message.clone() },
    }
}

pub fn repo(r: &RepoInfo) -> RepoInfoW {
    RepoInfoW { root: rp(&r.root), git_dir: rp(&r.git_dir), opened_root: r.opened_root.as_deref().map(rp) }
}

pub fn state(s: &RepoState) -> GitState {
    let mut statuses: Vec<StatusW> = s.statuses.iter().map(|(p, st)| status(p, st)).collect();
    statuses.sort_by(|a, b| a.path.cmp(&b.path));
    GitState { root: rp(&s.root), opened_root: s.opened_root.as_deref().map(rp), branch: branch(&s.branch), statuses }
}

pub fn branch_entry(b: &BranchEntry) -> BranchEntryW {
    BranchEntryW { name: b.name.clone(), is_current: b.is_current, is_remote: b.is_remote }
}

pub fn git_op(op: GitOp) -> GitOpKind {
    match op {
        GitOp::Stage => GitOpKind::Stage,
        GitOp::Unstage => GitOpKind::Unstage,
        GitOp::Discard => GitOpKind::Discard,
        GitOp::Commit => GitOpKind::Commit,
        GitOp::Checkout => GitOpKind::Checkout,
        GitOp::CreateBranch => GitOpKind::CreateBranch,
    }
}

pub fn server_key(k: &ferrum_lsp::ServerKey) -> ServerKeyW {
    ServerKeyW { language_id: k.language_id.clone(), root: rp(&k.root) }
}

pub fn key_in(k: &ServerKeyW) -> ferrum_lsp::ServerKey {
    ferrum_lsp::ServerKey { language_id: k.language_id.clone(), root: np(&k.root) }
}

pub fn server_config(c: &ServerConfigW) -> ferrum_lsp::ServerConfig {
    ferrum_lsp::ServerConfig {
        command: c.command.clone(),
        args: c.args.clone(),
        env: c.env.iter().cloned().collect(),
        initialization_options: c.init_options_json.as_deref().and_then(|j| serde_json::from_str(j).ok()),
        language_ids: c.language_ids.clone(),
        allow_utf8_positions: c.allow_utf8,
        alternatives: c.alternatives.clone(),
    }
}

pub fn encoding_in(e: EncodingW) -> ferrum_text::Encoding {
    match e {
        EncodingW::Utf8 => ferrum_text::Encoding::Utf8,
        EncodingW::Utf8Bom => ferrum_text::Encoding::Utf8Bom,
        EncodingW::Utf16Le => ferrum_text::Encoding::Utf16Le,
        EncodingW::Utf16Be => ferrum_text::Encoding::Utf16Be,
    }
}

pub fn eol_in(e: EolW) -> ferrum_text::LineEnding {
    match e {
        EolW::Lf => ferrum_text::LineEnding::Lf,
        EolW::Crlf => ferrum_text::LineEnding::Crlf,
    }
}
