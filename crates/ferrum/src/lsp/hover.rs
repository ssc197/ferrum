//! Hover: on mouse rest (~300 ms) or ctrl+k ctrl+i. Shows diagnostics at the position
//! plus the server's Markdown, positioned above (or below) the word, scrollable.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::markdown::{self, Block, Laid, Span};
use super::state::{DocDiag, LspState, Pending, TIMER_HOVER};
use crate::docs::DocId;
use crate::editor::ext::EditorOverlay;
use crate::keymap::ContextKeys;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::{Cx, Event, Key, MouseButton, Point, Rect, Scene, Size};
use ferrum_lsp::lsp_types::Hover;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const REST: Duration = Duration::from_millis(300);

pub struct HoverState {
    pub doc: DocId,
    pub epoch: u64,
    pub anchor: usize,
    pub range: Range<usize>,
    pub blocks: Vec<Block>,
    pub laid: Option<Laid>,
    pub scroll: f32,
    pub rect: Rect,
    pub keyboard: bool,
    /// Screen y of the anchor line's top, its height, and the window height.
    pub anchor_y: f32,
    pub line_h: f32,
    pub win_h: f32,
    pub above: bool,
    pub max_h: f32,
    pub lang: Option<&'static str>,
}

pub struct RestState {
    pub doc: DocId,
    pub offset: usize,
    pub word: Range<usize>,
    pub due: Instant,
    pub sent: bool,
    pub epoch: u64,
    pub keyboard: bool,
}

fn diag_blocks(diags: &[DocDiag], s: &LspState) -> Vec<Block> {
    let mut out = Vec::new();
    for d in diags {
        let mut lines = d.message.lines();
        let first = lines.next().unwrap_or("");
        let src = match (&d.source, &d.code) {
            (Some(s), Some(c)) => format!("{s}({c})"),
            (Some(s), None) => s.clone(),
            (None, Some(c)) => format!("({c})"),
            _ => String::new(),
        };
        let mut spans = vec![
            Span { text: "\u{25CF} ".into(), color: Some(s.colors.severity(d.severity)), ..Default::default() },
            Span::plain(first),
        ];
        if !src.is_empty() {
            spans.push(Span { text: format!("  {src}"), color: Some(s.colors.fg.with_alpha(0.6)), ..Default::default() });
        }
        out.push(Block::Para(spans));
        for l in lines {
            if !l.trim().is_empty() {
                out.push(Block::Para(vec![Span::plain(l)]));
            }
        }
    }
    out
}

/// Show a hover for `doc` at `range` with `blocks`.
fn show(wb: &mut Workbench, doc: DocId, range: Range<usize>, blocks: Vec<Block>, keyboard: bool) {
    if blocks.is_empty() || wb.active_doc_id() != Some(doc) {
        return;
    }
    let m = wb.m;
    let Some((d, v)) = wb.active_doc_view() else { return };
    let lh = v.geo.line_h.max(1.0);
    let anchor_y = v.point_of(d, range.start, &m).y;
    let _ = lh;
    let caret = (d.id, v.sels.primary().head, d.buffer.version());
    let lang = Some(d.language.id);
    let win_h = wb.size.h;
    let rc = super::rc(wb);
    let epoch = {
        let mut s = rc.borrow_mut();
        let epoch = s.next_epoch();
        s.hover = Some(HoverState {
            doc,
            epoch,
            anchor: range.start,
            range,
            blocks,
            laid: None,
            scroll: 0.0,
            rect: Rect::ZERO,
            keyboard,
            anchor_y,
            line_h: lh,
            win_h,
            above: true,
            max_h: m.px(300.0),
            lang,
        });
        // A keyboard-invoked hover must survive the caret move that preceded it.
        s.last_caret = Some(caret);
        epoch
    };
    wb.show_overlay(Box::new(HoverOverlay { lsp: rc, epoch }));
}

pub fn close(wb: &mut Workbench) {
    let mut s = wb.lsp.0.borrow_mut();
    s.hover = None;
}

/// ctrl+k ctrl+i at the caret.
pub fn show_at_caret(wb: &mut Workbench) {
    let Some((doc, head)) = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head)) else { return };
    request(wb, doc, head, true);
}

