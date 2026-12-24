//! Selecting and copying the text of the conversation (the chat's transcript).
//!
//! A selection is two positions in the transcript MODEL, never pixels: a row (a transcript
//! item, or a notice row by a hash of its text) and a byte offset in that row's text. The text
//! of a Markdown row is the text its layout shows (`Laid::text`: hidden characters revealed,
//! list markers and headings as their visible text, code lines with their line breaks), so
//! the same offsets hold after a width change and while the chat scrolls. What is painted is
//! what is copied: nothing that is not painted is ever in a row's text.
//!
//! The geometry (which line of text is where) is the one the last paint recorded
//! (`SelLine`, visible lines only, one reused vector): hit testing uses nothing else. The row
//! sources of the whole conversation are kept only while a selection exists (`SelRow`).
//! There is no timer anywhere: a drag past the edge scrolls on each mouse move.

use std::ops::Range;
use std::sync::Arc;

use ferrum_gfx::{Color, Cx, Key, Modifiers, Point, Rect, Scene, ShapedLine};
use serde_json::{Value, json};

use super::{Act, ChatView};
use crate::agent::chat_layout::MdLayout;
use crate::menu::MenuEntry;
use crate::workbench::Workbench;

/// One selectable row of the transcript, by identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RowKey {
    /// A transcript item (its index).
    Item(usize),
    /// A notice, error or link row: a hash of its text.
    Note(u64),
}

impl RowKey {
    /// A notice, error or link row by its kind and text.
    pub fn note(kind: u8, text: &str) -> RowKey {
        RowKey::Note(ferrum_agent::util::fnv64(&[&[kind], text.as_bytes()]))
    }

