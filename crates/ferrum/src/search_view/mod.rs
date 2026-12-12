//! Project-wide Search side bar view (ctrl+shift+f): query / replace / glob inputs, streamed
//! results as a virtualised file -> match tree, replace through buffers or on disk.
//!
//! Disk results come from the host's search (`host::services::HostSearchHandle`: the local
//! `ferrum_workspace::search::Search`, or the server's inside WSL; cancellable, streaming);
//! matches in open *dirty* buffers are computed from the buffer text on a worker thread and
//! take precedence over the disk results for those paths. A remote replace rewrites files
//! on the server, after checking (stat) that each is still what was searched.

mod glob;
mod replace;

use crate::commands::Command;
use crate::icons::{self, Icon};
use crate::keymap::ContextKeys;
use crate::modal::Modal;
use crate::notify::Level;
use crate::view_kit::{self, Glyph};
use crate::workbench::views::{SidebarView, with_sidebar_of};
use crate::workbench::{OpenOptions, TIMER_USER_BASE, Workbench};
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, TextInput, visible_range};
use ferrum_gfx::{Color, Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene, TextStyle};
use ferrum_text::{Buffer, Finder, Rope};
use crate::docs::DocId;
use crate::host::HostPath;
use crate::host::services::{HostSearchEvent, HostSearchHandle, HostStamp};
use ferrum_workspace::search::{FileStamp, LineMatch, SearchQuery};
use replace::{Expect, FileJob, ResultStamp, Target};
use serde_json::{Value, json};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub const ID: &str = "workbench.view.search";
const TIMER_SEARCH: u64 = TIMER_USER_BASE + 710;
const DEBOUNCE: Duration = Duration::from_millis(200);
const MAX_RESULTS: usize = 10_000;
/// Open dirty buffers bigger than this are not searched in memory.
const MAX_BUFFER_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Query,
    Replace,
    Include,
    Exclude,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RAct {
    ReplaceOne,
    ReplaceFile,
    Dismiss,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    ToggleReplace,
    Case,
    Word,
    Regex,
    ReplaceAll,
    Details,
    Refresh,
    Clear,
    Collapse,
    Row(usize),
    RowAction(usize, RAct),
}

