//! Signature help: on trigger characters (`(` `,`), re-triggered while typing inside
//! the call, and ctrl+shift+space. The active parameter is highlighted.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::markdown::{self, Block, Laid, Span};
use super::state::{LspState, Pending, TIMER_SIGNATURE};
use crate::docs::DocId;
use crate::editor::ext::EditorOverlay;
use crate::keymap::ContextKeys;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::{Cx, Event, FontId, Key, Point, Rect, Scene, Size, TextStyle};
use ferrum_lsp::lsp_types::{Documentation, ParameterLabel, SignatureHelp};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const RETRIGGER: Duration = Duration::from_millis(60);

pub struct SigState {
    pub doc: DocId,
    pub epoch: u64,
    pub anchor: usize,
    pub help: Option<SignatureHelp>,
    pub active: usize,
    pub laid: Option<(Laid, f32)>,
    pub rect: Rect,
    pub due: Option<Instant>,
    pub req_epoch: u64,
    pub shown: bool,
}

fn chars(s: &LspState, doc: DocId) -> (Vec<String>, Vec<String>) {
    let p = s.caps_for_doc(doc).and_then(|c| c.signature_help_provider.clone());
    match p {
        Some(p) => (p.trigger_characters.unwrap_or_default(), p.retrigger_characters.unwrap_or_default()),
        None => (Vec::new(), Vec::new()),
    }
}

/// ctrl+shift+space.
pub fn trigger(wb: &mut Workbench) {
    let Some(doc) = wb.active_doc_id() else { return };
    if !super::has_cap(wb, doc, |c| c.signature_help_provider.is_some()) {
        super::no_provider(wb, "signature help");
        return;
    }
    request(wb, doc);
}

fn request(wb: &mut Workbench, doc: DocId) {
    let Some((uri, version)) = wb.lsp.0.borrow().docs.get(&doc).map(|t| (t.uri.clone(), t.version)) else { return };
    let Some(head) = wb.active_view().map(|v| v.sels.primary().head) else { return };
    let Some(pos) = super::lsp_pos(wb, doc, head) else { return };
    let epoch = {
        let mut s = wb.lsp.0.borrow_mut();
        let epoch = s.next_epoch();
        match s.signature.as_mut() {
            Some(sg) if sg.doc == doc => {
                sg.req_epoch = epoch;
                sg.due = None;
            }
            _ => {
                s.signature = Some(SigState {
                    doc,
                    epoch,
                    anchor: head,
                    help: None,
                    active: 0,
                    laid: None,
                    rect: Rect::ZERO,
                    due: None,
                    req_epoch: epoch,
                    shown: false,
                })
            }
        }
        epoch
    };
    super::request(wb, doc, Pending::Signature { doc, version, epoch }, |c| c.signature_help(&uri, pos));
}

pub fn close(wb: &mut Workbench) {
    wb.lsp.0.borrow_mut().signature = None;
}

pub fn after_input(wb: &mut Workbench, cx: &mut Cx, changed: bool, typed: Option<&str>) {
    let Some((doc, head)) = wb.active_doc_view().map(|(d, v)| (d.id, v.sels.primary().head)) else {
        close(wb);
        return;
    };
    let (trig, retrig, open, anchor_row_ok) = {
        let s = wb.lsp.0.borrow();
        if !s.docs.contains_key(&doc) {
            return;
        }
        let (t, r) = chars(&s, doc);
        let open = s.signature.as_ref().filter(|sg| sg.doc == doc);
        let row_ok = open.is_some_and(|sg| {
            wb.docs.get(doc).is_some_and(|d| d.buffer.row_of(sg.anchor.min(d.buffer.len_bytes())) == d.buffer.row_of(head) && head + 1 >= sg.anchor)
        });
        (t, r, open.is_some(), row_ok)
    };
    if open && !anchor_row_ok {
        close(wb);
        return;
    }
    if changed
        && let Some(t) = typed
        && (trig.iter().any(|c| t.starts_with(c.as_str()) || t.ends_with(c.as_str()))
            || open && retrig.iter().any(|c| t.starts_with(c.as_str())))
    {
        request(wb, doc);
        return;
    }
    if open {
        if let Some(sg) = wb.lsp.0.borrow_mut().signature.as_mut() {
            sg.due = Some(Instant::now() + RETRIGGER);
        }
        wb.timers.request(cx, RETRIGGER, TIMER_SIGNATURE);
    }
}

pub fn run_due(wb: &mut Workbench, _cx: &mut Cx, now: Instant) -> bool {
    let due = wb.lsp.0.borrow().signature.as_ref().filter(|s| s.due.is_some_and(|d| d <= now)).map(|s| s.doc);
    if let Some(doc) = due {
        if let Some(sg) = wb.lsp.0.borrow_mut().signature.as_mut() {
            sg.due = None;
        }
        request(wb, doc);
        return true;
    }
    false
}