    fn name(&self) -> String {
        match self {
            RowKey::Item(i) => format!("item:{i}"),
            RowKey::Note(h) => format!("note:{h:x}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pos {
    pub row: RowKey,
    pub off: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sel {
    Range { anchor: Pos, focus: Pos },
    /// Every row, whole (Ctrl+A, "Select all").
    All,
}

/// A press that may become a drag.
#[derive(Clone, Copy, Debug)]
pub(super) struct SelPress {
    at: Point,
    anchor: Pos,
    moved: bool,
}

/// Where a selectable row's text comes from, kept while a selection exists.
pub(super) enum Src {
    Md(MdLayout),
}

pub(super) struct SelRow {
    pub key: RowKey,
    pub src: Src,
}

/// One painted line of selectable text (visible lines of the last paint only).
pub(super) struct SelLine {
    pub key: RowKey,
    pub rect: Rect,
    /// Where a press still counts as on the text (the right edge of its row).
    pub right: f32,
    pub shaped: Arc<ShapedLine>,
    /// The line's first byte in its row's text, and the bytes of that text it stands for.
    pub off: usize,
    pub len: usize,
    /// The block (paragraph, code block, list item) the line belongs to: a triple click.
    pub block: Range<usize>,
}

impl SelLine {
    /// The row offset under `x`.
    fn offset_at(&self, x: f32) -> usize {
        let t = self.shaped.text();
        let mut i = self.shaped.index_for_x((x - self.rect.x).max(0.0)).min(t.len());
        while !t.is_char_boundary(i) {
            i -= 1;
        }
        self.off + i
    }

    /// The x of row offset `o` (clamped to the line).
    fn x_of(&self, o: usize) -> f32 {
        let t = self.shaped.text();
        let mut i = o.saturating_sub(self.off).min(t.len());
        while !t.is_char_boundary(i) {
            i -= 1;
        }
        self.rect.x + self.shaped.x_for_index(i)
    }
}

/// The text of a Markdown row: its blocks as their layouts show them, a blank line between
/// blocks (a line break between two list items).
pub(super) fn md_text(parts: &MdLayout) -> String {
    let mut s = String::new();
    each_block(parts, |base, l, _| {
        if base > s.len() {
            s.push_str(if base - s.len() == 1 { "\n" } else { "\n\n" });
        }
        s.push_str(&l.text);
    });
    s
}

/// Each block with text: (its first byte in the row's text, the block, is it code).
pub(super) fn each_block(parts: &MdLayout, mut f: impl FnMut(usize, &crate::lsp::markdown::Laid, bool)) {
    let mut at = 0usize;
    let mut prev_item = false;
    let mut first = true;
    for (l, code) in parts.blocks() {
        if l.text.is_empty() {
            continue;
        }
        if !first {
            at += if prev_item && l.item { 1 } else { 2 };
        }
        f(at, l, *code);
        at += l.text.len();
        prev_item = l.item;
        first = false;
    }
}

/// The lines of a painted Markdown row, recorded as `paint_md` places them.
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_md(out: &mut Vec<SelLine>, key: RowKey, parts: &MdLayout, x: f32, y: f32, gap: f32, pad: f32, right: f32, clip: Rect) {
    let mut by = y;
    // `paint_md` walks every block (also the ones without text) to place the next
    let mut text_at = std::collections::VecDeque::new();
    each_block(parts, |base, l, _| text_at.push_back((base, l.text.len())));
    for (l, code) in parts.blocks() {
        let (ox, oy, bh) = if *code { (x + pad, by + pad, l.height + pad * 2.0) } else { (x, by, l.height) };
        if !l.text.is_empty() {
            let (base, len) = text_at.pop_front().unwrap_or((0, 0));
            if by + bh >= clip.y && by <= clip.bottom() {
                for ln in &l.lines {
                    let r = Rect::new(ox + ln.x, oy + ln.y, ln.shaped.width(), ln.h);
                    if r.bottom() < clip.y || r.y > clip.bottom() {
                        continue;
                    }
                    out.push(SelLine { key, rect: r, right, shaped: ln.shaped.clone(), off: base + ln.off, len: ln.shaped.text().len(), block: base..base + len });
                }
            }
        }
        by += bh + gap;
    }
}

/// The part of a row a selection covers: `0..usize::MAX` for a whole row.
#[derive(Clone, Copy, Debug)]
pub(super) struct Span {
    all: bool,
    lo: usize,
    lo_off: usize,
    hi: usize,
    hi_off: usize,
}

impl Span {
    pub fn of(&self, ordinal: usize) -> Option<Range<usize>> {
        if self.all {
            return Some(0..usize::MAX);
        }
        if ordinal < self.lo || ordinal > self.hi {
            return None;
        }
        Some(if ordinal == self.lo { self.lo_off } else { 0 }..if ordinal == self.hi { self.hi_off } else { usize::MAX })
    }
}

/// The selection as a span over the rows (in document order); `None` when it names a row that
/// is not there (it goes).
pub(super) fn span_of(sel: &Sel, rows: &[RowKey]) -> Option<Span> {
    match sel {
        Sel::All => Some(Span { all: true, lo: 0, lo_off: 0, hi: 0, hi_off: 0 }),
        Sel::Range { anchor, focus } => {
            let a = rows.iter().position(|k| *k == anchor.row)?;
            let b = rows.iter().position(|k| *k == focus.row)?;
            let (lo, hi) = if (a, anchor.off) <= (b, focus.off) { (anchor, focus) } else { (focus, anchor) };
            let (lo_i, hi_i) = if (a, anchor.off) <= (b, focus.off) { (a, b) } else { (b, a) };
            Some(Span { all: false, lo: lo_i, lo_off: lo.off, hi: hi_i, hi_off: hi.off })
        }
    }
}

/// The selection's highlight over `lines`, behind the text they carry.
pub(super) fn highlight<'a>(scene: &mut Scene, lines: impl Iterator<Item = &'a SelLine>, r: &Range<usize>, c: Color) {
    for l in lines {
        let a = r.start.max(l.off);
        let b = r.end.min(l.off + l.len);
        if a >= b {
            continue;
        }
        let (xa, xb) = (l.x_of(a), l.x_of(b));
        scene.fill_rect(Rect::new(xa, l.rect.y, (xb - xa).max(1.0), l.rect.h), c);
    }
}

fn slice(t: &str, r: Range<usize>) -> &str {
    let mut a = r.start.min(t.len());
    let mut b = r.end.min(t.len());
    while !t.is_char_boundary(a) {
        a -= 1;
    }
    while !t.is_char_boundary(b) {
        b -= 1;
    }
    if a >= b { "" } else { &t[a..b] }
}

/// The text a selection covers over the rows of the last paint, rows a blank line apart.
pub(super) fn selected_text(sel: &Sel, rows: &[SelRow]) -> String {
    let keys: Vec<RowKey> = rows.iter().map(|r| r.key).collect();
    let Some(span) = span_of(sel, &keys) else { return String::new() };
    let mut out = String::new();
    for (k, row) in rows.iter().enumerate() {
        let Some(r) = span.of(k) else { continue };
        let text = match &row.src {
            Src::Md(l) => md_text(l),
        };
        let part = slice(&text, r);
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(part);
    }
    out
}

fn is_collapsed(sel: &Sel) -> bool {
    matches!(sel, Sel::Range { anchor, focus } if anchor == focus)
}

impl ChatView {
    /// Replace the selection (what the next paint has not seen yet is not valid).
    pub(super) fn set_sel(&mut self, s: Option<Sel>) {
        self.sel = s;
        self.rows_valid = false;
    }

    pub(super) fn clear_sel(&mut self) {
        self.sel_press = None;
        if self.sel.is_some() {
            self.set_sel(None);
        }
    }

    /// The position under `p` when `p` is on a line of selectable text.
    fn text_at(&self, p: Point) -> Option<(usize, Pos)> {
        let slop = 4.0;
        let (i, l) = self.sel_lines.iter().enumerate().find(|(_, l)| p.y >= l.rect.y && p.y < l.rect.bottom() && p.x >= l.rect.x - slop && p.x <= l.right)?;
        Some((i, Pos { row: l.key, off: l.offset_at(p.x) }))
    }

    /// The position nearest to `p` (a drag may go anywhere).
    fn text_near(&self, p: Point) -> Option<Pos> {
        let mut best: Option<(f32, &SelLine)> = None;
        for l in &self.sel_lines {
            let d = if p.y < l.rect.y { l.rect.y - p.y } else if p.y >= l.rect.bottom() { p.y - l.rect.bottom() } else { 0.0 };
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, l));
            }
        }
        let (_, l) = best?;
        let off = if p.y < l.rect.y {
            l.off
        } else if p.y >= l.rect.bottom() {
            l.off + l.len
        } else {
            l.offset_at(p.x)
        };
        Some(Pos { row: l.key, off })
    }

