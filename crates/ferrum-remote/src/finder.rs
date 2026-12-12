//! `RemoteFinder` (Ctrl+P) and `RemoteSearch` / `RemoteReplace` (find / replace in files).

use crate::conn::{Chan, Connection, lock};
use crate::docs::{DiskStamp, stamp_in};
use crate::watch::{RemoteFsEvent, events_out};
use crate::Waker;
use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::RemotePath;
use ferrum_workspace::SearchQuery;
use std::ops::Range;
use std::sync::Mutex;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteMatch {
    pub path: RemotePath,
    /// Relative to the root, `/`-separated (lossy UTF-8 for display and highlighting).
    pub rel_path: String,
    pub score: u32,
    /// Byte offsets into `rel_path`.
    pub match_indices: Vec<u32>,
}

#[derive(Default)]
struct FinderState {
    version: u64,
    query: String,
    matches: Vec<RemoteMatch>,
    indexing: bool,
    file_count: usize,
    index_bytes: usize,
}

/// Mirrors `FileFinder`: the index and the matching run on the server; the newest
/// results (up to the configured limit, default 200) are pushed after each change.
pub struct RemoteFinder {
    chan: Chan,
    s: Mutex<FinderState>,
    server_events: bool,
}

impl RemoteFinder {
    pub fn new(conn: &Connection, root: RemotePath, waker: Waker) -> RemoteFinder {
        Self::with_limit(conn, root, 200, waker)
    }

    pub fn with_limit(conn: &Connection, root: RemotePath, limit: u32, waker: Waker) -> RemoteFinder {
        Self::open(conn, root, limit, waker, false)
    }

    /// Like [`RemoteFinder::with_limit`], but the server feeds the finder the fs events of
    /// every [`RemoteWatcher`](crate::RemoteWatcher) of this connection itself (no client
    /// round trip): [`RemoteFinder::apply_events`] becomes a no-op, so the app may keep
    /// calling it unchanged. Needs a server with the `fs-subscriptions` capability and a
    /// connected [`Connection`]; otherwise (handshake not done, older server) this is
    /// `with_limit` and `apply_events` forwards as before: check
    /// [`RemoteFinder::server_events`].
    pub fn with_server_events(conn: &Connection, root: RemotePath, limit: u32, waker: Waker) -> RemoteFinder {
        let on = conn.server_has(ferrum_remote_proto::version::CAP_FS_SUBSCRIPTIONS);
        Self::open(conn, root, limit, waker, on)
    }

    fn open(conn: &Connection, root: RemotePath, limit: u32, waker: Waker, server_events: bool) -> RemoteFinder {
        let chan = Chan::open(conn, Msg::OpenFinder(msg::OpenFinder { root, limit, server_events }), waker, None);
        RemoteFinder { chan, s: Mutex::new(FinderState { indexing: true, ..Default::default() }), server_events }
    }

    /// The server feeds this finder its watcher events (see
    /// [`RemoteFinder::with_server_events`]).
    pub fn server_events(&self) -> bool {
        self.server_events
    }

    /// Messages this proxy sent to the server after opening (tests, diagnostics).
    pub fn sent_messages(&self) -> u64 {
        self.chan.sent()
    }

    fn sync(&self) {
        let msgs = self.chan.drain();
        if msgs.is_empty() {
            return;
        }
        let mut s = lock(&self.s);
        for m in msgs {
            if let Msg::FinderResults(r) = m {
                s.version = r.version;
                s.query = r.query;
                s.indexing = r.indexing;
                s.file_count = r.file_count as usize;
                s.index_bytes = r.index_bytes as usize;
                s.matches = r
                    .matches
                    .into_iter()
                    .map(|m| RemoteMatch { path: m.path, rel_path: m.rel_path, score: m.score, match_indices: m.indices })
                    .collect();
            }
        }
    }

    pub fn set_query(&self, q: &str) {
        self.chan.send(msg::FinderQuery { query: q.to_string() });
    }

    pub fn set_result_limit(&self, limit: u32) {
        self.chan.send(msg::FinderLimit { limit });
    }

    pub fn results(&self, limit: usize) -> Vec<RemoteMatch> {
        self.sync();
        lock(&self.s).matches.iter().take(limit).cloned().collect()
    }

    pub fn results_with_query(&self, limit: usize) -> (String, Vec<RemoteMatch>) {
        self.sync();
        let s = lock(&self.s);
        (s.query.clone(), s.matches.iter().take(limit).cloned().collect())
    }

    pub fn results_version(&self) -> u64 {
        self.sync();
        lock(&self.s).version
    }

    pub fn is_indexing(&self) -> bool {
        self.sync();
        lock(&self.s).indexing
    }

    pub fn file_count(&self) -> usize {
        self.sync();
        lock(&self.s).file_count
    }

    pub fn index_bytes(&self) -> usize {
        self.sync();
        lock(&self.s).index_bytes
    }

    /// Forward watcher events (`FinderApply`). A no-op when the server feeds the finder
    /// itself ([`RemoteFinder::server_events`]).
    pub fn apply_events(&self, events: &[RemoteFsEvent]) {
        if self.server_events {
            return;
        }
        let ev: Vec<_> = events.iter().filter(|e| e.kind != ferrum_workspace::FsEventKind::Modified).cloned().collect();
        if !ev.is_empty() {
            self.chan.send(msg::FinderApply { events: events_out(&ev) });
        }
    }

