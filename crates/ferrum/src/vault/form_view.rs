//! Painting the template form at the top of the Agent Customizations view, and its keyboard
//! and mouse input (the Add MCP Server form is the model).
//!
//! * The layout is a pure function of the form, this state, the metrics and the width
//!   ([`layout`]): [`height`] and [`paint`] use the same one, so the form's height is known
//!   before it is painted. Text wraps by a character estimate, as the view's detail lines do.
//! * Only the focused row has a live control (one `TextInput`, one `TextArea`); the other
//!   rows are painted from the model's values. Every change of a text row goes through
//!   `forms::form_set` (so the plain-HTTP question and the refusals apply; called directly,
//!   so `vault.form.set` can stay test-only); the `.add` rows set on Enter.
//! * The OpenAPI row: its value and note as text, its four buttons on a wrapped line.
//! * No timer: the caret is the `TextInput` / `TextArea` one, as everywhere in the view.
//! * Auth rows are field NAMES; no secret is ever in the form. A key pasted into a name box
//!   leaves the live control too (form fix): the control is emptied when the focus moves
//!   (the row's value is loaded again on focus), and an `.add` row refused for a key is
//!   emptied, undo history included.

use super::forms::{self, FieldKind, FormRow, TemplateForm};
use super::st;
use crate::icons::{self, Icon};
use crate::quick_input::QuickItem;
use crate::view_kit::{self, Glyph, TextArea};
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Cx, Event, FontId, Key, Point, Rect, RectStyle, Scene};
use serde_json::{Value, json};

/// A hit target of the form.
#[derive(Clone, Debug, PartialEq)]
pub enum FHit {
    /// A row's control (its field id).
    Row(String),
    Save,
    Cancel,
    /// The More switch.
    More,
}

/// The template form's view state.
#[derive(Default)]
pub struct FormView {
    /// The live control of the focused text or number row.
    input: TextInput,
    /// The live control of the focused multi-line row.
    area: TextArea,
    /// The focused row's field id, or `save` / `cancel`.
    pub focus: Option<String>,
    /// Escape left the field: the form still takes the next key (a second Escape cancels).
    armed: bool,
    /// The scroll offset of a form taller than its area.
    pub scroll: f32,
    /// The view's width (set by the view before [`height`]).
    pub width: f32,
    /// The hit hovered in the last frame (set by the view).
    pub hover: Option<FHit>,
    /// The form this state belongs to ([`TemplateForm::id`]).
    form_id: Option<u64>,
    /// The row whose value is in the live control, and the form's `rev` it matches.
    loaded: Option<(String, u64)>,
    /// The focus the scroll was last brought to.
    scrolled_for: Option<String>,
    /// The focus's place among the stops (to land near it when its row goes away).
    focus_index: usize,
    /// The frame (`Workbench::frame_count`) of the last paint: an anchored pick of the form
    /// closes when the form was not painted in its frame.
    painted: u64,
    /// The last paint: each row's rect, Save's and Cancel's (window coordinates).
    rects: Vec<(String, Rect)>,
    save: Option<Rect>,
    cancel: Option<Rect>,
    /// The last paint's area height and content height (the scroll's end).
    area_h: f32,
    content_h: f32,
    /// The last paint's scrolling part (a click outside it is not the text control's).
    body: Rect,
}

const SAVE: &str = "save";
const CANCEL: &str = "cancel";
const MORE: &str = "more";

// ------------------------------------------------------------------ layout

#[derive(Clone, Debug)]
enum Piece {
    Title(String),
    Label(String),
    Hint(String),
    Error(String),
    Row(FormRow),
    /// A fixed or secret header's line: its text (the row is its remove button).
    Value(String),
    Save,
    Cancel,
}

/// A piece of the form; `rect` in content coordinates (x from the area's left, y from the
/// form's top). `hit` is the row's target.
#[derive(Clone, Debug)]
struct Placed {
    rect: Rect,
    piece: Piece,
    hit: Option<(Rect, FHit)>,
    /// In the footer (Save, Cancel and the error of no row), which does not scroll; `rect`
    /// is then from the footer's top.
    footer: bool,
}

struct Lay<'a> {
    m: &'a Metrics,
    out: Vec<Placed>,
    y: f32,
    x0: f32,
    w: f32,
    chars: usize,
    footer: bool,
}

impl Lay<'_> {
    fn put(&mut self, rect: Rect, piece: Piece, hit: Option<(Rect, FHit)>) {
        self.out.push(Placed { rect, piece, hit, footer: self.footer });
    }
    /// Lines of small text (a hint, an error) at `x`, one under another.
    fn lines(&mut self, x: f32, text: &str, error: bool) {
        let w = self.x0 + self.w - x;
        let chars = ((w / (self.m.ui_small * 0.55)).max(10.0) as usize).min(self.chars.max(10));
        for l in wrap(text, chars) {
            let r = Rect::new(x, self.y, w, self.m.px(16.0));
            self.put(r, if error { Piece::Error(l) } else { Piece::Hint(l) }, None);
            self.y += self.m.px(16.0);
        }
    }
}

