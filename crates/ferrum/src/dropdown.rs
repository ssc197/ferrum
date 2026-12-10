//! An anchored dropdown with a filter field: the list a composer
//! control opens right above itself (the chat's model, mode and option controls). It takes
//! the popup menu's look (radius 10, rows of `menu_row_h`, the check mark column) and adds
//! the filter field at its top; the Quick Pick at the top of the window stays the route of
//! the command palette and the key bindings.
//!
//! A dropdown can also be a menu (`open_menu`): no filter field, a separator or a heading drawn
//! above a row (`Break`; never selectable, never picked by a click), and no row highlighted until
//! a key or the pointer says so.
//!
//! Placement: left edges aligned, directly above the anchor; below it when there is no room
//! above; shifted left (or narrowed) to stay inside the window. Keys: type to filter, Up /
//! Down, Enter, Escape. A click outside closes it without a change.

use crate::mark::Mark;
use crate::quick_input::QuickItem;
use crate::theme::UiTheme;
use crate::workbench::{Metrics, Workbench};
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Value, json};

pub type Pick = Box<dyn FnOnce(&mut Workbench, &mut Cx, &QuickItem)>;

/// Most rows shown at once (the list scrolls beyond).
const MAX_ROWS: usize = 8;
const RADIUS: f32 = 10.0;

/// What a menu draws above one of its rows (`open_menu`). A break is part of the row below it:
/// the arrow keys and the pointer go from row to row, so a break is never selected or picked.
/// `Heading` is a separator line (except above the first row) and the heading text.
#[derive(Clone, Debug, PartialEq)]
pub enum Break {
    None,
    Separator,
    Heading(String),
}

/// The chat control a dropdown belongs to: its chat (agent and session) and the label of its
/// action in the chat's `acts` (the anchor is read again from there at every paint).
#[derive(Clone, Debug, PartialEq)]
pub struct Owner {
    pub agent: String,
    pub sid: String,
    pub act: String,
}

pub struct Dropdown {
    pub owner: Option<Owner>,
    /// The agent menu's control (Agent Mode's New chat, the title-bar +, a project's +, the chat's +):
    /// each frame the dropdown follows its rect and closes when the control is not on screen.
    pub control: Option<crate::agent::menu::Control>,
    /// Rows shown by the last paint, and whether the next paint scrolls the selection into view
    /// (after a key or a filter change, never after the wheel).
    visible: usize,
    reveal_pending: bool,
    pub input: TextInput,
    /// A Vault form's button the dropdown was opened at: (form id, button id). It closes when
    /// that form is not painted in this frame, is another form, or has no such button.
    pub form_button: Option<(u64, String)>,
    /// The History tab's agent filter opened it, at the tab's filter button: it closes when the tab
    /// is not what the last paint drew, and follows the button.
    pub history_filter: bool,
    items: Vec<QuickItem>,
    /// A leading mark per item (`open_marked`; empty: none): the mark and the agent id it is painted for.
    marks: Vec<Option<(Mark, String)>>,
    /// A menu (`open_menu`): the break above each item (parallel to `items`). `None`: a list with
    /// the filter field.
    breaks: Option<Vec<Break>>,
    /// Indices into `items` that match the filter.
    shown: Vec<usize>,
    /// Position in `shown`.
    selected: usize,
    /// No row is highlighted (a menu opened with `highlight: None`, until a key or the pointer).
    unselected: bool,
    scroll: usize,
    pub anchor: Rect,
    /// The chat panel a chat control's dropdown stays inside (sideways); `None`: the window.
    pub bounds: Option<Rect>,
    pub rect: Rect,
    input_rect: Rect,
    /// Rows with the description on a second line (when label and description do not fit on
    /// one line, every row of the list is laid out so), as last painted.
    stacked: bool,
    /// The scrollbar as last painted: (track, thumb); only while the list overflows.
    bar: Option<(Rect, Rect)>,
    /// Dragging the thumb: where in the thumb it was taken.
    drag: Option<f32>,
    /// (rect, position in `shown`, item index) of the rows the last paint drew.
    rows: Vec<(Rect, usize, usize)>,
    /// The dump of the mark painted in each of `rows` (null: none), parallel to it.
    row_marks: Vec<Value>,
    on_pick: Option<Pick>,
}

impl Dropdown {
    fn checked(it: &QuickItem) -> bool {
        it.detail == "current"
    }

    /// The item of a painted row, if the list still is what the paint drew.
    fn row_item(&self, pos: usize, i: usize) -> Option<&QuickItem> {
        (self.shown.get(pos) == Some(&i)).then(|| self.items.get(i)).flatten()
    }

    fn refilter(&mut self) {
        let q = self.input.text().trim().to_string();
        self.shown = (0..self.items.len())
            .filter(|i| q.is_empty() || crate::fuzzy::fuzzy_match(&q, &self.items[*i].label).is_some() || crate::fuzzy::fuzzy_match(&q, &self.items[*i].description).is_some())
            .collect();
        self.selected = 0;
        self.scroll = 0;
        self.reveal_pending = true;
    }

