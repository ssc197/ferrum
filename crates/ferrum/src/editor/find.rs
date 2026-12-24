//! Find / replace widget (per editor view): incremental search, match count,
//! case / whole word / regex toggles, replace one / all.

use crate::docs::{Document, LARGE_FILE_BYTES};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::ui::{HitMap, TextInput, TextInputStyle};
use ferrum_gfx::{Cx, FontId, Point, Rect, RectStyle, Scene};
use ferrum_text::{Finder, SearchOptions, SelectionSet};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindFocus {
    None,
    Find,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindHit {
    ToggleReplace,
    Case,
    Word,
    Regex,
    Prev,
    Next,
    Close,
    ReplaceOne,
    ReplaceAll,
    FindInput,
    ReplaceInput,
    Body,
}

/// Matches are capped to keep huge documents responsive (memory stays bounded: beyond the
/// cap a background search of a huge document only counts).
const MAX_MATCHES: usize = 20_000;

/// A document above [`LARGE_FILE_BYTES`] is searched on a worker thread, in chunks of this
/// many bytes (cut at line starts), never on the UI thread.
const CHUNK: usize = 4 << 20;
/// Extra bytes searched past a chunk's end so a match spanning the cut is found once.
const OVERLAP: usize = 64 << 10;

/// The window's waker (set once by the workbench): a background search wakes it for each
/// chunk it finished.
static WAKER: std::sync::OnceLock<crate::workbench::Waker> = std::sync::OnceLock::new();

impl FindHit {
    /// VS Code's tooltip title of a find widget button and the command whose key it names
    /// (`None`: not a button). Exhaustive: a new hit must say whether it is an icon-only
    /// button. The key is the keymap's (`Workbench::find_tip`), so a rebind shows.
    pub fn tip(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            FindHit::ToggleReplace => ("Toggle Replace", "editor.action.toggleFindReplace"),
            FindHit::Case => ("Match Case", "toggleFindCaseSensitive"),
            FindHit::Word => ("Match Whole Word", "toggleFindWholeWord"),
            FindHit::Regex => ("Use Regular Expression", "toggleFindRegex"),
            FindHit::Prev => ("Previous Match", "editor.action.previousMatchFindAction"),
            FindHit::Next => ("Next Match", "editor.action.nextMatchFindAction"),
            FindHit::Close => ("Close", "closeFindWidget"),
            FindHit::ReplaceOne => ("Replace", "editor.action.replaceOne"),
            FindHit::ReplaceAll => ("Replace All", "editor.action.replaceAll"),
            FindHit::FindInput | FindHit::ReplaceInput | FindHit::Body => return None,
        })
    }

    /// The `when` fragment of the binding the widget names in its tooltip (VS Code shows
    /// the key that works in the field: Enter, not F3).
    pub fn tip_context(self) -> &'static str {
        match self {
            FindHit::Prev | FindHit::Next => "findInputFocussed",
            FindHit::ReplaceOne => "replaceInputFocussed",
            _ => "",
        }
    }
}

pub fn set_waker(w: crate::workbench::Waker) {
    let _ = WAKER.set(w);
}

/// What a background search sends after each chunk.
struct ChunkDone {
    matches: Vec<Range<usize>>,
    /// Matches found in the chunk (including those past the cap, not sent).
    count: usize,
    /// Bytes searched so far.
    scanned: usize,
    done: bool,
}

/// The background search of a huge document (whole file, streamed, cancellable).
struct BgFind {
    rx: crossbeam_channel::Receiver<ChunkDone>,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    total_bytes: usize,
    scanned: usize,
    /// Every match found so far (the stored ones are capped at [`MAX_MATCHES`]).
    count: usize,
}