/// Word-wrap `text` at `n` characters a line (a longer word is cut).
pub(super) fn wrap(text: &str, n: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let mut word = word.to_string();
        while word.chars().count() > n {
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            let cut: String = word.chars().take(n).collect();
            word = word.chars().skip(n).collect();
            out.push(cut);
        }
        let len = line.chars().count() + usize::from(!line.is_empty()) + word.chars().count();
        if !line.is_empty() && len > n {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// The hint painted under a row (the model's, the Variables one with what it takes).
fn hint(r: &FormRow) -> String {
    if r.id == "vars" { format!("Comma-separated, used as {{name}} in base URLs. {}", r.hint) } else { r.hint.clone() }
}

/// The placeholder of a text row: the environment's base URL override and a path rule's pattern, whose labels are
/// not painted (the other rows have their label above and their hint below).
fn placeholder(r: &FormRow) -> &'static str {
    if r.id.starts_with("env.") && r.id.ends_with(".base_url") {
        "Base URL override"
    } else if r.id.starts_with("path_rules.") && r.id.ends_with(".path") {
        "/path"
    } else {
        ""
    }
}

/// The lines a multi-line control shows for `text` (1 to 8).
fn area_lines(text: &str) -> usize {
    text.split('\n').count().clamp(1, 8)
}

fn hit_of(r: &FormRow) -> FHit {
    if r.id == MORE { FHit::More } else { FHit::Row(r.id.clone()) }
}

/// The form's pieces, the height of its rows (they scroll) and of its footer (it does not).
fn layout(f: &TemplateForm, fv: &FormView, m: &Metrics, width: f32) -> (Vec<Placed>, f32, f32) {
    let pad = m.px(8.0);
    let gap = m.px(6.0);
    let lh = m.px(24.0);
    let label_h = m.px(18.0);
    let line_h = m.px(22.0);
    let w = (width - pad * 2.0).max(m.px(80.0));
    let chars = ((w / (m.ui_small * 0.55)).max(10.0)) as usize;
    let mut l = Lay { m, out: Vec::new(), y: 0.0, x0: pad, w, chars, footer: false };
    let title = match &f.original {
        Some(n) => format!("Edit {n}"),
        None => "New connection template".to_string(),
    };
    l.put(Rect::new(0.0, 0.0, width, m.px(22.0)), Piece::Title(title), None);
    l.y = m.px(22.0) + gap;
    let error = f.error.clone();
    let rows = f.rows();
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let error_of = |id: &str| error.as_ref().filter(|(e, _)| e == id).map(|(_, m)| m.clone());
    let mut i = 0;
    let mut env_label = false;
    let mut methods_done = false;
    let mut rules_label = false;
    while i < rows.len() {
        let r = &rows[i];
        let x = pad + r.indent.min(1) as f32 * m.px(12.0);
        let cw = pad + w - x;
        if r.id.starts_with("path_rules.") && !rules_label {
            rules_label = true;
            l.put(Rect::new(pad, l.y, w, label_h), Piece::Label("Path rules".into()), None);
            l.y += label_h;
        }
        // a path rule: its method, pattern, decision and Remove on one line; in a narrow
        // side bar the pattern goes to a line of its own. What the form says about the
        // rule (or its refusal) is under it.
        if let Some(n) = r.id.strip_prefix("path_rules.").and_then(|s| s.strip_suffix(".method")) {
            let prefix = format!("path_rules.{n}.");
            let part = |what: &str| rows.iter().find(|x| x.id == format!("{prefix}{what}"));
            let b = m.px(22.0);
            let (method_w, then_w) = (m.px(84.0), m.px(72.0));
            let one_line = cw >= m.px(120.0) + method_w + then_w + b + gap * 3.0;
            let mr = Rect::new(x, l.y, method_w.min(cw), lh);
            l.put(mr, Piece::Row(r.clone()), Some((mr, hit_of(r))));
            let path_r = if one_line { Rect::new(mr.right() + gap, l.y, cw - method_w - then_w - b - gap * 3.0, lh) } else { Rect::new(x, l.y + lh + m.px(4.0), cw, lh) };
            if let Some(p) = part("path") {
                l.put(path_r, Piece::Row(p.clone()), Some((path_r, hit_of(p))));
            }
            let then_x = if one_line { path_r.right() + gap } else { mr.right() + gap };
            if let Some(p) = part("then") {
                let tr = Rect::new(then_x, l.y, then_w, lh);
                l.put(tr, Piece::Row(p.clone()), Some((tr, hit_of(p))));
            }
            if let Some(p) = part("remove") {
                let rr = Rect::new(pad + w - b, l.y + (lh - b) * 0.5, b, b);
                l.put(rr, Piece::Row(p.clone()), Some((rr, hit_of(p))));
            }
            l.y += if one_line { lh } else { lh * 2.0 + m.px(4.0) };
            match error.as_ref().filter(|(e, _)| e.starts_with(&prefix)).map(|(_, m)| m.clone()) {
                Some(e) => l.lines(x, &e, true),
                None => {
                    if let Some(h) = part("path").map(|p| p.hint.clone()).filter(|h| !h.is_empty()) {
                        l.lines(x, &h, false);
                    }
                }
            }
            l.y += gap;
            while i < rows.len() && rows[i].id.starts_with(&prefix) {
                i += 1;
            }
            continue;
        }
        // an environment: name, Protected, reads on one line; its base URL, up, down and
        // remove on the next
        if let Some(n) = r.id.strip_prefix("env.").and_then(|s| s.strip_suffix(".name")) {
            if !env_label {
                env_label = true;
                l.put(Rect::new(pad, l.y, w, label_h), Piece::Label("Environments".into()), None);
                l.y += label_h;
            }
            let prefix = format!("env.{n}.");
            let part = |what: &str| rows.iter().find(|x| x.id == format!("{prefix}{what}"));
            let b = m.px(22.0);
            let reads_w = m.px(70.0);
            let prot_w = m.px(16.0) + m.px(6.0) + 9.0 * m.ui_small * 0.55 + m.px(4.0);
            // a narrow side bar: the reads pick goes to a line of its own
            let one_line = cw >= m.px(48.0) + prot_w + reads_w + gap * 2.0;
            let name_w = if one_line { cw - reads_w - prot_w - gap * 2.0 } else { (cw - prot_w - gap).max(m.px(24.0)) };
            let nr = Rect::new(x, l.y, name_w, lh);
            l.put(nr, Piece::Row(r.clone()), Some((nr, hit_of(r))));
            if let Some(p) = part("protected") {
                let pr = Rect::new(nr.right() + gap, l.y + (lh - line_h) * 0.5, prot_w, line_h);
                l.put(pr, Piece::Row(p.clone()), Some((pr, hit_of(p))));
            }
            if !one_line {
                l.y += lh + m.px(4.0);
            }
            if let Some(p) = part("reads") {
                let rr = if one_line { Rect::new(pad + w - reads_w, l.y, reads_w, lh) } else { Rect::new(x, l.y, reads_w.min(cw), lh) };
                l.put(rr, Piece::Row(p.clone()), Some((rr, hit_of(p))));
            }
            l.y += lh + m.px(4.0);
            let bx = pad + w - b * 3.0 - m.px(4.0);
            if let Some(p) = part("base_url") {
                let br = Rect::new(x, l.y, (bx - gap - x).max(m.px(48.0)), lh);
                l.put(br, Piece::Row(p.clone()), Some((br, hit_of(p))));
            }
            for (k, what) in ["up", "down", "remove"].iter().enumerate() {
                if let Some(p) = part(what) {
                    let rr = Rect::new(bx + m.px(4.0) + k as f32 * b, l.y + (lh - b) * 0.5, b, b);
                    l.put(rr, Piece::Row(p.clone()), Some((rr, hit_of(p))));
                }
            }
            l.y += lh;
            if let Some(e) = error.as_ref().filter(|(e, _)| e.starts_with(&prefix)).map(|(_, m)| m.clone()) {
                l.lines(x, &e, true);
            }
            l.y += gap;
            while i < rows.len() && rows[i].id.starts_with(&prefix) {
                i += 1;
            }
            continue;
        }
        // the OpenAPI document: its value and note, then its buttons on a wrapped line
        if r.id == forms::DOC_ROW {
            l.put(Rect::new(x, l.y, cw, label_h), Piece::Label(r.label.clone()), None);
            l.y += label_h;
            let vh = m.px(18.0);
            for line in wrap(&r.value, chars) {
                l.put(Rect::new(x, l.y, cw, vh), Piece::Value(line), None);
                l.y += vh;
            }
            match error_of(&r.id) {
                Some(e) => l.lines(x, &e, true),
                None if !r.hint.is_empty() => l.lines(x, &r.hint, false),
                None => {}
            }
            l.y += m.px(4.0);
            let bh = m.px(26.0);
            let mut bx = x;
            for b in rows.iter().filter(|b| b.id.starts_with("openapi.")) {
                let bw = (b.label.chars().count() as f32 * m.ui * 0.55 + m.px(20.0)).min(cw);
                if bx > x && bx + bw > x + cw {
                    bx = x;
                    l.y += bh + m.px(4.0);
                }
                let br = Rect::new(bx, l.y, bw, bh);
                l.put(br, Piece::Row(b.clone()), Some((br, hit_of(b))));
                bx += bw + gap;
            }
            l.y += bh + gap;
            i += 1;
            continue;
        }
        if r.id.starts_with("openapi.") {
            i += 1;
            continue;
        }
        // the methods: check boxes on one wrapped line
        if r.id.starts_with("methods.") {
            if !methods_done {
                methods_done = true;
                l.put(Rect::new(pad, l.y, w, label_h), Piece::Label("Methods".into()), None);
                l.y += label_h;
                let cell = m.px(80.0);
                let per = ((w / cell).floor() as usize).max(1);
                let methods: Vec<&FormRow> = rows.iter().filter(|x| x.id.starts_with("methods.")).collect();
                for (k, p) in methods.iter().enumerate() {
                    let cr = Rect::new(pad + (k % per) as f32 * cell, l.y + (k / per) as f32 * line_h, cell, line_h);
                    l.put(cr, Piece::Row((*p).clone()), Some((cr, hit_of(p))));
                }
                l.y += methods.len().div_ceil(per) as f32 * line_h;
                if let Some(e) = error.as_ref().filter(|(e, _)| e.starts_with("methods")).map(|(_, m)| m.clone()) {
                    l.lines(pad, &e, true);
                }
                l.y += gap;
            }
            i += 1;
            continue;
        }
        match &r.kind {
            FieldKind::Switch | FieldKind::Check => {
                let rr = Rect::new(x, l.y, cw, line_h);
                l.put(rr, Piece::Row(r.clone()), Some((rr, hit_of(r))));
                l.y += line_h;
            }
            FieldKind::Button => {
                // a fixed or secret header: its text and a remove button
                let b = m.px(22.0);
                l.put(Rect::new(x, l.y, cw - b - gap, line_h), Piece::Value(r.value.clone()), None);
                let br = Rect::new(pad + w - b, l.y, b, b);
                l.put(br, Piece::Row(r.clone()), Some((br, hit_of(r))));
                l.y += line_h;
            }
            kind => {
                let lr = Rect::new(x, l.y, cw, label_h);
                l.put(lr, Piece::Label(r.label.clone()), None);
                l.y += label_h;
                let h = match kind {
                    FieldKind::MultiLine => {
                        let text = if fv.focus.as_deref() == Some(r.id.as_str()) { fv.area.text() } else { r.value.as_str() };
                        area_lines(text) as f32 * m.px(18.0) + m.px(6.0)
                    }
                    _ => lh,
                };
                let cwid = if matches!(kind, FieldKind::Pick(_)) { cw.min(m.px(160.0)) } else { cw };
                let cr = Rect::new(x, l.y, cwid, h);
                l.put(cr, Piece::Row(r.clone()), Some((lr.union(&cr), hit_of(r))));
                l.y += h;
            }
        }
        // the error takes the hint's place (as VS Code's input validation does)
        match error_of(&r.id) {
            Some(e) => l.lines(x, &e, true),
            None => {
                let h = hint(r);
                if !h.is_empty() {
                    l.lines(x, &h, false);
                }
            }
        }
        l.y += gap;
        i += 1;
    }
    // the footer: an error of no row (a service failure, "Loading connections...") by the
    // buttons, Save and Cancel
    let body_h = l.y;
    l.footer = true;
    l.y = m.px(4.0);
    if let Some((field, msg)) = &error
        && !ids.contains(&field.as_str())
        && !field.starts_with("env.")
        && !field.starts_with("methods")
    {
        l.lines(pad, msg, true);
        l.y += m.px(2.0);
    }
    let bh = m.px(26.0);
    let bw = (w - gap) / 2.0;
    let sr = Rect::new(pad, l.y, bw, bh);
    l.put(sr, Piece::Save, Some((sr, FHit::Save)));
    let cr = Rect::new(sr.right() + gap, l.y, bw, bh);
    l.put(cr, Piece::Cancel, Some((cr, FHit::Cancel)));
    l.y += bh + m.px(10.0);
    (l.out, body_h, l.y)
}

// ------------------------------------------------------------------ the focus

fn fv(wb: &mut Workbench) -> &mut FormView {
    &mut st(wb).form_view
}

fn form(wb: &Workbench) -> Option<&TemplateForm> {
    wb.agent.custom.vault.form.as_ref()
}

/// The stops of Tab: every row that can change, then Save and Cancel.
fn stops(f: &TemplateForm) -> Vec<String> {
    let mut v: Vec<String> = f.rows().into_iter().filter(|r| !r.read_only).map(|r| r.id).collect();
    v.push(SAVE.into());
    v.push(CANCEL.into());
    v
}

fn row_of(f: &TemplateForm, id: &str) -> Option<FormRow> {
    f.rows().into_iter().find(|r| r.id == id)
}

/// Focus `id` (a row, `save` or `cancel`; none: nothing).
fn set_focus(wb: &mut Workbench, id: Option<String>) {
    let stops = form(wb).map(stops).unwrap_or_default();
    let v = fv(wb);
    if let Some(i) = id.as_ref().and_then(|id| stops.iter().position(|s| s == id)) {
        v.focus_index = i;
    }
    v.focus = id;
    v.armed = false;
    v.loaded = None;
    // (the next `sync` loads the focused row's value; nothing typed stays behind, nor in undo)
    v.input.set_text("");
    v.input.set_focused(false);
    v.area.set_focused(false);
}

/// Bring this state in line with the open form: a new form starts at its `focus` (or its
/// first row) with no scroll; a focus whose row went away moves to the stop in its place;
/// the focused text row's control holds its value.
fn sync(wb: &mut Workbench) {
    let Some(f) = form(wb) else {
        let v = fv(wb);
        if v.form_id.is_some() {
            *v = FormView { width: v.width, ..FormView::default() };
        }
        return;
    };
    let (id, rev, first) = (f.id(), f.rev, f.focus.clone());
    let stops = stops(f);
    if fv(wb).form_id != Some(id) {
        let w = fv(wb).width;
        *fv(wb) = FormView { width: w, form_id: Some(id), ..FormView::default() };
        set_focus(wb, Some(first.unwrap_or_else(|| stops[0].clone())));
    }
    if let Some(cur) = fv(wb).focus.clone()
        && !stops.contains(&cur)
    {
        let i = fv(wb).focus_index.min(stops.len() - 1);
        set_focus(wb, Some(stops[i].clone()));
    }
    let Some(cur) = fv(wb).focus.clone() else { return };
    let Some(r) = form(wb).and_then(|f| row_of(f, &cur)) else { return };
    let v = fv(wb);
    let fresh = v.loaded.as_ref().is_none_or(|(id, _)| *id != cur);
    let stale = v.loaded.as_ref().is_some_and(|(_, r)| *r != rev);
    let value = if cur.ends_with(".add") { String::new() } else { r.value.clone() };
    match r.kind {
        FieldKind::Text | FieldKind::Number => {
            if fresh || (stale && !cur.ends_with(".add") && v.input.text() != value) {
                v.input.set_text(value);
            }
            v.input.placeholder = placeholder(&r).to_string();
            v.input.set_focused(true);
            v.area.set_focused(false);
        }
        FieldKind::MultiLine => {
            if fresh || (stale && v.area.text() != value) {
                v.area.set_text(&value);
            }
            v.area.max_lines = 8;
            v.area.set_focused(true);
            v.input.set_focused(false);
        }
        _ => {
            v.input.set_focused(false);
            v.area.set_focused(false);
        }
    }
    v.loaded = Some((cur, rev));
}

/// The template form has the keyboard: a row or button is focused, or Escape just left one.
pub fn has_focus(wb: &Workbench) -> bool {
    let v = &wb.agent.custom.vault.form_view;
    form(wb).is_some() && (v.focus.is_some() || v.armed)
}

/// The focus goes elsewhere in the view (the filter, the list, the Add MCP Server form).
pub fn blur(wb: &mut Workbench) {
    set_focus(wb, None);
}

/// Scroll the form by `dy` (the wheel over it).
pub fn scroll_by(wb: &mut Workbench, dy: f32) {
    let v = fv(wb);
    v.scroll = (v.scroll + dy).clamp(0.0, (v.content_h - v.area_h).max(0.0));
}

// ------------------------------------------------------------------ the view's calls

/// The form's height: 0 without a form; at most `max` (the view passes 60 % of its height).
pub fn height(wb: &Workbench, max: f32) -> f32 {
    let Some(f) = form(wb) else { return 0.0 };
    let v = &wb.agent.custom.vault.form_view;
    let (_, body, footer) = layout(f, v, &wb.m, width(wb));
    (body + footer).min(max.max(footer))
}

fn width(wb: &Workbench) -> f32 {
    let w = wb.agent.custom.vault.form_view.width;
    if w > 0.0 { w } else { wb.m.px(300.0) }
}

/// Paint the form in `area` (its [`height`]); returns its hit targets (only the parts in
/// view). `focused`: the view has the keyboard.
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, area: Rect, focused: bool) -> Vec<(Rect, FHit)> {
    sync(wb);
    let Some(f) = form(wb).cloned() else { return Vec::new() };
    fv(wb).width = area.w;
    let frame = wb.frame_count;
    fv(wb).painted = frame;
    if !focused {
        // no caret while the view does not have the keyboard (`event` gives it back)
        let v = fv(wb);
        v.input.set_focused(false);
        v.area.set_focused(false);
    }
    let m = wb.m;
    let th = wb.theme.clone();
    let (pieces, content_h, footer_h) = layout(&f, &wb.agent.custom.vault.form_view, &m, area.w);
    let body = Rect::new(area.x, area.y, area.w, (area.h - footer_h).max(0.0));
    let foot = Rect::new(area.x, body.bottom(), area.w, area.bottom() - body.bottom());
    // keep the focus in view (once per focus change), then clamp
    {
        let v = fv(wb);
        v.body = body;
        v.area_h = body.h;
        v.content_h = content_h;
        if v.scrolled_for != v.focus {
            v.scrolled_for = v.focus.clone();
            let target = v.focus.as_deref().and_then(|id| {
                pieces.iter().filter(|p| !p.footer).find_map(|p| match &p.hit {
                    Some((r, FHit::Row(x))) if x == id => Some(*r),
                    Some((r, FHit::More)) if id == MORE => Some(*r),
                    Some((r, FHit::Save)) if id == SAVE => Some(*r),
                    Some((r, FHit::Cancel)) if id == CANCEL => Some(*r),
                    _ => None,
                })
            });
            if let Some(r) = target {
                if r.y < v.scroll {
                    v.scroll = r.y;
                } else if r.bottom() > v.scroll + body.h {
                    v.scroll = r.bottom() - body.h + m.px(4.0);
                }
            }
        }
        v.scroll = v.scroll.clamp(0.0, (content_h - body.h).max(0.0));
    }
    let (scroll, hover, focus) = {
        let v = &wb.agent.custom.vault.form_view;
        (v.scroll, v.hover.clone(), v.focus.clone())
    };
    let at = |r: Rect, footer: bool| if footer { Rect::new(area.x + r.x, foot.y + r.y, r.w, r.h) } else { Rect::new(area.x + r.x, area.y + r.y - scroll, r.w, r.h) };
    let input_st = view_kit::input_style(&th, &m);
    let mut hits = Vec::new();
    let mut rects = Vec::new();
    let (mut save, mut cancel) = (None, None);
    for p in &pieces {
        let clip = if p.footer { foot } else { body };
        let r = at(p.rect, p.footer);
        if let Some((h, hit)) = &p.hit {
            let h = at(*h, p.footer);
            match hit {
                FHit::Row(id) => rects.push((id.clone(), h)),
                FHit::More => rects.push((MORE.to_string(), h)),
                FHit::Save => save = Some(h),
                FHit::Cancel => cancel = Some(h),
            }
            if h.intersects(&clip) {
                hits.push((h.intersect(&clip), hit.clone()));
            }
        }
        if !r.intersects(&clip) {
            continue;
        }
        scene.push_clip(clip);
        let hovered = p.hit.as_ref().is_some_and(|(_, h)| hover.as_ref() == Some(h));
        match &p.piece {
            Piece::Title(t) => {
                scene.fill_rect(r, th.section_header_bg);
                let l = view_kit::ellipsize(cx, t, crate::workbench::UI_SEMIBOLD, m.ui_small, r.w - m.px(28.0), th.section_header_fg);
                scene.draw_text_line(&l, Point::new(r.x + m.px(20.0), r.y), r.h);
            }
            Piece::Label(t) => text(scene, cx, t, m.ui_small, th.desc_fg, r),
            Piece::Hint(t) => text(scene, cx, t, m.ui_small, th.desc_fg, r),
            Piece::Error(t) => text(scene, cx, t, m.ui_small, th.error_fg, r),
            Piece::Value(t) => text(scene, cx, t, m.ui_small, th.fg, r),
            Piece::Save | Piece::Cancel => {
                let is_save = matches!(p.piece, Piece::Save);
                let label = if is_save { if f.saving { "Saving..." } else { "Save" } } else { "Cancel" };
                secondary_button(scene, cx, &th, &m, r, label, hovered, !is_save || !f.saving);
                if focused && focus.as_deref() == Some(if is_save { SAVE } else { CANCEL }) {
                    view_kit::focus_ring(scene, &th, &m, r, m.px(8.0));
                }
            }
            Piece::Row(row) => {
                let is_focus = focus.as_deref() == Some(row.id.as_str());
                let ring = focused && is_focus;
                match &row.kind {
                    FieldKind::Text | FieldKind::Number if is_focus && !row.read_only => {
                        let v = fv(wb);
                        v.input.style = input_st;
                        v.input.paint(scene, cx, r);
                    }
                    FieldKind::MultiLine if is_focus && !row.read_only => {
                        let v = fv(wb);
                        v.area.style = input_st;
                        v.area.paint(scene, cx, r, m.px(18.0));
                    }
                    FieldKind::Text | FieldKind::Number => {
                        let value = if row.id.ends_with(".add") { "" } else { row.value.as_str() };
                        boxed(scene, cx, &th, &m, r, value, placeholder(row), row.read_only);
                    }
                    FieldKind::MultiLine => {
                        scene.rect(r, RectStyle { fill: th.input_bg, border_color: th.input_border, border_width: 1.0, radius: m.px(6.0) });
                        let lh = m.px(18.0);
                        scene.push_clip(r.intersect(&clip));
                        for (k, line) in row.value.split('\n').take(8).enumerate() {
                            text(scene, cx, line, m.ui, th.input_fg, Rect::new(r.x + m.px(6.0), r.y + m.px(3.0) + k as f32 * lh, r.w - m.px(12.0), lh));
                        }
                        scene.pop_clip();
                    }
                    FieldKind::Switch => {
                        let sw = Rect::new(r.right() - m.px(40.0), r.y, m.px(40.0), m.px(22.0));
                        text(scene, cx, &row.label, m.ui_small, th.fg, Rect::new(r.x, r.y, (sw.x - r.x - m.px(8.0)).max(0.0), r.h));
                        view_kit::paint_switch_enabled(scene, &th, &m, sw, row.value == "true", !f.saving);
                        if ring {
                            view_kit::focus_ring(scene, &th, &m, sw, sw.h * 0.5);
                        }
                    }
                    FieldKind::Check => {
                        let b = Rect::new(r.x, r.y + (r.h - m.px(16.0)) * 0.5, m.px(16.0), m.px(16.0));
                        let on = row.value == "true";
                        let (fill, border) = if on { (th.input_option_active_bg, th.input_option_active_border) } else { (th.input_bg, th.input_border) };
                        scene.rect(b, RectStyle { fill: if hovered { fill.lerp(th.fg, 0.08) } else { fill }, border_color: border, border_width: 1.0, radius: m.px(4.0) });
                        if on {
                            view_kit::draw_glyph(scene, Glyph::Check, b, th.input_fg);
                        }
                        if ring {
                            view_kit::focus_ring(scene, &th, &m, b, m.px(4.0));
                        }
                        let tx = b.right() + m.px(6.0);
                        text(scene, cx, &row.label, m.ui_small, th.fg, Rect::new(tx, r.y, (r.right() - tx).max(0.0), r.h));
                    }
                    FieldKind::Pick(_) => {
                        let fill = if hovered { th.list_hover_bg } else { th.input_bg };
                        scene.rect(r, RectStyle { fill, border_color: th.input_border, border_width: 1.0, radius: m.px(6.0) });
                        text(scene, cx, &format!("{} \u{25be}", row.value), m.ui, th.input_fg, Rect::new(r.x + m.px(8.0), r.y, r.w - m.px(12.0), r.h));
                        if ring {
                            view_kit::focus_ring(scene, &th, &m, r, m.px(6.0));
                        }
                    }
                    FieldKind::Button if row.id.starts_with("openapi.") => {
                        secondary_button(scene, cx, &th, &m, r, &row.label, hovered, !row.read_only);
                        if ring {
                            view_kit::focus_ring(scene, &th, &m, r, m.px(8.0));
                        }
                    }
                    FieldKind::Button => {
                        let icon = match row.id.rsplit('.').next() {
                            Some("up") => Icon::ArrowUp,
                            Some("down") => Icon::ArrowDown,
                            _ => Icon::Close,
                        };
                        if row.read_only {
                            icons::draw(scene, icon, r.inset(r.w * 0.2), th.icon_fg.fade(0.4));
                        } else {
                            view_kit::icon_button(scene, &th, r, hovered, |sc, rr, c| icons::draw(sc, icon, rr, c));
                        }
                        if ring {
                            view_kit::focus_ring(scene, &th, &m, r, m.px(6.0));
                        }
                    }
                }
            }
        }
        scene.pop_clip();
    }
    let v = fv(wb);
    v.rects = rects;
    v.save = save;
    v.cancel = cancel;
    hits
}