pub fn on_response(wb: &mut Workbench, cx: &mut Cx, p: Pending, result: Value) {
    let Pending::Signature { doc, version, epoch } = p else { return };
    let rc = super::rc(wb);
    let help: Option<SignatureHelp> = serde_json::from_value(result).ok().flatten();
    let show = {
        let mut s = rc.borrow_mut();
        let cur = s.docs.get(&doc).map(|t| t.version);
        let Some(sg) = s.signature.as_mut() else { return };
        if sg.req_epoch != epoch || sg.doc != doc {
            return;
        }
        let _ = (cur, version);
        match help.filter(|h| !h.signatures.is_empty()) {
            None => {
                s.signature = None;
                return;
            }
            Some(h) => {
                let keep = sg.help.as_ref().map(|old| old.signatures.len() == h.signatures.len()).unwrap_or(false);
                sg.active = if keep { sg.active.min(h.signatures.len() - 1) } else { h.active_signature.unwrap_or(0) as usize };
                sg.active = sg.active.min(h.signatures.len() - 1);
                sg.help = Some(h);
                sg.laid = None;
                let first = !sg.shown;
                sg.shown = true;
                first.then_some(sg.epoch)
            }
        }
    };
    if let Some(g) = show {
        wb.show_overlay(Box::new(SignatureOverlay { lsp: rc, epoch: g }));
    }
    cx.request_redraw();
}

pub fn dump(s: &LspState) -> Value {
    match s.signature.as_ref().and_then(|sg| sg.help.as_ref().map(|h| (sg, h))) {
        None => Value::Null,
        Some((sg, h)) => {
            let sig = &h.signatures[sg.active.min(h.signatures.len() - 1)];
            let (label, param) = label_parts(h, sg.active);
            json!({ "label": sig.label, "activeParameter": param.map(|r| label[r].to_string()), "count": h.signatures.len() })
        }
    }
}

/// The active signature label and the byte range of its active parameter.
fn label_parts(h: &SignatureHelp, active: usize) -> (String, Option<std::ops::Range<usize>>) {
    let sig = &h.signatures[active.min(h.signatures.len() - 1)];
    let label = sig.label.clone();
    let ap = sig.active_parameter.or(h.active_parameter).unwrap_or(0) as usize;
    let range = sig.parameters.as_ref().and_then(|ps| ps.get(ap)).and_then(|p| match &p.label {
        ParameterLabel::Simple(s) => {
            // First occurrence after the opening paren.
            let from = label.find('(').unwrap_or(0);
            label[from..].find(s.as_str()).map(|i| from + i..from + i + s.len())
        }
        ParameterLabel::LabelOffsets([a, b]) => {
            let to_byte = |u: u32| -> usize {
                let mut units = 0u32;
                for (i, ch) in label.char_indices() {
                    if units >= u {
                        return i;
                    }
                    units += ch.len_utf16() as u32;
                }
                label.len()
            };
            Some(to_byte(*a)..to_byte(*b))
        }
    });
    (label, range)
}

fn doc_blocks(d: &Documentation) -> Vec<Block> {
    let r = ferrum_lsp::markup::documentation_text(d);
    if r.is_empty() {
        return Vec::new();
    }
    if r.is_markdown { markdown::parse(&r.value) } else { markdown::plain(&r.value) }
}

pub struct SignatureOverlay {
    pub lsp: Rc<RefCell<LspState>>,
    pub epoch: u64,
}