    /// A left press in the transcript where no button is (or on a tool row, whose click
    /// still toggles it when the pointer does not move): starts a selection, or selects a
    /// word (double click) or a block (triple click). True when the press was on text.
    pub(super) fn sel_down(&mut self, wb: &Workbench, pos: Point, click_count: u32, shift: bool, on_row_act: bool) -> bool {
        let Some((li, p)) = self.text_at(pos) else { return false };
        if on_row_act && click_count > 1 {
            return false;
        }
        self.text_focus = true;
        self.input.set_focused(false);
        self.focus = None;
        match click_count {
            1 => {
                let anchor = match (self.sel, shift) {
                    (Some(Sel::Range { anchor, .. }), true) => anchor,
                    _ => p,
                };
                self.set_sel(Some(Sel::Range { anchor, focus: p }));
                self.sel_press = Some(SelPress { at: pos, anchor, moved: false });
            }
            2 => {
                let l = &self.sel_lines[li];
                let t = l.shaped.text();
                let mut i = p.off.saturating_sub(l.off).min(t.len());
                while !t.is_char_boundary(i) {
                    i -= 1;
                }
                let w = ferrum_gfx::ui::word_range_in(t, i);
                if w.is_empty() {
                    self.set_sel(Some(Sel::Range { anchor: p, focus: p }));
                } else {
                    let (a, b) = (l.off + w.start, l.off + w.end);
                    self.set_sel(Some(Sel::Range { anchor: Pos { row: p.row, off: a }, focus: Pos { row: p.row, off: b } }));
                }
            }
            _ => {
                let b = self.sel_lines[li].block.clone();
                self.set_sel(Some(Sel::Range { anchor: Pos { row: p.row, off: b.start }, focus: Pos { row: p.row, off: b.end } }));
            }
        }
        let _ = wb;
        true
    }