fn request(wb: &mut Workbench, doc: DocId, offset: usize, keyboard: bool) {
    let rc = super::rc(wb);
    let word = wb
        .docs
        .get(doc)
        .and_then(|d| d.buffer.word_range_at(offset))
        .unwrap_or(offset..offset);
    let (has_hover, uri, version) = {
        let s = rc.borrow();
        let t = s.docs.get(&doc);
        (
            s.caps_for_doc(doc).is_some_and(|c| c.hover_provider.is_some()),
            t.map(|t| t.uri.clone()),
            t.map(|t| t.version).unwrap_or(0),
        )
    };
    let epoch = {
        let mut s = rc.borrow_mut();
        let epoch = s.next_epoch();
        s.hover_rest = Some(RestState { doc, offset, word: word.clone(), due: Instant::now(), sent: true, epoch, keyboard });
        epoch
    };
    match (has_hover, uri, super::lsp_pos(wb, doc, offset)) {
        (true, Some(uri), Some(pos)) => {
            super::request(wb, doc, Pending::Hover { doc, version, offset, epoch }, |c| c.hover(&uri, pos));
        }
        _ => {
            // No hover provider: diagnostics only.
            let blocks = {
                let s = rc.borrow();
                diag_blocks(&super::diagnostics::at_offset(&s, doc, offset), &s)
            };
            show(wb, doc, word, blocks, keyboard);
        }
    }
}

pub fn show_diagnostics_at(wb: &mut Workbench, _cx: &mut Cx, doc: DocId, off: usize) {
    let blocks = {
        let s = wb.lsp.0.borrow();
        diag_blocks(&super::diagnostics::at_offset(&s, doc, off), &s)
    };
    let range = wb.docs.get(doc).and_then(|d| d.buffer.word_range_at(off)).unwrap_or(off..off);
    show(wb, doc, range, blocks, true);
}

pub fn show_diagnostics_when_ready(wb: &mut Workbench, path: crate::host::HostPath, pos: (u32, u32)) {
    wb.lsp.0.borrow_mut().marker_pending = Some((path, pos, Instant::now() + Duration::from_secs(5)));
}

pub fn run_due(wb: &mut Workbench, _cx: &mut Cx, now: Instant) -> bool {
    let due = {
        let s = wb.lsp.0.borrow();
        s.hover_rest.as_ref().filter(|r| !r.sent && r.due <= now).map(|r| (r.doc, r.offset))
    };
    let mut did = due.is_some();
    if let Some((doc, off)) = due {
        request(wb, doc, off, false);
    }
    // F8 into another file: show the marker once it is loaded.
    let marker = wb.lsp.0.borrow().marker_pending.clone();
    if let Some((path, pos, deadline)) = marker {
        if now > deadline {
            wb.lsp.0.borrow_mut().marker_pending = None;
        } else if let Some(id) = wb.docs.by_host_path(&path.normalized())
            && wb.docs.get(id).is_some_and(|d| d.is_ready())
            && wb.active_doc_id() == Some(id)
            && wb.lsp.0.borrow().docs.contains_key(&id)
        {
            wb.lsp.0.borrow_mut().marker_pending = None;
            let off = wb.docs.get(id).map(|d| d.buffer.lsp_to_offset(pos.0, pos.1)).unwrap_or(0);
            show_diagnostics_at(wb, _cx, id, off);
            did = true;
        }
    }
    did
}

pub fn on_response(wb: &mut Workbench, _cx: &mut Cx, p: Pending, result: Value) {
    let Pending::Hover { doc, version, offset, epoch } = p else { return };
    let rc = super::rc(wb);
    let (keyboard, word) = {
        let s = rc.borrow();
        let Some(r) = s.hover_rest.as_ref() else { return };
        if r.epoch != epoch {
            return;
        }
        if s.docs.get(&doc).map(|t| t.version) != Some(version) {
            return; // stale
        }
        (r.keyboard, r.word.clone())
    };
    let hover: Option<Hover> = serde_json::from_value(result).ok().flatten();
    let (mut blocks, range) = {
        let s = rc.borrow();
        (diag_blocks(&super::diagnostics::at_offset(&s, doc, offset), &s), word)
    };
    let mut range = range;
    if let Some(h) = hover {
        let t = ferrum_lsp::markup::hover_text(&h);
        if !t.is_empty() {
            if !blocks.is_empty() {
                blocks.push(Block::Rule);
            }
            blocks.extend(if t.is_markdown { markdown::parse(&t.value) } else { markdown::plain(&t.value) });
        }
        if let (Some(r), Some(d)) = (h.range, wb.docs.get(doc)) {
            let a = d.buffer.lsp_to_offset(r.start.line, r.start.character);
            let b = d.buffer.lsp_to_offset(r.end.line, r.end.character);
            if a <= offset && offset <= b {
                range = a..b;
            }
        }
    }
    if blocks.is_empty() {
        return;
    }
    show(wb, doc, range, blocks, keyboard);
}