impl Hit {
    /// The tooltip of an icon-only button or toggle (`None`: a row). Exhaustive: a new hit
    /// must say whether it needs one. VS Code's wording; the key comes from `tip_command`.
    fn tip_text(self) -> Option<&'static str> {
        Some(match self {
            Hit::ToggleReplace => "Toggle Replace",
            Hit::Case => "Match Case",
            Hit::Word => "Match Whole Word",
            Hit::Regex => "Use Regular Expression",
            Hit::ReplaceAll => "Replace All",
            Hit::Details => "Toggle Search Details",
            Hit::Refresh => "Refresh",
            Hit::Clear => "Clear Search Results",
            Hit::Collapse => "Collapse All",
            Hit::RowAction(_, RAct::ReplaceOne) => "Replace",
            Hit::RowAction(_, RAct::ReplaceFile) => "Replace All",
            Hit::RowAction(_, RAct::Dismiss) => "Dismiss",
            Hit::Row(_) => return None,
        })
    }

    fn tip_command(self) -> Option<&'static str> {
        match self {
            Hit::Case => Some("toggleSearchCaseSensitive"),
            Hit::Word => Some("toggleSearchWholeWord"),
            Hit::Regex => Some("toggleSearchRegex"),
            Hit::ReplaceAll => Some("search.action.replaceAll"),
            Hit::Details => Some("workbench.action.search.toggleQueryDetails"),
            Hit::Refresh => Some("search.action.refreshSearchResults"),
            Hit::Clear => Some("search.action.clearSearchResults"),
            Hit::Collapse => Some("search.action.collapseSearchResults"),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Status {
    Idle,
    Searching,
    Done { truncated: bool },
    Error(String),
}

struct FileResult {
    /// What the matches were computed from (open document version / disk stamp): a replace
    /// refuses to act on a file that is no longer that.
    stamp: ResultStamp,
    path: HostPath,
    name: String,
    dir: String,
    matches: Vec<LineMatch>,
    collapsed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    fi: usize,
    mi: Option<usize>,
    /// Which match of line `mi` (VS Code: one row per match, the line shown once per match
    /// with that match highlighted; replace / dismiss act on exactly that match).
    ri: usize,
}

enum BufEvent {
    Files(Vec<(HostPath, Vec<LineMatch>, DocId, u64)>),
    Done { truncated: bool },
}

struct PendingSelect {
    path: HostPath,
    line: u64,
    text: String,
    range: std::ops::Range<usize>,
    /// Byte offset of `text` within its line (a truncated long line).
    offset: usize,
}

pub struct SearchView {
    query: TextInput,
    replace: TextInput,
    include: TextInput,
    exclude: TextInput,
    case: bool,
    word: bool,
    regex: bool,
    replace_open: bool,
    details_open: bool,
    files: Vec<FileResult>,
    rows: Vec<Row>,
    file_row_start: Vec<usize>,
    rows_dirty: bool,
    selected: Option<(HostPath, Option<(usize, usize)>)>,
    status: Status,
    handle: Option<HostSearchHandle>,
    disk_done: bool,
    buf_rx: Option<Receiver<BufEvent>>,
    buf_cancel: Option<Arc<AtomicBool>>,
    buf_done: bool,
    buf_truncated: bool,
    dirty_paths: HashSet<HostPath>,
    query_used: Option<SearchQuery>,
    pending_start: Option<Instant>,
    replace_tx: Sender<Vec<(HostPath, Result<usize, String>)>>,
    replace_rx: Receiver<Vec<(HostPath, Result<usize, String>)>>,
    replace_busy: u32,
    /// Replaces running on the server (stat check, then the rewrite).
    remote_replaces: Vec<RemoteReplaceJob>,
    /// Single-match replaces in remote files that were not open: (document opened for it,
    /// the job, query, replacement, edit context), run once the document has loaded.
    deferred: Vec<(DocId, FileJob, SearchQuery, String, ferrum_text::oplog::EditContext)>,
    /// The host connection generation the results came from (a reconnect clears them).
    results_generation: u64,
    pending_select: Option<PendingSelect>,
    scroll: f32,
    row_h: f32,
    list_rect: Rect,
    hits: Vec<(Rect, Hit)>,
    hover: Option<Hit>,
    scrollbar: Scrollbar,
    focused: bool,
    results_focus: bool,
    finder_cache: Option<(String, bool, bool, bool, Option<Finder>)>,
    /// Replace previews of regex matches, computed once per visible match (not per frame).
    preview_cache: HashMap<(usize, usize, usize), String>,
    preview_sig: (String, bool, String),
    /// Match-line count per file when it was inserted (to detect dismissed matches).
    original: HashMap<HostPath, usize>,
}

/// A replace on the server: every file is first stat'ed (it must still be what was
/// searched), then the unchanged ones are rewritten by the server's `replace_in_files`.
struct RemoteReplaceJob {
    docs: ferrum_remote::RemoteDocs,
    /// Stat request id -> (file, the stamp the search saw).
    stats: HashMap<u64, (ferrum_remote::RemotePath, Option<ferrum_remote::DiskStamp>)>,
    unchanged: Vec<ferrum_remote::RemotePath>,
    stale: Vec<HostPath>,
    run: Option<ferrum_remote::RemoteReplace>,
    query: SearchQuery,
    replacement: String,
    conn: ferrum_remote::Connection,
}

impl RemoteReplaceJob {
    /// Advance; the outcomes once finished.
    fn poll(&mut self, waker: &crate::workbench::Waker) -> Option<Vec<(HostPath, Result<usize, String>)>> {
        for ev in self.docs.poll() {
            if let ferrum_remote::DocEvent::Stat { id, stamp, .. } = ev
                && let Some((p, want)) = self.stats.remove(&id)
            {
                if want.is_some() && stamp == want {
                    self.unchanged.push(p);
                } else {
                    self.stale.push(HostPath::Remote(p));
                }
            }
        }
        if let Some(why) = self.docs.dead()
            && !self.stats.is_empty()
        {
            let all: Vec<HostPath> = self.stats.drain().map(|(_, (p, _))| HostPath::Remote(p)).chain(self.unchanged.drain(..).map(HostPath::Remote)).collect();
            return Some(all.into_iter().map(|p| (p, Err(why.clone()))).collect());
        }
        if !self.stats.is_empty() {
            return None;
        }
        let stale_out = |s: &mut Vec<HostPath>| s.drain(..).map(|p| (p, Err("file changed since the search".to_string()))).collect::<Vec<_>>();
        if self.unchanged.is_empty() && self.run.is_none() {
            return Some(stale_out(&mut self.stale));
        }
        if self.run.is_none() {
            let files = std::mem::take(&mut self.unchanged);
            self.run = Some(ferrum_remote::RemoteSearch::replace_in_files(&self.conn, &self.query, &self.replacement, &files, waker.clone()));
        }
        let r = self.run.as_mut()?.poll()?;
        let mut out = stale_out(&mut self.stale);
        match r {
            Ok(v) => out.extend(v.into_iter().map(|o| (HostPath::Remote(o.path), o.result))),
            Err(e) => out.push((HostPath::Remote(ferrum_remote::RemotePath::default()), Err(e))),
        }
        Some(out)
    }
}

impl Default for SearchView {
    fn default() -> Self {
        Self::new()
    }
}

/// Register the Search view and its commands.
pub fn install(wb: &mut Workbench) {
    wb.register_sidebar_view(Box::new(SearchView::new()));
    register_commands(wb);
}

fn split_globs(s: &str) -> Vec<String> {
    s.split(',').map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect()
}

impl SearchView {
    pub fn new() -> SearchView {
        let mut query = TextInput::new();
        query.placeholder = "Search".into();
        let mut replace = TextInput::new();
        replace.placeholder = "Replace".into();
        let mut include = TextInput::new();
        include.placeholder = "e.g. *.ts, src/**/include".into();
        let mut exclude = TextInput::new();
        exclude.placeholder = "e.g. *.ts, src/**/exclude".into();
        let (replace_tx, replace_rx) = unbounded();
        SearchView {
            query,
            replace,
            include,
            exclude,
            case: false,
            word: false,
            regex: false,
            replace_open: false,
            details_open: false,
            files: Vec::new(),
            rows: Vec::new(),
            file_row_start: Vec::new(),
            rows_dirty: false,
            selected: None,
            status: Status::Idle,
            handle: None,
            disk_done: true,
            buf_rx: None,
            buf_cancel: None,
            buf_done: true,
            buf_truncated: false,
            dirty_paths: HashSet::new(),
            query_used: None,
            pending_start: None,
            replace_tx,
            replace_rx,
            replace_busy: 0,
            remote_replaces: Vec::new(),
            deferred: Vec::new(),
            results_generation: 0,
            pending_select: None,
            scroll: 0.0,
            row_h: 22.0,
            list_rect: Rect::ZERO,
            hits: Vec::new(),
            hover: None,
            scrollbar: Scrollbar::vertical(),
            focused: false,
            results_focus: false,
            finder_cache: None,
            preview_cache: HashMap::new(),
            preview_sig: (String::new(), false, String::new()),
            original: HashMap::new(),
        }
    }

    fn input_mut(&mut self, f: Field) -> &mut TextInput {
        match f {
            Field::Query => &mut self.query,
            Field::Replace => &mut self.replace,
            Field::Include => &mut self.include,
            Field::Exclude => &mut self.exclude,
        }
    }

    fn focused_field(&self) -> Option<Field> {
        [Field::Query, Field::Replace, Field::Include, Field::Exclude].into_iter().find(|f| match f {
            Field::Query => self.query.is_focused(),
            Field::Replace => self.replace.is_focused(),
            Field::Include => self.include.is_focused(),
            Field::Exclude => self.exclude.is_focused(),
        })
    }

    fn visible_fields(&self) -> Vec<Field> {
        let mut v = vec![Field::Query];
        if self.replace_open {
            v.push(Field::Replace);
        }
        if self.details_open {
            v.push(Field::Include);
            v.push(Field::Exclude);
        }
        v
    }

    fn focus_field(&mut self, f: Option<Field>) {
        for k in [Field::Query, Field::Replace, Field::Include, Field::Exclude] {
            self.input_mut(k).set_focused(Some(k) == f);
        }
        self.results_focus = f.is_none();
    }

    /// Focus the query box (optionally seeding it) – used by the commands.
    pub fn focus_query(&mut self, seed: Option<String>) {
        if let Some(s) = seed {
            self.query.set_text(s);
            self.query.select_all();
            self.pending_start = Some(Instant::now());
        } else {
            self.query.select_all();
        }
        self.focus_field(Some(Field::Query));
    }

    fn schedule(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        self.pending_start = Some(Instant::now() + DEBOUNCE);
        wb.timers.request(cx, DEBOUNCE, TIMER_SEARCH);
    }

    // ------------------------------------------------------------------ searching

    fn build_query(&self) -> SearchQuery {
        SearchQuery {
            pattern: self.query.text().to_string(),
            regex: self.regex,
            case_sensitive: self.case,
            whole_word: self.word,
            include_globs: split_globs(self.include.text()),
            exclude_globs: split_globs(self.exclude.text()),
            max_results: MAX_RESULTS,
        }
    }

    fn cancel_running(&mut self) {
        self.handle = None;
        if let Some(c) = self.buf_cancel.take() {
            c.store(true, Ordering::SeqCst);
        }
        self.buf_rx = None;
    }

    fn clear_results(&mut self) {
        self.files.clear();
        self.rows.clear();
        self.file_row_start.clear();
        self.rows_dirty = false;
        self.selected = None;
        self.scroll = 0.0;
        self.original.clear();
        self.preview_cache.clear();
    }

    /// Start a new search now (cancelling the previous one).
    pub fn start(&mut self, wb: &mut Workbench) {
        self.pending_start = None;
        self.cancel_running();
        self.clear_results();
        self.dirty_paths.clear();
        let q = self.build_query();
        self.query_used = Some(q.clone());
        if q.pattern.is_empty() {
            self.status = Status::Idle;
            return;
        }
        let opts = replace::options(&q);
        if let Err(e) = Finder::new(&q.pattern, opts) {
            self.status = Status::Error(e.to_string().lines().last().unwrap_or("invalid pattern").trim().to_string());
            return;
        }
        let Some(root) = wb.workspace.as_ref().map(|w| w.root.clone()) else {
            self.status = Status::Error("Open a folder to search.".into());
            return;
        };
        if let Some(why) = wb.host.offline() {
            self.status = Status::Error(why);
            return;
        }
        self.results_generation = wb.host.generation();
        // Dirty open buffers are searched from memory; their disk copies are ignored (local
        // and remote documents alike: a remote document's unsaved text is only here).
        let mut bufs: Vec<(HostPath, Rope, DocId, u64)> = Vec::new();
        for d in wb.docs.iter() {
            if d.is_ready()
                && d.buffer.is_dirty()
                && !d.large
                && d.buffer.len_bytes() <= MAX_BUFFER_BYTES
                && let Some(p) = d.host_path()
                && p.starts_with(&root)
                && d.untitled.is_none()
            {
                self.dirty_paths.insert(p.clone());
                bufs.push((p, d.buffer.rope().clone(), d.id, d.buffer.version()));
            }
        }
        self.status = Status::Searching;
        self.buf_truncated = false;
        self.disk_done = false;
        self.handle = HostSearchHandle::start(wb.host.conn(), &root, q.clone(), wb.waker.clone());
        if self.handle.is_none() {
            self.status = Status::Error(wb.host.offline().unwrap_or_else(|| "The search is not available.".into()));
            return;
        }
        if bufs.is_empty() {
            self.buf_done = true;
        } else {
            self.buf_done = false;
            let (tx, rx) = unbounded();
            let cancel = Arc::new(AtomicBool::new(false));
            self.buf_rx = Some(rx);
            self.buf_cancel = Some(cancel.clone());
            let waker = wb.waker.clone();
            let _ = std::thread::Builder::new().name("ferrum-search-buf".into()).spawn(move || {
                search_buffers(bufs, root, q, tx, cancel, waker);
            });
        }
    }

    fn total_matches(&self) -> usize {
        self.files.iter().map(|f| f.matches.iter().map(|m| m.ranges.len().max(1)).sum::<usize>()).sum()
    }

    fn insert_file(&mut self, path: HostPath, matches: Vec<LineMatch>, stamp: ResultStamp, root: &HostPath) {
        self.preview_cache.clear();
        let (name, dir) = {
            let rel = path.relative_to(root).unwrap_or_else(|| path.display());
            match rel.rfind(['/', '\\']) {
                Some(i) => (rel[i + 1..].to_string(), rel[..i].to_string()),
                None => (rel, String::new()),
            }
        };
        self.original.insert(path.clone(), matches.iter().map(|m| m.ranges.len().max(1)).sum());
        let fr = FileResult { stamp, path, name, dir, matches, collapsed: false };
        match self.files.binary_search_by(|f| f.path.cmp(&fr.path)) {
            Ok(i) => self.files[i] = fr,
            Err(i) => self.files.insert(i, fr),
        }
        self.rows_dirty = true;
    }

    fn poll_results(&mut self, wb: &Workbench) -> bool {
        let root = wb.workspace.as_ref().map(|w| w.root.clone()).unwrap_or(HostPath::Local(PathBuf::new()));
        let mut changed = false;
        // Results of a connection that is gone must not look live.
        if self.results_generation != wb.host.generation() && (!self.files.is_empty() || self.handle.is_some()) {
            self.cancel_running();
            self.clear_results();
            self.status = Status::Idle;
            self.results_generation = wb.host.generation();
            changed = true;
        }
        if let Some(h) = self.handle.as_mut() {
            for e in h.poll() {
                changed = true;
                match e {
                    HostSearchEvent::Files(fs) => {
                        for f in fs {
                            if !self.dirty_paths.contains(&f.path) {
                                let st = match f.stamp {
                                    Some(HostStamp::Remote(s)) => ResultStamp::Remote(Some(s)),
                                    Some(HostStamp::Local(s)) => ResultStamp::Disk(Some(s)),
                                    None if f.path.is_remote() => ResultStamp::Remote(None),
                                    None => ResultStamp::Disk(None),
                                };
                                let matches = f.matches.into_iter().map(|m| LineMatch { line_number: m.line_number, line_text: m.line_text, ranges: m.ranges, offset: m.offset }).collect();
                                self.insert_file(f.path, matches, st, &root);
                            }
                        }
                    }
                    HostSearchEvent::Done { truncated } => {
                        self.disk_done = true;
                        if truncated {
                            self.status = Status::Done { truncated: true };
                        }
                    }
                    HostSearchEvent::Error(e) => {
                        self.disk_done = true;
                        self.status = Status::Error(e);
                    }
                }
            }
        }
        if let Some(rx) = &self.buf_rx {
            let evs: Vec<BufEvent> = rx.try_iter().collect();
            for e in evs {
                changed = true;
                match e {
                    BufEvent::Files(fs) => {
                        for (path, matches, id, version) in fs {
                            self.insert_file(path, matches, ResultStamp::Doc { id, version }, &root);
                        }
                    }
                    BufEvent::Done { truncated } => {
                        self.buf_done = true;
                        self.buf_truncated |= truncated;
                    }
                }
            }
        }
        if self.disk_done && self.buf_done && self.status == Status::Searching {
            self.status = Status::Done { truncated: self.buf_truncated };
            changed = true;
        }
        changed
    }

    // ------------------------------------------------------------------ rows / selection

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.file_row_start.clear();
        for (fi, f) in self.files.iter().enumerate() {
            self.file_row_start.push(self.rows.len());
            self.rows.push(Row { fi, mi: None, ri: 0 });
            if !f.collapsed {
                for (mi, m) in f.matches.iter().enumerate() {
                    for ri in 0..m.ranges.len().max(1) {
                        self.rows.push(Row { fi, mi: Some(mi), ri });
                    }
                }
            }
        }
        self.rows_dirty = false;
    }

    fn row_of(&self, key: &(HostPath, Option<(usize, usize)>)) -> Option<usize> {
        let fi = self.files.binary_search_by(|f| f.path.cmp(&key.0)).ok()?;
        let start = *self.file_row_start.get(fi)?;
        let f = &self.files[fi];
        match key.1 {
            None => Some(start),
            Some((mi, ri)) if !f.collapsed && mi < f.matches.len() => {
                let n = f.matches[mi].ranges.len().max(1);
                let before: usize = f.matches[..mi].iter().map(|m| m.ranges.len().max(1)).sum();
                Some(start + 1 + before + ri.min(n - 1))
            }
            Some(_) => Some(start),
        }
    }

    fn selected_row(&self) -> Option<usize> {
        self.selected.as_ref().and_then(|k| self.row_of(k))
    }

    fn select_row(&mut self, row: usize) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        if let Some(r) = self.rows.get(row) {
            self.selected = Some((self.files[r.fi].path.clone(), r.mi.map(|mi| (mi, r.ri))));
            let vh = self.list_rect.h.max(self.row_h);
            self.scroll = ferrum_gfx::ui::scroll_to_reveal(self.scroll, vh, self.row_h, row);
        }
    }

    fn move_selection(&mut self, d: i64) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        if self.rows.is_empty() {
            return;
        }
        let cur = self.selected_row().map(|i| i as i64).unwrap_or(-1);
        let n = (cur + d).clamp(0, self.rows.len() as i64 - 1) as usize;
        self.select_row(n);
    }

    fn toggle_file(&mut self, fi: usize) {
        if let Some(f) = self.files.get_mut(fi) {
            f.collapsed = !f.collapsed;
            self.rows_dirty = true;
        }
    }

    /// F4 / shift+F4: select and reveal the next / previous match, from anywhere.
    pub fn goto_result(&mut self, wb: &mut Workbench, cx: &mut Cx, forward: bool) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let matches: Vec<usize> = (0..self.rows.len()).filter(|&i| self.rows[i].mi.is_some()).collect();
        if matches.is_empty() {
            return;
        }
        let cur = self.selected_row();
        let target = match (forward, cur) {
            (true, Some(c)) => matches.iter().copied().find(|&i| i > c).unwrap_or(matches[0]),
            (false, Some(c)) => matches.iter().rev().copied().find(|&i| i < c).unwrap_or(*matches.last().unwrap_or(&0)),
            (true, None) => matches[0],
            (false, None) => *matches.last().unwrap_or(&0),
        };
        self.select_row(target);
        self.open_selected(wb, cx, true, false);
    }

    fn open_selected(&mut self, wb: &mut Workbench, cx: &mut Cx, preview: bool, focus: bool) {
        let Some(row) = self.selected_row() else { return };
        let Some(r) = self.rows.get(row).copied() else { return };
        let f = &self.files[r.fi];
        let path = f.path.clone();
        match r.mi {
            None => {
                wb.open_host_file(cx, &path, OpenOptions { preview, focus, ..Default::default() });
            }
            Some(mi) => {
                let m = &f.matches[mi];
                let rg = m.ranges.get(r.ri).or(m.ranges.first()).cloned().unwrap_or(0..0);
                // Character column of the match start (the line text may be truncated; the
                // editor fix-up below uses the real buffer line).
                let col = m.line_text[..rg.start.min(m.line_text.len())].chars().count() as u32 + 1;
                self.pending_select = Some(PendingSelect { path: path.clone(), line: m.line_number, text: m.line_text.clone(), range: rg, offset: m.offset });
                wb.open_host_file(
                    cx,
                    &path,
                    OpenOptions { preview, focus, goto: Some((m.line_number as u32, col)), ..Default::default() },
                );
                self.apply_pending_select(wb);
            }
        }
    }

    /// Select the match text in the editor once the document is loaded.
    fn apply_pending_select(&mut self, wb: &mut Workbench) -> bool {
        let Some(p) = &self.pending_select else { return false };
        let Some(id) = wb.docs.by_host_path(&p.path.normalized()) else { return false };
        let ready = wb.docs.get(id).is_some_and(|d| d.is_ready());
        if !ready {
            return true;
        }
        let m = wb.m;
        let Some(view) = wb.groups.get_mut(wb.active_group).and_then(|g| g.active_view_mut()) else { return false };
        if view.doc != id {
            return false;
        }
        let Some(doc) = wb.docs.get(id) else { return false };
        let b = &doc.buffer;
        let row = (p.line.saturating_sub(1) as u32).min(b.max_row());
        let line = b.line(row);
        let off = if line.get(p.offset..).is_some_and(|l| l.starts_with(p.text.as_str())) {
            p.offset
        } else {
            line.find(p.text.as_str()).unwrap_or(0)
        };
        let ls = b.line_start(row);
        let (s, e) = (ls + off + p.range.start, ls + off + p.range.end);
        let (s, e) = (b.clip_offset(s.min(b.line_end(row))), b.clip_offset(e.min(b.line_end(row))));
        view.sels.set_single(ferrum_text::Selection::new(s, e));
        view.reveal(doc, &m, true);
        self.pending_select = None;
        false
    }

    // ------------------------------------------------------------------ replace

    fn dismiss(&mut self, row: usize) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let Some(r) = self.rows.get(row).copied() else { return };
        match r.mi {
            None => {
                self.files.remove(r.fi);
            }
            Some(mi) => {
                // exactly this match: the line stays while it has others
                let lm = &mut self.files[r.fi].matches[mi];
                if lm.ranges.len() > 1 && r.ri < lm.ranges.len() {
                    lm.ranges.remove(r.ri);
                } else {
                    self.files[r.fi].matches.remove(mi);
                }
                if self.files[r.fi].matches.is_empty() {
                    self.files.remove(r.fi);
                }
            }
        }
        self.rows_dirty = true;
        self.rebuild_rows();
        let n = row.min(self.rows.len().saturating_sub(1));
        if !self.rows.is_empty() {
            self.select_row(n);
        } else {
            self.selected = None;
        }
    }


    /// The replace job of file `fi`: every match, or `only` = (line, match on that line).
    fn job_for(&self, fi: usize, only: Option<(usize, usize)>) -> Option<FileJob> {
        let f = self.files.get(fi)?;
        let live: usize = f.matches.iter().map(|m| m.ranges.len().max(1)).sum();
        let truncated = matches!(self.status, Status::Done { truncated: true });
        let all = only.is_none() && !truncated && self.original.get(&f.path) == Some(&live);
        let targets = if all {
            None
        } else {
            let mut v = Vec::new();
            for (mi, m) in f.matches.iter().enumerate() {
                if only.is_none_or(|o| o.0 == mi) {
                    let text_of = |r: &std::ops::Range<usize>| m.line_text.get(r.clone()).map(str::to_string);
                    if m.ranges.is_empty() {
                        v.push(Expect { target: Target { line: m.line_number, start: None }, text: None });
                    } else if let Some((_, ri)) = only {
                        // One result row = exactly the match it opens and highlights.
                        let Some(r) = m.ranges.get(ri) else { continue };
                        v.push(Expect { target: Target { line: m.line_number, start: Some(m.offset + r.start) }, text: text_of(r) });
                    } else {
                        for r in &m.ranges {
                            v.push(Expect { target: Target { line: m.line_number, start: Some(m.offset + r.start) }, text: text_of(r) });
                        }
                    }
                }
            }
            Some(v)
        };
        Some(FileJob { path: f.path.clone(), targets, stamp: f.stamp })
    }

    /// Replace one match line (`only`), a whole file's matches, or everything.
    fn replace_rows(&mut self, wb: &mut Workbench, cx: &mut Cx, scope: Scope) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let jobs: Vec<FileJob> = match scope {
            Scope::All => (0..self.files.len()).filter_map(|fi| self.job_for(fi, None)).collect(),
            Scope::File(fi) => self.job_for(fi, None).into_iter().collect(),
            Scope::Match(fi, mi, ri) => self.job_for(fi, Some((mi, ri))).into_iter().collect(),
        };
        if jobs.is_empty() {
            return;
        }
        let q = self.query_used.clone().unwrap_or_else(|| self.build_query());
        let replacement = self.replace.text().to_string();
        let mut disk = Vec::new();
        let mut remote: Vec<(ferrum_remote::RemotePath, Option<ferrum_remote::DiskStamp>)> = Vec::new();
        let mut stale: HashSet<HostPath> = HashSet::new();
        // One Replace All is one action: every open document's edits share a group.
        let ctx = ferrum_text::oplog::EditContext::new(
            ferrum_text::oplog::Author::Tool(ferrum_text::oplog::ToolKind::Search),
            ferrum_text::oplog::GroupId::fresh(),
        );
        let prev_ctx = wb.edit_ctx.replace(ctx);
        for j in &jobs {
            let open = wb
                .docs
                .by_host_path(&j.path.normalized())
                .filter(|id| wb.docs.get(*id).is_some_and(|d| d.is_ready() && d.read_only.is_none()));
            match (open, j.path.as_remote()) {
                (Some(id), _) => replace_in_doc(wb, id, j, &q, &replacement, &mut stale),
                // A file in WSL that is not open: a whole-file replace runs on the server
                // (after a stat); a single match is replaced in the document, which is
                // opened for it (in the background) and replaced once it loaded.
                (None, Some(p)) => {
                    if j.targets.is_some() {
                        let doc = wb.docs.open_remote(p);
                        self.deferred.push((doc, j.clone(), q.clone(), replacement.clone(), ctx));
                        self.replace_busy += 1;
                    } else if let ResultStamp::Remote(s) = j.stamp {
                        remote.push((p.clone(), s));
                    }
                }
                (None, None) => disk.push(j.clone()),
            }
        }
        wb.edit_ctx = prev_ctx;
        if !remote.is_empty()
            && let Some(conn) = wb.host.conn().cloned()
        {
            let docs = ferrum_remote::RemoteDocs::new(&conn, wb.waker.clone());
            let stats = remote.into_iter().map(|(p, s)| (docs.stat(&p), (p, s))).collect();
            self.remote_replaces.push(RemoteReplaceJob {
                docs,
                stats,
                unchanged: Vec::new(),
                stale: Vec::new(),
                run: None,
                query: q.clone(),
                replacement: replacement.clone(),
                conn,
            });
            self.replace_busy += 1;
        }
        if !disk.is_empty() {
            let tx = self.replace_tx.clone();
            let waker = wb.waker.clone();
            self.replace_busy += 1;
            let q2 = q.clone();
            let r2 = replacement.clone();
            let _ = std::thread::Builder::new().name("ferrum-replace".into()).spawn(move || {
                let res = replace::replace_on_disk(&q2, &r2, &disk);
                let _ = tx.send(res);
                waker();
            });
        }
        if !stale.is_empty() {
            // Nothing was replaced in these: the file moved on since the search. Say so and
            // search again so the list matches what is there now.
            wb.notify(
                Level::Warning,
                &format!(
                    "{} file{} changed since the search and {} not modified; searching again.",
                    stale.len(),
                    plural(stale.len()),
                    if stale.len() == 1 { "was" } else { "were" }
                ),
            );
            self.pending_start = Some(Instant::now() + DEBOUNCE);
            wb.timers.request(cx, DEBOUNCE, TIMER_SEARCH);
        }
        // Update the model: the replaced lines are no longer results.
        for j in &jobs {
            if stale.contains(&j.path) {
                continue;
            }
            if let Some(fi) = self.files.iter().position(|f| f.path == j.path) {
                // The edit was ours: the surviving results describe the new text.
                if let Some(id) = wb.docs.by_host_path(&j.path.normalized())
                    && let Some(d) = wb.docs.get(id)
                {
                    self.files[fi].stamp = ResultStamp::Doc { id, version: d.buffer.version() };
                }
                match &j.targets {
                    None => {
                        self.files.remove(fi);
                    }
                    Some(ts) => {
                        // Drop exactly the replaced ranges (last first, so earlier offsets stay
                        // valid) and shift the ones after them on the same line.
                        let mut ts: Vec<Target> = ts.iter().map(|e| e.target).collect();
                        ts.sort_by_key(|t| std::cmp::Reverse(t.start));
                        for t in ts {
                            let Some(mi) = self.files[fi].matches.iter().position(|m| m.line_number == t.line) else { continue };
                            let lm = self.files[fi].matches[mi].clone();
                            let ri = t.start.and_then(|st| lm.ranges.iter().position(|r| lm.offset + r.start == st));
                            let Some(ri) = ri else {
                                self.files[fi].matches.remove(mi);
                                continue;
                            };
                            let old = lm.ranges[ri].clone();
                            let new_text = self.preview_for(&lm.line_text, &old);
                            let lm = &mut self.files[fi].matches[mi];
                            lm.ranges.remove(ri);
                            if lm.line_text.is_char_boundary(old.start) && lm.line_text.is_char_boundary(old.end.min(lm.line_text.len())) {
                                lm.line_text.replace_range(old.start..old.end.min(lm.line_text.len()), &new_text);
                            }
                            for r in lm.ranges.iter_mut().skip(ri) {
                                r.start = (r.start + new_text.len()).saturating_sub(old.len());
                                r.end = (r.end + new_text.len()).saturating_sub(old.len());
                            }
                            if lm.ranges.is_empty() {
                                self.files[fi].matches.remove(mi);
                            }
                        }
                        if self.files[fi].matches.is_empty() {
                            self.files.remove(fi);
                        }
                    }
                }
            }
        }
        self.rows_dirty = true;
        self.rebuild_rows();
        if self.selected_row().is_none() {
            self.selected = None;
        }
        if replacement.contains('\n') || (q.regex && replacement.contains("\\n")) {
            self.pending_start = Some(Instant::now() + Duration::from_millis(400));
            wb.timers.request(cx, Duration::from_millis(400), TIMER_SEARCH);
        }
        cx.request_redraw();
    }

    fn confirm_replace_all(&mut self, wb: &mut Workbench) {
        let (n, f) = (self.total_matches(), self.files.len());
        if n == 0 {
            return;
        }
        let r = self.replace.text().to_string();
        let msg = if r.is_empty() {
            format!("Replace {n} occurrence{} across {f} file{}?", plural(n), plural(f))
        } else {
            format!("Replace {n} occurrence{} across {f} file{} with '{r}'?", plural(n), plural(f))
        };
        wb.show_modal(Modal::new(
            &msg,
            "Files that are open in the editor are changed in their buffers (undoable); other files are rewritten on disk.",
            &["Replace", "Cancel"],
            1,
            |wb, cx, c| {
                if c == 0 {
                    with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| v.replace_rows(wb, cx, Scope::All));
                }
            },
        ));
    }

    fn finder(&mut self) -> Option<&Finder> {
        let key = (self.query.text().to_string(), self.case, self.word, self.regex);
        let stale = !matches!(&self.finder_cache, Some((p, c, w, r, _)) if *p == key.0 && *c == key.1 && *w == key.2 && *r == key.3);
        if stale {
            let f = Finder::new(&key.0, ferrum_text::SearchOptions { case_sensitive: key.1, whole_word: key.2, regex: key.3 }).ok();
            self.finder_cache = Some((key.0, key.1, key.2, key.3, f));
        }
        self.finder_cache.as_ref().and_then(|c| c.4.as_ref())
    }

    /// The text a match would be replaced with (for the preview).
    fn preview_for(&mut self, line: &str, range: &std::ops::Range<usize>) -> String {
        let repl = self.replace.text().to_string();
        if !self.regex {
            return repl;
        }
        let buf = Buffer::from_str(line);
        match self.finder() {
            Some(f) => f.expand_replacement(&buf, range.clone(), &repl).unwrap_or(repl),
            None => repl,
        }
    }

    fn act(&mut self, wb: &mut Workbench, cx: &mut Cx, row: usize, act: RAct) {
        if self.rows_dirty {
            self.rebuild_rows();
        }
        let Some(r) = self.rows.get(row).copied() else { return };
        match act {
            RAct::Dismiss => self.dismiss(row),
            RAct::ReplaceFile => self.replace_rows(wb, cx, Scope::File(r.fi)),
            RAct::ReplaceOne => match r.mi {
                Some(mi) => self.replace_rows(wb, cx, Scope::Match(r.fi, mi, r.ri)),
                None => self.replace_rows(wb, cx, Scope::File(r.fi)),
            },
        }
    }

    fn collapse_all(&mut self) {
        let any_open = self.files.iter().any(|f| !f.collapsed);
        for f in &mut self.files {
            f.collapsed = any_open;
        }
        self.rows_dirty = true;
    }

    fn clear_all(&mut self) {
        self.cancel_running();
        self.clear_results();
        self.query.set_text("");
        self.status = Status::Idle;
        self.pending_start = None;
    }

    fn summary(&self) -> (String, bool) {
        match &self.status {
            Status::Idle => (String::new(), false),
            Status::Error(e) => (e.clone(), true),
            s => {
                let (n, f) = (self.total_matches(), self.files.len());
                let searching = *s == Status::Searching;
                if n == 0 {
                    return (if searching { "Searching…".into() } else { "No results found.".into() }, false);
                }
                let mut t = format!("{n} result{} in {f} file{}", plural(n), plural(f));
                if matches!(s, Status::Done { truncated: true }) || n >= MAX_RESULTS {
                    t.push_str(" (showing first 10,000)");
                } else if searching {
                    t.push('…');
                }
                (t, false)
            }
        }
    }
}

