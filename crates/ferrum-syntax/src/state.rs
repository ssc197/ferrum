//! Per-document incremental syntax state: parsing, injections and visible-range highlights.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::iter::Once;
use std::ops::{ControlFlow, Range};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tree_sitter::{
    InputEdit, Node, ParseOptions, ParseState, Parser, Point, QueryCursor, StreamingIterator,
    TextProvider, Tree,
};

use crate::grammar::GrammarGroup;
use crate::language::{Language, LanguageRegistry};
use crate::scope::ScopeId;

const GROUP_BITS: [GrammarGroup; 4] = [
    GrammarGroup::Web,
    GrammarGroup::Systems,
    GrammarGroup::Scripting,
    GrammarGroup::Data,
];

fn group_bit(g: GrammarGroup) -> u8 {
    1 << GROUP_BITS.iter().position(|x| *x == g).unwrap_or(0)
}

thread_local! {
    /// While a `parse` discovers injections on this thread: the groups of the blocks whose
    /// language had no grammar (bits of `GROUP_BITS`).
    static MISSED_FENCES: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
}

/// A text edit, in the same shape as tree-sitter's `InputEdit`. Points are
/// `(row, byte_col)`. Multiple edits must be given in application order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_point: (u32, u32),
    pub old_end_point: (u32, u32),
    pub new_end_point: (u32, u32),
}

impl Edit {
    fn to_input(self) -> InputEdit {
        let p = |(r, c): (u32, u32)| Point::new(r as usize, c as usize);
        InputEdit {
            start_byte: self.start_byte,
            old_end_byte: self.old_end_byte,
            new_end_byte: self.new_end_byte,
            start_position: p(self.start_point),
            old_end_position: p(self.old_end_point),
            new_end_position: p(self.new_end_point),
        }
    }
}

/// A highlighted byte range. Spans returned by [`SyntaxState::highlights`] are sorted and
/// never overlap; gaps mean "no scope" (default foreground).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub range: Range<usize>,
    pub scope: ScopeId,
}

/// Outcome of [`SyntaxState::parse`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseStatus {
    /// The tree is up to date.
    Complete,
    /// Timed out or cancelled. The previous (edited) tree is kept; call `parse` again
    /// (with no new edits) to resume where the parser stopped.
    Interrupted,
    /// The language has no grammar (plain text); there is nothing to parse.
    NoGrammar,
}

const MAX_INJECTION_DEPTH: u8 = 3;
const MAX_CACHED_LAYER_TREES: usize = 256;
/// Languages whose layer trees must not be reused across edits.
const NO_TREE_REUSE: &[&str] = &["markdown_inline"];

struct Layer {
    lang: &'static Language,
    ranges: Vec<tree_sitter::Range>,
    span: Range<usize>,
    /// Union of the nodes the injection match was made from (content and language), used
    /// to tell whether the host change can have affected this layer at all.
    host: Range<usize>,
    depth: u8,
    tree: Option<Tree>,
    parsed: bool,
    children_found: bool,
    /// Nested injections (depth + 1), discovered when this layer is parsed.
    children: Vec<Layer>,
}

#[derive(Default)]
struct Inner {
    parsers: HashMap<&'static str, Parser>,
    layers: Vec<Layer>,
}

/// Incremental syntax tree and highlighter for one document.
pub struct SyntaxState {
    lang: &'static Language,
    parser: Option<Parser>,
    tree: Option<Tree>,
    timeout: Option<Duration>,
    cancel: Arc<AtomicBool>,
    /// Tree before the last reparse (edited to match), for lazy `changed_ranges`.
    prev_tree: Option<Tree>,
    edit_ranges: Vec<Range<usize>>,
    /// Edits already applied to `tree` but not yet absorbed by a completed parse
    /// (they survive an interrupted parse so nothing is lost on resume).
    pending_edits: Vec<Edit>,
    changed: OnceLock<Vec<Range<usize>>>,
    inner: Mutex<Inner>,
    /// The grammar groups of the injected blocks (a Markdown fence, an HTML script) whose
    /// language had no grammar when the host was parsed (bits of `GROUP_BITS`).
    missed_fences: u8,
}

struct Prov<'a, 't>(&'a mut dyn FnMut(usize) -> &'t [u8]);

fn read_range<'t>(f: &mut dyn FnMut(usize) -> &'t [u8], r: Range<usize>) -> Vec<u8> {
    let mut out = Vec::with_capacity(r.end.saturating_sub(r.start));
    let mut pos = r.start;
    while pos < r.end {
        let c = f(pos);
        if c.is_empty() {
            break;
        }
        let n = c.len().min(r.end - pos);
        out.extend_from_slice(&c[..n]);
        pos += n;
    }
    out
}

