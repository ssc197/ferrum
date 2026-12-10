//! `LocalShare`: the gateway's own `ferrum_workspace` services rooted at


//! the shared folder of a host whose folder is local. The code mirrors `ferrum-server`'s
//! `tree.rs` and `services.rs` workers (inbox, outbox, coalescing) without sharing the
//! binary, with the jail on every path in both directions:
//!
//! * tree: `ListDir` (entries a guest may not see are left out), `SetExcludes` (display
//!   excludes on top of the host's exclusions); `FileOp` and `SetUseTrash` are refused;
//! * watcher: `Watch` of directories and files under the root; events outside the root or
//!   excluded are dropped, the rest rewritten to virtual paths;
//! * finder: the index of the shared root; results filtered and rewritten; `FinderApply`
//!   changes only this finder's own index (its paths go through the jail);
//! * search: the query of `OpenSearch` under the shared root; results filtered and
//!   rewritten; `SearchCancel`.

use super::{Cx, Outbox, Service};
use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{self, EntryKindW, FsEventW, FsKind, ListEntry, Msg, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_workspace::search::SearchEvent;
use ferrum_workspace::{FileFinder, FsEvent, FsEventKind, Search, SearchHandle, SearchQuery, Watcher};
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) type OpenResult = Result<Box<dyn Service>, (u16, String)>;

const NOT_FOUND: &str = "not found";

pub(crate) fn open(cx: &Cx, m: Msg) -> OpenResult {
    Ok(match m {
        Msg::OpenTree(o) => Box::new(TreeSvc::open(cx, o)?),
        Msg::OpenWatcher(o) => Box::new(WatchSvc::open(cx, o)?),
        Msg::OpenFinder(o) => Box::new(FinderSvc::open(cx, o)?),
        Msg::OpenSearch(o) => Box::new(SearchSvc::open(cx, o)?),
        _ => return Err((code::UNSUPPORTED, "not available to collaboration guests".into())),
    })
}

fn build_globs(globs: &[String]) -> GlobSet {
    let mut b = GlobSetBuilder::new();
    for g in globs {
        if let Ok(g) = Glob::new(g) {
            b.add(g);
        }
    }
    b.build().unwrap_or_else(|_| GlobSet::empty())
}

/// The shared root a guest named (only the virtual root itself opens a finder or search).
fn root_of(cx: &Cx, v: &RemotePath) -> Result<PathBuf, (u16, String)> {
    match cx.real(v) {
        Some(p) if p.is_dir() => Ok(p),
        _ => Err((code::NOT_FOUND, NOT_FOUND.into())),
    }
}

fn fs_kind(k: FsEventKind) -> FsKind {
    match k {
        FsEventKind::Created => FsKind::Created,
        FsEventKind::Modified => FsKind::Modified,
        FsEventKind::Removed => FsKind::Removed,
        FsEventKind::Renamed => FsKind::Renamed,
    }
}

fn fs_event_kind(k: FsKind) -> FsEventKind {
    match k {
        FsKind::Created => FsEventKind::Created,
        FsKind::Modified => FsEventKind::Modified,
        FsKind::Removed => FsEventKind::Removed,
        FsKind::Renamed => FsEventKind::Renamed,
    }
}

// ---- tree -------------------------------------------------------------------------------

struct Raw {
    name: String,
    kind: EntryKindW,
    is_dir: bool,
    ignored: bool,
}

/// `ferrum-server`'s listing (directories first, natural order), with only the entries the
/// jail lets this guest see.
fn list_dir(cx: &Cx, dir: &Path, dir_rel: &str, excludes: &GlobSet, parent_ignored: bool, limit: usize) -> Result<(Vec<ListEntry>, u64), String> {
    let jail = cx.jail();
    let rd = std::fs::read_dir(dir).map_err(|_| NOT_FOUND.to_string())?;
    let mut all: Vec<Raw> = Vec::new();
    let mut more = 0u64;
    for e in rd.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
        if !jail.visible(dir_rel, &name) {
            continue;
        }
        let rel = if dir_rel.is_empty() { name.clone() } else { format!("{dir_rel}/{name}") };
        if excludes.is_match(&rel) {
            continue;
        }
        if all.len() >= limit {
            more += 1;
            continue;
        }
        let path = e.path();
        let Ok(ft) = e.file_type() else { continue };
        let (kind, is_dir) = if ft.is_symlink() {
            // A link whose target leaves the root is listed, but cannot be opened (every
            // open goes through the jail's resolution step).
            (EntryKindW::Symlink, std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false))
        } else if ft.is_dir() {
            (EntryKindW::Dir, true)
        } else {
            (EntryKindW::File, false)
        };
        all.push(Raw { name, kind, is_dir, ignored: parent_ignored });
    }
    if !parent_ignored && !all.is_empty() && ferrum_workspace::safe_read::ignore_files_ok(dir) {
        let mut visible = std::collections::HashSet::new();
        let walker = ignore::WalkBuilder::new(dir).max_depth(Some(1)).hidden(false).require_git(false).build();
        for ent in walker.flatten() {
            if ent.depth() == 1
                && let Some(n) = ent.file_name().to_str()
            {
                visible.insert(n.to_string());
            }
        }
        for r in &mut all {
            r.ignored = !visible.contains(&r.name);
        }
    }
    all.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| ferrum_workspace::util::natural_cmp(&a.name, &b.name)).then_with(|| a.name.cmp(&b.name)));
    let entries = all.into_iter().map(|r| ListEntry { name: Bytes(r.name.into_bytes()), kind: r.kind, is_dir: r.is_dir, ignored: r.ignored }).collect();
    Ok((entries, more))
}