    /// The break above item `i` (a list has none).
    fn break_of(&self, i: usize) -> &Break {
        self.breaks.as_ref().and_then(|b| b.get(i)).unwrap_or(&Break::None)
    }

    /// The row (position in `shown`, item index) under `p`: only the rows' own rects, never the
    /// separator or heading above one.
    fn pointer_row(&self, p: Point) -> Option<(usize, usize)> {
        self.rows.iter().find(|(r, ..)| r.contains(p)).filter(|(_, pos, i)| self.row_item(*pos, *i).is_some()).map(|(_, pos, i)| (*pos, *i))
    }

    /// The pointer moved to `p`: the row under it is highlighted.
    fn point_at(&mut self, p: Point) -> bool {
        match self.pointer_row(p) {
            Some((pos, _)) => {
                // true only when the highlight moved (a pointer inside one row asks for no frame)
                let changed = self.selected != pos || self.unselected;
                self.selected = pos;
                self.unselected = false;
                changed
            }
            None => false,
        }
    }

    /// A navigation key. Returns whether it was one. With no row highlighted Down takes the first
    /// and Up the last.
    fn nav(&mut self, key: &Key) -> bool {
        let last = self.shown.len().saturating_sub(1);
        let page = self.visible.saturating_sub(1).max(1);
        let was_none = std::mem::take(&mut self.unselected);
        match key {
            Key::Down if was_none => self.selected = 0,
            Key::Up if was_none => self.selected = last,
            Key::Down => self.selected = (self.selected + 1).min(last),
            Key::Up => self.selected = self.selected.saturating_sub(1),
            Key::PageDown => self.selected = (self.selected + page).min(last),
            Key::PageUp => self.selected = self.selected.saturating_sub(page),
            Key::Home if self.input.text().is_empty() => self.selected = 0,
            Key::End if self.input.text().is_empty() => self.selected = last,
            _ => {
                self.unselected = was_none;
                return false;
            }
        }
        true
    }

