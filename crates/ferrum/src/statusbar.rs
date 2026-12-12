//! Status bar items, registered dynamically by id.
//!
//! `wb.status.set(StatusItem::new("my.item", "text").right(50).command("some.command"))`
//! adds or updates an item; `wb.status.remove("my.item")` removes it.

use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

#[derive(Clone, Debug)]
pub struct StatusItem {
    pub id: String,
    pub text: String,
    pub tooltip: String,
    pub icon: Option<Icon>,
    pub command: Option<String>,
    pub args: Value,
    pub align: Align,
    /// Higher = further left (VS Code semantics, for both alignments).
    pub priority: i32,
    pub color: Option<Color>,
    pub background: Option<Color>,
    /// A 6 px dot before the text instead of an icon (branch, problem counts).
    pub dot: Option<Color>,
}

impl StatusItem {
    pub fn new(id: &str, text: impl Into<String>) -> StatusItem {
        StatusItem {
            id: id.to_string(),
            text: text.into(),
            tooltip: String::new(),
            icon: None,
            command: None,
            args: Value::Null,
            align: Align::Left,
            priority: 0,
            color: None,
            background: None,
            dot: None,
        }
    }
    pub fn left(mut self, priority: i32) -> Self {
        self.align = Align::Left;
        self.priority = priority;
        self
    }
    pub fn right(mut self, priority: i32) -> Self {
        self.align = Align::Right;
        self.priority = priority;
        self
    }
    pub fn command(mut self, c: &str) -> Self {
        self.command = Some(c.to_string());
        self
    }
    pub fn icon(mut self, i: Icon) -> Self {
        self.icon = Some(i);
        self
    }
    pub fn dot(mut self, c: Color) -> Self {
        self.dot = Some(c);
        self
    }
    pub fn tooltip(mut self, t: &str) -> Self {
        self.tooltip = t.to_string();
        self
    }
}

#[derive(Default)]
pub struct StatusBar {
    items: Vec<StatusItem>,
    hits: Vec<(Rect, usize)>,
    pub hover: Option<usize>,
}

impl StatusBar {
    /// Add or replace (by id).
    pub fn set(&mut self, item: StatusItem) {
        match self.items.iter_mut().find(|i| i.id == item.id) {
            Some(slot) => *slot = item,
            None => self.items.push(item),
        }
    }
    pub fn remove(&mut self, id: &str) {
        self.items.retain(|i| i.id != id);
    }
    pub fn get(&self, id: &str) -> Option<&StatusItem> {
        self.items.iter().find(|i| i.id == id)
    }
    pub fn items(&self) -> &[StatusItem] {
        &self.items
    }

    /// Item under `p` (index into `items`).
    pub fn hit(&self, p: Point) -> Option<usize> {
        self.hits.iter().find(|(r, _)| r.contains(p)).map(|(_, i)| *i)
    }

    /// Where the item with `id` was last painted.
    pub fn rect_of(&self, id: &str) -> Option<Rect> {
        self.hits.iter().find(|(_, i)| self.items.get(*i).is_some_and(|it| it.id == id)).map(|(r, _)| *r)
    }

    pub fn item(&self, i: usize) -> Option<&StatusItem> {
        self.items.get(i)
    }