struct TreeSvc {
    excludes: GlobSet,
    out: Outbox,
}

impl TreeSvc {
    fn open(cx: &Cx, o: msg::OpenTree) -> Result<TreeSvc, (u16, String)> {
        root_of(cx, &o.root)?;
        Ok(TreeSvc { excludes: build_globs(&o.excludes), out: Outbox::default() })
    }
}

impl Service for TreeSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::ListDir(q) => {
                let limit = (q.limit as usize).clamp(1, 1_000_000);
                let reply = match cx.jail().admit(&q.dir).ok().zip(cx.real(&q.dir)) {
                    Some((a, real)) if real.is_dir() => match list_dir(cx, &real, &a.rel, &self.excludes, q.parent_ignored, limit) {
                        Ok((entries, more)) => msg::Listing { id: q.id, dir: q.dir, entries, more, error: None },
                        Err(e) => msg::Listing { id: q.id, dir: q.dir, entries: vec![], more: 0, error: Some(e) },
                    },
                    _ => msg::Listing { id: q.id, dir: q.dir, entries: vec![], more: 0, error: Some(NOT_FOUND.into()) },
                };
                self.out.push(reply);
            }
            Msg::SetExcludes(s) => self.excludes = build_globs(&s.globs),
            Msg::SetUseTrash(_) => {}
            Msg::FileOp(f) => cx.error(f.id, code::REFUSED, "Guests cannot change files and folders in this version."),
            other => {
                if let Some(id) = other.request_id() {
                    cx.error(id, code::UNSUPPORTED, format!("{} is not a tree request", other.name()));
                }
            }
        }
        self.out.flush(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        self.out.flush(cx);
    }
}

// ---- watcher ------------------------------------------------------------------------------

const WATCH_BATCH: usize = 4096;
/// Paths one watcher channel watches at most (a guest's explorer watches the folders it
/// shows).
pub(crate) const MAX_WATCHES: usize = 1024;
/// Events of one `FinderApply` taken.
const MAX_APPLY: usize = 4096;

struct WatchSvc {
    w: Watcher,
    order: Vec<RemotePath>,
    kinds: HashMap<RemotePath, FsEventKind>,
    watched: HashSet<(PathBuf, bool)>,
}

impl WatchSvc {
    fn open(cx: &Cx, o: msg::OpenWatcher) -> Result<WatchSvc, (u16, String)> {
        let d = Duration::from_millis(o.debounce_ms.clamp(10, 5000) as u64);
        let w = Watcher::with_debounce(cx.waker.clone(), d).map_err(|e| (code::IO, e.to_string()))?;
        Ok(WatchSvc { w, order: Vec::new(), kinds: HashMap::new(), watched: HashSet::new() })
    }
}

impl Service for WatchSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        if let Msg::Watch(w) = m {
            // A path the guest may not see is silently not watched (no oracle).
            let Some(p) = cx.real(&w.path) else { return };
            let key = (p.clone(), w.target == 0);
            if w.on {
                // Only paths that exist, at most MAX_WATCHES per channel
                // (each watch the OS refuses was retried at every later `Watch`).
                if self.watched.contains(&key) || !p.exists() || self.watched.len() >= MAX_WATCHES {
                    return;
                }
                self.watched.insert(key);
            } else if !self.watched.remove(&key) {
                return;
            }
            match (w.target, w.on) {
                (0, true) => self.w.watch_dir(&p),
                (0, false) => self.w.unwatch_dir(&p),
                (_, true) => self.w.watch_file(&p),
                (_, false) => self.w.unwatch_file(&p),
            }
        }
    }

    fn on_wake(&mut self, cx: &Cx) {
        for e in self.w.poll() {
            let Some(v) = cx.jail().to_virtual(&e.path) else { continue };
            match self.kinds.get_mut(&v) {
                Some(k) => *k = e.kind,
                None => {
                    self.order.push(v.clone());
                    self.kinds.insert(v, e.kind);
                }
            }
        }
        while !self.order.is_empty() && cx.link.queued(cx.chan) == 0 {
            let n = self.order.len().min(WATCH_BATCH);
            let events: Vec<FsEventW> = self.order.drain(..n).filter_map(|p| self.kinds.remove(&p).map(|k| FsEventW { path: p, kind: fs_kind(k) })).collect();
            cx.send(msg::FsEvents { events, overflowed: false });
        }
    }
}