    fn reveal(&mut self, visible: usize) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible.max(1) {
            self.scroll = self.selected + 1 - visible.max(1);
        }
    }

    /// The mark of item `i`, when the dropdown was opened with marks.
    fn mark_of(&self, i: usize) -> Option<&(Mark, String)> {
        self.marks.get(i).and_then(Option::as_ref)
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        self.rows.clear();
        self.row_marks.clear();
        let menu = self.breaks.is_some();
        // room for a leading mark in front of every label (rows without one leave it empty, so the labels align)
        let lead = if self.marks.iter().any(Option::is_some) { m.px(crate::mark::SIZE) + m.px(8.0) } else { 0.0 };
        let mark_bgs = crate::mark::menu_backgrounds(th);
        let pad = m.px(6.0);
        let row_h = m.menu_row_h;
        // a menu has no filter field
        let in_h = if menu { 0.0 } else { m.px(30.0) };
        let after_input = if menu { 0.0 } else { m.px(4.0) };
        let sep_h = m.px(9.0);
        let margin = m.px(8.0);
        let gap = m.px(4.0);
        let check_w = m.px(16.0) + m.px(6.0);
        let row_pad = m.px(10.0);
        let mut label_w: f32 = 0.0;
        let mut desc_w: f32 = 0.0;
        for it in &self.items {
            label_w = label_w.max(cx.text().shape(&it.label, FontId::UI, m.ui, th.menu_fg).width());
            desc_w = desc_w.max(cx.text().shape(&it.description, FontId::UI, m.px(12.0), th.text_subtle).width());
        }
        let want = (pad * 2.0 + row_pad * 2.0 + check_w + lead + label_w + if desc_w > 0.0 { m.px(24.0) + desc_w } else { 0.0 }).ceil();
        let u = Units { pad, row_h, in_h, gap, margin, min_w: m.px(220.0), floor_w: m.px(80.0), after_input };
        // sideways a chat control's dropdown stays inside the chat panel (when the panel has
        // room for the narrowest list), else inside the window; up and down inside the window
        // (the panel's own edge is the limit: the window's margin already lies outside it)
        let area = match self.bounds.filter(|b| b.w >= u.min_w) {
            Some(b) => {
                let (x0, x1) = ((b.x - margin).max(area.x), (b.right() + margin).min(area.right()));
                Rect::new(x0, area.y, x1 - x0, area.h)
            }
            None => area,
        };
        // One line when label and description fit side by side in the widest the list may be;
        // else (every row alike) the description wraps under the label, as in VS Code's Quick Pick.
        let cap = (area.w - margin * 2.0).min(m.px(440.0)).max(u.min_w);
        self.stacked = want > cap && desc_w > 0.0;
        let want_w = if self.stacked { cap } else { want };
        let w_probe = want_w.max(self.anchor.w).max(u.min_w).min((area.w - margin * 2.0).max(u.floor_w));
        let text_w = (w_probe - pad * 2.0 - row_pad * 2.0 - check_w - lead).max(m.px(40.0));
        let small = m.ui_small;
        let line_h = m.px(16.0);
        let label_h = m.px(20.0);
        let vpad = m.px(4.0);
        // each shown row: its height and its wrapped description lines (empty: one-line rows)
        let mut wraps: Vec<Vec<String>> = Vec::with_capacity(self.shown.len());
        let mut heights: Vec<f32> = Vec::with_capacity(self.shown.len());
        // the break drawn above each shown row (none above the first), already in `heights`
        let mut break_hs: Vec<f32> = Vec::with_capacity(self.shown.len());
        for (pos, &i) in self.shown.iter().enumerate() {
            let it = &self.items[i];
            let bh = match self.break_of(i) {
                Break::None => 0.0,
                _ if pos == 0 => if matches!(self.break_of(i), Break::Heading(_)) { m.px(24.0) } else { 0.0 },
                Break::Separator => sep_h,
                Break::Heading(_) => sep_h + m.px(24.0),
            };
            break_hs.push(bh);
            if self.stacked {
                let lines = if it.description.is_empty() {
                    Vec::new()
                } else {
                    crate::view_kit::wrap_detail(&it.description, text_w, |t| cx.text().shape(t, FontId::UI, small, th.text_subtle).width())
                };
                heights.push((vpad * 2.0 + label_h + lines.len() as f32 * line_h).max(row_h) + bh);
                wraps.push(lines);
            } else {
                heights.push(row_h + bh);
                wraps.push(Vec::new());
            }
        }
        let (r, visible, list_h) = place_rows(self.anchor, area, want_w, &heights, &u);
        self.visible = visible;
        self.scroll = self.scroll.min(self.shown.len().saturating_sub(visible));
        if std::mem::take(&mut self.reveal_pending) {
            self.reveal(visible);
        }
        self.rect = r;
        scene.push_layer();
        crate::view_kit::popup_box(scene, th, m, r, RADIUS * m.zoom, th.menu_bg, th.menu_border, 1);
        let ir = Rect::new(r.x + pad, r.y + pad, r.w - pad * 2.0, in_h);
        self.input_rect = ir;
        let mut style = crate::view_kit::input_style(th, m);
        style.radius = m.px(6.0);
        self.input.style = style;
        self.input.set_focused(true);
        if !menu {
            self.input.paint(scene, cx, ir);
        }
        let mut yy = ir.bottom() + after_input;
        if self.shown.is_empty() {
            let l = cx.text().shape("No options match", FontId::UI, m.ui, th.text_subtle);
            scene.draw_text_line(&l, Point::new(r.x + pad + row_pad, yy), row_h);
        }
        for (pos, &i) in self.shown.iter().enumerate().skip(self.scroll).take(visible) {
            let it = &self.items[i];
            // a menu's separator or heading above the row: drawn, never part of the row
            let bh = break_hs[pos];
            if bh > 0.0 {
                let mut y = yy;
                let sep = !matches!(self.break_of(i), Break::None) && pos > 0;
                if sep {
                    scene.fill_rect(Rect::new(r.x + pad + row_pad, y + m.px(4.0), r.w - (pad + row_pad) * 2.0, m.px(1.0)), th.menu_separator);
                    y += sep_h;
                }
                if let Break::Heading(text) = self.break_of(i) {
                    let hh = m.px(24.0);
                    let l = crate::view_kit::ellipsize(cx, text, FontId::UI, m.ui_small, (r.w - pad * 2.0 - row_pad * 2.0).max(0.0), th.text_subtle);
                    scene.draw_text_color(&l, Point::new(r.x + pad + row_pad, y + l.baseline_in(hh)), th.text_subtle);
                }
                yy += bh;
            }
            let h = heights[pos] - bh;
            let rr = Rect::new(r.x + pad, yy, r.w - pad * 2.0, h);
            let sel = !self.unselected && pos == self.selected;
            if sel {
                scene.fill_rounded(rr, m.px(6.0), th.menu_sel_bg);
            }
            let fg = if sel { th.menu_sel_fg } else { th.menu_fg };
            let mark_x = rr.x + row_pad + check_w;
            let tx = mark_x + lead;
            // the first line: the label (and the check mark), centred in it
            let first_h = if self.stacked { vpad * 2.0 + label_h } else { h };
            let first_h = first_h.min(h);
            if self.stacked {
                let l = crate::view_kit::ellipsize(cx, &it.label, FontId::UI, m.ui, (rr.right() - row_pad - tx).max(0.0), fg);
                scene.draw_text_color(&l, Point::new(tx, yy + l.baseline_in(first_h)), fg);
                for (k, line) in wraps[pos].iter().enumerate() {
                    let d = cx.text().shape(line, FontId::UI, small, th.text_subtle);
                    scene.draw_text_color(&d, Point::new(tx, yy + first_h + k as f32 * line_h + d.baseline_in(line_h)), th.text_subtle);
                }
            } else {
                let desc = if it.description.is_empty() { None } else { Some(cx.text().shape(&it.description, FontId::UI, m.px(12.0), th.text_subtle)) };
                let dw = desc.as_ref().map_or(0.0, |d| d.width().min((rr.right() - row_pad - tx) * 0.5));
                let lw = (rr.right() - row_pad - tx - if dw > 0.0 { dw + m.px(12.0) } else { 0.0 }).max(0.0);
                let l = crate::view_kit::ellipsize(cx, &it.label, FontId::UI, m.ui, lw, fg);
                scene.draw_text_color(&l, Point::new(tx, yy + l.baseline_in(row_h)), fg);
                if let Some(d) = desc {
                    let d = if d.width() > dw { crate::view_kit::ellipsize(cx, &it.description, FontId::UI, m.px(12.0), dw, th.text_subtle) } else { d };
                    scene.draw_text_color(&d, Point::new((rr.right() - row_pad - d.width()).round(), yy + d.baseline_in(row_h)), th.text_subtle);
                }
            }
            // the agent's mark (a logo is drawn as it is: no tint, no fade on the selected row)
            let mut mark_json = Value::Null;
            if let Some((mark, agent)) = self.mark_of(i) {
                let sq = m.px(crate::mark::SIZE);
                let mr = Rect::new(mark_x, yy + ((first_h - sq) * 0.5).round(), sq, sq);
                crate::mark::paint_on(scene, cx, th, m, mr, mark, agent, &mark_bgs);
                mark_json = crate::mark::json(mark, Some(mr), th);
            }
            self.row_marks.push(mark_json);
            if Self::checked(it) {
                let s = m.px(12.0);
                let c = Rect::new(rr.x + row_pad + (m.px(16.0) - s) * 0.5, yy + (first_h - s) * 0.5, s, s);
                scene.line(Point::new(c.x + s * 0.1, c.y + s * 0.55), Point::new(c.x + s * 0.4, c.y + s * 0.82), 1.5, fg);
                scene.line(Point::new(c.x + s * 0.4, c.y + s * 0.82), Point::new(c.x + s * 0.92, c.y + s * 0.2), 1.5, fg);
            }
            self.rows.push((rr, pos, i));
            yy += h;
        }
        // The thin scrollbar: a thumb in the popup's right padding, only while the list overflows.
        self.bar = None;
        let count = self.shown.len();
        if count > visible && visible > 0 {
            let top = ir.bottom() + after_input;
            let track = Rect::new(r.right() - m.px(6.0), top, m.px(5.0), list_h);
            let th_h = (track.h * visible as f32 / count as f32).max(m.px(20.0)).min(track.h);
            let max = (count - visible) as f32;
            let ty = track.y + (track.h - th_h) * (self.scroll as f32 / max);
            let thumb = Rect::new(track.x + m.px(1.0), ty, m.px(3.0), th_h);
            scene.fill_rounded(thumb, m.px(1.5), if self.drag.is_some() { th.slider_active } else { th.slider });
            self.bar = Some((track, thumb));
        }
        scene.pop_layer();
    }

    /// dump-state `/dropdown`.
    pub fn dump(&self) -> Value {
        let j = |r: Rect| json!([r.x, r.y, r.w, r.h]);
        json!({
            "rect": j(self.rect),
            "anchor": j(self.anchor),
            "input": {"rect": j(self.input_rect), "text": self.input.text(), "focused": self.input.is_focused(), "placeholder": "Select an option\u{2026}"},
            // false: a menu (`open_menu`)
            "filter": self.breaks.is_none(),
            "selected": if self.unselected { Value::Null } else { json!(self.selected) },
            "visible": self.visible,
            "scroll": self.scroll,
            "rows": self.rows.iter().enumerate().filter_map(|(n, (r, pos, i))| {
                let it = self.row_item(*pos, *i)?;
                let mut row = json!({"label": it.label, "description": it.description, "checked": Self::checked(it), "id": it.id, "rect": j(*r)});
                // a marked dropdown (the History filter): the mark painted in the row
                if let Some(mk) = self.row_marks.get(n).filter(|v| !v.is_null()) {
                    row["mark"] = mk.clone();
                }
                // a menu: what is drawn above the row (null: nothing)
                if self.breaks.is_some() {
                    row["break"] = match self.break_of(*i) {
                        Break::None => Value::Null,
                        Break::Separator => json!({"kind": "separator"}),
                        Break::Heading(t) => json!({"kind": "heading", "text": t}),
                    };
                }
                Some(row)
            }).collect::<Vec<_>>(),
            "count": self.shown.len(),
            "stacked": self.stacked,
            "scrollbar": self.bar.map(|(t, h)| json!({"track": j(t), "thumb": j(h)})),
        })
    }
}