impl Drop for BgFind {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The worker: `rope` (a snapshot: ropes clone in O(1)) in line-aligned chunks; each
/// chunk's text is searched on its own (memory: one chunk, not the document).
fn search_chunks(rope: ferrum_text::Rope, finder: Finder, tx: crossbeam_channel::Sender<ChunkDone>, cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::Ordering;
    let len = rope.len_bytes();
    let line_start_at_or_after = |b: usize| -> usize {
        if b >= len {
            return len;
        }
        let line = rope.byte_to_line(b);
        let ls = rope.line_to_byte(line);
        if ls == b { b } else { rope.line_to_byte((line + 1).min(rope.len_lines())).min(len) }
    };
    let t0 = std::time::Instant::now();
    let mut start = 0usize;
    let mut last_end = 0usize;
    let mut stored = 0usize;
    let mut found = 0usize;
    while start < len {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let mut end = line_start_at_or_after((start + CHUNK).min(len));
        if end <= start {
            end = len;
        }
        let scan_end = line_start_at_or_after((end + OVERLAP).min(len)).max(end);
        let text = rope.byte_slice(start..scan_end).to_string();
        let chunk = ferrum_text::Buffer::from_str(&text);
        let mut matches = Vec::new();
        let mut count = 0;
        for m in finder.find_all(&chunk) {
            let (a, b) = (m.start + start, m.end + start);
            // a match belongs to the chunk it starts in; never one overlapping the last
            if a >= end || a < last_end {
                continue;
            }
            count += 1;
            last_end = b;
            if stored < MAX_MATCHES {
                stored += 1;
                matches.push(a..b);
            }
        }
        start = end;
        found += count;
        let done = start >= len;
        if done {
            log::info!("find: {} MB searched in {:?} on a worker, {found} matches", len >> 20, t0.elapsed());
        }
        if tx.send(ChunkDone { matches, count, scanned: start, done }).is_err() {
            return;
        }
        if let Some(w) = WAKER.get() {
            w();
        }
    }
    if len == 0 {
        let _ = tx.send(ChunkDone { matches: Vec::new(), count: 0, scanned: 0, done: true });
        if let Some(w) = WAKER.get() {
            w();
        }
    }
}

pub struct FindWidget {
    pub visible: bool,
    pub replace_visible: bool,
    pub input: TextInput,
    pub replace: TextInput,
    pub focus: FindFocus,
    pub opts: SearchOptions,
    pub matches: Vec<Range<usize>>,
    pub current: Option<usize>,
    key: Option<(u64, String, SearchOptions)>,
    pub error: bool,
    /// Matches were capped (stored up to [`MAX_MATCHES`]; the count goes on).
    pub limited: bool,
    /// A huge document's search running in the background (the matches stream in).
    bg: Option<BgFind>,
    /// Every match of the last search (above the cap too).
    pub total: usize,
    pub rect: Rect,
    hits: HitMap<FindHit>,
    pub hover: Option<FindHit>,
}

impl Default for FindWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl FindWidget {
    pub fn new() -> FindWidget {
        FindWidget {
            visible: false,
            replace_visible: false,
            input: TextInput::new().with_placeholder("Find"),
            replace: TextInput::new().with_placeholder("Replace"),
            focus: FindFocus::None,
            opts: SearchOptions::default(),
            matches: Vec::new(),
            current: None,
            key: None,
            error: false,
            limited: false,
            bg: None,
            total: 0,
            rect: Rect::ZERO,
            hits: HitMap::new(),
            hover: None,
        }
    }

    pub fn query(&self) -> &str {
        self.input.text()
    }

    pub fn finder(&self) -> Option<Finder> {
        if self.query().is_empty() {
            return None;
        }
        Finder::new(self.query(), self.opts).ok()
    }

