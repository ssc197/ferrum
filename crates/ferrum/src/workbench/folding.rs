//! Folding in the workbench: each document's fold ranges (from its language server, else
//! indentation + region markers computed on a worker thread), the fold commands, the
//! gutter chevrons' clicks, and fold persistence per file (`state.json`, keyed by path and
//! the text's identity).
//!
//! Energy: ranges are computed only when something needs them — expanded chevrons on
//! screen (the pointer over the gutter with `showFoldingControls: mouseover`, or
//! `always`), or a fold command — never while idle. Between computations they are shifted
//! through edits. The worker thread is started on first use and blocks on its channel.

use super::Workbench;
use crate::docs::DocId;
use crate::editor::fold::{self, FoldKind, FoldRange};
use crossbeam_channel::{Receiver, Sender};
use ferrum_gfx::Cx;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Indentation,
    Lsp,
}

/// Fold ranges of one document.
#[derive(Clone, Debug)]
pub struct DocRanges {
    pub ranges: Arc<Vec<FoldRange>>,
    /// Buffer version they were computed for.
    pub version: u64,
    /// Shifted through edits since (approximate until recomputed).
    pub stale: bool,
    pub source: Source,
    /// A computation for this buffer version is under way.
    pub requested: Option<u64>,
    /// More than `editor.foldingMaximumRegions`: only the outermost are kept.
    pub limited: bool,
    /// The language server failed to answer for this buffer version (not asked again).
    pub lsp_failed: Option<u64>,
}

struct Job {
    doc: DocId,
    version: u64,
    rope: ferrum_text::Rope,
    tab: u32,
    language: &'static str,
    max: usize,
}

struct Done {
    doc: DocId,
    version: u64,
    ranges: Vec<FoldRange>,
    limited: bool,
}

struct Worker {
    tx: Sender<Job>,
    rx: Receiver<Done>,
}

#[derive(Default)]
pub struct Folding {
    pub docs: HashMap<DocId, DocRanges>,
    worker: Option<Worker>,
    /// Indentation computations run (dump-state, energy tests).
    pub computed: u64,
}

impl Folding {
    /// End the worker thread (Agent Mode: no editor; a later request starts it again).
    pub fn stop_worker(&mut self) {
        self.worker = None;
    }
}

fn spawn_worker(waker: super::Waker) -> Worker {
    let (tx, jobs) = crossbeam_channel::unbounded::<Job>();
    let (done, rx) = crossbeam_channel::unbounded::<Done>();
    std::thread::Builder::new()
        .name("ferrum-folding".into())
        .spawn(move || {
            while let Ok(mut job) = jobs.recv() {
                // Only the newest job of each document matters.
                while let Ok(next) = jobs.try_recv() {
                    if next.doc == job.doc {
                        job = next;
                    } else {
                        let r = compute(&job);
                        if done.send(r).is_err() {
                            return;
                        }
                        waker();
                        job = next;
                    }
                }
                let r = compute(&job);
                if done.send(r).is_err() {
                    return;
                }
                waker();
            }
        })
        .ok();
    Worker { tx, rx }
}

fn compute(j: &Job) -> Done {
    let (ranges, limited) = fold::indent_ranges_rope(&j.rope, j.tab, fold::offside(j.language), fold::markers_for(j.language), j.max);
    Done { doc: j.doc, version: j.version, ranges, limited }
}

impl Workbench {
    /// Fold ranges of `doc` when folding applies to it (`editor.folding`, not virtual).
    pub fn fold_ranges(&self, doc: DocId) -> Option<&[FoldRange]> {
        if !self.editor.folding {
            return None;
        }
        self.folding.docs.get(&doc).map(|r| r.ranges.as_slice())
    }