    /// Paint the bar: `ui.label` text on the frame, the left group from
    /// `left_x`, the right group ending 16 px from the right, 18 px between items; an
    /// item's hit rect is its content + 6 px each side, full height. Items with a
    /// background are pills (20 high, radius 10, a 6 px dot + text). An item whose `command` is
    /// not registered (its feature is off) is not painted: `command_exists` is one hash lookup
    /// per item.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, left_x: f32, th: &UiTheme, m: &Metrics, bg: Color, command_exists: &dyn Fn(&str) -> bool) {
        self.hits.clear();
        if bg.a > 0.0 {
            scene.fill_rect(rect, bg);
        }
        let pad = m.px(6.0);
        let gap = m.px(18.0) - 2.0 * pad;
        let icon_w = m.px(13.0);
        let dot_w = m.px(6.0);
        let fs = m.px(12.0);
        let pill_pad = m.px(10.0) - pad;
        let shown = |it: &StatusItem| it.command.as_deref().is_none_or(command_exists);
        let mut left: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].align == Align::Left && shown(&self.items[i])).collect();
        left.sort_by_key(|&i| -self.items[i].priority);
        let mut right: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].align == Align::Right && shown(&self.items[i])).collect();
        // Laid out from the right edge: lowest priority right-most.
        right.sort_by_key(|&i| self.items[i].priority);
        let pill = |it: &StatusItem| it.background.is_some() && !it.text.is_empty();
        let measure = |cx: &mut Cx, it: &StatusItem| {
            let l = cx.text().shape(&it.text, FontId::UI, fs, it.color.unwrap_or(th.status_fg));
            let lead = if pill(it) || it.dot.is_some() {
                dot_w + m.px(6.0)
            } else if it.icon.is_some() {
                icon_w + if it.text.is_empty() { 0.0 } else { m.px(6.0) }
            } else {
                0.0
            };
            let extra = if pill(it) { pill_pad * 2.0 } else { 0.0 };
            (l.clone(), (l.width() + lead + extra + pad * 2.0).round())
        };
        let mut x = left_x - pad;
        let mut placed: Vec<(usize, Rect, std::sync::Arc<ferrum_gfx::ShapedLine>)> = Vec::new();
        for &i in &left {
            let it = &self.items[i];
            if it.text.is_empty() && it.icon.is_none() {
                continue;
            }
            let (l, w) = measure(cx, it);
            placed.push((i, Rect::new(x, rect.y, w, rect.h), l));
            x += w + gap;
        }
        let left_end = x;
        let mut xr = rect.right() - m.px(16.0) + pad;
        for &i in &right {
            let it = &self.items[i];
            if it.text.is_empty() && it.icon.is_none() {
                continue;
            }
            let (l, w) = measure(cx, it);
            if xr - w < left_end {
                break;
            }
            xr -= w;
            placed.push((i, Rect::new(xr, rect.y, w, rect.h), l));
            xr -= gap;
        }
        let hover_h = m.px(22.0);
        for (i, r, l) in &placed {
            let it = &self.items[*i];
            let fg = it.color.unwrap_or(th.status_fg);
            if self.hover == Some(*i) && it.command.is_some() {
                let hr = Rect::new(r.x, r.y + ((r.h - hover_h) * 0.5).round(), r.w, hover_h);
                scene.fill_rounded(hr, m.px(6.0), th.status_hover_bg);
            }
            let mut tx = r.x + pad;
            if pill(it) {
                let ph = m.px(20.0);
                let pr = Rect::new(r.x + pad, r.y + ((r.h - ph) * 0.5).round(), r.w - 2.0 * pad, ph);
                scene.fill_rounded(pr, ph * 0.5, it.background.unwrap_or(bg));
                tx += pill_pad;
            }
            if pill(it) || it.dot.is_some() {
                let c = it.dot.unwrap_or(fg);
                scene.fill_rounded(Rect::new(tx, r.y + ((r.h - dot_w) * 0.5).round(), dot_w, dot_w), dot_w * 0.5, c);
                tx += dot_w + m.px(6.0);
            } else if let Some(ic) = it.icon {
                let c = if it.color.is_some() { fg } else if it.text.is_empty() { th.icon_subtle } else { fg };
                icons::draw(scene, ic, Rect::new(tx, r.y + ((r.h - icon_w) * 0.5).round(), icon_w, icon_w), c);
                tx += icon_w + if it.text.is_empty() { 0.0 } else { m.px(6.0) };
            }
            scene.draw_text_line(l, Point::new(tx, r.y), r.h);
            self.hits.push((*r, *i));
        }
    }
}