    pub fn refresh(&self) {
        self.chan.send(msg::FinderRefresh {});
    }

    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }
}

pub fn query_out(q: &SearchQuery) -> msg::SearchQueryW {
    msg::SearchQueryW {
        pattern: q.pattern.clone(),
        regex: q.regex,
        case_sensitive: q.case_sensitive,
        whole_word: q.whole_word,
        include_globs: q.include_globs.clone(),
        exclude_globs: q.exclude_globs.clone(),
        max_results: q.max_results as u64,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLineMatch {
    pub line_number: u64,
    pub line_text: String,
    pub ranges: Vec<Range<usize>>,
    pub offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFileMatches {
    pub path: RemotePath,
    pub matches: Vec<RemoteLineMatch>,
    pub stamp: Option<DiskStamp>,
}

#[derive(Debug, Clone)]
pub enum RemoteSearchEvent {
    Files(Vec<RemoteFileMatches>),
    Done { total_matches: usize, files_with_matches: usize, truncated: bool, cancelled: bool },
    Error(String),
}

pub struct RemoteSearch;

/// Mirrors `SearchHandle`. Dropping it cancels the search on the server.
pub struct RemoteSearchHandle {
    chan: Chan,
    finished: bool,
}

/// Valid byte ranges of a (server-produced, so untrusted) match line.
fn ranges_in(text: &str, r: &[(u32, u32)]) -> Vec<Range<usize>> {
    r.iter()
        .map(|&(a, b)| (a as usize, b as usize))
        .filter(|&(a, b)| a <= b && b <= text.len() && text.is_char_boundary(a) && text.is_char_boundary(b))
        .map(|(a, b)| a..b)
        .collect()
}

impl RemoteSearch {
    pub fn start(conn: &Connection, root: RemotePath, query: SearchQuery, waker: Waker) -> RemoteSearchHandle {
        let chan = Chan::open(conn, Msg::OpenSearch(msg::OpenSearch { root, query: query_out(&query) }), waker, None);
        RemoteSearchHandle { chan, finished: false }
    }

    /// `replace_in_files` on the server (asynchronous here; locally it is a blocking call
    /// the app runs on a worker thread).
    pub fn replace_in_files(conn: &Connection, query: &SearchQuery, replacement: &str, files: &[RemotePath], waker: Waker) -> RemoteReplace {
        let chan = Chan::open(
            conn,
            Msg::OpenReplace(msg::OpenReplace { query: query_out(query), replacement: replacement.to_string(), files: files.to_vec() }),
            waker,
            None,
        );
        RemoteReplace { chan }
    }
}

impl RemoteSearchHandle {
    pub fn poll(&mut self) -> Vec<RemoteSearchEvent> {
        let mut v = Vec::new();
        for m in self.chan.drain() {
            match m {
                Msg::SearchFiles(f) => v.push(RemoteSearchEvent::Files(
                    f.files
                        .into_iter()
                        .map(|f| RemoteFileMatches {
                            path: f.path,
                            stamp: f.stamp.as_ref().map(stamp_in),
                            matches: f
                                .matches
                                .into_iter()
                                .map(|m| RemoteLineMatch {
                                    line_number: m.line_number,
                                    ranges: ranges_in(&m.text, &m.ranges),
                                    line_text: m.text,
                                    offset: m.offset as usize,
                                })
                                .collect(),
                        })
                        .collect(),
                )),
                Msg::SearchDone(d) => {
                    self.finished = true;
                    v.push(RemoteSearchEvent::Done {
                        total_matches: d.total_matches as usize,
                        files_with_matches: d.files_with_matches as usize,
                        truncated: d.truncated,
                        cancelled: d.cancelled,
                    });
                }
                Msg::SearchFailed(e) => {
                    self.finished = true;
                    v.push(RemoteSearchEvent::Error(e.message));
                }
                Msg::ChannelError(e) => {
                    self.finished = true;
                    v.push(RemoteSearchEvent::Error(e.message));
                }
                _ => {}
            }
        }
        if !self.finished
            && let Some(r) = self.chan.dead()
        {
            self.finished = true;
            v.push(RemoteSearchEvent::Error(r));
        }
        v
    }

    pub fn cancel(&self) {
        self.chan.send(msg::SearchCancel {});
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteReplaceOutcome {
    pub path: RemotePath,
    pub result: Result<usize, String>,
}

pub struct RemoteReplace {
    chan: Chan,
}

impl RemoteReplace {
    /// The outcomes once the server finished (`Err` = the connection or the channel failed).
    pub fn poll(&mut self) -> Option<Result<Vec<RemoteReplaceOutcome>, String>> {
        for m in self.chan.drain() {
            match m {
                Msg::ReplaceDone(d) => {
                    return Some(Ok(d
                        .outcomes
                        .into_iter()
                        .map(|o| RemoteReplaceOutcome { path: o.path, result: o.error.map_or(Ok(o.count as usize), Err) })
                        .collect()));
                }
                Msg::ChannelError(e) => return Some(Err(e.message)),
                _ => {}
            }
        }
        self.chan.dead().map(Err)
    }
}