impl<'a, 't> TextProvider<Vec<u8>> for Prov<'a, 't> {
    type I = Once<Vec<u8>>;
    fn text(&mut self, node: Node) -> Self::I {
        std::iter::once(read_range(self.0, node.start_byte()..node.end_byte()))
    }
}

fn make_parser(lang: &'static Language) -> Option<Parser> {
    let g = lang.grammar()?;
    let mut p = Parser::new();
    p.set_language(&g.ts).ok()?;
    Some(p)
}

fn run_parse<'t>(
    parser: &mut Parser,
    text: &mut dyn FnMut(usize) -> &'t [u8],
    old: Option<&Tree>,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) -> Option<Tree> {
    let mut cb = |b: usize, _p: Point| -> &'t [u8] { text(b) };
    let mut progress = |_s: &ParseState| {
        if cancel.load(Ordering::Relaxed) || deadline.is_some_and(|d| Instant::now() >= d) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    parser.parse_with_options(
        &mut cb,
        old,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    )
}

impl SyntaxState {
    /// New state for `lang`. Nothing is parsed until [`parse`](Self::parse).
    pub fn new(lang: &'static Language) -> Self {
        SyntaxState {
            lang,
            parser: None,
            tree: None,
            timeout: Some(Duration::from_secs(2)),
            cancel: Arc::new(AtomicBool::new(false)),
            prev_tree: None,
            edit_ranges: Vec::new(),
            pending_edits: Vec::new(),
            changed: OnceLock::new(),
            inner: Mutex::new(Inner::default()),
            missed_fences: 0,
        }
    }

    pub fn language(&self) -> &'static Language {
        self.lang
    }

    /// Switch language; drops the tree (call `parse` afterwards).
    pub fn set_language(&mut self, lang: &'static Language) {
        self.lang = lang;
        self.parser = None;
        self.tree = None;
        self.prev_tree = None;
        self.edit_ranges.clear();
        self.pending_edits.clear();
        self.changed = OnceLock::new();
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = Inner::default();
        self.missed_fences = 0;
    }

    /// Did the last parse find an injected block (a Markdown fence, an HTML script) of `group`
    /// whose language had no grammar? An incremental parse looks again only where the text
    /// changed, so an answer of an earlier parse is kept until the next full one.
    pub fn missed_injection(&self, group: GrammarGroup) -> bool {
        self.missed_fences & group_bit(group) != 0
    }

    /// [`missed_injection`](Self::missed_injection) for every group.
    pub fn missed_injections(&self) -> Vec<GrammarGroup> {
        GROUP_BITS
            .into_iter()
            .filter(|g| self.missed_injection(*g))
            .collect()
    }

    /// Per-`parse` time budget (default 2 s). `None` disables the timeout.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) {
        self.timeout = timeout;
    }

    /// Shared flag; store `true` from any thread to abort the parse in flight. It is
    /// cleared at the start of every `parse` call.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn has_tree(&self) -> bool {
        self.tree.is_some()
    }

    /// Byte ranges (new-text coordinates, sorted, merged) whose syntax or text changed in
    /// the last successful `parse`: tree-sitter's changed ranges plus the edits themselves.
    /// After the first parse this is the whole document. Computed lazily on first call
    /// (the tree diff is not free on huge flat files).
    pub fn changed_ranges(&self) -> &[Range<usize>] {
        self.changed.get_or_init(|| match self.tree.as_ref() {
            Some(new) => compute_changed(self.prev_tree.as_ref(), new, &self.edit_ranges),
            None => Vec::new(),
        })
    }

    /// Whether the root tree contains syntax errors.
    pub fn has_errors(&self) -> bool {
        self.tree
            .as_ref()
            .is_some_and(|t| t.root_node().has_error())
    }

    /// The named nodes containing byte `at`, innermost first: (kind, byte range). Used to
    /// find what a Ctrl+click landed on (an import specifier, a definition's name).
    pub fn nodes_at(&self, at: usize) -> Vec<(String, Range<usize>)> {
        let Some(t) = self.tree.as_ref() else { return Vec::new() };
        let mut n = t.root_node().named_descendant_for_byte_range(at, at);
        let mut out = Vec::new();
        while let Some(x) = n {
            out.push((x.kind().to_string(), x.byte_range()));
            n = x.parent();
        }
        out
    }

    /// Every named node of one of `kinds` whose `name` field (or, without one, first
    /// named child) is an identifier spelled `name`: definition sites. (node kind, name
    /// byte range), in document order, at most `limit`.
    pub fn definitions_named(&self, text: &str, name: &str, kinds: &[&str], limit: usize) -> Vec<(String, Range<usize>)> {
        let Some(t) = self.tree.as_ref() else { return Vec::new() };
        let mut out = Vec::new();
        let mut cur = t.root_node().walk();
        let mut stack = vec![t.root_node()];
        while let Some(node) = stack.pop() {
            if out.len() >= limit {
                break;
            }
            if kinds.contains(&node.kind()) {
                let nm = node.child_by_field_name("name").or_else(|| node.named_child(0));
                if let Some(nm) = nm
                    && text.get(nm.byte_range()) == Some(name)
                {
                    out.push((node.kind().to_string(), nm.byte_range()));
                }
            }
            let kids: Vec<_> = node.named_children(&mut cur).collect();
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    /// S-expression of the root tree (debugging / tests).
    pub fn sexp(&self) -> Option<String> {
        self.tree.as_ref().map(|t| t.root_node().to_sexp())
    }

    /// Parse (or incrementally reparse) the document. `edits` are the changes since the
    /// previous call, in application order; pass `&[]` for the first parse. `text(offset)`
    /// must return the text chunk starting at that byte offset (empty at end of text).
    pub fn parse<'t>(
        &mut self,
        text: &mut dyn FnMut(usize) -> &'t [u8],
        edits: &[Edit],
    ) -> ParseStatus {
        let Some(grammar) = self.lang.grammar() else {
            return ParseStatus::NoGrammar;
        };
        let _ = grammar;
        if self.parser.is_none() {
            self.parser = make_parser(self.lang);
        }
        let Some(parser) = self.parser.as_mut() else {
            return ParseStatus::NoGrammar;
        };
        self.cancel.store(false, Ordering::Relaxed);

        if !edits.is_empty() {
            if let Some(t) = self.tree.as_mut() {
                for e in edits {
                    t.edit(&e.to_input());
                }
                // Remember them until a parse completes: an interrupted parse must not
                // lose them (changed ranges, injection layers), and they must not be
                // applied to the tree a second time on resume.
                self.pending_edits.extend_from_slice(edits);
            }
            // An interrupted parse cannot be resumed after the text changed.
            parser.reset();
        }
        let edited_old = self.tree.clone();
        let deadline = self.timeout.map(|d| Instant::now() + d);
        let new = run_parse(parser, text, self.tree.as_ref(), deadline, &self.cancel);
        let Some(new) = new else {
            return ParseStatus::Interrupted;
        };

        // Remember what is needed to compute changed ranges lazily.
        let pending = std::mem::take(&mut self.pending_edits);
        let mut edit_ranges: Vec<Range<usize>> = Vec::new();
        for e in &pending {
            let delta = e.new_end_byte as isize - e.old_end_byte as isize;
            for r in edit_ranges.iter_mut() {
                let adj = |p: usize| -> usize {
                    if p >= e.old_end_byte {
                        (p as isize + delta).max(0) as usize
                    } else if p > e.start_byte {
                        e.new_end_byte
                    } else {
                        p
                    }
                };
                *r = adj(r.start)..adj(r.end);
            }
            edit_ranges.push(e.start_byte..e.new_end_byte);
        }
        self.edit_ranges = edit_ranges;
        self.prev_tree = edited_old;
        self.changed = OnceLock::new();
        self.tree = Some(new);

        // Injection layers: descriptors only; their trees parse lazily on highlight.
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let has_injections = self
            .lang
            .grammar()
            .is_some_and(|g| g.injections.as_ref().is_some_and(|i| i.content.is_some()));
        if let Some(tree) = self.tree.as_ref() {
            if !has_injections {
                inner.layers.clear();
                self.missed_fences = 0;
            } else if self.prev_tree.is_none() {
                MISSED_FENCES.with(|m| m.set(Some(0)));
                inner.layers = discover(tree, self.lang, 1, text, None);
                self.missed_fences = MISSED_FENCES.with(|m| m.take()).unwrap_or(0);
            } else if !pending.is_empty() {
                MISSED_FENCES.with(|m| m.set(Some(self.missed_fences)));
                // Rediscover only where the host tree changed; keep (and edit) the rest.
                let changed = compute_changed(self.prev_tree.as_ref(), tree, &self.edit_ranges);
                let old = std::mem::take(&mut inner.layers);
                inner.layers = update_layers(
                    old,
                    tree,
                    self.lang,
                    text,
                    &changed,
                    &pending,
                    &self.edit_ranges,
                );
                self.missed_fences = MISSED_FENCES.with(|m| m.take()).unwrap_or(0);
                let _ = self.changed.set(changed);
            }
        }
        ParseStatus::Complete
    }

    /// Convenience for tests and small buffers: parse from a `&str`.
    pub fn parse_str(&mut self, text: &str, edits: &[Edit]) -> ParseStatus {
        let bytes = text.as_bytes();
        let mut cb = |b: usize| -> &[u8] { if b >= bytes.len() { &[] } else { &bytes[b..] } };
        self.parse(&mut cb, edits)
    }

    /// Sorted, non-overlapping highlight spans for `range` (clipped to it). Overlapping
    /// captures resolve by depth (injections over host), then nesting (inner over outer),
    /// then pattern order (later pattern wins).
    pub fn highlights<'t>(
        &self,
        range: Range<usize>,
        text: &mut dyn FnMut(usize) -> &'t [u8],
    ) -> Vec<HighlightSpan> {
        let (Some(tree), Some(grammar)) = (self.tree.as_ref(), self.lang.grammar()) else {
            return Vec::new();
        };
        if range.start >= range.end {
            return Vec::new();
        }
        let mut cursor = QueryCursor::new();
        let mut cands: Vec<Cand> = Vec::new();
        collect(
            tree,
            grammar,
            range.clone(),
            0,
            text,
            &mut cursor,
            &mut cands,
        );

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = self.timeout.map(|d| Instant::now() + d);
        {
            let Inner { parsers, layers } = &mut *inner;
            highlight_layers(
                layers,
                parsers,
                &range,
                text,
                deadline,
                &self.cancel,
                &mut cursor,
                &mut cands,
            );
            // Bound memory: drop trees of off-screen layers once too many are cached.
            if count_trees(layers) > MAX_CACHED_LAYER_TREES {
                drop_offscreen(layers, &range);
            }
        }
        drop(inner);
        sanitize(flatten(cands), &range, text)
    }

    /// Convenience: highlights over a `&str`.
    pub fn highlights_str(&self, range: Range<usize>, text: &str) -> Vec<HighlightSpan> {
        let bytes = text.as_bytes();
        let mut cb = |b: usize| -> &[u8] { if b >= bytes.len() { &[] } else { &bytes[b..] } };
        self.highlights(range, &mut cb)
    }
}

