//! An anchored dropdown with a filter field: the list a composer
//! control opens right above itself (the chat's model, mode and option controls). It takes
//! the popup menu's look (radius 10, rows of `menu_row_h`, the check mark column) and adds
//! the filter field at its top; the Quick Pick at the top of the window stays the route of
//! the command palette and the key bindings.
//!
//! Placement: left edges aligned, directly above the anchor; below it when there is no room
//! above; shifted left (or narrowed) to stay inside the window. Keys: type to filter, Up /
//! Down, Enter, Escape. A click outside closes it without a change.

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

pub struct Dropdown {
    pub input: TextInput,
    items: Vec<QuickItem>,
    /// Indices into `items` that match the filter.
    shown: Vec<usize>,
    /// Position in `shown`.
    selected: usize,
    scroll: usize,
    pub anchor: Rect,
    pub rect: Rect,
    input_rect: Rect,
    rows: Vec<(Rect, usize)>,
    on_pick: Option<Pick>,
}

impl Dropdown {
    fn checked(it: &QuickItem) -> bool {
        it.detail == "current"
    }

    fn refilter(&mut self) {
        let q = self.input.text().trim().to_string();
        self.shown = (0..self.items.len())
            .filter(|i| q.is_empty() || crate::fuzzy::fuzzy_match(&q, &self.items[*i].label).is_some() || crate::fuzzy::fuzzy_match(&q, &self.items[*i].description).is_some())
            .collect();
        self.selected = 0;
        self.scroll = 0;
    }

    fn reveal(&mut self, visible: usize) {
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + visible.max(1) {
            self.scroll = self.selected + 1 - visible.max(1);
        }
    }

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, th: &UiTheme, m: &Metrics) {
        self.rows.clear();
        let pad = m.px(6.0);
        let row_h = m.menu_row_h;
        let in_h = m.px(30.0);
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
        let want = pad * 2.0 + row_pad * 2.0 + check_w + label_w + if desc_w > 0.0 { m.px(24.0) + desc_w } else { 0.0 };
        let max_w = (area.w - margin * 2.0).max(m.px(80.0));
        let w = want.ceil().max(self.anchor.w).max(m.px(220.0)).min(max_w);
        // rows that fit on the roomier side
        let above = self.anchor.y - gap - area.y - margin;
        let below = area.bottom() - self.anchor.bottom() - gap - margin;
        let room = above.max(below) - pad * 2.0 - in_h - m.px(4.0);
        let fit = ((room / row_h).floor() as usize).max(1);
        let visible = self.shown.len().clamp(1, MAX_ROWS).min(fit);
        self.reveal(visible);
        let list_h = visible as f32 * row_h;
        let h = pad * 2.0 + in_h + m.px(4.0) + list_h;
        let mut x = self.anchor.x;
        if x + w > area.right() - margin {
            x = area.right() - margin - w;
        }
        x = x.max(area.x + margin);
        let mut y = self.anchor.y - gap - h;
        if y < area.y + margin && below >= above.min(h) || y < area.y + margin {
            // no room above: below the control
            y = self.anchor.bottom() + gap;
        }
        if y + h > area.bottom() - margin {
            y = (area.bottom() - margin - h).max(area.y);
        }
        let r = Rect::new(x.round(), y.round(), w, h);
        self.rect = r;
        scene.push_layer();
        crate::view_kit::popup_box(scene, th, m, r, RADIUS * m.zoom, th.menu_bg, th.menu_border, 1);
        let ir = Rect::new(r.x + pad, r.y + pad, r.w - pad * 2.0, in_h);
        self.input_rect = ir;
        let mut style = crate::view_kit::input_style(th, m);
        style.radius = m.px(6.0);
        self.input.style = style;
        self.input.set_focused(true);
        self.input.paint(scene, cx, ir);
        let mut yy = ir.bottom() + m.px(4.0);
        if self.shown.is_empty() {
            let l = cx.text().shape("No options match", FontId::UI, m.ui, th.text_subtle);
            scene.draw_text_line(&l, Point::new(r.x + pad + row_pad, yy), row_h);
        }
        for (pos, &i) in self.shown.iter().enumerate().skip(self.scroll).take(visible) {
            let it = &self.items[i];
            let rr = Rect::new(r.x + pad, yy, r.w - pad * 2.0, row_h);
            let sel = pos == self.selected;
            if sel {
                scene.fill_rounded(rr, m.px(6.0), th.menu_sel_bg);
            }
            let fg = if sel { th.menu_sel_fg } else { th.menu_fg };
            let tx = rr.x + row_pad + check_w;
            let desc = if it.description.is_empty() { None } else { Some(cx.text().shape(&it.description, FontId::UI, m.px(12.0), th.text_subtle)) };
            let dw = desc.as_ref().map_or(0.0, |d| d.width().min((rr.right() - row_pad - tx) * 0.5));
            let lw = (rr.right() - row_pad - tx - if dw > 0.0 { dw + m.px(12.0) } else { 0.0 }).max(0.0);
            let l = crate::view_kit::ellipsize(cx, &it.label, FontId::UI, m.ui, lw, fg);
            scene.draw_text_color(&l, Point::new(tx, yy + l.baseline_in(row_h)), fg);
            if let Some(d) = desc {
                let d = if d.width() > dw { crate::view_kit::ellipsize(cx, &it.description, FontId::UI, m.px(12.0), dw, th.text_subtle) } else { d };
                scene.draw_text_color(&d, Point::new((rr.right() - row_pad - d.width()).round(), yy + d.baseline_in(row_h)), th.text_subtle);
            }
            if Self::checked(it) {
                let s = m.px(12.0);
                let c = Rect::new(rr.x + row_pad + (m.px(16.0) - s) * 0.5, yy + (row_h - s) * 0.5, s, s);
                scene.line(Point::new(c.x + s * 0.1, c.y + s * 0.55), Point::new(c.x + s * 0.4, c.y + s * 0.82), 1.5, fg);
                scene.line(Point::new(c.x + s * 0.4, c.y + s * 0.82), Point::new(c.x + s * 0.92, c.y + s * 0.2), 1.5, fg);
            }
            self.rows.push((rr, pos));
            yy += row_h;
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
            "selected": self.selected,
            "rows": self.rows.iter().map(|(r, pos)| {
                let it = &self.items[self.shown[*pos]];
                json!({"label": it.label, "description": it.description, "checked": Self::checked(it), "id": it.id, "rect": j(*r)})
            }).collect::<Vec<_>>(),
            "count": self.shown.len(),
        })
    }
}