    /// The pointer moved with the button down from a press on text.
    pub(super) fn sel_drag(&mut self, wb: &Workbench, pos: Point) {
        let Some(mut sp) = self.sel_press else { return };
        if !sp.moved {
            let d = (pos.x - sp.at.x).abs().max((pos.y - sp.at.y).abs());
            if d < wb.m.px(3.0) {
                return;
            }
            sp.moved = true;
            self.sel_press = Some(sp);
            // a drag is not a click: the tool row under the press does not toggle
            self.pressed = None;
        }
        // past the edge the transcript scrolls by a step on each move (no timer)
        let tr = self.transcript_rect;
        let step = |d: f32| (d * 0.5).clamp(wb.m.px(4.0), wb.m.px(40.0));
        let max = (self.content_h - tr.h).max(0.0);
        if pos.y < tr.y {
            self.scroll = (self.scroll - step(tr.y - pos.y)).clamp(0.0, max);
            self.stick_bottom = false;
        } else if pos.y > tr.bottom() {
            self.scroll = (self.scroll + step(pos.y - tr.bottom())).clamp(0.0, max);
            self.stick_bottom = self.scroll >= max - 1.0;
        }
        if let Some(f) = self.text_near(pos) {
            self.set_sel(Some(Sel::Range { anchor: sp.anchor, focus: f }));
        }
    }

    /// The left button went up. True when it ended a drag (the press must not act).
    pub(super) fn sel_up(&mut self) -> bool {
        let Some(sp) = self.sel_press.take() else { return false };
        if sp.moved {
            return true;
        }
        // a click without movement: no selection (the click is a caret nowhere)
        if self.sel.as_ref().is_some_and(is_collapsed) {
            self.set_sel(None);
        }
        false
    }

    pub(super) fn select_all(&mut self, cx: &mut Cx) {
        self.set_sel(Some(Sel::All));
        self.text_focus = true;
        self.input.set_focused(false);
        cx.request_redraw();
    }

    /// Keys while the transcript has the focus (a click on its text). True when taken.
    pub(super) fn sel_key(&mut self, cx: &mut Cx, key: &Key, mods: &Modifiers) -> bool {
        if key.is_modifier() {
            return false;
        }
        match key {
            Key::Char('a') if mods.cmd() && !mods.alt && !mods.shift => {
                self.select_all(cx);
                true
            }
            Key::Char('c') if mods.cmd() && !mods.alt && !mods.shift => {
                self.copy_sel(cx);
                true
            }
            Key::Escape if self.sel.is_some() => {
                self.clear_sel();
                self.text_focus = false;
                cx.request_redraw();
                true
            }
            _ => {
                self.text_focus = false;
                false
            }
        }
    }

    /// Copy the selection as plain text; when the rows of the selection are not known yet (it
    /// was made since the last paint) the copy happens at the next paint.
    pub(super) fn copy_sel(&mut self, cx: &mut Cx) {
        let Some(sel) = self.sel else { return };
        if self.rows_valid {
            let t = selected_text(&sel, &self.sel_rows);
            if !t.is_empty() {
                cx.clipboard_set(t);
            }
        } else {
            self.copy_pending = true;
            cx.request_redraw();
        }
    }