/// The sizes of the popup's parts, already scaled.
struct Units {
    pad: f32,
    row_h: f32,
    in_h: f32,
    gap: f32,
    margin: f32,
    min_w: f32,
    floor_w: f32,
    after_input: f32,
}

/// [`place_rows`] for `n` rows of one height.
#[cfg(test)]
fn place(anchor: Rect, area: Rect, want_w: f32, n: usize, u: &Units) -> (Rect, usize) {
    let (r, visible, _) = place_rows(anchor, area, want_w, &vec![u.row_h; n], u);
    (r, visible)
}

/// The tallest run of `n` rows in a row after row: the list's height, so that it does not change
/// while the list scrolls.
fn window_h(heights: &[f32], n: usize) -> f32 {
    heights.windows(n.max(1)).map(|w| w.iter().sum::<f32>()).fold(0.0, f32::max)
}

/// Where the popup goes: directly above `anchor` (left edges aligned), below it when there is
/// more room there, shifted left at the window's edge, never wider than the window less a
/// margin each side, and with as many rows as fit on the roomier side (at most `MAX_ROWS`).
/// Rows have their own heights; returns the rect, the rows shown at once and the list's height.
fn place_rows(anchor: Rect, area: Rect, want_w: f32, heights: &[f32], u: &Units) -> (Rect, usize, f32) {
    let n = heights.len();
    let max_w = (area.w - u.margin * 2.0).max(u.floor_w);
    let w = want_w.max(anchor.w).max(u.min_w).min(max_w);
    let above = anchor.y - u.gap - area.y - u.margin;
    let below = area.bottom() - anchor.bottom() - u.gap - u.margin;
    let room = above.max(below) - u.pad * 2.0 - u.in_h - u.after_input;
    let mut visible = n.clamp(1, MAX_ROWS);
    while visible > 1 && window_h(heights, visible) > room {
        visible -= 1;
    }
    let list_h = if n == 0 { u.row_h } else { window_h(heights, visible) };
    let h = u.pad * 2.0 + u.in_h + u.after_input + list_h;
    let mut x = anchor.x;
    if x + w > area.right() - u.margin {
        x = area.right() - u.margin - w;
    }
    x = x.max(area.x + u.margin);
    let mut y = anchor.y - u.gap - h;
    if y < area.y + u.margin {
        // no room above: below the control
        y = anchor.bottom() + u.gap;
    }
    if y + h > area.bottom() - u.margin {
        y = (area.bottom() - u.margin - h).max(area.y);
    }
    (Rect::new(x.round(), y.round(), w, h), visible, list_h)
}