// ---- finder -------------------------------------------------------------------------------

struct FinderSvc {
    f: FileFinder,
    limit: usize,
    sent: Option<(u64, bool, usize)>,
}

impl FinderSvc {
    fn open(cx: &Cx, o: msg::OpenFinder) -> Result<FinderSvc, (u16, String)> {
        let root = root_of(cx, &o.root)?;
        Ok(FinderSvc { f: FileFinder::new(root, cx.waker.clone()), limit: (o.limit as usize).clamp(1, 500), sent: None })
    }
}

impl Service for FinderSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::FinderQuery(q) => self.f.set_query(&q.query),
            Msg::FinderRefresh(_) => self.f.refresh(),
            Msg::FinderApply(a) => {
                // Only this finder's own index changes. A removal only drops entries (steps
                // 1 to 3); anything else may make the finder walk the path, so it takes all
                // four steps: a link out of the root is never walked.
                let evs: Vec<FsEvent> = a
                    .events
                    .iter()
                    .take(MAX_APPLY)
                    .filter_map(|e| {
                        let path = if e.kind == FsKind::Removed { cx.jail().admit(&e.path).ok()?.real } else { cx.real(&e.path)? };
                        Some(FsEvent { path, kind: fs_event_kind(e.kind) })
                    })
                    .collect();
                if !evs.is_empty() {
                    self.f.apply_events(&evs);
                }
            }
            Msg::FinderLimit(l) => {
                self.limit = (l.limit as usize).clamp(1, 500);
                self.sent = None;
                self.on_wake(cx);
            }
            _ => {}
        }
    }

    fn on_wake(&mut self, cx: &Cx) {
        let now = (self.f.results_version(), self.f.is_indexing(), self.f.file_count());
        if self.sent == Some(now) || cx.link.queued(cx.chan) > 0 {
            return;
        }
        let (query, matches) = self.f.results_with_query(self.limit);
        let jail = cx.jail();
        cx.send(msg::FinderResults {
            version: now.0,
            query,
            matches: matches
                .iter()
                .filter_map(|m| jail.to_virtual(&m.path).map(|path| msg::MatchW { path, rel_path: m.rel_path.clone(), score: m.score, indices: m.match_indices.clone() }))
                .collect(),
            indexing: now.1,
            file_count: now.2 as u64,
            index_bytes: 0,
        });
        self.sent = Some(now);
    }
}

// ---- search -------------------------------------------------------------------------------

const SEARCH_MSG_BYTES: usize = 256 * 1024;

struct SearchSvc {
    h: SearchHandle,
    out: Outbox,
    /// What was sent (the totals of `SearchDone` count only these: matches in excluded
    /// files are not even counted for a guest).
    files: u64,
    matches: u64,
}

impl SearchSvc {
    fn open(cx: &Cx, o: msg::OpenSearch) -> Result<SearchSvc, (u16, String)> {
        let root = root_of(cx, &o.root)?;
        let q = &o.query;
        let query = SearchQuery {
            pattern: q.pattern.clone(),
            regex: q.regex,
            case_sensitive: q.case_sensitive,
            whole_word: q.whole_word,
            include_globs: q.include_globs.clone(),
            exclude_globs: q.exclude_globs.clone(),
            max_results: usize::try_from(q.max_results).unwrap_or(usize::MAX).min(1_000_000),
        };
        // Excluded files are never entered or read, whatever the guest's include globs say
        // (before, a match in `.env` showed in `SearchDone.truncated`).
        let jail = cx.sh.cfg.jail.clone();
        let deny: ferrum_workspace::search::EntryFilter = Arc::new(move |p: &std::path::Path| jail.hides(p));
        Ok(SearchSvc { h: Search::start_filtered(root, query, Some(deny), cx.waker.clone()), out: Outbox::default(), files: 0, matches: 0 })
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
        let jail = cx.jail();
        for ev in self.h.poll() {
            match ev {
                SearchEvent::Files(files) => {
                    let mut batch = Vec::new();
                    let mut bytes = 0;
                    for f in files {
                        let Some(path) = jail.to_virtual(&f.path) else { continue };
                        let w = msg::FileMatchesW {
                            path,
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
                            // The host's file identity stays on the host.
                            stamp: None,
                        };
                        self.files += 1;
                        self.matches += w.matches.iter().map(|m| m.ranges.len().max(1) as u64).sum::<u64>();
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
                SearchEvent::Done { truncated, cancelled, .. } => self.out.push(msg::SearchDone { total_matches: self.matches, files_with_matches: self.files, truncated, cancelled }),
                SearchEvent::Error(e) => self.out.push(msg::SearchFailed { message: e }),
            }
        }
        self.out.flush(cx);
    }

    fn shutdown(&mut self, _cx: &Cx) {
        self.h.cancel();
    }
}