    /// Ask for fresh ranges of `doc` if they are missing or stale (async).
    pub fn want_fold_ranges(&mut self, doc: DocId) {
        if !self.editor.folding {
            return;
        }
        let Some(d) = self.docs.get(doc) else { return };
        if !d.is_ready() || d.is_virtual() {
            return;
        }
        let version = d.buffer.version();
        let failed = self.folding.docs.get(&doc).is_some_and(|r| r.lsp_failed == Some(version));
        let lsp = !failed && !self.editor.folding_indentation && crate::lsp::has_cap(self, doc, |c| c.folding_range_provider.is_some());
        if let Some(r) = self.folding.docs.get(&doc)
            // Fresh, unless they are indentation ranges standing in for the server's.
            && ((!r.stale && r.version == version && (r.source == Source::Lsp || !lsp)) || r.requested == Some(version))
        {
            return;
        }
        if lsp && crate::lsp::folding::request(self, doc, version) {
            self.folding.docs.entry(doc).or_insert_with(|| empty(version, Source::Lsp)).requested = Some(version);
            return;
        }
        let d = self.docs.get(doc).expect("checked above");
        let job = Job { doc, version, rope: d.buffer.rope().clone(), tab: d.buffer.tab_width, language: d.language.id, max: self.editor.folding_max_regions };
        let waker = self.waker.clone();
        let w = self.folding.worker.get_or_insert_with(|| spawn_worker(waker));
        if w.tx.send(job).is_ok() {
            self.folding.docs.entry(doc).or_insert_with(|| empty(version, Source::Indentation)).requested = Some(version);
        }
    }

    /// Ranges for `doc` now (a fold command): fresh ones when the text did not change since
    /// they were computed, else computed here (indentation; the language server's are
    /// asked for too and replace them when they arrive).
    pub fn fold_ranges_now(&mut self, doc: DocId) -> Arc<Vec<FoldRange>> {
        let Some(d) = self.docs.get(doc) else { return Arc::default() };
        let version = d.buffer.version();
        if let Some(r) = self.folding.docs.get(&doc)
            && r.version == version
            && !r.stale
            && (!r.ranges.is_empty() || r.requested.is_none())
        {
            return r.ranges.clone();
        }
        let lsp_known = self.folding.docs.get(&doc).is_some_and(|r| r.source == Source::Lsp && !r.ranges.is_empty());
        if lsp_known {
            // The server's ranges, shifted through the edits since; fresh ones are asked for.
            let r = self.folding.docs[&doc].ranges.clone();
            self.want_fold_ranges(doc);
            return r;
        }
        let job = Job { doc, version, rope: d.buffer.rope().clone(), tab: d.buffer.tab_width, language: d.language.id, max: self.editor.folding_max_regions };
        let r = compute(&job);
        self.folding.computed += 1;
        self.set_fold_ranges(doc, version, r.ranges, r.limited, Source::Indentation);
        self.want_fold_ranges(doc);
        self.folding.docs.get(&doc).map(|r| r.ranges.clone()).unwrap_or_default()
    }

    /// New ranges for `doc` at buffer `version` (ignored when the text changed since: they
    /// are asked for again by whoever needs them).
    pub fn set_fold_ranges(&mut self, doc: DocId, version: u64, ranges: Vec<FoldRange>, limited: bool, source: Source) {
        let Some(d) = self.docs.get(doc) else { return };
        let e = self.folding.docs.entry(doc).or_insert_with(|| empty(version, source));
        if e.requested.is_some_and(|v| v <= version) {
            e.requested = None;
        }
        if d.buffer.version() != version {
            return;
        }
        // The language server wins over indentation for the same text.
        if source == Source::Indentation && e.source == Source::Lsp && e.version == version && !e.stale && !e.ranges.is_empty() {
            return;
        }
        let lsp_failed = e.lsp_failed;
        *e = DocRanges { ranges: Arc::new(ranges), version, stale: false, source, requested: None, limited, lsp_failed };
        let ranges = e.ranges.clone();
        let buf = &d.buffer;
        for g in &mut self.groups {
            for tv in g.tabs.iter_mut().filter_map(|t| t.view_mut()) {
                if tv.doc == doc && tv.folds.match_ranges(&ranges) {
                    tv.folds_changed(buf);
                }
            }
        }
    }

