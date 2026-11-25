//! Output panel view: the application log ("Log (Window)") and named channels other parts
//! append to (VS Code's Output channels, e.g. "Agent Customizations"). A selector row at the
//! top switches between them when a channel exists.

use crate::applog;
use crate::workbench::Workbench;
use crate::workbench::views::PanelView;
use ferrum_gfx::ui::{ScrollMetrics, Scrollbar, visible_range};
use ferrum_gfx::{Cx, Event, FontId, MouseButton, Point, Rect, Scene};
use std::any::Any;

pub const ID: &str = "workbench.panel.output";

/// The application log's name in the channel selector.
pub const LOG: &str = "Log (Window)";

static CHANNELS: std::sync::Mutex<Vec<(String, Vec<String>)>> = std::sync::Mutex::new(Vec::new());
static CH_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Lines a channel keeps.
const CHANNEL_MAX: usize = 5000;

fn channels() -> std::sync::MutexGuard<'static, Vec<(String, Vec<String>)>> {
    CHANNELS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Append a line to channel `name` (created on first use; bounded).
pub fn channel_append(name: &str, line: &str) {
    let mut c = channels();
    let i = match c.iter().position(|(n, _)| n == name) {
        Some(i) => i,
        None => {
            c.push((name.to_string(), Vec::new()));
            c.len() - 1
        }
    };
    let lines = &mut c[i].1;
    for l in line.lines() {
        lines.push(l.to_string());
    }
    if lines.len() > CHANNEL_MAX {
        let cut = lines.len() - CHANNEL_MAX;
        lines.drain(..cut);
    }
    CH_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The lines of channel `name`.
pub fn channel_lines(name: &str) -> Vec<String> {
    channels().iter().find(|(n, _)| n == name).map(|(_, l)| l.clone()).unwrap_or_default()
}

pub fn channel_names() -> Vec<String> {
    channels().iter().map(|(n, _)| n.clone()).collect()
}

/// Show the Output panel with channel `name` selected.
pub fn show_channel(wb: &mut Workbench, name: &str) {
    if let Some(i) = wb.panel.index_of(ID) {
        wb.panel.active = i;
        wb.panel.visible = true;
    }
    crate::workbench::views::with_panel_of::<OutputView, _>(wb, ID, |v, _| {
        v.channel = Some(name.to_string());
        v.follow = true;
    });
}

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
    /// The channel shown (`None`: the application log).
    pub channel: Option<String>,
    seen_ch: u64,
    selector: Rect,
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
            channel: None,
            seen_ch: u64::MAX,
            selector: Rect::ZERO,
        }
    }

    fn len(&self) -> usize {
        match &self.channel {
            Some(c) => channel_lines(c).len(),
            None => applog::len(),
        }
    }

    fn metrics(&self) -> ScrollMetrics {
        ScrollMetrics {
            viewport: self.rect.h,
            content: self.len() as f32 * self.line_h + 8.0,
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
        let c = CH_VERSION.load(std::sync::atomic::Ordering::Relaxed);
        let changed = if self.channel.is_some() { c != self.seen_ch } else { v != self.seen };
        if is_showing(wb) {
            self.seen = v;
            self.seen_ch = c;
        }
        changed && is_showing(wb)
    }

    fn dump_state(&self) -> serde_json::Value {
        serde_json::json!({ "channel": self.channel, "channels": channel_names(), "lines": self.channel.as_deref().map(channel_lines) })
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, _focused: bool) {
        self.seen = applog::version();
        self.seen_ch = CH_VERSION.load(std::sync::atomic::Ordering::Relaxed);
        let m = wb.m;
        let th = &wb.theme;
        let fs = (m.editor_font - 1.0).max(8.0);
        self.line_h = (fs * 1.4).round();
        // the channel selector (VS Code's Output dropdown), once a channel exists
        let mut rect = rect;
        self.selector = Rect::ZERO;
        if !channel_names().is_empty() {
            let row = m.px(24.0);
            let label = format!("{}  \u{25be}", self.channel.as_deref().unwrap_or(LOG));
            let l = cx.text().shape(&label, FontId::UI, m.ui_small + 1.0, th.fg);
            let r = Rect::new(rect.x + m.px(16.0), rect.y + m.px(2.0), l.width() + m.px(16.0), row - m.px(4.0));
            scene.fill_rounded(r, 2.0, th.input_bg);
            scene.border(r, 1.0, 2.0, th.input_border);
            scene.draw_text_line(&l, Point::new(r.x + m.px(8.0), r.y), r.h);
            self.selector = r;
            rect = Rect::new(rect.x, rect.y + row, rect.w, (rect.h - row).max(0.0));
        }
        self.rect = rect;
        let n = self.len();
        let max = (n as f32 * self.line_h + 8.0 - rect.h).max(0.0);
        if self.follow {
            self.scroll = max;
        }
        self.scroll = self.scroll.clamp(0.0, max);
        let range = visible_range(self.scroll, rect.h, self.line_h, n, 0);
        let lines = match &self.channel {
            Some(c) => channel_lines(c).get(range.clone()).map(<[String]>::to_vec).unwrap_or_default(),
            None => applog::lines(range.start, range.end),
        };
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

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        if let Event::MouseDown { button: MouseButton::Left, pos, .. } = ev
            && self.selector.contains(*pos)
        {
            let mut names = vec![LOG.to_string()];
            names.extend(channel_names());
            let items = names.iter().map(|n| crate::quick_input::QuickItem { label: n.clone(), id: n.clone(), ..Default::default() }).collect();
            crate::quick_input::open_pick(wb, "Select an output channel", items, |wb, _cx, it| {
                let ch = (it.id != LOG).then(|| it.id.clone());
                crate::workbench::views::with_panel_of::<OutputView, _>(wb, ID, |v, _| v.channel = ch);
            });
            cx.request_redraw();
            return true;
        }
        let rect = self.rect;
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