impl SignatureOverlay {
    fn layout(&self, sg: &mut SigState, cx: &mut Cx, th: &UiTheme, m: &Metrics) -> Option<(Laid, f32)> {
        let h = sg.help.as_ref()?;
        if let Some(l) = &sg.laid {
            return Some(l.clone());
        }
        let fg = th.get("editorHoverWidget.foreground", th.editor_fg);
        let hl = th.get("editorHoverWidget.highlightForeground", th.list_highlight_fg);
        let st = markdown::Style { th, m, fg, default_lang: None };
        let (label, prange) = label_parts(h, sg.active);
        let mut spans = Vec::new();
        let counter = if h.signatures.len() > 1 { format!("{}/{}  ", sg.active + 1, h.signatures.len()) } else { String::new() };
        if !counter.is_empty() {
            spans.push(Span { text: counter, color: Some(th.desc_fg), ..Default::default() });
        }
        match prange {
            Some(r) if r.start <= r.end && r.end <= label.len() => {
                spans.push(Span::plain(&label[..r.start]));
                spans.push(Span { text: label[r.clone()].to_string(), bold: true, color: Some(hl), ..Default::default() });
                spans.push(Span::plain(&label[r.end..]));
            }
            _ => spans.push(Span::plain(&label)),
        }
        let max_w = m.px(560.0);
        let mut laid = Laid::default();
        let mut y = 0.0;
        let line_h = (m.editor_font * 1.5).round();
        markdown::wrap_spans(cx, &spans, &st, FontId::MONO, m.editor_font, max_w, 0.0, m.px(16.0), line_h, &mut y, &mut laid);
        // Underline the active parameter.
        let label_h = y;
        let sig = &h.signatures[sg.active.min(h.signatures.len() - 1)];
        let ap = sig.active_parameter.or(h.active_parameter).unwrap_or(0) as usize;
        let mut docs: Vec<Block> = Vec::new();
        if let Some(pd) = sig.parameters.as_ref().and_then(|ps| ps.get(ap)).and_then(|p| p.documentation.as_ref()) {
            docs.extend(doc_blocks(pd));
        }
        if let Some(sd) = &sig.documentation {
            let b = doc_blocks(sd);
            if !b.is_empty() {
                if !docs.is_empty() {
                    docs.push(Block::Rule);
                }
                docs.extend(b);
            }
        }
        if !docs.is_empty() {
            let mut rest = markdown::layout(cx, &docs, &st, max_w);
            let off = label_h + m.px(8.0);
            laid.rects.push((Rect::new(0.0, label_h + m.px(3.0), -1.0, 1.0), th.widget_border));
            for l in rest.lines.iter_mut() {
                l.y += off;
            }
            for (r, _) in rest.rects.iter_mut() {
                r.y += off;
            }
            laid.width = laid.width.max(rest.width);
            laid.lines.extend(rest.lines);
            laid.rects.extend(rest.rects);
            laid.height = off + rest.height;
        } else {
            laid.height = label_h;
        }
        let w = laid.width;
        for (r, _) in laid.rects.iter_mut() {
            if r.w < 0.0 {
                r.w = w;
            }
        }
        let _ = TextStyle::default();
        sg.laid = Some((laid, label_h));
        sg.laid.clone()
    }
}

impl EditorOverlay for SignatureOverlay {
    fn doc(&self) -> DocId {
        self.lsp.try_borrow().ok().and_then(|s| s.signature.as_ref().map(|h| h.doc)).unwrap_or(DocId::MAX)
    }
    fn anchor(&self) -> usize {
        self.lsp.try_borrow().ok().and_then(|s| s.signature.as_ref().map(|h| h.anchor)).unwrap_or(0)
    }
    fn prefer_above(&self) -> bool {
        true
    }
    fn is_closed(&self) -> bool {
        self.lsp.try_borrow().map(|s| !s.signature.as_ref().is_some_and(|h| h.epoch == self.epoch)).unwrap_or(false)
    }
    fn context_keys(&self, keys: &mut ContextKeys) {
        keys.set("parameterHintsVisible", true);
    }
    fn size(&self, cx: &mut Cx, th: &UiTheme, m: &Metrics) -> Size {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return Size::ZERO };
        let Some(sg) = s.signature.as_mut() else { return Size::ZERO };
        let Some((l, _)) = self.layout(sg, cx, th, m) else { return Size::ZERO };
        let pad = m.px(8.0);
        Size::new(l.width + pad * 2.0, (l.height + pad * 2.0).min(m.px(300.0)))
    }
    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, th: &UiTheme, m: &Metrics) {
        let Ok(mut s) = self.lsp.try_borrow_mut() else { return };
        let Some(sg) = s.signature.as_mut() else { return };
        let Some((l, _)) = self.layout(sg, cx, th, m) else { return };
        let rect = Rect::new(rect.x, rect.y - 2.0, rect.w, rect.h);
        sg.rect = rect;
        markdown::frame(scene, rect, th);
        let pad = m.px(8.0);
        markdown::paint(scene, &l, Point::new(rect.x + pad, rect.y + pad), 0.0, rect.inset(1.0));
    }
    fn event(&mut self, wb: &mut Workbench, ev: &Event, _cx: &mut Cx, _rect: Rect) -> bool {
        let Event::KeyDown { key, mods, .. } = ev else { return false };
        let completion_open = self.lsp.borrow().completion.as_ref().is_some_and(|c| c.visible());
        if completion_open || mods.ctrl || mods.alt {
            return false;
        }
        match key {
            Key::Escape => {
                close(wb);
                true
            }
            Key::Up | Key::Down => {
                let mut s = self.lsp.borrow_mut();
                let Some(sg) = s.signature.as_mut() else { return false };
                let n = sg.help.as_ref().map(|h| h.signatures.len()).unwrap_or(0);
                if n < 2 {
                    return false;
                }
                sg.active = if *key == Key::Down { (sg.active + 1) % n } else { (sg.active + n - 1) % n };
                sg.laid = None;
                true
            }
            _ => false,
        }
    }
}