    /// The language server could not give ranges: use indentation.
    pub fn fold_lsp_failed(&mut self, doc: DocId) {
        let version = self.docs.get(doc).map(|d| d.buffer.version());
        if let Some(e) = self.folding.docs.get_mut(&doc) {
            e.requested = None;
            e.source = Source::Indentation;
            e.stale = true;
            e.lsp_failed = version;
        }
        let saved = self.editor.folding_indentation;
        self.editor.folding_indentation = true;
        self.want_fold_ranges(doc);
        self.editor.folding_indentation = saved;
    }

    /// Edits of `doc`: shift its ranges (until recomputed).
    pub fn fold_ranges_edited(&mut self, doc: DocId, edits: &[ferrum_text::TextEdit]) {
        if let Some(e) = self.folding.docs.get_mut(&doc) {
            let mut v = (*e.ranges).clone();
            fold::shift_ranges(&mut v, edits);
            e.ranges = Arc::new(v);
            e.stale = true;
        }
    }

    /// Poll the worker (UI wake). Returns true when something visible changed.
    pub fn poll_folding(&mut self) -> bool {
        let Some(w) = &self.folding.worker else { return false };
        let done: Vec<Done> = w.rx.try_iter().collect();
        let any = !done.is_empty();
        for d in done {
            self.folding.computed += 1;
            self.set_fold_ranges(d.doc, d.version, d.ranges, d.limited, Source::Indentation);
        }
        any
    }

    /// A document closed: forget its ranges.
    pub fn fold_doc_closed(&mut self, doc: DocId) {
        self.folding.docs.remove(&doc);
    }

    /// Run a fold command on the active view.
    pub fn fold_command(&mut self, cmd: FoldCmd, cx: &mut Cx) {
        let Some(doc) = self.active_doc_id() else { return };
        if !self.editor.folding || self.docs.get(doc).is_none_or(|d| d.is_virtual() || !d.is_ready()) {
            return;
        }
        let ranges = self.fold_ranges_now(doc);
        let m = self.m;
        self.with_active(|v, d, _| {
            let buf = &d.buffer;
            let lines: Vec<u32> = v.sels.iter().map(|s| buf.row_of(s.head)).collect();
            let levels = fold::levels(&ranges);
            let mut changed = false;
            match cmd {
                FoldCmd::Fold => {
                    for &l in &lines {
                        if let Some(r) = fold::innermost(&ranges, l, |r| !v.folds.is_collapsed(r.start)) {
                            v.folds.collapse(&r);
                            changed = true;
                        }
                    }
                }
                FoldCmd::Unfold => {
                    for &l in &lines {
                        // The collapsed region at the caret's line (its header or inside).
                        let hit = v.folds.collapsed.iter().filter(|f| f.0 <= l && l <= f.1).max_by_key(|f| f.0).copied();
                        if let Some(f) = hit {
                            changed |= v.folds.expand(f.0);
                        }
                    }
                }
                FoldCmd::Toggle => {
                    for &l in &lines {
                        if let Some(f) = v.folds.collapsed.iter().find(|f| f.0 == l).copied() {
                            changed |= v.folds.expand(f.0);
                        } else if let Some(r) = fold::innermost(&ranges, l, |_| true) {
                            if v.folds.is_collapsed(r.start) {
                                changed |= v.folds.expand(r.start);
                            } else {
                                v.folds.collapse(&r);
                                changed = true;
                            }
                        }
                    }
                }
                FoldCmd::FoldRecursive | FoldCmd::UnfoldRecursive => {
                    for &l in &lines {
                        let Some(outer) = fold::innermost(&ranges, l, |_| true) else { continue };
                        for r in ranges.iter().filter(|r| r.start >= outer.start && r.end <= outer.end) {
                            if cmd == FoldCmd::FoldRecursive {
                                v.folds.collapse(r);
                            } else {
                                v.folds.expand(r.start);
                            }
                            changed = true;
                        }
                    }
                }
                FoldCmd::FoldAll => {
                    for r in ranges.iter() {
                        v.folds.collapse(r);
                    }
                    changed = true;
                }
                FoldCmd::UnfoldAll => {
                    changed = !v.folds.is_empty();
                    v.folds.collapsed.clear();
                }
                FoldCmd::FoldLevel(n) => {
                    // VS Code: fold every region of level n, except those holding a caret.
                    for (r, lv) in ranges.iter().zip(&levels) {
                        if *lv == n && !lines.iter().any(|&l| r.start <= l && l <= r.end) {
                            v.folds.collapse(r);
                            changed = true;
                        }
                    }
                }
                FoldCmd::FoldRegions | FoldCmd::UnfoldRegions => {
                    for r in ranges.iter().filter(|r| r.kind == FoldKind::Region) {
                        if cmd == FoldCmd::FoldRegions {
                            v.folds.collapse(r);
                        } else {
                            v.folds.expand(r.start);
                        }
                        changed = true;
                    }
                }
                FoldCmd::FoldComments => {
                    for r in ranges.iter().filter(|r| r.kind == FoldKind::Comment) {
                        v.folds.collapse(r);
                        changed = true;
                    }
                }
            }
            if changed {
                v.folds_changed(buf);
                v.carets_out_of_folds(buf);
                v.reveal(d, &m, false);
            }
        });
        cx.request_redraw();
    }