/// One line of text in `r`, cut with an ellipsis where it does not fit.
pub(super) fn text(scene: &mut Scene, cx: &mut Cx, t: &str, size: f32, col: ferrum_gfx::Color, r: Rect) {
    let l = view_kit::ellipsize(cx, t, FontId::UI, size, r.w.max(0.0), col);
    scene.push_clip(r);
    scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
    scene.pop_clip();
}

/// An input box that is not focused: its value, else its placeholder.
#[allow(clippy::too_many_arguments)]
fn boxed(scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme, m: &Metrics, r: Rect, value: &str, placeholder: &str, read_only: bool) {
    let fill = if read_only { th.input_bg.fade(0.5) } else { th.input_bg };
    scene.rect(r, RectStyle { fill, border_color: th.input_border, border_width: 1.0, radius: m.px(6.0) });
    let inner = Rect::new(r.x + m.px(6.0), r.y, (r.w - m.px(12.0)).max(0.0), r.h);
    let (t, col) = if value.is_empty() { (placeholder, th.input_placeholder) } else { (value, if read_only { th.desc_fg } else { th.input_fg }) };
    text(scene, cx, t, m.ui, col, inner);
}

/// A secondary button (no Ember fill).
#[allow(clippy::too_many_arguments)]
pub(super) fn secondary_button(scene: &mut Scene, cx: &mut Cx, th: &crate::theme::UiTheme, m: &Metrics, r: Rect, label: &str, hover: bool, enabled: bool) {
    let bg = if hover && enabled { th.button_secondary_hover_bg } else { th.button_secondary_bg };
    scene.fill_rounded(r, m.px(8.0), if enabled { bg } else { bg.fade(0.5) });
    let fg = th.button_secondary_fg;
    let l = view_kit::ellipsize(cx, label, FontId::UI, m.ui, (r.w - m.px(8.0)).max(0.0), if enabled { fg } else { fg.fade(0.6) });
    scene.draw_text_line(&l, Point::new(r.x + (r.w - l.width()) * 0.5, r.y), r.h);
}