pub fn after_input(wb: &mut Workbench, changed: bool) {
    let mut s = wb.lsp.0.borrow_mut();
    if changed || s.hover.as_ref().is_some_and(|h| h.keyboard) {
        s.hover = None;
        s.hover_rest = None;
    }
}

pub fn dump(s: &LspState) -> Value {
    match &s.hover {
        None => Value::Null,
        Some(h) => {
            let text: Vec<String> = h
                .blocks
                .iter()
                .map(|b| match b {
                    Block::Para(sp) | Block::Heading(_, sp) | Block::Quote(sp) | Block::Item { spans: sp, .. } => {
                        sp.iter().map(|x| x.text.as_str()).collect::<String>()
                    }
                    Block::Code { text, .. } => text.clone(),
                    Block::Table { header, rows, .. } => {
                        let row = |cells: &[Vec<crate::lsp::markdown::Span>]| {
                            cells.iter().map(|c| c.iter().map(|x| x.text.as_str()).collect::<String>()).collect::<Vec<_>>().join("\t")
                        };
                        std::iter::once(row(header)).chain(rows.iter().map(|r| row(r))).collect::<Vec<_>>().join("\n")
                    }
                    Block::Rule => "---".into(),
                })
                .collect();
            json!({ "text": text.join("\n"), "keyboard": h.keyboard, "above": h.above })
        }
    }
}

// ---------------------------------------------------------------------------- mouse

