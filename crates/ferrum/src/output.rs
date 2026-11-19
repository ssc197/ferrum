//! Output panel view: the application log.

use crate::applog;
use crate::workbench::Workbench;
use crate::workbench::views::PanelView;
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, visible_range};
use ferrum_gfx::{Cx, Event, FontId, MouseButton, Point, Rect, Scene};
use std::any::Any;

pub const ID: &str = "workbench.panel.output";

/// The Output panel is on screen (log lines are visible only then).
pub fn is_showing(wb: &Workbench) -> bool {
    wb.panel.visible && wb.panel.active_id() == Some(ID)
}

pub struct OutputView {
    scroll: f32,
    /// Stick to the bottom as new lines arrive.
    follow: bool,
    scrollbar: Scrollbar,
    rect: Rect,
    line_h: f32,
    /// `applog::version()` at the last paint / wake.
    seen: u64,
}

impl Default for OutputView {
    fn default() -> Self {
        Self::new()
    }
}

impl OutputView {
    pub fn new() -> OutputView {
        OutputView {
            scroll: 0.0,
            follow: true,
            scrollbar: Scrollbar::vertical(),
            rect: Rect::ZERO,
            line_h: 18.0,
            seen: u64::MAX,
        }
    }

    fn metrics(&self) -> ScrollMetrics {
        ScrollMetrics {
            viewport: self.rect.h,
            content: applog::len() as f32 * self.line_h + 8.0,
            offset: self.scroll,
        }
    }
}

impl PanelView for OutputView {
    fn id(&self) -> &'static str {
        ID
    }
    fn title(&self) -> String {
        "Output".into()
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn on_wake(&mut self, wb: &mut Workbench, _cx: &mut Cx) -> bool {
        // New log lines repaint the panel only while it is showing.
        let v = applog::version();
        let changed = v != self.seen;
        if is_showing(wb) {
            self.seen = v;
        }
        changed && is_showing(wb)
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, _focused: bool) {
        self.seen = applog::version();
        let m = wb.m;
        let th = &wb.theme;
        self.rect = rect;
        let fs = (m.editor_font - 1.0).max(8.0);
        self.line_h = (fs * 1.4).round();
        let n = applog::len();
        let max = (n as f32 * self.line_h + 8.0 - rect.h).max(0.0);
        if self.follow {
            self.scroll = max;
        }
        self.scroll = self.scroll.clamp(0.0, max);
        let range = visible_range(self.scroll, rect.h, self.line_h, n, 0);
        let lines = applog::lines(range.start, range.end);
        scene.push_clip(rect);
        for (k, text) in lines.iter().enumerate() {
            let i = range.start + k;
            let y = rect.y + 4.0 + i as f32 * self.line_h - self.scroll;
            let color = if text.contains(" ERROR ") {
                th.error_fg
            } else if text.contains(" WARN ") {
                th.warning_icon
            } else {
                th.editor_fg
            };
            let shown: String = text.chars().take(400).collect();
            let l = cx.text().shape(&shown, FontId::MONO, fs, color);
            scene.draw_text_line(&l, Point::new(rect.x + m.px(20.0), y), self.line_h);
        }
        scene.pop_clip();
        let track = Rect::new(rect.right() - m.px(14.0), rect.y, m.px(14.0), rect.h);
        let style = crate::editor::paint_style(th);
        self.scrollbar.paint(scene, track, self.metrics(), &style);
    }

    fn event(&mut self, _wb: &mut Workbench, ev: &Event, cx: &mut Cx, rect: Rect) -> bool {
        let track = Rect::new(rect.right() - 14.0, rect.y, 14.0, rect.h);
        let style = ferrum_gfx::ui::ScrollbarStyle::default();
        match ev {
            Event::Scroll { delta, pos, .. } if rect.contains(*pos) => {
                let max = self.metrics().max_offset();
                self.scroll = (self.scroll + delta.y).clamp(0.0, max);
                self.follow = self.scroll >= max - 1.0;
                cx.request_redraw();
                true
            }
            Event::MouseDown {
                button: MouseButton::Left,
                pos,
                ..
            } => {
                if let Some(off) = self.scrollbar.mouse_down(*pos, track, self.metrics(), &style) {
                    self.scroll = off;
                    self.follow = false;
                    cx.request_redraw();
                    return true;
                }
                rect.contains(*pos)
            }
            Event::MouseMove { pos, .. } => {
                if let Some(off) = self.scrollbar.mouse_move(*pos, track, self.metrics(), &style) {
                    self.scroll = off;
                    self.follow = self.scroll >= self.metrics().max_offset() - 1.0;
                    cx.request_redraw();
                    return true;
                }
                false
            }
            Event::MouseUp { .. } => self.scrollbar.mouse_up(),
            _ => false,
        }
    }
}

/// Placeholder panel registered under the terminal id until the terminal view lands.
pub struct PlaceholderPanel {
    pub id: &'static str,
    pub title: &'static str,
    pub message: &'static str,
}

impl PanelView for PlaceholderPanel {
    fn id(&self) -> &'static str {
        self.id
    }
    fn title(&self) -> String {
        self.title.to_string()
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, _focused: bool) {
        let l = cx.text().shape(self.message, FontId::UI, wb.m.ui, wb.theme.desc_fg);
        scene.draw_text_line(&l, Point::new(rect.x + wb.m.px(20.0), rect.y + wb.m.px(10.0)), wb.m.px(22.0));
    }
    fn event(&mut self, _wb: &mut Workbench, _ev: &Event, _cx: &mut Cx, _rect: Rect) -> bool {
        false
    }
}