// ------------------------------------------------------------------ actions

/// Set a field: `forms::form_set` itself, not the (test-only) command.
fn set(wb: &mut Workbench, _cx: &mut Cx, field: &str, value: Value) {
    forms::form_set(wb, &json!({"field": field, "value": value}));
}

/// The form's error is on `field` (a refusal of the last set).
fn refused(wb: &Workbench, field: &str) -> bool {
    form(wb).and_then(|f| f.error.as_ref()).is_some_and(|(e, _)| e == field)
}

/// The form's error says what was typed looks like a key (the box is to be emptied).
fn refused_as_key(wb: &Workbench) -> bool {
    form(wb).and_then(|f| f.error.as_ref()).is_some_and(|(_, m)| m.starts_with(forms::KEY_IN_NAME_BOX))
}

/// Act on a row: toggle a switch or check, open a pick, press a button (text rows: none).
fn act(wb: &mut Workbench, cx: &mut Cx, r: &FormRow) {
    if r.read_only || form(wb).is_some_and(|f| f.saving) {
        return;
    }
    match &r.kind {
        FieldKind::Switch | FieldKind::Check => set(wb, cx, &r.id, json!(r.value != "true")),
        FieldKind::Button if r.id.starts_with("openapi.") => forms::doc_button(wb, cx, &r.id),
        FieldKind::Button => set(wb, cx, &r.id, Value::Null),
        FieldKind::Pick(options) => {
            let items = options.iter().map(|o| QuickItem { label: o.clone(), id: o.clone(), ..Default::default() }).collect();
            let field = r.id.clone();
            super::pick(wb, &r.label, items, move |wb, cx, it| set(wb, cx, &field, json!(it.id)));
        }
        _ => {}
    }
}