/// Open a dropdown under `anchor` (the control's rect) with `items` (an item whose `detail`
/// is "current" is checked and selected first); `on_pick` runs with the chosen item.
pub fn open(wb: &mut Workbench, anchor: Rect, items: Vec<QuickItem>, on_pick: Pick) {
    let mut d = Dropdown {
        input: TextInput::new().with_placeholder("Select an option\u{2026}"),
        items,
        shown: Vec::new(),
        selected: 0,
        scroll: 0,
        anchor,
        rect: Rect::ZERO,
        input_rect: Rect::ZERO,
        rows: Vec::new(),
        on_pick: Some(on_pick),
    };
    d.refilter();
    d.selected = d.shown.iter().position(|i| Dropdown::checked(&d.items[*i])).unwrap_or(0);
    d.input.set_focused(true);
    wb.dropdown = Some(d);
}

/// Close without a change; the focus goes back to the composer.
pub fn cancel(wb: &mut Workbench, cx: &mut Cx) {
    if wb.dropdown.take().is_some() {
        back_to_composer(wb, cx);
    }
}

fn back_to_composer(wb: &mut Workbench, cx: &mut Cx) {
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
    back_to_composer(wb, cx);
    if let Some(cb) = cb {
        cb(wb, cx, &it);
    }
}

/// An event while a dropdown is open. Returns: consumed.
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx) -> bool {
    let Some(d) = wb.dropdown.as_mut() else { return false };
    match ev {
        Event::KeyDown { key, .. } => {
            match key {
                Key::Escape => {
                    cancel(wb, cx);
                    return true;
                }
                Key::Down => d.selected = (d.selected + 1).min(d.shown.len().saturating_sub(1)),
                Key::Up => d.selected = d.selected.saturating_sub(1),
                Key::Home if d.input.text().is_empty() => d.selected = 0,
                Key::End if d.input.text().is_empty() => d.selected = d.shown.len().saturating_sub(1),
                Key::Enter => {
                    let at = d.selected;
                    choose(wb, cx, at);
                    return true;
                }
                Key::Tab => {}
                _ => {
                    let before = d.input.text().to_string();
                    d.input.event(ev, cx);
                    if d.input.text() != before {
                        d.refilter();
                    }
                }
            }
            cx.request_redraw();
            true
        }
        Event::TextInput(_) | Event::ImePreedit { .. } => {
            let before = d.input.text().to_string();
            d.input.event(ev, cx);
            if d.input.text() != before {
                d.refilter();
            }
            cx.request_redraw();
            true
        }
        Event::MouseMove { pos, .. } => {
            if let Some((_, p)) = d.rows.iter().find(|(r, _)| r.contains(*pos)) {
                d.selected = *p;
                cx.request_redraw();
            }
            d.rect.contains(*pos)
        }
        Event::MouseDown { button, pos, .. } => {
            if let Some(p) = d.rows.iter().find(|(r, _)| r.contains(*pos)).map(|(_, p)| *p) {
                choose(wb, cx, p);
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
            d.input.event(ev, cx);
            d.rect.contains(ev_pos(ev))
        }
        Event::Scroll { delta, pos, .. } if d.rect.contains(*pos) => {
            let max = d.shown.len().saturating_sub(MAX_ROWS);
            d.scroll = if delta.y > 0.0 { (d.scroll + 1).min(max) } else { d.scroll.saturating_sub(1) };
            cx.request_redraw();
            true
        }
        _ => false,
    }
}

fn ev_pos(ev: &Event) -> Point {
    match ev {
        Event::MouseUp { pos, .. } => *pos,
        _ => Point::new(-1.0, -1.0),
    }
}