fn merge_ranges(mut v: Vec<Range<usize>>) -> Vec<Range<usize>> {
    v.sort_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range<usize>> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

struct Cand {
    start: usize,
    end: usize,
    pattern: u32,
    depth: u8,
    /// `None` erases lower-priority scopes (`@none`).
    scope: Option<ScopeId>,
}

fn collect<'t>(
    tree: &Tree,
    grammar: &crate::grammar::Grammar,
    range: Range<usize>,
    depth: u8,
    text: &mut dyn FnMut(usize) -> &'t [u8],
    cursor: &mut QueryCursor,
    out: &mut Vec<Cand>,
) {
    let Some(query) = grammar.highlights.as_ref() else {
        return;
    };
    cursor.set_byte_range(range.clone());
    let mut caps = cursor.captures(query, tree.root_node(), Prov(text));
    while let Some((m, ci)) = caps.next() {
        let cap = m.captures()[*ci];
        let idx = cap.index as usize;
        let scope = grammar.capture_scopes.get(idx).copied().flatten();
        let is_none = grammar.none_capture.get(idx).copied().unwrap_or(false);
        if scope.is_none() && !is_none {
            continue;
        }
        let start = cap.node.start_byte().max(range.start);
        let end = cap.node.end_byte().min(range.end);
        if start >= end {
            continue;
        }
        out.push(Cand {
            start,
            end,
            pattern: m.pattern_index as u32,
            depth,
            scope,
        });
    }
}