fn save(wb: &mut Workbench, cx: &mut Cx) {
    forms::save(wb);
    cx.request_redraw();
}

/// The last paint's rect of row `id` (an anchored pick opens there).
pub(super) fn rect_of(wb: &Workbench, id: &str) -> Option<Rect> {
    wb.agent.custom.vault.form_view.rects.iter().find(|(x, _)| x == id).map(|(_, r)| *r)
}

/// The rect of the button `id` of the form `form`, when that form is open and was painted in
/// this frame (a pick anchored at it follows it; None: the pick closes).
pub(super) fn anchor_of(wb: &Workbench, form: u64, id: &str) -> Option<Rect> {
    // (the Add key form's controls)
    if let Some(r) = super::quick::anchor_of(wb, form, id) {
        return Some(r);
    }
    let v = &wb.agent.custom.vault.form_view;
    let open = wb.agent.custom.vault.form.as_ref().is_some_and(|f| f.id() == form);
    (open && v.form_id == Some(form) && v.painted == wb.frame_count).then(|| rect_of(wb, id)).flatten()
}

/// Cancel: the form closes (asking first when it changed).
fn cancel_asking(wb: &mut Workbench, cx: &mut Cx) {
    forms::close_then(wb, cx, |_, _| {});
}

/// A click on a hit of the form (the view gives the keyboard to the form first).
pub fn click(wb: &mut Workbench, cx: &mut Cx, h: &FHit) {
    let Some(f) = form(wb) else { return };
    match h {
        FHit::Row(_) | FHit::More => {
            let id = id_of(h);
            let Some(r) = row_of(f, &id) else { return };
            if r.read_only {
                return;
            }
            set_focus(wb, Some(id));
            act(wb, cx, &r);
        }
        FHit::Save => {
            set_focus(wb, Some(SAVE.into()));
            save(wb, cx);
        }
        FHit::Cancel => {
            set_focus(wb, Some(CANCEL.into()));
            cancel_asking(wb, cx);
        }
    }
    cx.request_redraw();
}