    pub fn set_focus(&mut self, f: FindFocus) {
        self.focus = f;
        self.input.set_focused(f == FindFocus::Find);
        self.replace.set_focused(f == FindFocus::Replace);
    }

    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Recompute matches if the query, options or document changed. Returns true when
    /// the match list changed.
    /// (`_caret`: kept for the callers; a huge document is searched whole, not around it.)
    pub fn refresh(&mut self, doc: &Document, _caret: usize) -> bool {
        if !self.visible {
            return false;
        }
        let key = (doc.buffer.version(), self.query().to_string(), self.opts);
        if self.key.as_ref() == Some(&key) {
            return false;
        }
        self.key = Some(key);
        self.matches.clear();
        self.error = false;
        self.limited = false;
        self.total = 0;
        // a running search of an older text / query is cancelled (dropping it)
        self.bg = None;
        if self.query().is_empty() {
            self.current = None;
            return true;
        }
        match Finder::new(self.query(), self.opts) {
            Ok(f) => {
                let buf = &doc.buffer;
                if buf.len_bytes() > LARGE_FILE_BYTES {
                    // the whole file, on a worker, streamed (no silent cutoff)
                    let (tx, rx) = crossbeam_channel::unbounded();
                    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let (rope, c2) = (buf.rope().clone(), cancel.clone());
                    let spawned = std::thread::Builder::new().name("ferrum-find".into()).spawn(move || search_chunks(rope, f, tx, c2));
                    if spawned.is_ok() {
                        self.bg = Some(BgFind { rx, cancel, total_bytes: buf.len_bytes(), scanned: 0, count: 0 });
                    }
                    return true;
                }
                let mut all = f.find_in_range(buf, 0..buf.len_bytes());
                self.total = all.len();
                if all.len() > MAX_MATCHES {
                    all.truncate(MAX_MATCHES);
                    self.limited = true;
                }
                self.matches = all;
            }
            Err(_) => self.error = true,
        }
        true
    }

    /// Take what a background search found since the last call (a wake). Returns true when
    /// anything changed (matches, progress, done).
    pub fn poll(&mut self) -> bool {
        let Some(bg) = self.bg.as_mut() else { return false };
        let mut changed = false;
        let mut done = false;
        for c in bg.rx.try_iter() {
            changed = true;
            bg.count += c.count;
            bg.scanned = c.scanned;
            let room = MAX_MATCHES.saturating_sub(self.matches.len());
            if c.matches.len() > room || bg.count > MAX_MATCHES {
                self.limited = true;
            }
            self.matches.extend(c.matches.into_iter().take(room));
            done |= c.done;
        }
        self.total = bg.count;
        if done {
            self.bg = None;
        }
        changed
    }

    /// A background search is running: (bytes searched, bytes in all).
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.bg.as_ref().map(|b| (b.scanned, b.total_bytes))
    }

    /// Set `current` to the match equal to the primary selection, else the first
    /// match at/after it.
    pub fn sync_current(&mut self, sels: &SelectionSet) {
        let p = sels.primary();
        if self.matches.is_empty() {
            self.current = None;
            return;
        }
        if let Some(i) = self.matches.iter().position(|m| *m == p.range()) {
            self.current = Some(i);
            return;
        }
        let i = self.matches.partition_point(|m| m.start < p.start());
        self.current = Some(i % self.matches.len());
    }