/// Resolve overlapping candidates into sorted, non-overlapping, merged spans.
fn flatten(mut cands: Vec<Cand>) -> Vec<HighlightSpan> {
    if cands.is_empty() {
        return Vec::new();
    }
    // Paint order: later in this order paints over earlier.
    cands.sort_by_key(|c| (c.depth, c.start, Reverse(c.end), c.pattern));
    let n = cands.len();
    let mut by_start: Vec<usize> = (0..n).collect();
    by_start.sort_by_key(|&i| cands[i].start);
    let mut points: Vec<usize> = Vec::with_capacity(n * 2);
    for c in &cands {
        points.push(c.start);
        points.push(c.end);
    }
    points.sort_unstable();
    points.dedup();

    let mut heap: BinaryHeap<(usize, usize)> = BinaryHeap::new(); // (rank, end)
    let mut next = 0;
    let mut out: Vec<HighlightSpan> = Vec::new();
    for w in points.windows(2) {
        let (p, q) = (w[0], w[1]);
        while next < n && cands[by_start[next]].start <= p {
            let i = by_start[next];
            heap.push((i, cands[i].end));
            next += 1;
        }
        while let Some(&(_, end)) = heap.peek() {
            if end <= p {
                heap.pop();
            } else {
                break;
            }
        }
        let Some(&(rank, _)) = heap.peek() else {
            continue;
        };
        let Some(scope) = cands[rank].scope else {
            continue;
        };
        match out.last_mut() {
            Some(last) if last.range.end == p && last.scope == scope => last.range.end = q,
            _ => out.push(HighlightSpan { range: p..q, scope }),
        }
    }
    out
}