    /// A click in the gutter's folding lane or on a folded line's `⋯`. Returns true when
    /// it was one.
    pub fn fold_click(&mut self, gi: usize, pos: ferrum_gfx::Point) -> bool {
        let (doc, marker, in_lane, line, collapsed) = {
            let Some(view) = self.groups.get(gi).and_then(|g| g.active_view()) else { return false };
            let Some(d) = self.docs.get(view.doc) else { return false };
            let marker = view.fold_markers.iter().find(|(r, _)| r.contains(pos)).map(|m| m.1);
            let in_lane = self.editor.folding && view.geo.fold_lane.contains(pos) && !d.is_virtual() && d.is_ready();
            let line = view.line_at_y(d, pos.y, &self.m);
            (view.doc, marker, in_lane, line, view.folds.is_collapsed(line))
        };
        if let Some(header) = marker {
            let Some(v) = self.groups.get_mut(gi).and_then(|g| g.active_view_mut()) else { return false };
            let Some(d) = self.docs.get(doc) else { return false };
            if v.folds.expand(header) {
                v.folds_changed(&d.buffer);
            }
            return true;
        }
        if !in_lane {
            return false;
        }
        let range = if collapsed {
            None
        } else {
            let ranges = self.fold_ranges_now(doc);
            let i = ranges.partition_point(|r| r.start < line);
            ranges.get(i).filter(|r| r.start == line).copied()
        };
        if !collapsed && range.is_none() {
            return false;
        }
        let Some(v) = self.groups.get_mut(gi).and_then(|g| g.active_view_mut()) else { return false };
        let Some(d) = self.docs.get(doc) else { return false };
        if collapsed {
            v.folds.expand(line);
        } else if let Some(r) = range {
            v.folds.collapse(&r);
        }
        v.folds_changed(&d.buffer);
        v.carets_out_of_folds(&d.buffer);
        true
    }

    /// Remember the folds of the open file views in `state.json` (path + text identity).
    pub fn save_folds(&mut self) {
        let mut out: Vec<(String, Option<ferrum_workspace::state::FoldMemo>)> = Vec::new();
        for g in &self.groups {
            for tv in g.tabs.iter().filter_map(|t| t.view()) {
                if let Some(m) = self.fold_memo(tv) {
                    out.push(m);
                }
            }
        }
        for (k, m) in out {
            self.store.state.set_folds(&k, m);
        }
    }