enum Scope {
    All,
    File(usize),
    /// (file, line, match on that line)
    Match(usize, usize, usize),
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Worker: search the in-memory text of dirty open buffers. Results follow the library
/// path exactly: at most `MAX_RESULTS` matches overall, long lines cut to the display window
/// around the first match (char-boundary safe; `LineMatch::offset` locates the window).
/// Replace `j` in the open document `id` (in memory, through the edit path), when the
/// document is still what the results were computed from; otherwise `j.path` goes to `stale`.
fn replace_in_doc(wb: &mut Workbench, id: DocId, j: &FileJob, q: &SearchQuery, replacement: &str, stale: &mut HashSet<HostPath>) {
    let fresh = wb.docs.get(id).is_some_and(|d| match j.stamp {
        ResultStamp::Doc { id: sid, version } => sid == id && d.buffer.version() == version,
        ResultStamp::Disk(st) => !d.buffer.is_dirty() && st.is_some_and(|st| d.disk.is_some_and(|x| x.mtime == st.mtime && x.len == st.len)),
        // A remote file the server searched: the document must be its unchanged disk text.
        ResultStamp::Remote(st) => !d.buffer.is_dirty() && st.is_some_and(|st| d.disk.is_some_and(|x| x.mtime == st.mtime && x.len == st.len)),
    });
    if !fresh {
        stale.insert(j.path.clone());
        return;
    }
    let version = wb.docs.get(id).map(|d| d.buffer.version());
    let plan = match wb.docs.get(id) {
        Some(d) => replace::plan_replace(&d.buffer, q, replacement, j.targets.as_deref()),
        None => Ok((Vec::new(), 0)),
    };
    let res = plan.and_then(|(edits, refused)| {
        if refused > 0 {
            stale.insert(j.path.clone());
            return Ok(Vec::new());
        }
        wb.apply_edits(id, &edits, crate::docs::bus::EditOrigin::Search, version, crate::workbench::UndoGroup::Separate).map_err(|e| e.to_string())
    });
    if let Err(e) = res {
        stale.insert(j.path.clone());
        wb.notify(Level::Error, &format!("Replace failed in {}: {e}", j.path.display()));
    }
}

fn search_buffers(bufs: Vec<(HostPath, Rope, DocId, u64)>, root: HostPath, q: SearchQuery, tx: Sender<BufEvent>, cancel: Arc<AtomicBool>, waker: crate::workbench::Waker) {
    let Ok(finder) = Finder::new(&q.pattern, replace::options(&q)) else {
        let _ = tx.send(BufEvent::Done { truncated: false });
        waker();
        return;
    };
    let cap = q.max_results;
    let mut total = 0usize;
    let mut truncated = false;
    let mut out = Vec::new();
    'files: for (path, rope, id, version) in bufs {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let rel = path.relative_to(&root).unwrap_or_else(|| path.display()).replace('\\', "/");
        if !glob::allowed(&q.include_globs, &q.exclude_globs, &rel) {
            continue;
        }
        let buf = Buffer::from_str(&rope.to_string());
        // (row, ranges within the full line)
        let mut rows: Vec<(u32, Vec<std::ops::Range<usize>>)> = Vec::new();
        for r in finder.find_all(&buf) {
            if total >= cap {
                truncated = true;
                break;
            }
            total += 1;
            let row = buf.row_of(r.start);
            let (ls, le) = (buf.line_start(row), buf.line_end(row));
            let rg = (r.start - ls)..(r.end.min(le) - ls);
            match rows.last_mut() {
                Some((rr, v)) if *rr == row => v.push(rg),
                _ => rows.push((row, vec![rg])),
            }
        }
        let mut lines: Vec<LineMatch> = Vec::with_capacity(rows.len());
        for (row, ranges) in rows {
            let text = buf.slice(buf.line_start(row)..buf.line_end(row));
            let text = text.trim_end_matches('\r');
            let ranges: Vec<_> = ranges.into_iter().map(|r| r.start.min(text.len())..r.end.min(text.len())).collect();
            let (line_text, ranges, offset) = ferrum_workspace::search::truncate_match_line(text, &ranges);
            lines.push(LineMatch { line_number: row as u64 + 1, line_text, ranges, offset });
        }
        if !lines.is_empty() {
            out.push((path, lines, id, version));
        }
        if truncated {
            break 'files;
        }
    }
    if !cancel.load(Ordering::Relaxed) {
        let _ = tx.send(BufEvent::Files(out));
        let _ = tx.send(BufEvent::Done { truncated });
        waker();
    }
}