/// Gap-aware ranges for an injection content node.
fn node_ranges(node: Node, include_children: bool) -> Vec<tree_sitter::Range> {
    let whole = tree_sitter::Range {
        start_byte: node.start_byte(),
        end_byte: node.end_byte(),
        start_point: node.start_position(),
        end_point: node.end_position(),
    };
    if include_children || node.child_count() == 0 {
        return vec![whole];
    }
    let mut out = Vec::new();
    let mut cur_b = node.start_byte();
    let mut cur_p = node.start_position();
    let mut cursor = node.walk();
    for ch in node.children(&mut cursor) {
        // Anonymous and zero-width children (the markdown grammar emits both inside
        // `code_fence_content`) are not real sub-structure; do not split around them.
        if !ch.is_named() || ch.start_byte() == ch.end_byte() {
            continue;
        }
        if ch.start_byte() > cur_b {
            out.push(tree_sitter::Range {
                start_byte: cur_b,
                end_byte: ch.start_byte(),
                start_point: cur_p,
                end_point: ch.start_position(),
            });
        }
        cur_b = ch.end_byte();
        cur_p = ch.end_position();
    }
    if node.end_byte() > cur_b {
        out.push(tree_sitter::Range {
            start_byte: cur_b,
            end_byte: node.end_byte(),
            start_point: cur_p,
            end_point: node.end_position(),
        });
    }
    out
}

fn tpoint(p: (u32, u32)) -> Point {
    Point::new(p.0 as usize, p.1 as usize)
}

/// Map a position through one edit. `is_end` selects whether the position closes a range
/// (an insertion exactly at the end then extends it).
fn map_pos(byte: usize, pt: Point, e: &Edit, is_end: bool) -> (usize, Point) {
    let (old_end, new_end) = (tpoint(e.old_end_point), tpoint(e.new_end_point));
    let shifted = || {
        let np = if pt.row == old_end.row {
            Point::new(
                new_end.row,
                (new_end.column + pt.column).saturating_sub(old_end.column),
            )
        } else {
            Point::new(
                (pt.row + new_end.row).saturating_sub(old_end.row),
                pt.column,
            )
        };
        (byte - e.old_end_byte + e.new_end_byte, np)
    };
    if is_end {
        if byte >= e.old_end_byte {
            shifted()
        } else if byte > e.start_byte {
            (e.new_end_byte, new_end)
        } else {
            (byte, pt)
        }
    } else if byte <= e.start_byte {
        (byte, pt)
    } else if byte >= e.old_end_byte {
        shifted()
    } else {
        (e.start_byte, tpoint(e.start_point))
    }
}

fn map_ranges(ranges: &[tree_sitter::Range], edits: &[Edit]) -> Vec<tree_sitter::Range> {
    let mut v = ranges.to_vec();
    for e in edits {
        for r in v.iter_mut() {
            let (sb, sp) = map_pos(r.start_byte, r.start_point, e, false);
            let (eb, ep) = map_pos(r.end_byte, r.end_point, e, true);
            *r = tree_sitter::Range {
                start_byte: sb,
                end_byte: eb,
                start_point: sp,
                end_point: ep,
            };
        }
        v.retain(|r| r.start_byte < r.end_byte);
    }
    v
}

fn map_bytes(r: &Range<usize>, edits: &[Edit]) -> Range<usize> {
    let (mut s, mut e) = (r.start, r.end);
    let z = Point::new(0, 0);
    for ed in edits {
        s = map_pos(s, z, ed, false).0;
        e = map_pos(e, z, ed, true).0;
    }
    s..e.max(s)
}

fn span_of(ranges: &[tree_sitter::Range]) -> Range<usize> {
    match (ranges.first(), ranges.last()) {
        (Some(a), Some(b)) => a.start_byte..b.end_byte,
        _ => 0..0,
    }
}