    /// A view closes: remember its folds.
    pub fn remember_view_folds(&mut self, view: &crate::editor::EditorView) {
        if let Some((k, m)) = self.fold_memo(view) {
            self.store.state.set_folds(&k, m);
        }
    }

    fn fold_memo(&self, view: &crate::editor::EditorView) -> Option<(String, Option<ferrum_workspace::state::FoldMemo>)> {
        let d = self.docs.get(view.doc)?;
        if !d.is_ready() || d.is_virtual() {
            return None;
        }
        let key = d.host_path().map(|p| p.display())?;
        if view.folds.is_empty() {
            return Some((key, None));
        }
        let ident = text_ident(d)?;
        Some((key, Some(ferrum_workspace::state::FoldMemo { text: ident, folds: view.folds.collapsed.clone(), used: 0 })))
    }

    /// The document of `view` became ready: restore the folds remembered for its file when
    /// its text is the one they were made for.
    pub fn restore_folds(&mut self, doc: DocId) {
        let Some(d) = self.docs.get(doc) else { return };
        if !self.editor.folding || d.is_virtual() {
            return;
        }
        let Some(key) = d.host_path().map(|p| p.display()) else { return };
        let Some(memo) = self.store.state.folds.get(&key).cloned() else { return };
        if text_ident(d).as_deref() != Some(memo.text.as_str()) {
            return;
        }
        let lines = d.buffer.len_lines() as u32;
        let mut any = false;
        for g in &mut self.groups {
            for tv in g.tabs.iter_mut().filter_map(|t| t.view_mut()) {
                if tv.doc == doc && tv.folds.is_empty() {
                    tv.folds.collapsed = memo.folds.iter().copied().filter(|f| f.1 < lines && f.0 < f.1).collect();
                    tv.folds.collapsed.sort_unstable();
                    tv.folds_changed(&d.buffer);
                    any = true;
                }
            }
        }
        if any {
            self.want_fold_ranges(doc);
        }
    }

    pub fn folding_dump(&self) -> Value {
        let active = self.active_doc_id().and_then(|id| self.folding.docs.get(&id));
        json!({
            "ranges": active.map(|r| r.ranges.iter().map(|x| json!([x.start + 1, x.end + 1, format!("{:?}", x.kind)])).collect::<Vec<_>>()),
            "source": active.map(|r| format!("{:?}", r.source)),
            "stale": active.map(|r| r.stale),
            "limited": active.map(|r| r.limited),
            "computed": self.folding.computed,
            "worker": self.folding.worker.is_some(),
        })
    }
}

/// Identity of a document's text for fold persistence: the confirmed disk text when the
/// document is clean (computed when it was loaded), else hashed now (bounded size).
fn text_ident(d: &crate::docs::Document) -> Option<String> {
    let id = if !d.is_dirty() && d.disk_text.is_some() {
        d.disk_text?
    } else if d.buffer.len_bytes() <= crate::docs::LARGE_FILE_BYTES {
        crate::docs::TextIdent::of(d.buffer.rope())
    } else {
        return None;
    };
    Some(format!("{}:{:032x}", id.len, id.hash))
}

fn empty(version: u64, source: Source) -> DocRanges {
    DocRanges { ranges: Arc::default(), version, stale: true, source, requested: None, limited: false, lsp_failed: None }
}

/// The fold commands (VS Code ids in `commands::editor_cmds`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FoldCmd {
    Fold,
    Unfold,
    Toggle,
    FoldRecursive,
    UnfoldRecursive,
    FoldAll,
    UnfoldAll,
    FoldLevel(u32),
    FoldRegions,
    UnfoldRegions,
    FoldComments,
}