fn id_of(h: &FHit) -> String {
    match h {
        FHit::Row(id) => id.clone(),
        FHit::More => MORE.into(),
        FHit::Save => SAVE.into(),
        FHit::Cancel => CANCEL.into(),
    }
}

/// Move the focus `d` stops (Tab: 1, Shift+Tab: -1), wrapping.
fn walk(wb: &mut Workbench, d: i64) {
    let Some(f) = form(wb) else { return };
    let stops = stops(f);
    let cur = fv(wb).focus.as_ref().and_then(|c| stops.iter().position(|s| s == c));
    let n = stops.len() as i64;
    let next = match cur {
        Some(i) => (i as i64 + d).rem_euclid(n),
        None if d > 0 => 0,
        None => n - 1,
    };
    set_focus(wb, Some(stops[next as usize].clone()));
}

/// Keys and text while the form has the keyboard ([`has_focus`]); a left click inside the
/// focused text control places its caret. True when the form used it.
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    sync(wb);
    let focus = wb.agent.custom.vault.form_view.focus.clone();
    let Some(f) = form(wb) else { return false };
    let saving = f.saving;
    let row = focus.as_deref().and_then(|id| row_of(f, id));
    if let Event::MouseDown { pos, .. } = ev {
        let v = fv(wb);
        let inside = v.body.contains(*pos) && ((v.input.is_focused() && v.input.rect().contains(*pos)) || (v.area.is_focused() && v.area.rect().contains(*pos)));
        if !inside {
            return false;
        }
        let _ = if v.input.is_focused() { v.input.event(ev, cx) } else { v.area.event(ev, cx) };
        return true;
    }
    let Event::KeyDown { key, mods, .. } = ev else {
        return match ev {
            Event::TextInput(_) | Event::ImePreedit { .. } if row.is_some() => edit(wb, ev, cx, row.as_ref()),
            _ => false,
        };
    };
    let done = |cx: &mut Cx| {
        cx.request_redraw();
        true
    };
    match key {
        Key::Escape => {
            if focus.is_some() {
                set_focus(wb, None);
                fv(wb).armed = true;
            } else {
                fv(wb).armed = false;
                cancel_asking(wb, cx);
            }
            return done(cx);
        }
        Key::Tab => {
            walk(wb, if mods.shift { -1 } else { 1 });
            return done(cx);
        }
        _ => {}
    }
    let Some(id) = focus else {
        // Escape left the field: other keys go back to the view
        fv(wb).armed = false;
        return false;
    };
    if id == SAVE || id == CANCEL {
        if matches!(key, Key::Enter | Key::Space) {
            if id == SAVE {
                save(wb, cx);
            } else {
                cancel_asking(wb, cx);
            }
            return done(cx);
        }
        // Up and Down stay in the form (they never move the list's selection)
        return matches!(key, Key::Up | Key::Down);
    }
    let Some(r) = row else { return false };
    let used = match (&r.kind, key) {
        (FieldKind::Text | FieldKind::Number, Key::Enter) => {
            if r.id.ends_with(".add") {
                let t = fv(wb).input.text().to_string();
                if !t.trim().is_empty() && !saving {
                    set(wb, cx, &r.id, json!(t));
                    if !refused(wb, &r.id) || refused_as_key(wb) {
                        fv(wb).input.set_text("");
                    }
                }
            } else {
                walk(wb, 1);
            }
            done(cx)
        }
        (FieldKind::Text | FieldKind::Number | FieldKind::MultiLine, _) => edit(wb, ev, cx, Some(&r)),
        (FieldKind::Switch | FieldKind::Check | FieldKind::Button | FieldKind::Pick(_), Key::Space) | (FieldKind::Button | FieldKind::Pick(_), Key::Enter) => {
            act(wb, cx, &r);
            done(cx)
        }
        (_, Key::Enter) => {
            walk(wb, 1);
            done(cx)
        }
        _ => false,
    };
    // Up and Down stay in the form (they never move the list's selection)
    used || matches!(key, Key::Up | Key::Down)
}

