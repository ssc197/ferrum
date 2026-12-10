//! Scrollbar painter + drag math, and a timer-driven smooth-scroll animator.

use crate::geometry::{Color, Point, Rect};
use crate::scene::Scene;
use std::time::{Duration, Instant};

/// Scroll state along one axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollMetrics {
    /// Visible length.
    pub viewport: f32,
    /// Total content length.
    pub content: f32,
    /// Current offset (0 = start).
    pub offset: f32,
}

impl ScrollMetrics {
    pub fn max_offset(&self) -> f32 {
        (self.content - self.viewport).max(0.0)
    }
    pub fn scrollable(&self) -> bool {
        self.content > self.viewport + 0.5
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScrollbarStyle {
    pub track: Color,
    pub thumb: Color,
    pub thumb_hover: Color,
    pub thumb_active: Color,
    pub min_thumb: f32,
    /// A pill-shaped slider: radius = half the bar's thickness.

    pub round: bool,
}

impl Default for ScrollbarStyle {
    /// VS Code dark defaults (`scrollbarSlider.*`).
    fn default() -> Self {
        Self {
            track: Color::TRANSPARENT,
            thumb: Color::rgba(0x79797966),
            thumb_hover: Color::rgba(0x646464b3),
            thumb_active: Color::rgba(0xbfbfbf66),
            min_thumb: 20.0,
            round: false,
        }
    }
}

/// Interaction state for one scrollbar.
#[derive(Clone, Copy, Debug, Default)]
pub struct Scrollbar {
    pub vertical: bool,
    pub hovered: bool,
    /// Pointer offset within the thumb while dragging.
    drag: Option<f32>,
    pub style_override: Option<ScrollbarStyle>,
}

impl Scrollbar {
    pub fn vertical() -> Self {
        Self {
            vertical: true,
            ..Default::default()
        }
    }
    pub fn horizontal() -> Self {
        Self {
            vertical: false,
            ..Default::default()
        }
    }

    fn axis(&self, p: Point) -> f32 {
        if self.vertical { p.y } else { p.x }
    }
    fn track_span(&self, track: &Rect) -> (f32, f32) {
        if self.vertical {
            (track.y, track.h)
        } else {
            (track.x, track.w)
        }
    }

    /// Thumb rect inside `track`, or None if nothing to scroll.
    pub fn thumb_rect(
        &self,
        track: Rect,
        m: ScrollMetrics,
        style: &ScrollbarStyle,
    ) -> Option<Rect> {
        if !m.scrollable() {
            return None;
        }
        let (start, len) = self.track_span(&track);
        let thumb_len = (len * m.viewport / m.content).clamp(style.min_thumb.min(len), len);
        let travel = len - thumb_len;
        let pos = start
            + if m.max_offset() > 0.0 {
                travel * (m.offset / m.max_offset()).clamp(0.0, 1.0)
            } else {
                0.0
            };
        Some(if self.vertical {
            Rect::new(track.x, pos, track.w, thumb_len)
        } else {
            Rect::new(pos, track.y, thumb_len, track.h)
        })
    }

    /// Offset for a thumb whose leading edge is at `thumb_start` (axis coordinate).
    fn offset_for_thumb(
        &self,
        track: Rect,
        m: ScrollMetrics,
        thumb_start: f32,
        style: &ScrollbarStyle,
    ) -> f32 {
        let (start, len) = self.track_span(&track);
        let thumb_len =
            (len * m.viewport / m.content.max(1e-3)).clamp(style.min_thumb.min(len), len);
        let travel = (len - thumb_len).max(1e-3);
        ((thumb_start - start) / travel).clamp(0.0, 1.0) * m.max_offset()
    }

    pub fn paint(&self, scene: &mut Scene, track: Rect, m: ScrollMetrics, style: &ScrollbarStyle) {
        let style = self.style_override.as_ref().unwrap_or(style);
        scene.fill_rect(track, style.track);
        if let Some(t) = self.thumb_rect(track, m, style) {
            let c = if self.drag.is_some() {
                style.thumb_active
            } else if self.hovered {
                style.thumb_hover
            } else {
                style.thumb
            };
            if style.round {
                scene.fill_rounded(t, (t.w.min(t.h) * 0.5).floor(), c);
            } else {
                scene.fill_rect(t, c);
            }
        }
    }

    /// Mouse down at `pos`. Returns the new offset if the press was on the track
    /// (thumb jumps so its center is under the pointer) and starts a drag.
    /// Returns None (and does nothing) if `pos` is outside the track.
    pub fn mouse_down(
        &mut self,
        pos: Point,
        track: Rect,
        m: ScrollMetrics,
        style: &ScrollbarStyle,
    ) -> Option<f32> {
        if !track.contains(pos) {
            return None;
        }
        let thumb = self.thumb_rect(track, m, style)?;
        let p = self.axis(pos);
        let (t0, tl) = if self.vertical {
            (thumb.y, thumb.h)
        } else {
            (thumb.x, thumb.w)
        };
        if p >= t0 && p < t0 + tl {
            self.drag = Some(p - t0);
            Some(m.offset)
        } else {
            self.drag = Some(tl * 0.5);
            Some(self.offset_for_thumb(track, m, p - tl * 0.5, style))
        }
    }

    /// While dragging, returns the new offset for pointer `pos`.
    pub fn mouse_move(
        &mut self,
        pos: Point,
        track: Rect,
        m: ScrollMetrics,
        style: &ScrollbarStyle,
    ) -> Option<f32> {
        self.hovered = track.contains(pos);
        let grab = self.drag?;
        Some(self.offset_for_thumb(track, m, self.axis(pos) - grab, style))
    }

    pub fn mouse_up(&mut self) -> bool {
        self.drag.take().is_some()
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }
}

/// Ease-out smooth scrolling driven by `Cx::request_timer`.
///
/// Usage: on wheel input call `scroll_by`, then while `tick(now)` returns true, request
/// a redraw and a timer of [`SmoothScroll::FRAME`]; read `value()` when painting.
#[derive(Clone, Copy, Debug)]
pub struct SmoothScroll {
    from: f32,
    target: f32,
    value: f32,
    start: Instant,
    pub duration: Duration,
    animating: bool,
}

impl SmoothScroll {
    /// Timer interval to use while animating.
    pub const FRAME: Duration = Duration::from_millis(8);

    pub fn new(value: f32) -> Self {
        Self {
            from: value,
            target: value,
            value,
            start: Instant::now(),
            duration: Duration::from_millis(125),
            animating: false,
        }
    }

    pub fn value(&self) -> f32 {
        self.value
    }
    pub fn target(&self) -> f32 {
        self.target
    }
    pub fn is_animating(&self) -> bool {
        self.animating
    }

    /// Jump without animation (e.g. touchpad deltas, scrollbar drags).
    pub fn jump(&mut self, value: f32) {
        self.from = value;
        self.target = value;
        self.value = value;
        self.animating = false;
    }

    /// Animate toward `target` (clamped to `[0, max]`) starting at `now`.
    pub fn set_target(&mut self, target: f32, max: f32, now: Instant) {
        let target = target.clamp(0.0, max.max(0.0));
        if (target - self.target).abs() < 0.01 && self.animating {
            return;
        }
        self.from = self.value;
        self.target = target;
        self.start = now;
        self.animating = (self.target - self.value).abs() > 0.01;
        if !self.animating {
            self.value = target;
        }
    }

    /// Add `delta` to the current target.
    pub fn scroll_by(&mut self, delta: f32, max: f32, now: Instant) {
        let base = self.target;
        self.set_target(base + delta, max, now);
    }

    /// Advance; returns true while still animating.
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.animating {
            return false;
        }
        let t = (now.saturating_duration_since(self.start).as_secs_f32()
            / self.duration.as_secs_f32().max(1e-3))
        .clamp(0.0, 1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        self.value = self.from + (self.target - self.from) * e;
        if t >= 1.0 {
            self.value = self.target;
            self.animating = false;
        }
        self.animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_and_drag() {
        let style = ScrollbarStyle::default();
        let mut sb = Scrollbar::vertical();
        let track = Rect::new(90.0, 0.0, 10.0, 100.0);
        let m = ScrollMetrics {
            viewport: 100.0,
            content: 400.0,
            offset: 0.0,
        };
        let t = sb.thumb_rect(track, m, &style).unwrap();
        assert_eq!((t.y, t.h), (0.0, 25.0));
        let m_end = ScrollMetrics { offset: 300.0, ..m };
        assert_eq!(sb.thumb_rect(track, m_end, &style).unwrap().y, 75.0);
        assert!(
            sb.thumb_rect(
                track,
                ScrollMetrics {
                    viewport: 100.0,
                    content: 50.0,
                    offset: 0.0
                },
                &style
            )
            .is_none()
        );
        // Grab thumb at its middle and drag down 37.5px -> half way.
        assert_eq!(
            sb.mouse_down(Point::new(95.0, 12.5), track, m, &style),
            Some(0.0)
        );
        let off = sb
            .mouse_move(Point::new(95.0, 50.0), track, m, &style)
            .unwrap();
        assert!((off - 150.0).abs() < 0.01, "{off}");
        assert!(sb.mouse_up());
        assert!(
            sb.mouse_move(Point::new(95.0, 60.0), track, m, &style)
                .is_none()
        );
        // Click on the track: thumb centers at pointer.
        let off = sb
            .mouse_down(Point::new(95.0, 100.0 - 12.5), track, m, &style)
            .unwrap();
        assert!((off - 300.0).abs() < 0.01);
        assert_eq!(
            sb.mouse_down(Point::new(10.0, 10.0), track, m, &style),
            None
        );
    }

    #[test]
    fn smooth_scroll_converges() {
        let now = Instant::now();
        let mut s = SmoothScroll::new(0.0);
        s.scroll_by(100.0, 1000.0, now);
        assert!(s.is_animating());
        assert!(s.tick(now + Duration::from_millis(40)));
        assert!(s.value() > 0.0 && s.value() < 100.0);
        assert!(!s.tick(now + Duration::from_millis(500)));
        assert_eq!(s.value(), 100.0);
        s.scroll_by(5000.0, 1000.0, now);
        assert_eq!(s.target(), 1000.0);
        s.jump(3.0);
        assert!(!s.is_animating());
        assert_eq!(s.value(), 3.0);
    }

    /// The slider of a 10 px scroll bar has radius 5 (half its thickness).

    #[test]
    fn a_rounded_slider_has_half_its_thickness_as_radius() {
        use crate::geometry::Size;
        use crate::scene::Painted;
        let style = ScrollbarStyle { round: true, ..ScrollbarStyle::default() };
        let mut scene = Scene::new(Size::new(200.0, 200.0), 1.0);
        let m = ScrollMetrics { viewport: 100.0, content: 400.0, offset: 0.0 };
        Scrollbar::vertical().paint(&mut scene, Rect::new(190.0, 0.0, 10.0, 100.0), m, &style);
        let radii: Vec<f32> = scene.inspect().iter().filter_map(|p| match p {
            Painted::Rect { style, .. } if style.fill.a > 0.0 => Some(style.radius),
            _ => None,
        }).collect();
        assert_eq!(radii, vec![5.0], "one thumb with radius 5");
        // the default stays square
        let mut scene = Scene::new(Size::new(200.0, 200.0), 1.0);
        Scrollbar::vertical().paint(&mut scene, Rect::new(190.0, 0.0, 10.0, 100.0), m, &ScrollbarStyle::default());
        assert!(scene.inspect().iter().all(|p| !matches!(p, Painted::Rect { style, .. } if style.radius > 0.0)));
    }
}