    /// Index of the match to select for "next" from `from` (wrapping).
    pub fn next_index(&self, from: usize, forward: bool) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let n = self.matches.len();
        Some(if forward {
            let i = self.matches.partition_point(|m| m.start < from);
            i % n
        } else {
            let i = self.matches.partition_point(|m| m.start < from);
            (i + n - 1) % n
        })
    }

    pub fn count_label(&self) -> String {
        if self.query().is_empty() {
            return "No results".into();
        }
        if self.error {
            return "Invalid".into();
        }
        // a huge document still being searched: what is found so far and how far it got
        if let Some((done, all)) = self.progress() {
            let pct = (done as u128 * 100 / all.max(1) as u128) as usize;
            return match (self.current, self.total) {
                (_, 0) => format!("Searching {pct}%"),
                (Some(i), n) => format!("{} of {n}+ ({pct}%)", i + 1),
                (None, n) => format!("{n}+ ({pct}%)"),
            };
        }
        if self.matches.is_empty() {
            return "No results".into();
        }
        // stored matches are capped; the count is exact
        let total = self.total.max(self.matches.len()).to_string();
        match self.current {
            Some(i) => format!("{} of {}", i + 1, total),
            None => format!("? of {total}"),
        }
    }

    /// The tooltip of the button under `p`: its rect and text.
    pub fn tooltip_at(&self, p: Point) -> Option<(Rect, FindHit)> {
        if !self.visible || !self.rect.contains(p) {
            return None;
        }
        let (r, h) = self.hits.hit_rect(p)?;
        h.tip()?;
        Some((r, h))
    }

    /// Every button as last painted, with its tooltip (dump-state).
    pub fn tips(&self) -> Vec<(Rect, FindHit)> {
        if !self.visible {
            return Vec::new();
        }
        self.hits.entries().iter().filter_map(|(r, h)| h.tip().map(|_| (*r, *h))).collect()
    }

    pub fn hit(&self, p: Point) -> Option<FindHit> {
        if !self.visible || !self.rect.contains(p) {
            return None;
        }
        self.hits.hit(p).or(Some(FindHit::Body))
    }

    fn style(theme: &UiTheme, m: &Metrics) -> TextInputStyle {
        TextInputStyle {
            font: FontId::UI,
            font_size: m.ui,
            text: theme.input_fg,
            placeholder: theme.input_placeholder,
            background: theme.input_bg,
            border: theme.input_border,
            focus_border: theme.focus_border,
            selection: theme.text_selection,
            caret: theme.input_fg,
            radius: 2.0,
            padding: m.px(6.0),
        }
    }

    /// Paint at the top right of `area` (the editor's text + gutter rect).
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, theme: &UiTheme, m: &Metrics) {
        self.hits.clear();
        if !self.visible {
            self.rect = Rect::ZERO;
            return;
        }
        let row_h = m.px(33.0);
        let w = m.px(430.0).min(area.w - m.px(20.0)).max(m.px(200.0));
        let h = if self.replace_visible { row_h * 2.0 - m.px(4.0) } else { row_h };
        let r = Rect::new(area.right() - w - m.px(28.0), area.y, w, h);
        self.rect = r;
        // The Forge popup box: radius 8, elevation 1.
        crate::view_kit::popup_box(scene, theme, m, r, m.px(8.0), theme.widget_bg, theme.popup_border, 1);
        let style = Self::style(theme, m);
        self.input.style = style;
        self.replace.style = style;
        let pad = m.px(4.0);
        let btn = m.px(22.0);
        let toggle_w = m.px(16.0);
        // Expand/collapse replace.
        let tr = Rect::new(r.x + 2.0, r.y + 2.0, toggle_w, h - 4.0);
        self.hits.push(tr, FindHit::ToggleReplace);
        if self.hover == Some(FindHit::ToggleReplace) {
            scene.fill_rounded(tr, m.px(4.0), theme.status_hover_bg);
        }
        icons::draw(
            scene,
            if self.replace_visible {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            Rect::new(tr.x, r.y + (row_h - btn) * 0.5, tr.w, btn),
            theme.icon_fg,
        );
        let x0 = tr.right() + pad;
        let label = self.count_label();
        let label_line = cx.text().shape(
            &label,
            FontId::UI,
            m.ui_small + 1.0,
            if self.matches.is_empty() && !self.query().is_empty() {
                theme.error_fg
            } else {
                theme.widget_fg
            },
        );
        let count_w = m.px(72.0);
        let buttons_w = btn * 3.0 + pad * 2.0;
        let input_w = (r.right() - x0 - count_w - buttons_w - pad).max(m.px(80.0));
        let ih = m.px(24.0);
        let iy = r.y + (row_h - ih) * 0.5;
        let input_rect = Rect::new(x0, iy, input_w, ih);
        // Leave room for the three option toggles inside the input.
        let opt = m.px(20.0);
        scene.rect(
            input_rect,
            RectStyle {
                fill: theme.input_bg,
                border_color: theme.input_border,
                border_width: 1.0,
                radius: 2.0,
            },
        );
        let mut inner = style;
        inner.border = theme.input_bg;
        inner.focus_border = theme.input_bg;
        self.input.style = inner;
        let text_rect = Rect::new(x0 + 1.0, iy + 1.0, input_w - opt * 3.0 - 6.0, ih - 2.0);
        self.input.paint(scene, cx, text_rect);
        self.hits.push(input_rect, FindHit::FindInput);
        let opts = [
            (FindHit::Case, "Aa", self.opts.case_sensitive),
            (FindHit::Word, "ab", self.opts.whole_word),
            (FindHit::Regex, ".*", self.opts.regex),
        ];
        let mut ox = input_rect.right() - 3.0 - opt * 3.0;
        for (hit, txt, on) in opts {
            let b = Rect::new(ox, iy + (ih - opt) * 0.5, opt - 1.0, opt);
            if on {
                scene.rect(
                    b,
                    RectStyle {
                        fill: theme.input_option_active_bg,
                        border_color: theme.input_option_active_border,
                        border_width: 1.0,
                        radius: 3.0,
                    },
                );
            } else if self.hover == Some(hit) {
                scene.fill_rounded(b, m.px(4.0), theme.status_hover_bg);
            }
            let l = cx.text().shape(txt, FontId::UI, m.ui_small + 1.0, theme.widget_fg);
            scene.draw_text_line(&l, Point::new(b.x + (b.w - l.width()) * 0.5, b.y), b.h);
            self.hits.push(b, hit);
            ox += opt;
        }
        if self.input.is_focused() {
            scene.border(input_rect, 1.0, 2.0, theme.focus_border);
        }
        let lx = input_rect.right() + pad + 2.0;
        scene.push_clip(Rect::new(lx, r.y, count_w, row_h));
        scene.draw_text_line(&label_line, Point::new(lx, r.y), row_h);
        scene.pop_clip();
        let mut bx = lx + count_w;
        for (hit, icon) in [
            (FindHit::Prev, Icon::ArrowUp),
            (FindHit::Next, Icon::ArrowDown),
            (FindHit::Close, Icon::Close),
        ] {
            let b = Rect::new(bx, r.y + (row_h - btn) * 0.5, btn, btn);
            if self.hover == Some(hit) {
                scene.fill_rounded(b, m.px(4.0), theme.status_hover_bg);
            }
            let disabled = matches!(hit, FindHit::Prev | FindHit::Next) && self.matches.is_empty();
            let c = if disabled { theme.icon_fg.fade(0.4) } else { theme.icon_fg };
            icons::draw(scene, icon, b.inset(m.px(4.0)), c);
            self.hits.push(b, hit);
            bx += btn;
        }
        if self.replace_visible {
            let ry = r.y + row_h - m.px(4.0);
            let rr = Rect::new(x0, ry + (row_h - ih) * 0.5 - 2.0, input_w, ih);
            self.replace.paint(scene, cx, rr);
            self.hits.push(rr, FindHit::ReplaceInput);
            let mut bx = rr.right() + pad;
            for (hit, icon) in [
                (FindHit::ReplaceOne, Icon::ReplaceOne),
                (FindHit::ReplaceAll, Icon::ReplaceAll),
            ] {
                let b = Rect::new(bx, rr.y + (ih - btn) * 0.5, btn, btn);
                if self.hover == Some(hit) {
                    scene.fill_rounded(b, m.px(4.0), theme.status_hover_bg);
                }
                icons::draw(scene, icon, b.inset(m.px(4.0)), theme.icon_fg);
                self.hits.push(b, hit);
                bx += btn + 2.0;
            }
        }
    }
}