/// Open a dropdown under `anchor` (the control's rect) with `items` (an item whose `detail`
/// is "current" is checked and selected first); `on_pick` runs with the chosen item.
pub fn open(wb: &mut Workbench, anchor: Rect, owner: Option<Owner>, items: Vec<QuickItem>, on_pick: Pick) {
    open_marked(wb, anchor, owner, items, Vec::new(), on_pick);
}

/// [`open`] with a leading mark on rows: `marks` runs parallel to `items` (a missing or `None` entry:
/// no mark). The marks are built by the caller when the dropdown opens, never per paint; every row's
/// label is the caller's (`mark::label`).
pub fn open_marked(wb: &mut Workbench, anchor: Rect, owner: Option<Owner>, items: Vec<QuickItem>, marks: Vec<Option<(Mark, String)>>, on_pick: Pick) {
    wb.dropdown = Some(Dropdown::build(anchor, owner, items, marks, None, None, on_pick));
}

/// A menu: no filter field; `breaks` (parallel to `items`) says what is drawn above each row, never
/// selectable and never picked; the arrow keys go from row to row. `highlight` is the row
/// highlighted at the start; `None` highlights none until a key or the pointer does (Enter then
/// picks nothing). `on_pick` runs with the chosen item.
#[allow(clippy::too_many_arguments)]
pub fn open_menu(wb: &mut Workbench, anchor: Rect, owner: Option<Owner>, items: Vec<QuickItem>, marks: Vec<Option<(Mark, String)>>, breaks: Vec<Break>, highlight: Option<usize>, on_pick: Pick) {
    wb.dropdown = Some(Dropdown::build(anchor, owner, items, marks, Some(breaks), highlight, on_pick));
}

impl Dropdown {
    /// A new dropdown: a list with a filter field (`breaks: None`) or a menu. In a list the item
    /// with `detail == "current"` is selected first; in a menu `highlight` is.
    fn build(anchor: Rect, owner: Option<Owner>, items: Vec<QuickItem>, marks: Vec<Option<(Mark, String)>>, breaks: Option<Vec<Break>>, highlight: Option<usize>, on_pick: Pick) -> Dropdown {
        let menu = breaks.is_some();
        let mut d = Dropdown {
            owner,
            control: None,
            visible: MAX_ROWS,
            reveal_pending: true,
            input: TextInput::new().with_placeholder("Select an option\u{2026}"),
            form_button: None,
            history_filter: false,
            items,
            marks,
            breaks,
            shown: Vec::new(),
            selected: 0,
            unselected: false,
            scroll: 0,
            anchor,
            bounds: None,
            rect: Rect::ZERO,
            input_rect: Rect::ZERO,
            stacked: false,
            bar: None,
            drag: None,
            rows: Vec::new(),
            row_marks: Vec::new(),
            on_pick: Some(on_pick),
        };
        d.refilter();
        if menu {
            d.selected = highlight.map_or(0, |h| h.min(d.shown.len().saturating_sub(1)));
            d.unselected = highlight.is_none();
        } else {
            d.selected = d.shown.iter().position(|i| Dropdown::checked(&d.items[*i])).unwrap_or(0);
        }
        d.input.set_focused(true);
        d
    }
}