    /// The text of the message `key` names, for "Copy message": a reply as its Markdown source
    /// (hidden characters revealed), a user message as typed, any other row as painted.
    fn message_text(&self, wb: &Workbench, key: RowKey) -> Option<String> {
        use ferrum_agent::runtime::TranscriptItem;
        if let RowKey::Item(i) = key
            && let Some((_, rt, sid)) = wb.agent.current()
            && let Some(sess) = rt.session(sid)
        {
            match sess.transcript.get(i) {
                Some(TranscriptItem::User(t)) => return Some(ferrum_agent::policy::reveal_text(t)),
                Some(TranscriptItem::Agent { text, .. }) | Some(TranscriptItem::Thought { text, .. }) => return Some(ferrum_agent::policy::reveal_text(text)),
                _ => {}
            }
        }
        let lines: Vec<&str> = self.sel_lines.iter().filter(|l| l.key == key).map(|l| l.shaped.text()).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Right-click in the transcript: Copy, Copy message, Select all.
    pub(super) fn sel_menu(&mut self, wb: &mut Workbench, cx: &mut Cx, pos: Point) -> bool {
        let msg = self.text_at(pos).map(|(_, p)| p.row).and_then(|k| self.message_text(wb, k));
        let copy = self.sel.is_some_and(|s| !is_collapsed(&s));
        let entries = vec![
            MenuEntry::item("Copy", super::COPY_SELECTION),
            MenuEntry::with_args("Copy message", super::COPY_MESSAGE, json!({"text": msg.clone().unwrap_or_default()})),
            MenuEntry::Separator,
            MenuEntry::item("Select all", super::SELECT_ALL),
        ];
        let mut off: Vec<&str> = Vec::new();
        if !copy {
            off.push("Copy");
        }
        if msg.is_none() {
            off.push("Copy message");
        }
        wb.open_context_menu_with(pos, entries, &off);
        cx.request_redraw();
        true
    }

    /// The message a "Copy message" without a position copies: the last reply.
    pub(super) fn last_reply(wb: &Workbench) -> Option<String> {
        use ferrum_agent::runtime::TranscriptItem;
        let (_, rt, sid) = wb.agent.current()?;
        let sess = rt.session(sid)?;
        sess.transcript.iter().rev().find_map(|t| match t {
            TranscriptItem::Agent { text, .. } => Some(ferrum_agent::policy::reveal_text(text)),
            _ => None,
        })
    }

    /// Test mode: the painted lines and the selection for the dump.
    pub(super) fn sel_dump(&self) -> Value {
        let lines: Vec<Value> = self
            .sel_lines
            .iter()
            .map(|l| {
                let t = l.shaped.text();
                let xs: Vec<f32> = t.char_indices().map(|(i, _)| l.rect.x + l.shaped.x_for_index(i)).chain(std::iter::once(l.rect.x + l.shaped.width())).collect();
                json!({"row": l.key.name(), "rect": [l.rect.x, l.rect.y, l.rect.w, l.rect.h], "off": l.off, "text": t, "xs": xs})
            })
            .collect();
        let sel = match self.sel {
            None => Value::Null,
            Some(Sel::All) => json!({"all": true, "text": self.painted.sel_text}),
            Some(Sel::Range { anchor, focus }) => json!({
                "all": false,
                "anchor": {"row": anchor.row.name(), "offset": anchor.off},
                "focus": {"row": focus.row.name(), "offset": focus.off},
                "text": self.painted.sel_text,
            }),
        };
        let mut v = json!({"selection": sel, "lines": lines, "textFocus": self.text_focus, "codeBlocks": self.code_blocks.iter().map(|r| json!([r.x, r.y, r.w, r.h])).collect::<Vec<_>>()});
        if let (Some(o), Value::Object(l)) = (v.as_object_mut(), self.links.dump()) {
            o.extend(l);
        }
        v
    }

    /// A painted Markdown row: its lines recorded for hit testing, the selection's highlight
    /// behind them, the text itself, and a copy button on each code block under the pointer.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn md_row(&mut self, scene: &mut Scene, wb: &Workbench, ri: usize, parts: &MdLayout, x: f32, y: f32, w: f32, gap: f32, pad: f32, clip: Rect, right: f32) {
        let start = self.sel_lines.len();
        let range = match self.sel_keys.get(ri).copied().flatten() {
            Some((k, key)) => {
                collect_md(&mut self.sel_lines, key, parts, x, y, gap, pad, right, clip);
                self.span.and_then(|s| s.of(k))
            }
            None => None,
        };
        let c = if self.focused { wb.theme.text_selection } else { wb.theme.inactive_text_selection };
        let hl = range.as_ref().map(|r| (&self.sel_lines[start..], r, c));
        ChatView::paint_md(scene, wb, parts, x, y, w, gap, pad, clip, hl);
        if let Some((_, key)) = self.sel_keys.get(ri).copied().flatten() {
            self.links.collect(key, parts, x, y, gap, pad, clip);
            self.links.paint_hover(scene, wb, key, clip);
        }
        // the code blocks: where they are, and the copy button of the one under the pointer
        let mut by = y;
        for (l, code) in parts.blocks() {
            for t in &l.tables {
                let r = Rect::new(x + t.rect.x, by + t.rect.y, t.rect.w, t.rect.h);
                if r.bottom() >= clip.y && r.y <= clip.bottom() {
                    self.painted.tables.push(json!({"rows": t.rows, "cols": t.cols, "rect": [r.x, r.y, r.w, r.h]}));
                }
            }
            let bh = if *code { l.height + pad * 2.0 } else { l.height };
            if *code {
                let r = Rect::new(x, by, w, bh);
                if r.bottom() >= clip.y && r.y <= clip.bottom() {
                    self.code_blocks.push(r);
                    let run = self.run_button(scene, wb, l, r, pad, clip);
                    if self.pointer.is_some_and(|p| r.contains(p) && clip.contains(p)) {
                        let s = wb.m.px(22.0);
                        // (left of Run, on a block that has it)
                        let b = match run {
                            Some(run) => Rect::new(run.x - s - wb.m.px(2.0), run.y, s, s),
                            None => Rect::new(r.right() - s - wb.m.px(6.0), r.y + wb.m.px(6.0), s, s),
                        };
                        self.icon_act(scene, wb, b, Act::Copy(l.text.clone()), false, |sc, rr, col| crate::view_kit::draw_glyph(sc, crate::view_kit::Glyph::Copy, rr.inset(-(wb.m.px(16.0) - rr.w.min(rr.h)) * 0.5), col)); // (icon redraw: the 16 px box in the same slot) changed (icon tooltips): was OpenFile
                    }
                }
            }
            by += bh + gap;
        }
    }