/// An edit of the focused text row: the control takes it, and a change is set at once
/// (an `.add` row waits for Enter). A refused multi-line value is put back.
fn edit(wb: &mut Workbench, ev: &Event, cx: &mut Cx, r: Option<&FormRow>) -> bool {
    let Some(r) = r else { return false };
    if r.read_only {
        return false;
    }
    let multi = r.kind == FieldKind::MultiLine;
    let v = fv(wb);
    let resp = if multi { v.area.event(ev, cx) } else { v.input.event(ev, cx) };
    if resp.submitted && multi {
        walk(wb, 1);
        cx.request_redraw();
        return true;
    }
    if resp.changed && !r.id.ends_with(".add") && !form(wb).is_some_and(|f| f.saving) {
        let t = if multi { fv(wb).area.text().to_string() } else { fv(wb).input.text().to_string() };
        set(wb, cx, &r.id, json!(t));
        if multi && refused(wb, &r.id) {
            let value = form(wb).and_then(|f| row_of(f, &r.id)).map(|x| x.value).unwrap_or_default();
            fv(wb).area.set_text(&value);
        }
        let rev = form(wb).map_or(0, |f| f.rev);
        if let Some(l) = fv(wb).loaded.as_mut() {
            l.1 = rev;
        }
        cx.request_redraw();
    }
    resp.handled || resp.changed
}