/// Apply `edits` to a layer that stays valid: shift its ranges and edit its tree (and
/// those of its nested layers) so positions line up with the new text.
fn shift_layer(l: &mut Layer, edits: &[Edit]) {
    l.ranges = map_ranges(&l.ranges, edits);
    l.span = span_of(&l.ranges);
    l.host = map_bytes(&l.host, edits);
    if let Some(t) = l.tree.as_mut() {
        for e in edits {
            t.edit(&e.to_input());
        }
    }
    for c in l.children.iter_mut() {
        shift_layer(c, edits);
    }
}

/// Whether `r` touches any of the sorted, merged `set`.
fn touches(set: &[Range<usize>], r: &Range<usize>) -> bool {
    let i = set.partition_point(|c| c.end < r.start);
    set.get(i).is_some_and(|c| c.start <= r.end)
}

fn same_ranges(a: &[tree_sitter::Range], b: &[tree_sitter::Range]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.start_byte == y.start_byte
                && x.end_byte == y.end_byte
                && x.start_point == y.start_point
                && x.end_point == y.end_point
        })
}

/// Incrementally refresh top-level injection layers after a host reparse: rediscover only
/// inside `changed`, carry over (editing their trees) layers whose host node survives,
/// drop layers whose host node vanished and keep untouched layers as they are.
fn update_layers<'t>(
    old: Vec<Layer>,
    tree: &Tree,
    lang: &'static Language,
    text: &mut dyn FnMut(usize) -> &'t [u8],
    changed: &[Range<usize>],
    edits: &[Edit],
    edit_ranges: &[Range<usize>],
) -> Vec<Layer> {
    let edit_set = merge_ranges(edit_ranges.to_vec());
    // Old layers, mapped into new-text coordinates (trees are edited lazily below).
    let mut olds: Vec<(Layer, Vec<tree_sitter::Range>, Range<usize>)> = old
        .into_iter()
        .map(|l| {
            let m = map_ranges(&l.ranges, edits);
            // A layer whose content collapsed is gone; its host span still matters below.
            let sp = if m.is_empty() {
                map_bytes(&l.host, edits)
            } else {
                span_of(&m)
            };
            (l, m, sp)
        })
        .collect();
    olds.sort_by_key(|o| o.2.start);
    let mut claimed = vec![false; olds.len()];

    // Rediscover where the host changed and where an affected old layer used to be (its
    // host node may have shrunk or moved without the changed ranges reaching it).
    let mut windows: Vec<Range<usize>> = changed.to_vec();
    windows.extend(edit_set.iter().cloned());
    for o in &olds {
        let h = map_bytes(&o.0.host, edits);
        if [&o.2, &h]
            .iter()
            .any(|r| touches(changed, r) || touches(&edit_set, r))
        {
            windows.push(o.2.clone());
            windows.push(h);
        }
    }
    let windows = merge_ranges(windows);
    let found = discover(tree, lang, 1, text, Some(&windows));
    let mut out: Vec<Layer> = Vec::with_capacity(olds.len() + found.len());
    let mut reuse: Vec<(usize, Layer)> = Vec::new();
    for d in found {
        let from = olds.partition_point(|o| o.2.end <= d.span.start);
        let mut pick: Option<usize> = None;
        for (i, o) in olds.iter().enumerate().skip(from) {
            if o.2.start > d.span.end {
                break;
            }
            if claimed[i] || !std::ptr::eq(o.0.lang, d.lang) || o.0.depth != d.depth {
                continue;
            }
            let exact = same_ranges(&o.1, &d.ranges);
            if exact || o.2.start < d.span.end && o.2.end > d.span.start {
                pick = Some(i);
                if exact {
                    break;
                }
            }
        }
        match pick {
            Some(i) => {
                claimed[i] = true;
                reuse.push((i, d));
            }
            None => out.push(d),
        }
    }
    let mut reuse_map: HashMap<usize, Layer> = reuse.into_iter().collect();
    for (i, (mut l, mapped, span)) in olds.into_iter().enumerate() {
        if let Some(d) = reuse_map.remove(&i) {
            let clean = same_ranges(&mapped, &d.ranges) && !touches(&edit_set, &span);
            if clean {
                shift_layer(&mut l, edits);
                out.push(l);
            } else {
                // Same host node, new content: reparse incrementally from the old tree.
                let mut tree = l.tree.take();
                if let Some(t) = tree.as_mut() {
                    for e in edits {
                        t.edit(&e.to_input());
                    }
                }
                // The inline-markdown scanner keeps state that incremental reuse does not
                // track, so those layers always reparse from scratch (they are small).
                let tree = tree.filter(|_| !NO_TREE_REUSE.contains(&l.lang.id));
                out.push(Layer {
                    tree,
                    parsed: false,
                    children_found: false,
                    children: Vec::new(),
                    ..d
                });
            }
        } else if [&span, &map_bytes(&l.host, edits)]
            .iter()
            .any(|r| touches(changed, r) || touches(&edit_set, r))
        {
            // Host node disappeared.
        } else {
            shift_layer(&mut l, edits);
            out.push(l);
        }
    }
    out.sort_by_key(|l| l.span.start);
    out.dedup_by(|b, a| {
        std::ptr::eq(a.lang, b.lang) && a.depth == b.depth && same_ranges(&a.ranges, &b.ranges)
    });
    out
}