    /// The Run button of the code block `l` painted in `r`, when it is a command that may be run
    /// (`run_code`). It is always shown, and a line it covers or the box cuts off counts as
    /// partly shown.
    fn run_button(&mut self, scene: &mut Scene, wb: &Workbench, l: &crate::lsp::markdown::Laid, r: Rect, pad: f32, clip: Rect) -> Option<Rect> {
        if !self.offer_run {
            return None;
        }
        let mut o = super::run_code::offer(l.lang.as_deref()?, &l.text, crate::terminal::shell_is_windows(wb))?;
        let (s, side) = (wb.m.px(22.0), wb.m.px(6.0));
        let y = if l.lines.len() > 1 { r.y + side } else { (r.y + (r.h - s) * 0.5).round() };
        let b = Rect::new(r.right() - s - side, y, s, s);
        // only a button that is wholly in view
        if b.y < clip.y || b.bottom() > clip.bottom() {
            return None;
        }
        o.partly_shown |= l.lines.iter().any(|ln| r.x + pad + ln.x + ln.shaped.width() > b.x);
        let now = wb.clock.now();
        self.run_armed.entry(o.command.clone()).or_insert((now, wb.frame_count)).1 = wb.frame_count;
        let th = &wb.theme;
        scene.fill_rounded(b, wb.m.px(6.0), th.get("textCodeBlock.background", th.editor_bg.lerp(th.fg, 0.04)));
        self.icon_act(scene, wb, b, Act::RunCode(o), false, |sc, rr, col| crate::view_kit::draw_glyph(sc, crate::view_kit::Glyph::Run, rr, col));
        Some(b)
    }

    /// Hover over a code block: its copy button shows. True when the hover changed.
    pub(super) fn code_hover_at(&mut self, p: Point) -> bool {
        let h = self.code_blocks.iter().position(|r| r.contains(p));
        let changed = h != self.code_hover;
        self.code_hover = h;
        changed
    }
}
