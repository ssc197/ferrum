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

    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, rect: Rect, th: &UiTheme, m: &Metrics, bg: Color) {
        self.hits.clear();
        scene.fill_rect(rect, bg);
        if th.status_border.a > 0.0 {
            scene.fill_rect(Rect::new(rect.x, rect.y, rect.w, 1.0), th.status_border);
        }
        let pad = m.px(5.0);
        let gap = m.px(2.0);
        let icon_w = m.px(14.0);
        let fs = m.ui_small + 1.0;
        let mut left: Vec<usize> = (0..self.items.len())
            .filter(|&i| self.items[i].align == Align::Left)
            .collect();
        left.sort_by_key(|&i| -self.items[i].priority);
        let mut right: Vec<usize> = (0..self.items.len())
            .filter(|&i| self.items[i].align == Align::Right)
            .collect();
        // Laid out from the right edge: lowest priority right-most.
        right.sort_by_key(|&i| self.items[i].priority);
        let measure = |cx: &mut Cx, it: &StatusItem| {
            let l = cx.text().shape(&it.text, FontId::UI, fs, it.color.unwrap_or(th.status_fg));
            let w = l.width() + if it.icon.is_some() { icon_w + if it.text.is_empty() { 0.0 } else { m.px(4.0) } } else { 0.0 };
            (l, w + pad * 2.0)
        };
        let mut x = rect.x + m.px(6.0);
        let mut placed: Vec<(usize, Rect, std::sync::Arc<ferrum_gfx::ShapedLine>)> = Vec::new();
        for &i in &left {
            let (l, w) = measure(cx, &self.items[i]);
            placed.push((i, Rect::new(x, rect.y, w, rect.h), l));
            x += w + gap;
        }
        let left_end = x;
        let mut xr = rect.right() - m.px(6.0);
        for &i in &right {
            let (l, w) = measure(cx, &self.items[i]);
            if xr - w < left_end {
                break;
            }
            xr -= w;
            placed.push((i, Rect::new(xr, rect.y, w, rect.h), l));
            xr -= gap;
        }
        for (i, r, _) in &placed {
            let it = &self.items[*i];
            if let Some(b) = it.background {
                scene.fill_rect(*r, b);
            }
            if self.hover == Some(*i) && it.command.is_some() {
                scene.fill_rect(*r, th.status_hover_bg);
            }
        }
        for (i, r, l) in &placed {
            let it = &self.items[*i];
            let mut tx = r.x + pad;
            if let Some(ic) = it.icon {
                let s = icon_w;
                icons::draw(
                    scene,
                    ic,
                    Rect::new(tx, r.y + (r.h - s) * 0.5, s, s),
                    it.color.unwrap_or(th.status_fg),
                );
                tx += s + if it.text.is_empty() { 0.0 } else { m.px(4.0) };
            }
            scene.draw_text_line(l, Point::new(tx, r.y), r.h);
            self.hits.push((*r, *i));
        }
    }
}