/// Injection match: content node, language node, fixed language, include-children, host span.
type Pending<'a> = (
    Node<'a>,
    Option<Node<'a>>,
    Option<String>,
    bool,
    Range<usize>,
);

fn discover<'t>(
    tree: &Tree,
    lang: &'static Language,
    depth: u8,
    text: &mut dyn FnMut(usize) -> &'t [u8],
    within: Option<&[Range<usize>]>,
) -> Vec<Layer> {
    let mut layers = Vec::new();
    if depth > MAX_INJECTION_DEPTH {
        return layers;
    }
    let Some(inj) = lang.grammar().and_then(|g| g.injections.as_ref()) else {
        return layers;
    };
    let Some(content_idx) = inj.content else {
        return layers;
    };
    let registry = LanguageRegistry::builtin();
    let mut cursor = QueryCursor::new();
    // Collected first: reading language text needs the callback the cursor borrows.
    let mut pending: Vec<Pending> = Vec::new();
    let mut seen: std::collections::HashSet<(usize, usize)> = std::collections::HashSet::new();
    let windows: Vec<Option<&Range<usize>>> = match within {
        None => vec![None],
        Some(r) => r.iter().map(Some).collect(),
    };
    for w in windows {
        if let Some(w) = w {
            cursor.set_byte_range(w.start..w.end.max(w.start + 1));
        }
        let mut matches = cursor.matches(&inj.query, tree.root_node(), Prov(text));
        while let Some(m) = matches.next() {
            let mut content = None;
            let mut lang_node = None;
            for c in m.captures() {
                if c.index == content_idx {
                    content = Some(c.node);
                } else if Some(c.index) == inj.language {
                    lang_node = Some(c.node);
                }
            }
            let mut fixed = None;
            let mut include_children = false;
            let mut host: Option<Range<usize>> = None;
            for n in [content, lang_node].into_iter().flatten() {
                let r = n.start_byte()..n.end_byte();
                host = Some(match host {
                    Some(h) => h.start.min(r.start)..h.end.max(r.end),
                    None => r,
                });
            }
            for p in inj.query.property_settings(m.pattern_index) {
                match &*p.key {
                    "injection.language" => fixed = p.value.as_ref().map(|v| v.to_string()),
                    "injection.include-children" => include_children = true,
                    _ => {}
                }
            }
            if let Some(content) = content
                && seen.insert((content.id(), m.pattern_index))
            {
                pending.push((
                    content,
                    lang_node,
                    fixed,
                    include_children,
                    host.unwrap_or_default(),
                ));
            }
        }
    }
    for (content, lang_node, fixed, include_children, host) in pending {
        let name = match (fixed, lang_node) {
            (Some(f), _) => f,
            (None, Some(n)) => {
                String::from_utf8_lossy(&read_range(text, n.start_byte()..n.end_byte()))
                    .into_owned()
            }
            _ => continue,
        };
        // Info strings may carry attributes ("rust,ignore", "{.python}").
        let key: String = name
            .trim_matches(|c: char| c == '{' || c == '}' || c == '.')
            .split(|c: char| c == ',' || c.is_whitespace() || c == '{')
            .next()
            .unwrap_or("")
            .to_owned();
        let Some(target) = registry.by_alias(&key) else {
            continue;
        };
        if !target.has_grammar() {
            continue;
        }
        if target.grammar().is_none() {
            if let Some(g) = target.group() {
                MISSED_FENCES.with(|m| {
                    if let Some(bits) = m.get() {
                        m.set(Some(bits | group_bit(g)));
                    }
                });
            }
            continue;
        }
        let ranges = node_ranges(content, include_children);
        if ranges.is_empty() {
            continue;
        }
        let span = ranges[0].start_byte..ranges[ranges.len() - 1].end_byte;
        layers.push(Layer {
            lang: target,
            ranges,
            span,
            host,
            depth,
            tree: None,
            parsed: false,
            children_found: false,
            children: Vec::new(),
        });
    }
    layers.sort_by_key(|l| l.span.start);
    layers
}