fn seed_from_selection(wb: &Workbench) -> Option<String> {
    let (doc, view) = wb.active_doc_view()?;
    let s = view.sels.primary();
    if s.is_empty() || view.sels.len() > 1 {
        return None;
    }
    let t = doc.buffer.slice(s.range()).into_owned();
    (!t.contains('\n') && !t.trim().is_empty() && t.len() < 500).then_some(t)
}

fn open_search(wb: &mut Workbench, cx: &mut Cx, replace: bool) {
    let seed = seed_from_selection(wb);
    if let Some(i) = wb.sidebar.index_of(ID) {
        wb.sidebar.active = i;
        wb.focus_sidebar(cx);
    }
    let seeded = seed.is_some();
    with_sidebar_of::<SearchView, _>(wb, ID, |v, _wb| {
        if replace {
            v.replace_open = true;
        }
        v.focus_query(seed);
    });
    if seeded {
        // The seeded query is searched without waiting for another event.
        wb.timers.request(cx, Duration::from_millis(1), TIMER_SEARCH);
    }
    cx.request_redraw();
}

fn register_commands(wb: &mut Workbench) {
    let cmds = &mut wb.commands;
    cmds.register(Command::new("workbench.view.search", "Show Search", |wb, cx, _| open_search(wb, cx, false)).category("View"));
    cmds.register(Command::new("workbench.action.findInFiles", "Find in Files", |wb, cx, _| open_search(wb, cx, false)).category("Search"));
    cmds.register(Command::new("workbench.action.replaceInFiles", "Replace in Files", |wb, cx, _| open_search(wb, cx, true)).category("Search"));
    cmds.register(Command::new("search.action.focusNextSearchResult", "Focus Next Search Result", |wb, cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| v.goto_result(wb, cx, true));
    }).category("Search"));
    cmds.register(Command::new("search.action.focusPreviousSearchResult", "Focus Previous Search Result", |wb, cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| v.goto_result(wb, cx, false));
    }).category("Search"));
    cmds.register(Command::new("search.action.collapseSearchResults", "Collapse All", |wb, _cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, _| v.collapse_all());
    }).category("Search"));
    cmds.register(Command::new("search.action.clearSearchResults", "Clear Search Results", |wb, _cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, _| v.clear_all());
    }).category("Search"));
    cmds.register(Command::new("search.action.refreshSearchResults", "Refresh", |wb, _cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| v.start(wb));
    }).category("Search"));
    cmds.register(Command::new("search.action.replaceAll", "Replace All", |wb, _cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| v.confirm_replace_all(wb));
    }).category("Search"));
    cmds.register(Command::new("search.action.replaceSelected", "Replace Selected Result", |wb, cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| {
            if v.rows_dirty {
                v.rebuild_rows();
            }
            if let Some(r) = v.selected_row().and_then(|i| v.rows.get(i).copied()) {
                let scope = match r.mi {
                    Some(mi) => Scope::Match(r.fi, mi, r.ri),
                    None => Scope::File(r.fi),
                };
                v.replace_rows(wb, cx, scope);
            }
        });
    }).category("Search").test_only());
    cmds.register(Command::new("search.action.replaceAllNoConfirm", "Replace All (No Confirmation)", |wb, cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| v.replace_rows(wb, cx, Scope::All));
    }).category("Search").test_only());
    cmds.register(Command::new("workbench.action.search.toggleQueryDetails", "Toggle Search Details", |wb, _cx, _| {
        with_sidebar_of::<SearchView, _>(wb, ID, |v, _| v.details_open = !v.details_open);
    }).category("Search"));
    for (id, title, which) in [
        ("toggleSearchCaseSensitive", "Toggle Match Case", 0),
        ("toggleSearchWholeWord", "Toggle Match Whole Word", 1),
        ("toggleSearchRegex", "Toggle Use Regular Expression", 2),
    ] {
        cmds.register(Command::new(id, title, move |wb, cx, _| {
            with_sidebar_of::<SearchView, _>(wb, ID, |v, wb| {
                match which {
                    0 => v.case = !v.case,
                    1 => v.word = !v.word,
                    _ => v.regex = !v.regex,
                }
                v.schedule(wb, cx);
            });
        }).category("Search"));
    }
}