/// Close without a change; the focus goes back to the composer (a dropdown of no chat
/// control, the Vault form's, leaves the focus where it is).
pub fn cancel(wb: &mut Workbench, cx: &mut Cx) {
    if let Some(d) = wb.dropdown.take() {
        back_to_composer(wb, cx, d.owner.is_some());
    }
}

fn back_to_composer(wb: &mut Workbench, cx: &mut Cx, chat: bool) {
    if !chat {
        cx.request_redraw();
        return;
    }
    wb.agent.focus_input = true;
    wb.focus_aux(cx);
    cx.request_redraw();
}

fn choose(wb: &mut Workbench, cx: &mut Cx, pos: usize) {
    let Some(mut d) = wb.dropdown.take() else { return };
    let Some(it) = d.shown.get(pos).map(|i| d.items[*i].clone()) else {
        wb.dropdown = Some(d);
        return;
    };
    let cb = d.on_pick.take();
    back_to_composer(wb, cx, d.owner.is_some());
    if let Some(cb) = cb {
        cb(wb, cx, &it);
    }
}

/// An event while a dropdown is open. Returns: consumed. Like a menu, it swallows the mouse
/// moving and the wheel outside it; a click outside closes it and also acts on what is under it
/// (except on the anchor, which only closes).
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let slop = wb.m.px(2.0);
    let Some(d) = wb.dropdown.as_mut() else { return false };
    match ev {
        Event::KeyDown { key, .. } => {
            if d.nav(key) {
                // handled
            } else {
                match key {
                    Key::Escape => {
                        cancel(wb, cx);
                        return true;
                    }
                    Key::Enter => {
                        // a menu with no row highlighted picks nothing
                        if !d.unselected {
                            let at = d.selected;
                            choose(wb, cx, at);
                        }
                        return true;
                    }
                    Key::Tab => {}
                    // a menu has no filter field: typing does nothing
                    _ if d.breaks.is_some() => {}
                    _ => {
                        let before = d.input.text().to_string();
                        d.input.event(ev, cx);
                        if d.input.text() != before {
                            d.refilter();
                        }
                    }
                }
            }
            d.reveal_pending = true;
            cx.request_redraw();
            true
        }
        Event::TextInput(_) | Event::ImePreedit { .. } if d.breaks.is_some() => true,
        Event::TextInput(_) | Event::ImePreedit { .. } => {
            let before = d.input.text().to_string();
            d.input.event(ev, cx);
            if d.input.text() != before {
                d.refilter();
            }
            cx.request_redraw();
            true
        }
        Event::MouseMove { pos, .. } if d.drag.is_some() => {
            if let (Some(grab), Some((track, thumb))) = (d.drag, d.bar) {
                let max = d.shown.len().saturating_sub(d.visible);
                let room = (track.h - thumb.h).max(1.0);
                let frac = ((pos.y - grab - track.y) / room).clamp(0.0, 1.0);
                d.scroll = (frac * max as f32).round() as usize;
                cx.request_redraw();
            }
            true
        }
        Event::MouseMove { pos, .. } => {
            if d.point_at(*pos) {
                cx.request_redraw();
            }
            true
        }
        Event::MouseDown { button: MouseButton::Left, pos, .. } if d.bar.is_some_and(|(t, _)| t.inset(-slop).contains(*pos)) => {
            if let Some((track, thumb)) = d.bar {
                let max = d.shown.len().saturating_sub(d.visible);
                if thumb.contains(*pos) {
                    d.drag = Some(pos.y - thumb.y);
                } else {
                    // a click on the track puts the thumb's middle there
                    let room = (track.h - thumb.h).max(1.0);
                    let frac = ((pos.y - thumb.h * 0.5 - track.y) / room).clamp(0.0, 1.0);
                    d.scroll = (frac * max as f32).round() as usize;
                }
                cx.request_redraw();
            }
            true
        }
        Event::MouseDown { button, pos, .. } => {
            // a row the list no longer has under it (it changed since the paint) is not one; nor is the
            // separator or heading above a row
            if let Some((p, _)) = d.pointer_row(*pos) {
                choose(wb, cx, p);
                return true;
            }
            if d.rows.iter().any(|(r, ..)| r.contains(*pos)) {
                return true;
            }
            if d.rect.contains(*pos) {
                if *button == MouseButton::Left && d.input_rect.contains(*pos) {
                    d.input.event(ev, cx);
                }
                return true;
            }
            // outside: closes without a change; a click on the control itself only closes
            let on_anchor = d.anchor.contains(*pos);
            cancel(wb, cx);
            on_anchor
        }
        Event::MouseUp { .. } => {
            if d.drag.take().is_some() {
                cx.request_redraw();
            }
            d.input.event(ev, cx);
            true
        }
        Event::Scroll { delta, pos, .. } => {
            if d.rect.contains(*pos) {
                let max = d.shown.len().saturating_sub(d.visible);
                d.scroll = if delta.y > 0.0 { (d.scroll + 1).min(max) } else { d.scroll.saturating_sub(1) };
                cx.request_redraw();
            }
            true
        }
        _ => false,
    }
}