#[allow(clippy::too_many_arguments)]
fn highlight_layers<'t>(
    layers: &mut [Layer],
    parsers: &mut HashMap<&'static str, Parser>,
    range: &Range<usize>,
    text: &mut dyn FnMut(usize) -> &'t [u8],
    deadline: Option<Instant>,
    cancel: &AtomicBool,
    cursor: &mut QueryCursor,
    cands: &mut Vec<Cand>,
) {
    for l in layers.iter_mut() {
        if !(l.span.start < range.end && l.span.end > range.start) {
            continue;
        }
        ensure_layer(l, parsers, text, deadline, cancel);
        if l.parsed
            && let (Some(t), Some(g)) = (l.tree.as_ref(), l.lang.grammar())
        {
            let r = range.start.max(l.span.start)..range.end.min(l.span.end);
            collect(t, g, r, l.depth, text, cursor, cands);
        }
        highlight_layers(
            &mut l.children,
            parsers,
            range,
            text,
            deadline,
            cancel,
            cursor,
            cands,
        );
    }
}

fn count_trees(layers: &[Layer]) -> usize {
    layers
        .iter()
        .map(|l| usize::from(l.tree.is_some()) + count_trees(&l.children))
        .sum()
}

fn drop_offscreen(layers: &mut [Layer], range: &Range<usize>) {
    for l in layers.iter_mut() {
        if l.tree.is_some() && !(l.span.start < range.end && l.span.end > range.start) {
            l.tree = None;
            l.parsed = false;
        }
        drop_offscreen(&mut l.children, range);
    }
}

fn ensure_layer<'t>(
    l: &mut Layer,
    parsers: &mut HashMap<&'static str, Parser>,
    text: &mut dyn FnMut(usize) -> &'t [u8],
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) {
    if l.parsed {
        return;
    }
    let lang = l.lang;
    let parser = match parsers.get_mut(lang.id) {
        Some(p) => Some(p),
        None => make_parser(lang).map(|p| parsers.entry(lang.id).or_insert(p)),
    };
    let Some(p) = parser else {
        l.tree = None;
        l.parsed = true;
        return;
    };
    p.reset();
    if p.set_included_ranges(&l.ranges).is_err() {
        l.tree = None;
        l.parsed = true;
        return;
    }
    // Reuses the previous (edited) tree when there is one.
    let Some(tree) = run_parse(p, text, l.tree.as_ref(), deadline, cancel) else {
        // Interrupted: keep the old tree for the next attempt.
        return;
    };
    if !l.children_found {
        l.children = discover(&tree, lang, l.depth + 1, text, None);
        l.children_found = true;
    }
    l.tree = Some(tree);
    l.parsed = true;
}

fn compute_changed(
    prev: Option<&Tree>,
    new: &Tree,
    edit_ranges: &[Range<usize>],
) -> Vec<Range<usize>> {
    let Some(old) = prev else {
        return vec![Range {
            start: 0,
            end: new.root_node().end_byte(),
        }];
    };
    let mut v: Vec<Range<usize>> = old
        .changed_ranges(new)
        .map(|r| r.start_byte..r.end_byte)
        .collect();
    v.extend(edit_ranges.iter().cloned());
    merge_ranges(v)
}

/// Make spans safe against a text that no longer matches the tree: clip to `range` and to
/// the text length, snap to char boundaries and drop what becomes empty. Sorted and
/// non-overlapping input stays so.
fn sanitize<'t>(
    spans: Vec<HighlightSpan>,
    range: &Range<usize>,
    text: &mut dyn FnMut(usize) -> &'t [u8],
) -> Vec<HighlightSpan> {
    if spans.is_empty() {
        return spans;
    }
    // Text length, probed only if the text ends before the requested range does.
    let mut limit = usize::MAX;
    if text(range.end - 1).is_empty() {
        let (mut lo, mut hi) = (0usize, range.end - 1);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if text(mid).is_empty() {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        limit = lo;
    }
    let mut boundary = |pos: usize| -> bool {
        pos == 0 || pos >= limit || text(pos).first().is_none_or(|b| (b & 0xC0) != 0x80)
    };
    let mut out = Vec::with_capacity(spans.len());
    for s in spans {
        let mut start = s.range.start.max(range.start);
        let mut end = s.range.end.min(range.end).min(limit);
        while start < end && !boundary(start) {
            start += 1;
        }
        while end > start && !boundary(end) {
            end -= 1;
        }
        if start < end {
            out.push(HighlightSpan {
                range: start..end,
                scope: s.scope,
            });
        }
    }
    out
}