/// The tooltip of a hit (the icon buttons).
pub fn tooltip(wb: &Workbench, h: &FHit) -> Option<String> {
    let FHit::Row(id) = h else { return None };
    let r = form(wb).and_then(|f| row_of(f, id))?;
    (r.kind == FieldKind::Button).then_some(r.label)
}

/// Add the last paint's rects and the focus to the form's dump (`/vault/form`):
/// each row's `rect`, `save`, `cancel`, `focus`.
pub fn decorate(wb: &Workbench, out: &mut Value) {
    let v = &wb.agent.custom.vault.form_view;
    let Some(f) = form(wb) else { return };
    if v.form_id != Some(f.id()) {
        return;
    }
    let rj = |r: &Rect| json!([r.x, r.y, r.w, r.h]);
    if let Some(rows) = out.get_mut("rows").and_then(Value::as_array_mut) {
        for row in rows {
            let id = row["id"].as_str().unwrap_or_default().to_string();
            if let Some((_, r)) = v.rects.iter().find(|(x, _)| *x == id) {
                row["rect"] = rj(r);
            }
        }
    }
    out["focus"] = json!(v.focus);
    out["save"] = v.save.as_ref().map_or(Value::Null, rj);
    out["cancel"] = v.cancel.as_ref().map_or(Value::Null, rj);
}

/// Register this part's commands (none).
pub fn register(_wb: &mut Workbench) {}

/// This part's dump-state: nothing of its own (its rects are in `/vault/form`).
pub fn dump(_wb: &Workbench) -> Value {
    Value::Null
}

/// Tab from the view's list: the form's first stop (Shift+Tab: its last).
pub fn enter(wb: &mut Workbench, back: bool) {
    set_focus(wb, None);
    walk(wb, if back { -1 } else { 1 });
}