/// Before each paint: the dropdown closes (nothing applied) when another overlay is up, or when
/// its control is gone: the chat is not on screen, shows another chat or tab, another mode, or the
/// control moved away; else it follows the control's rect (a resize moves it).
pub fn sync(wb: &mut Workbench) {
    let Some(d) = wb.dropdown.as_ref() else { return };
    let overlay = wb.modal.is_some() || wb.menu_open.is_some() || wb.context_menu.is_some() || wb.quick.is_some();
    if overlay {
        wb.dropdown = None;
        return;
    }
    if let Some((id, button)) = d.form_button.clone() {
        match crate::vault::form_anchor(wb, id, &button) {
            Some(r) => {
                if let Some(d) = wb.dropdown.as_mut() {
                    d.anchor = r;
                }
            }
            None => wb.dropdown = None,
        }
        return;
    }
    if d.history_filter {
        match crate::agent::history_tab::filter_anchor(wb) {
            Some((button, panel)) => {
                if let Some(d) = wb.dropdown.as_mut() {
                    d.anchor = button;
                    d.bounds = Some(panel);
                }
            }
            None => wb.dropdown = None,
        }
        return;
    }
    if let Some(c) = d.control.clone() {
        match crate::agent::menu::control_rect(wb, &c) {
            Some(r) => {
                if let Some(d) = wb.dropdown.as_mut() {
                    d.anchor = r;
                }
            }
            None => wb.dropdown = None,
        }
        return;
    }
    let Some(o) = d.owner.clone() else { return };
    let same_chat = wb.agent.chat_frame == wb.frame_count && wb.agent.current().is_some_and(|(c, _, s)| c.id == o.agent && s == o.sid);
    let at = same_chat
        .then(|| wb.agent.view_state["acts"].as_array().and_then(|a| a.iter().find(|x| x["act"] == o.act.as_str())).map(|x| Rect::new(x["rect"][0].as_f64().unwrap_or(0.0) as f32, x["rect"][1].as_f64().unwrap_or(0.0) as f32, x["rect"][2].as_f64().unwrap_or(0.0) as f32, x["rect"][3].as_f64().unwrap_or(0.0) as f32)))
        .flatten();
    let panel = wb.layout.aux;
    match at {
        Some(r) => {
            if let Some(d) = wb.dropdown.as_mut() {
                d.anchor = r;
                d.bounds = Some(panel);
            }
        }
        None => wb.dropdown = None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units() -> Units {
        Units { pad: 6.0, row_h: 26.0, in_h: 30.0, gap: 4.0, margin: 8.0, min_w: 220.0, floor_w: 80.0, after_input: 4.0 }
    }

    const WIN: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 700.0 };

    #[test]
    fn above_the_control_with_the_left_edges_aligned() {
        let a = Rect::new(300.0, 600.0, 60.0, 22.0);
        let (r, v) = place(a, WIN, 240.0, 3, &units());
        assert_eq!((r.x, v), (300.0, 3));
        assert!((a.y - (r.y + r.h) - 4.0).abs() < 0.5, "4 px above the control: {r:?}");
    }

    #[test]
    fn below_the_control_when_that_is_the_roomier_side() {
        let a = Rect::new(300.0, 30.0, 60.0, 22.0);
        let (r, v) = place(a, WIN, 240.0, 8, &units());
        assert_eq!(v, 8);
        assert!((r.y - (a.bottom() + 4.0)).abs() < 0.5, "under the control: {r:?}");
        assert!(r.bottom() <= WIN.bottom() - 8.0);
    }

    #[test]
    fn shifted_left_at_the_window_edge_and_never_wider_than_the_window() {
        // a long option label at the right edge: the right edge stops 8 px inside the window
        let a = Rect::new(960.0, 600.0, 30.0, 22.0);
        let (r, _) = place(a, WIN, 400.0, 3, &units());
        assert_eq!(r.x + r.w, 992.0, "{r:?}");
        assert!(r.x < a.x);
    }

    #[test]
    fn in_a_narrow_window_the_width_gives_way_to_the_window_less_the_margins() {
        let narrow = Rect::new(0.0, 0.0, 200.0, 700.0);
        let (r, _) = place(Rect::new(150.0, 600.0, 40.0, 22.0), narrow, 400.0, 3, &units());
        assert_eq!((r.x, r.w), (8.0, 184.0), "{r:?}");
    }

    #[test]
    fn fewer_rows_when_the_window_is_short() {
        let (_, v) = place(Rect::new(300.0, 200.0, 60.0, 22.0), Rect::new(0.0, 0.0, 1000.0, 300.0), 240.0, 14, &units());
        assert!((1..MAX_ROWS).contains(&v), "{v}");
    }

    #[test]
    fn rows_of_their_own_heights_make_the_list_as_tall_as_the_tallest_run() {
        let h = [26.0, 52.0, 78.0, 26.0];
        let (r, v, list) = place_rows(Rect::new(300.0, 600.0, 60.0, 22.0), WIN, 240.0, &h, &units());
        assert_eq!(v, 4);
        assert_eq!(list, 182.0, "all four rows");
        assert!((600.0 - 4.0 - (r.y + r.h)).abs() < 0.5, "{r:?}");
        // a short window shows fewer rows, and the list is the tallest run of that many
        let (_, v, list) = place_rows(Rect::new(300.0, 200.0, 60.0, 22.0), Rect::new(0.0, 0.0, 1000.0, 300.0), 240.0, &h, &units());
        assert!((1..4).contains(&v), "{v}");
        assert_eq!(list, window_h(&h, v));
    }

    #[test]
    fn the_tallest_run_of_rows() {
        assert_eq!(window_h(&[10.0, 40.0, 10.0, 10.0], 2), 50.0);
        assert_eq!(window_h(&[10.0, 40.0, 10.0, 10.0], 4), 70.0);
        assert_eq!(window_h(&[], 3), 0.0);
    }

    fn qi(label: &str) -> QuickItem {
        QuickItem { label: label.into(), id: label.into(), ..Default::default() }
    }

    /// Terminal, a heading over Claude Code and Codex, a separator over the last row.
    fn a_menu(highlight: Option<usize>) -> Dropdown {
        let items = vec![qi("Terminal"), qi("Claude Code"), qi("Codex"), qi("Add more agents")];
        let breaks = vec![Break::None, Break::Heading("AI agents".into()), Break::None, Break::Separator];
        Dropdown::build(Rect::new(300.0, 600.0, 60.0, 22.0), None, items, Vec::new(), Some(breaks), highlight, Box::new(|_, _, _| {}))
    }

    #[test]
    fn a_menu_has_no_filter_field() {
        let d = a_menu(Some(0));
        assert_eq!(d.dump()["filter"], false);
        let list = Dropdown::build(Rect::ZERO, None, vec![qi("a")], Vec::new(), None, None, Box::new(|_, _, _| {}));
        assert_eq!(list.dump()["filter"], true);
    }

    #[test]
    fn arrows_skip_the_separators_and_the_heading() {
        let mut d = a_menu(Some(0));
        let mut seen = vec![d.selected];
        for _ in 0..5 {
            d.nav(&Key::Down);
            seen.push(d.selected);
        }
        // one step per row: the heading and the separator are drawn above rows, never rows themselves
        assert_eq!(seen, [0, 1, 2, 3, 3, 3]);
        assert_eq!(d.dump()["rows"].as_array().map(Vec::len), Some(0), "nothing painted yet");
        for _ in 0..5 {
            d.nav(&Key::Up);
        }
        assert_eq!(d.selected, 0);
        assert!(matches!(d.break_of(d.items.iter().position(|i| i.label == "Claude Code").unwrap()), Break::Heading(_)));
    }

    #[test]
    fn no_row_is_highlighted_until_asked() {
        let mut d = a_menu(None);
        assert_eq!(d.dump()["selected"], Value::Null);
        d.nav(&Key::Down);
        assert_eq!(d.dump()["selected"], 0);
        let mut d = a_menu(None);
        d.nav(&Key::Up);
        assert_eq!(d.dump()["selected"], 3, "Up from nothing is the last row");
        // a pointer over a row highlights it
        let mut d = a_menu(None);
        d.rows = vec![(Rect::new(0.0, 30.0, 100.0, 26.0), 2, 2)];
        d.point_at(Point::new(50.0, 40.0));
        assert_eq!(d.dump()["selected"], 2);
    }

    #[test]
    fn a_break_is_never_picked_by_a_click() {
        let mut d = a_menu(None);
        // a row at y 30..56 with its heading drawn above it at 0..30
        d.rows = vec![(Rect::new(0.0, 30.0, 100.0, 26.0), 1, 1)];
        assert_eq!(d.pointer_row(Point::new(50.0, 10.0)), None, "the heading");
        assert_eq!(d.pointer_row(Point::new(50.0, 40.0)), Some((1, 1)));
        d.point_at(Point::new(50.0, 10.0));
        assert_eq!(d.dump()["selected"], Value::Null, "hovering a heading highlights nothing");
    }
}