pub fn mouse_event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let rc = super::rc(wb);
    let hover_rect = rc.borrow().hover.as_ref().map(|h| h.rect).filter(|r| r.w > 0.0);
    match ev {
        Event::Scroll { delta, pos, .. } => {
            if let Some(r) = hover_rect
                && r.contains(*pos)
            {
                if let Some(h) = rc.borrow_mut().hover.as_mut() {
                    let content = h.laid.as_ref().map(|l| l.height).unwrap_or(0.0);
                    let vis = (r.h - 16.0).max(0.0);
                    h.scroll = (h.scroll + delta.y).clamp(0.0, (content - vis).max(0.0));
                }
                cx.request_redraw();
                return true;
            }
            let mut s = rc.borrow_mut();
            s.hover = None;
            s.hover_rest = None;
            false
        }
        Event::MouseDown { pos, button, .. } => {
            if let Some(r) = hover_rect
                && r.contains(*pos)
                && *button == MouseButton::Left
            {
                return true;
            }
            let mut s = rc.borrow_mut();
            s.hover = None;
            s.hover_rest = None;
            false
        }
        Event::MouseMove { pos, mods } => {
            if let Some(r) = hover_rect
                && r.inset(-4.0).contains(*pos)
            {
                return true;
            }
            if wb.drag.is_some() || mods.ctrl {
                return false;
            }
            let m = wb.m;
            let hit = (|| {
                let g = wb.groups.get(wb.active_group)?;
                let v = g.active_view()?;
                if !v.geo.text.contains(*pos) || v.find.hit(*pos).is_some() || wb.quick.is_some() {
                    return None;
                }
                let d = wb.docs.get(v.doc)?;
                if !d.is_ready() {
                    return None;
                }
                let off = v.offset_at(d, *pos, &m);
                // Past the end of the line is not "over" text.
                let (row, sub) = v.dm.line_at_row(v.vrow_at_y(pos.y, &m), d.buffer.len_lines() as u32);
                let l = v.lines.iter().find(|l| l.row == row && l.sub == sub)?;
                let x = pos.x - v.geo.text.x + v.scroll_x;
                let end = if l.wrapped { l.win_x + l.shaped.width() } else { l.end_x() };
                if x > end + v.geo.adv * 0.5 {
                    return None;
                }
                let word = d.buffer.word_range_at(off).filter(|w| w.start <= off && off < w.end).unwrap_or(off..off + 1);
                Some((v.doc, off, word))
            })();
            let mut s = rc.borrow_mut();
            match hit {
                Some((doc, off, word)) => {
                    let keep_hover = s.hover.as_ref().is_some_and(|h| h.doc == doc && (h.range.start <= off && off <= h.range.end || h.keyboard));
                    if !keep_hover {
                        s.hover = None;
                    }
                    let same = s.hover_rest.as_ref().is_some_and(|r| r.doc == doc && r.word == word);
                    if !same && !keep_hover {
                        let epoch = s.next_epoch();
                        s.hover_rest = Some(RestState { doc, offset: off, word, due: Instant::now() + REST, sent: false, epoch, keyboard: false });
                        drop(s);
                        wb.timers.request(cx, REST, TIMER_HOVER);
                    }
                }
                None => {
                    s.hover_rest = None;
                    if s.hover.as_ref().is_some_and(|h| !h.keyboard) {
                        s.hover = None;
                        cx.request_redraw();
                    }
                }
            }
            false
        }
        Event::MouseLeave => {
            let mut s = rc.borrow_mut();
            s.hover_rest = None;
            false
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------- overlay

pub struct HoverOverlay {
    pub lsp: Rc<RefCell<LspState>>,
    pub epoch: u64,
}

const PAD: f32 = 8.0;

impl EditorOverlay for HoverOverlay {
    fn doc(&self) -> DocId {
        self.lsp.try_borrow().ok().and_then(|s| s.hover.as_ref().map(|h| h.doc)).unwrap_or(DocId::MAX)
    }
    fn anchor(&self) -> usize {
        self.lsp.try_borrow().ok().and_then(|s| s.hover.as_ref().map(|h| h.anchor)).unwrap_or(0)
    }
    fn prefer_above(&self) -> bool {
        self.lsp.try_borrow().ok().and_then(|s| s.hover.as_ref().map(|h| h.above)).unwrap_or(true)
    }
    fn is_closed(&self) -> bool {
        self.lsp.try_borrow().map(|s| !s.hover.as_ref().is_some_and(|h| h.epoch == self.epoch)).unwrap_or(false)
    }
    fn context_keys(&self, keys: &mut ContextKeys) {
        keys.set("editorHoverVisible", true);
    }

    fn size(&self, cx: &mut Cx, th: &UiTheme, m: &Metrics) -> Size {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return Size::ZERO };
        let Some(h) = s.hover.as_mut() else { return Size::ZERO };
        if h.laid.is_none() {
            let fg = th.get("editorHoverWidget.foreground", th.editor_fg);
            let st = markdown::Style { th, m, fg, default_lang: h.lang };
            h.laid = Some(markdown::layout(cx, &h.blocks, &st, m.px(520.0)));
        }
        let laid = h.laid.as_ref().map(|l| (l.width, l.height)).unwrap_or((0.0, 0.0));
        let pad = m.px(PAD);
        let want = laid.1 + pad * 2.0;
        // Room above / below the anchor line (title bar and status bar excluded).
        let top_limit = m.px(40.0);
        let bottom_limit = h.win_h - m.px(26.0);
        let room_above = h.anchor_y - top_limit - 2.0;
        let room_below = bottom_limit - (h.anchor_y + h.line_h) - 2.0;
        h.above = want <= room_above || room_above >= room_below;
        let room = if h.above { room_above } else { room_below };
        h.max_h = room.clamp(m.px(40.0), m.px(420.0));
        Size::new(laid.0 + pad * 2.0, want.min(h.max_h))
    }

    fn paint(&mut self, scene: &mut Scene, _cx: &mut Cx, rect: Rect, th: &UiTheme, m: &Metrics) {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return };
        let Some(h) = s.hover.as_mut() else { return };
        // Keep a 1px gap between the hover and the hovered line.
        let rect = if h.above { Rect::new(rect.x, rect.y - 1.0, rect.w, rect.h) } else { Rect::new(rect.x, rect.y + 1.0, rect.w, rect.h) };
        h.rect = rect;
        markdown::frame(scene, rect, th);
        let pad = m.px(PAD);
        if let Some(l) = &h.laid {
            let inner = rect.inset(1.0);
            markdown::paint(scene, l, Point::new(rect.x + pad, rect.y + pad), h.scroll, inner);
            let vis = rect.h - pad * 2.0;
            if l.height > vis + 0.5 {
                let track = rect.h - 4.0;
                let th_h = (track * vis / l.height).max(m.px(16.0));
                let max = l.height - vis;
                let y = rect.y + 2.0 + (track - th_h) * (h.scroll / max).clamp(0.0, 1.0);
                scene.fill_rounded(Rect::new(rect.right() - m.px(6.0), y, m.px(4.0), th_h), m.px(2.0), th.slider_hover);
            }
        }
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, _cx: &mut Cx, _rect: Rect) -> bool {
        if let Event::KeyDown { key: Key::Escape, .. } = ev
            && self.lsp.borrow().hover.as_ref().is_some_and(|h| h.epoch == self.epoch)
        {
            close(wb);
            return true;
        }
        false
    }
}
