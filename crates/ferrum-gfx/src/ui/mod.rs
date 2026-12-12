//! Small reusable UI helpers (not a widget framework).

mod scroll;
mod text_input;

pub use scroll::{ScrollMetrics, Scrollbar, ScrollbarStyle, SmoothScroll};
pub use text_input::{TextInput, next_word_in, prev_word_in, word_range_in, TextInputResponse, TextInputStyle, ellipsize};

use crate::geometry::{Point, Rect};
use std::ops::Range;

/// Records interactive regions during paint; query the topmost one at a point.
/// Later pushes are considered on top (matching painter's order / layers).
#[derive(Debug, Clone)]
pub struct HitMap<T: Copy> {
    entries: Vec<(Rect, T)>,
}

impl<T: Copy> Default for HitMap<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T: Copy> HitMap<T> {
    pub fn new() -> Self {
        Self::default()
    }
    /// Clear (keeps capacity). Call at the start of paint.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    pub fn push(&mut self, rect: Rect, id: T) {
        self.entries.push((rect, id));
    }
    /// Topmost region containing `p`.
    pub fn hit(&self, p: Point) -> Option<T> {
        self.entries
            .iter()
            .rev()
            .find(|(r, _)| r.contains(p))
            .map(|(_, id)| *id)
    }
    /// Topmost region containing `p`, with its rect.
    pub fn hit_rect(&self, p: Point) -> Option<(Rect, T)> {
        self.entries
            .iter()
            .rev()
            .find(|(r, _)| r.contains(p))
            .copied()
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// Every region in paint order.
    pub fn entries(&self) -> &[(Rect, T)] {
        &self.entries
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Rows `[start, end)` intersecting the viewport, plus `overscan` rows on each side.
pub fn visible_range(
    scroll_offset: f32,
    viewport_h: f32,
    row_h: f32,
    count: usize,
    overscan: usize,
) -> Range<usize> {
    if count == 0 || row_h <= 0.0 || viewport_h <= 0.0 {
        return 0..0;
    }
    let first = (scroll_offset.max(0.0) / row_h).floor() as usize;
    let last = ((scroll_offset.max(0.0) + viewport_h) / row_h).ceil() as usize;
    let start = first.saturating_sub(overscan).min(count);
    let end = (last + overscan).min(count);
    start..end.max(start)
}

/// Clamp a scroll offset to `[0, content - viewport]`.
pub fn clamp_scroll(offset: f32, content: f32, viewport: f32) -> f32 {
    offset.clamp(0.0, (content - viewport).max(0.0))
}

/// Minimal scroll offset change that makes row `index` fully visible.
pub fn scroll_to_reveal(scroll_offset: f32, viewport_h: f32, row_h: f32, index: usize) -> f32 {
    let top = index as f32 * row_h;
    let bottom = top + row_h;
    if top < scroll_offset {
        top
    } else if bottom > scroll_offset + viewport_h {
        (bottom - viewport_h).max(0.0)
    } else {
        scroll_offset
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hitmap_topmost() {
        let mut h = HitMap::new();
        h.push(Rect::new(0.0, 0.0, 100.0, 100.0), 1);
        h.push(Rect::new(10.0, 10.0, 10.0, 10.0), 2);
        assert_eq!(h.hit(Point::new(15.0, 15.0)), Some(2));
        assert_eq!(h.hit(Point::new(50.0, 50.0)), Some(1));
        assert_eq!(h.hit(Point::new(150.0, 50.0)), None);
    }

    #[test]
    fn virtualisation() {
        assert_eq!(visible_range(0.0, 100.0, 20.0, 1000, 0), 0..5);
        assert_eq!(visible_range(10.0, 100.0, 20.0, 1000, 0), 0..6);
        assert_eq!(visible_range(200.0, 100.0, 20.0, 1000, 2), 8..17);
        assert_eq!(visible_range(19_990.0, 100.0, 20.0, 1000, 2), 997..1000);
        assert_eq!(visible_range(0.0, 100.0, 20.0, 0, 2), 0..0);
        assert_eq!(visible_range(1e9, 100.0, 20.0, 10, 2), 10..10);
        assert_eq!(scroll_to_reveal(0.0, 100.0, 20.0, 10), 120.0);
        assert_eq!(scroll_to_reveal(300.0, 100.0, 20.0, 10), 200.0);
        assert_eq!(scroll_to_reveal(190.0, 100.0, 20.0, 10), 190.0);
        assert_eq!(clamp_scroll(500.0, 300.0, 100.0), 200.0);
        assert_eq!(clamp_scroll(-5.0, 50.0, 100.0), 0.0);
    }
}