fn hex(c: Color) -> Color {
    c
}

impl SidebarView for SearchView {
    fn id(&self) -> &'static str {
        ID
    }
    fn title(&self) -> String {
        "Search".into()
    }
    fn icon(&self) -> Icon {
        Icon::Search
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_focus(&mut self, _wb: &mut Workbench, focused: bool) {
        self.focused = focused;
        if focused {
            if !self.results_focus && self.focused_field().is_none() {
                self.focus_field(Some(Field::Query));
            }
        } else {
            for f in [Field::Query, Field::Replace, Field::Include, Field::Exclude] {
                self.input_mut(f).set_focused(false);
            }
        }
    }

    fn context_keys(&self, focused: bool, keys: &mut ContextKeys) {
        keys.set("searchViewletVisible", true);
        if focused {
            keys.set("searchViewletFocus", true);
            match self.focused_field() {
                Some(f) => {
                    keys.set("inputFocus", true);
                    keys.set("searchInputBoxFocus", true);
                    keys.set("replaceInputBoxFocus", f == Field::Replace);
                }
                None => keys.set("searchResultsFocus", true),
            }
        }
    }

    fn global_context_keys(&self, keys: &mut ContextKeys) {
        keys.set("hasSearchResult", !self.files.is_empty());
    }

    fn on_wake(&mut self, wb: &mut Workbench, cx: &mut Cx) -> bool {
        // Deferred single-match replaces of remote files whose document finished loading.
        if !self.deferred.is_empty() {
            let mut keep = Vec::new();
            for (doc, j, q, r, ctx) in std::mem::take(&mut self.deferred) {
                match wb.docs.get(doc).map(|d| d.load.clone()) {
                    Some(crate::docs::LoadState::Loading) => keep.push((doc, j, q, r, ctx)),
                    Some(crate::docs::LoadState::Ready) => {
                        self.replace_busy = self.replace_busy.saturating_sub(1);
                        let mut stale = HashSet::new();
                        let prev = wb.edit_ctx.replace(ctx);
                        replace_in_doc(wb, doc, &j, &q, &r, &mut stale);
                        wb.edit_ctx = prev;
                        if stale.is_empty() {
                            if let Some(fi) = self.files.iter().position(|f| f.path == j.path)
                                && let Some(d) = wb.docs.get(doc)
                            {
                                self.files[fi].stamp = ResultStamp::Doc { id: doc, version: d.buffer.version() };
                            }
                        } else {
                            wb.notify(Level::Warning, &format!("{} changed since the search and was not modified.", j.path.display()));
                        }
                        self.rows_dirty = true;
                    }
                    _ => self.replace_busy = self.replace_busy.saturating_sub(1),
                }
            }
            self.deferred = keep;
        }
        let mut redraw = self.poll_results(wb);
        if let Some(t) = self.pending_start {
            if Instant::now() >= t {
                self.start(wb);
                redraw = true;
            } else {
                wb.timers.request(cx, t.saturating_duration_since(Instant::now()), TIMER_SEARCH);
            }
        }
        let mut done: Vec<_> = self.replace_rx.try_iter().collect();
        let waker = wb.waker.clone();
        let mut i = 0;
        while i < self.remote_replaces.len() {
            match self.remote_replaces[i].poll(&waker) {
                Some(out) => {
                    self.remote_replaces.remove(i);
                    done.push(out);
                }
                None => i += 1,
            }
        }
        for batch in done {
            self.replace_busy = self.replace_busy.saturating_sub(1);
            redraw = true;
            let mut failed = false;
            for (p, r) in batch {
                if r.is_ok()
                    && let Some(f) = self.files.iter_mut().find(|f| f.path == p)
                {
                    // Our own rewrite: the surviving results describe the new file.
                    f.stamp = match p.as_local() {
                        Some(l) => ResultStamp::Disk(FileStamp::of(l)),
                        // Unknown until searched again (a later replace is refused meanwhile).
                        None => ResultStamp::Remote(None),
                    };
                }
                if let Err(e) = r {
                    failed = true;
                    wb.notify(Level::Error, &format!("Replace failed in {}: {e}", crate::pathfmt::host_path(&p)));
                }
            }
            if failed {
                // The list may no longer match the files: search again.
                self.schedule(wb, cx);
            }
        }
        if self.pending_select.is_some() && self.apply_pending_select(wb) {
            // still waiting for the document to load
        }
        if self.rows_dirty {
            self.rebuild_rows();
            redraw = true;
        }
        redraw
    }

    fn tooltip_at(&mut self, wb: &Workbench, pos: Point) -> Option<crate::tooltip::Target> {
        // the topmost button under the pointer; a button of the results only where they show
        let (r, h) = self.hits.iter().rev().find(|(r, h)| r.contains(pos) && (!matches!(h, Hit::Row(_) | Hit::RowAction(..)) || self.list_rect.contains(pos)))?;
        let t = h.tip_text()?;
        let t = match h.tip_command() {
            Some(c) => wb.tip_with_key(t, c),
            None => t.to_string(),
        };
        Some(crate::tooltip::Target::new(*r, t, crate::tooltip::Place::Below))
    }

    fn dump_state(&self) -> Value {
        json!({
            // every icon button and toggle as last painted, with its tooltip
            "tips": self.hits.iter().filter(|(r, h)| !matches!(h, Hit::Row(_) | Hit::RowAction(..)) || self.list_rect.intersects(r)).filter_map(|(r, h)| Some(json!({"tip": h.tip_text()?, "rect": [r.x, r.y, r.w, r.h]}))).collect::<Vec<_>>(),
            "query": self.query.text(),
            "replace": self.replace.text(),
            "include": self.include.text(),
            "exclude": self.exclude.text(),
            "case": self.case, "word": self.word, "regex": self.regex,
            "replaceOpen": self.replace_open, "detailsOpen": self.details_open,
            "status": match &self.status {
                Status::Idle => "idle".to_string(),
                Status::Searching => "searching".to_string(),
                Status::Done { .. } => "done".to_string(),
                Status::Error(e) => format!("error: {e}"),
            },
            "summary": self.summary().0,
            "results": self.total_matches(),
            "fileCount": self.files.len(),
            "files": self.files.iter().map(|f| json!({
                "path": f.path.display(),
                "matches": f.matches.iter().map(|m| json!({"line": m.line_number, "text": m.line_text, "ranges": m.ranges.len()})).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "selected": self.selected.as_ref().map(|(p, m)| json!({"path": p.display(), "match": m.map(|x| x.0), "range": m.map(|x| x.1)})),
            "scroll": self.scroll,
            "rows": self.rows.len(),
            "replacing": self.replace_busy,
        })
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, focused: bool) {
        self.focused = focused;
        if self.rows_dirty {
            self.rebuild_rows();
        }
        self.hits.clear();
        let m = wb.m;
        let th = wb.theme.clone();
        // The explorer's row geometry.
        let row_h = m.row_h;
        self.row_h = row_h;
        let st = view_kit::input_style(&th, &m);
        for f in [Field::Query, Field::Replace, Field::Include, Field::Exclude] {
            self.input_mut(f).style = st;
        }
        let pad = m.px(8.0);
        let ih = m.px(24.0);
        let gap = m.px(4.0);
        let mut y = rect.y + m.px(4.0);
        // ---- header: summary + actions
        let hdr = Rect::new(rect.x, y, rect.w, row_h);
        let mut x = hdr.right() - pad;
        for (hit, draw) in [
            (Hit::Details, 0u8),
            (Hit::Refresh, 1),
            (Hit::Clear, 2),
            (Hit::Collapse, 3),
        ] {
            let b = Rect::new(x - m.px(22.0), hdr.y, m.px(22.0), m.px(22.0));
            let hv = self.hover == Some(hit);
            let active = hit == Hit::Details && self.details_open;
            if active {
                scene.fill_rounded(b, m.px(4.0), th.input_option_active_bg);
            }
            view_kit::icon_button(scene, &th, b, hv, |sc, r, c| match draw {
                0 => icons::draw(sc, Icon::Ellipsis, r.inset(-r.w * 0.1), c),
                1 => icons::draw(sc, Icon::Refresh, r, c),
                2 => view_kit::draw_glyph(sc, Glyph::ClearAll, r, c),
                _ => icons::draw(sc, Icon::Collapse, r, c),
            });
            self.hits.push((b, hit));
            x -= m.px(24.0);
        }
        let (sum, is_err) = self.summary();
        if !sum.is_empty() {
            let col = if is_err { th.error_fg } else { th.desc_fg };
            let l = cx.text().shape(&sum, FontId::UI, m.ui_small, col);
            scene.push_clip(Rect::new(hdr.x, hdr.y, (x - hdr.x).max(0.0), hdr.h));
            scene.draw_text_line(&l, Point::new(hdr.x + pad + m.px(4.0), hdr.y), hdr.h);
            scene.pop_clip();
        }
        y += row_h + gap;
        // ---- query row
        let chev = Rect::new(rect.x + m.px(2.0), y, m.px(18.0), ih);
        icons::draw(
            scene,
            if self.replace_open { Icon::ChevronDown } else { Icon::ChevronRight },
            Rect::new(chev.x, chev.y + (ih - m.px(16.0)) * 0.5, m.px(16.0), m.px(16.0)),
            th.icon_fg,
        );
        self.hits.push((chev, Hit::ToggleReplace));
        let ix = rect.x + m.px(20.0);
        let right = rect.right() - pad;
        let tw = m.px(22.0) * 3.0 + m.px(4.0);
        let q_r = Rect::new(ix, y, (right - ix - tw).max(m.px(40.0)), ih);
        self.query.paint(scene, cx, q_r);
        let tr = Rect::new(q_r.right(), y, right - q_r.right(), ih);
        scene.fill_rect(tr, th.input_bg);
        scene.fill_rect(Rect::new(tr.x, tr.y, tr.w, 1.0), th.input_border);
        scene.fill_rect(Rect::new(tr.x, tr.bottom() - 1.0, tr.w, 1.0), th.input_border);
        scene.fill_rect(Rect::new(tr.right() - 1.0, tr.y, 1.0, tr.h), th.input_border);
        let q_focus = self.query.is_focused();
        let tsz = m.px(20.0);
        for (i, (label, active, hit)) in [("Aa", self.case, Hit::Case), ("ab", self.word, Hit::Word), (".*", self.regex, Hit::Regex)].into_iter().enumerate() {
            let b = Rect::new(tr.x + m.px(2.0) + i as f32 * m.px(22.0), y + (ih - tsz) * 0.5, tsz, tsz);
            view_kit::paint_toggle(scene, cx, &th, &m, b, label, active, self.hover == Some(hit));
            self.hits.push((b, hit));
        }
        let _ = q_focus;
        y += ih + gap;
        // ---- replace row
        if self.replace_open {
            let r_r = Rect::new(ix, y, (right - ix - m.px(26.0)).max(m.px(40.0)), ih);
            self.replace.paint(scene, cx, r_r);
            let b = Rect::new(r_r.right() + m.px(3.0), y + (ih - tsz) * 0.5, tsz, tsz);
            view_kit::icon_button(scene, &th, b, self.hover == Some(Hit::ReplaceAll), |sc, r, c| icons::draw(sc, Icon::ReplaceAll, r.inset(-r.w * 0.1), c));
            self.hits.push((b, Hit::ReplaceAll));
            y += ih + gap;
        }
        // ---- details
        if self.details_open {
            for (label, f) in [("files to include", Field::Include), ("files to exclude", Field::Exclude)] {
                let l = cx.text().shape(label, FontId::UI, m.ui_small, th.desc_fg);
                scene.draw_text_line(&l, Point::new(ix, y), m.px(16.0));
                y += m.px(16.0);
                let r = Rect::new(ix, y, (right - ix).max(m.px(40.0)), ih);
                self.input_mut(f).paint(scene, cx, r);
                y += ih + gap;
            }
        }
        // ---- results list
        let body = Rect::new(rect.x, y + gap, rect.w, (rect.bottom() - y - gap).max(0.0));
        self.list_rect = body;
        let n = self.rows.len();
        let content_h = n as f32 * row_h;
        self.scroll = self.scroll.clamp(0.0, (content_h - body.h).max(0.0));
        let range = visible_range(self.scroll, body.h, row_h, n, 1);
        let show_repl = self.replace_open && !self.replace.text().is_empty();
        if show_repl && self.regex {
            let sig = (self.replace.text().to_string(), self.regex, self.query.text().to_string());
            if self.preview_sig != sig {
                self.preview_sig = sig;
                self.preview_cache.clear();
            }
            let _ = self.finder(); // keep the compiled query current (once per frame)
        }
        let sel_row = self.selected_row();
        scene.push_clip(body);
        let base_x = body.x + m.px(8.0);
        let twistie = m.px(16.0);
        let results_focused = focused && self.focused_field().is_none();
        let mut labels: Vec<(Rect, std::sync::Arc<ferrum_gfx::ShapedLine>, Point)> = Vec::new();
        for vi in range {
            let Some(rw) = self.rows.get(vi).copied() else { continue };
            let yy = body.y + vi as f32 * row_h - self.scroll;
            let rr = Rect::new(body.x, yy, body.w - m.px(10.0), row_h);
            let hl = Rect::new(body.x + m.px(8.0), yy, (body.w - m.px(16.0)).max(0.0), row_h);
            let hovered = matches!(self.hover, Some(Hit::Row(i)) | Some(Hit::RowAction(i, _)) if i == vi);
            let selected = sel_row == Some(vi);
            if selected {
                scene.fill_rounded(hl, m.px(6.0), if results_focused { th.list_active_bg } else { th.list_inactive_bg });
                if results_focused {
                    scene.border(hl, 1.0, m.px(6.0), th.list_focus_outline);
                }
            } else if hovered {
                scene.fill_rounded(hl, m.px(6.0), th.list_hover_bg);
            }
            self.hits.push((rr, Hit::Row(vi)));
            let fg = if selected && results_focused { th.list_active_fg } else { th.sidebar_fg };
            let btn = m.px(20.0);
            let by = yy + (row_h - btn) * 0.5;
            let acts: Vec<RAct> = match rw.mi {
                None => {
                    if self.replace_open {
                        vec![RAct::ReplaceFile, RAct::Dismiss]
                    } else {
                        vec![RAct::Dismiss]
                    }
                }
                Some(_) => {
                    if self.replace_open {
                        vec![RAct::ReplaceOne, RAct::Dismiss]
                    } else {
                        vec![RAct::Dismiss]
                    }
                }
            };
            let show_acts = hovered || selected;
            let mut act_left = rr.right() - m.px(6.0);
            if show_acts {
                let mut xr = rr.right() - m.px(6.0);
                for a in acts.iter().rev() {
                    let b = Rect::new(xr - btn, by, btn, btn);
                    let hv = self.hover == Some(Hit::RowAction(vi, *a));
                    view_kit::icon_button(scene, &th, b, hv, |sc, r, c| match a {
                        RAct::ReplaceOne => icons::draw(sc, Icon::ReplaceOne, r.inset(-r.w * 0.1), c),
                        RAct::ReplaceFile => icons::draw(sc, Icon::ReplaceAll, r.inset(-r.w * 0.1), c),
                        RAct::Dismiss => icons::draw(sc, Icon::Close, r, c),
                    });
                    self.hits.push((b, Hit::RowAction(vi, *a)));
                    xr -= btn + m.px(2.0);
                }
                act_left = xr;
            }
            let f = &self.files[rw.fi];
            match rw.mi {
                None => {
                    let isz = m.px(16.0);
                    icons::draw(
                        scene,
                        if f.collapsed { Icon::ChevronRight } else { Icon::ChevronDown },
                        Rect::new(base_x, yy + (row_h - isz) * 0.5, isz, isz),
                        th.icon_fg,
                    );
                    let name = cx.text().shape(&f.name, FontId::UI, m.ui, fg);
                    // The file-type mark before the name.
                    let mx = base_x + twistie + m.px(4.0);
                    let s6 = m.px(6.0);
                    let g = crate::filemark::group(&f.name, None);
                    scene.fill_rounded(Rect::new(mx.round(), (yy + (row_h - s6) * 0.5).round(), s6, s6), m.px(2.0), th.file_marks[g.index()]);
                    let lx = mx + s6 + m.px(8.0);
                    let clip = Rect::new(lx, yy, (act_left - lx - m.px(4.0)).max(0.0), row_h);
                    let nw = name.width();
                    labels.push((clip, name, Point::new(lx, yy)));
                    if !f.dir.is_empty() {
                        let d = cx.text().shape(&f.dir, FontId::UI, m.ui_small, th.desc_fg);
                        labels.push((clip, d, Point::new(lx + nw + m.px(6.0), yy)));
                    }
                    if !show_acts {
                        let cnt: usize = f.matches.iter().map(|x| x.ranges.len().max(1)).sum();
                        view_kit::paint_badge(scene, cx, &th, &m, rr.right() - m.px(8.0), yy + row_h * 0.5, cnt);
                    }
                }
                Some(mi) => {
                    let Some(lm) = f.matches.get(mi) else { continue };
                    let gx = (base_x + twistie * 0.5).round();
                    scene.fill_rect(Rect::new(gx, yy, 1.0, row_h), th.tree_indent_guide.fade(0.5));
                    let lx = base_x + twistie + m.px(8.0);
                    let lead = lm.line_text.len() - lm.line_text.trim_start().len();
                    let text = &lm.line_text[lead..];
                    let mut shown = String::new();
                    let mut runs: Vec<(std::ops::Range<usize>, TextStyle)> = Vec::new();
                    let mut hl: Vec<(std::ops::Range<usize>, Color)> = Vec::new();
                    let mut pos = 0usize;
                    let base = TextStyle::color(fg);
                    // this row's match only (VS Code: one row per match)
                    for (ri, rg) in lm.ranges.iter().enumerate().skip(rw.ri).take(1) {
                        let (a, b) = (rg.start.saturating_sub(lead).min(text.len()), rg.end.saturating_sub(lead).min(text.len()));
                        if a < pos || b < a {
                            continue;
                        }
                        let (Some(pre), Some(mid)) = (text.get(pos..a), text.get(a..b)) else { continue };
                        let s0 = shown.len();
                        shown.push_str(pre);
                        runs.push((s0..shown.len(), base));
                        let m0 = shown.len();
                        shown.push_str(mid);
                        let mrange = m0..shown.len();
                        if show_repl {
                            let mut del = base;
                            del.strikethrough = true;
                            runs.push((mrange.clone(), del));
                            hl.push((mrange, th.git_deleted.with_alpha(0.3)));
                            let r0 = shown.len();
                            if self.regex {
                                // Expanded once per match (captures), not once per frame.
                                let rep = self.preview_cache.entry((rw.fi, mi, ri)).or_insert_with(|| {
                                    let fnd = self.finder_cache.as_ref().and_then(|c| c.4.as_ref());
                                    let buf = Buffer::from_str(&lm.line_text);
                                    let r = self.replace.text().to_string();
                                    fnd.and_then(|f| f.expand_replacement(&buf, rg.clone(), &r)).unwrap_or(r)
                                });
                                shown.push_str(rep);
                            } else {
                                shown.push_str(self.replace.text());
                            }
                            runs.push((r0..shown.len(), base));
                            hl.push((r0..shown.len(), th.git_added.with_alpha(0.3)));
                        } else {
                            runs.push((mrange.clone(), base));
                            hl.push((mrange, hex(th.find_match_highlight)));
                        }
                        pos = b;
                    }
                    let s0 = shown.len();
                    let mut end = text.len().min(pos + 400);
                    while end > pos && !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    shown.push_str(text.get(pos..end).unwrap_or(""));
                    runs.push((s0..shown.len(), base));
                    let line = cx.text().shape_line(&shown, FontId::UI, m.ui, &runs);
                    let clip = Rect::new(lx, yy, (act_left - lx - m.px(4.0)).max(0.0), row_h);
                    scene.push_clip(clip);
                    let hh = row_h - m.px(6.0);
                    for (r, c) in &hl {
                        let (xa, xb) = (line.x_for_index(r.start), line.x_for_index(r.end));
                        scene.fill_rect(Rect::new(lx + xa, yy + (row_h - hh) * 0.5, (xb - xa).max(2.0), hh), *c);
                    }
                    scene.pop_clip();
                    labels.push((clip, line, Point::new(lx, yy)));
                }
            }
        }
        for (clip, l, p) in &labels {
            scene.push_clip(*clip);
            scene.draw_text_line(l, *p, row_h);
            scene.pop_clip();
        }
        scene.pop_clip();
        let track = Rect::new(body.right() - m.px(10.0), body.y, m.px(10.0), body.h);
        let sm = ScrollMetrics { viewport: body.h, content: content_h, offset: self.scroll };
        let style = crate::editor::paint_style(&th);
        self.scrollbar.paint(scene, track, sm, &style);
        if self.scroll > 0.5 && th.scrollbar_shadow.a > 0.0 {
            scene.push_clip(body);
            scene.shadow(Rect::new(body.x - 10.0, body.y - 6.0, body.w + 20.0, 6.0), 6.0, th.scrollbar_shadow);
            scene.pop_clip();
        }
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        // ---- keyboard for a focused input
        if let Some(f) = self.focused_field() {
            match ev {
                Event::KeyDown { key, mods, .. } => {
                    let order = self.visible_fields();
                    let idx = order.iter().position(|x| *x == f).unwrap_or(0);
                    match key {
                        Key::Tab => {
                            let n = order.len();
                            let next = if mods.shift { (idx + n - 1) % n } else { (idx + 1) % n };
                            self.focus_field(Some(order[next]));
                            cx.request_redraw();
                            return true;
                        }
                        Key::Down if !mods.has_command_mods() => {
                            if self.rows_dirty {
                                self.rebuild_rows();
                            }
                            if !self.rows.is_empty() {
                                self.focus_field(None);
                                if self.selected.is_none() {
                                    self.select_row(0);
                                }
                                cx.request_redraw();
                                return true;
                            }
                            if f == Field::Query && self.replace_open {
                                self.focus_field(Some(Field::Replace));
                                cx.request_redraw();
                                return true;
                            }
                        }
                        Key::Up if f != Field::Query && !mods.has_command_mods() => {
                            self.focus_field(Some(order[idx.saturating_sub(1)]));
                            cx.request_redraw();
                            return true;
                        }
                        Key::Escape => {
                            wb.focus_editor(cx);
                            return true;
                        }
                        Key::Enter if mods.cmd() && mods.alt && f == Field::Replace => {
                            self.confirm_replace_all(wb);
                            return true;
                        }
                        _ => {}
                    }
                }
                Event::TextInput(_) | Event::ImePreedit { .. } => {}
                _ => {}
            }
            if matches!(ev, Event::KeyDown { .. } | Event::TextInput(_) | Event::ImePreedit { .. }) {
                let r = self.input_mut(f).event(ev, cx);
                if r.submitted {
                    self.start(wb);
                    cx.request_redraw();
                } else if r.changed {
                    if f == Field::Replace {
                        // Replace text only changes the preview.
                        cx.request_redraw();
                    } else {
                        self.schedule(wb, cx);
                    }
                }
                return r.handled || r.changed || r.submitted;
            }
        }
        // ---- keyboard for the result list
        if self.results_focus && self.focused_field().is_none()
            && let Event::KeyDown { key, mods, .. } = ev
        {
            if self.rows_dirty {
                self.rebuild_rows();
            }
            let page = ((self.list_rect.h / self.row_h) as i64).max(1);
            let cur = self.selected_row();
            match key {
                Key::Down => self.move_selection(1),
                Key::Up => {
                    if cur == Some(0) || cur.is_none() {
                        self.focus_field(Some(Field::Query));
                    } else {
                        self.move_selection(-1);
                    }
                }
                Key::PageDown => self.move_selection(page),
                Key::PageUp => self.move_selection(-page),
                Key::Home => self.select_row(0),
                Key::End => self.select_row(self.rows.len().saturating_sub(1)),
                Key::Left => {
                    if let Some(c) = cur
                        && let Some(r) = self.rows.get(c).copied()
                    {
                        if r.mi.is_some() {
                            self.select_row(self.file_row_start[r.fi]);
                        } else if !self.files[r.fi].collapsed {
                            self.toggle_file(r.fi);
                        }
                    }
                }
                Key::Right => {
                    if let Some(c) = cur
                        && let Some(r) = self.rows.get(c).copied()
                        && r.mi.is_none()
                    {
                        if self.files[r.fi].collapsed {
                            self.toggle_file(r.fi);
                        } else {
                            self.move_selection(1);
                        }
                    }
                }
                Key::Enter => {
                    match cur.and_then(|c| self.rows.get(c).copied()) {
                        Some(r) if r.mi.is_none() => self.toggle_file(r.fi),
                        Some(_) => self.open_selected(wb, cx, true, false),
                        None => {}
                    }
                }
                Key::Delete | Key::Backspace => {
                    if let Some(c) = cur {
                        self.dismiss(c);
                    }
                }
                Key::Tab => self.focus_field(Some(Field::Query)),
                Key::Escape => wb.focus_editor(cx),
                _ => {
                    let _ = mods;
                    return false;
                }
            }
            cx.request_redraw();
            return true;
        }
        // ---- mouse
        let m = wb.m;
        let track = Rect::new(self.list_rect.right() - m.px(10.0), self.list_rect.y, m.px(10.0), self.list_rect.h);
        let sm = ScrollMetrics { viewport: self.list_rect.h, content: self.rows.len() as f32 * self.row_h, offset: self.scroll };
        let style = crate::editor::paint_style(&wb.theme);
        match ev {
            Event::MouseMove { pos, .. } => {
                for f in self.visible_fields() {
                    self.input_mut(f).event(ev, cx);
                }
                if let Some(off) = self.scrollbar.mouse_move(*pos, track, sm, &style) {
                    self.scroll = off;
                    cx.request_redraw();
                    return true;
                }
                let h = self.hit_at(*pos);
                if h != self.hover {
                    self.hover = h;
                    cx.request_redraw();
                }
                false
            }
            Event::MouseLeave => {
                self.hover = None;
                cx.request_redraw();
                false
            }
            Event::MouseUp { .. } => {
                for f in self.visible_fields() {
                    self.input_mut(f).event(ev, cx);
                }
                if self.scrollbar.mouse_up() {
                    cx.request_redraw();
                    return true;
                }
                false
            }
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                let max = (self.rows.len() as f32 * self.row_h - self.list_rect.h).max(0.0);
                self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                cx.request_redraw();
                true
            }
            Event::MouseDown { button, pos, click_count, .. } => {
                if let Some(off) = self.scrollbar.mouse_down(*pos, track, sm, &style) {
                    self.scroll = off;
                    cx.request_redraw();
                    return true;
                }
                // Inputs take clicks inside them (and unfocus on clicks elsewhere).
                let mut in_input = false;
                for f in self.visible_fields() {
                    let r = self.input_mut(f).event(ev, cx);
                    in_input |= r.handled;
                }
                if in_input {
                    self.results_focus = false;
                    return true;
                }
                if *button != MouseButton::Left {
                    return false;
                }
                let hit = self.hit_at(*pos);
                match hit {
                    Some(Hit::ToggleReplace) => self.replace_open = !self.replace_open,
                    Some(Hit::Details) => self.details_open = !self.details_open,
                    Some(Hit::Case) => {
                        self.case = !self.case;
                        self.start(wb);
                    }
                    Some(Hit::Word) => {
                        self.word = !self.word;
                        self.start(wb);
                    }
                    Some(Hit::Regex) => {
                        self.regex = !self.regex;
                        self.start(wb);
                    }
                    Some(Hit::ReplaceAll) => self.confirm_replace_all(wb),
                    Some(Hit::Refresh) => self.start(wb),
                    Some(Hit::Clear) => self.clear_all(),
                    Some(Hit::Collapse) => self.collapse_all(),
                    Some(Hit::RowAction(row, a)) => self.act(wb, cx, row, a),
                    Some(Hit::Row(row)) => {
                        self.focus_field(None);
                        self.select_row(row);
                        if let Some(r) = self.rows.get(row).copied() {
                            if r.mi.is_none() {
                                self.toggle_file(r.fi);
                            } else {
                                let dbl = *click_count >= 2;
                                self.open_selected(wb, cx, !dbl, dbl);
                            }
                        }
                    }
                    None => {
                        self.focus_field(None);
                        return false;
                    }
                }
                cx.request_redraw();
                true
            }
            _ => false,
        }
    }
}

impl SearchView {
    fn hit_at(&self, pos: Point) -> Option<Hit> {
        self.hits
            .iter()
            .rev()
            .find(|(r, h)| r.contains(*pos_ref(&pos)) && (!matches!(h, Hit::Row(_) | Hit::RowAction(..)) || self.list_rect.contains(pos)))
            .map(|(_, h)| *h)
    }
}

fn pos_ref(p: &Point) -> &Point {
    p
}
