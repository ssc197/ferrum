//! Output panel view: the application log ("Window" channel) and the "Git" channel
//! (`scm::gitlog`), and named channels other parts append to ([`channel_append`], e.g. "Agent
//! Customizations", "Agent Plugins"). A channel picker at the top right switches between
//! them, like VS Code's channel dropdown.

use crate::applog;
use crate::menu::MenuEntry;
use crate::scm::gitlog;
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

/// An output channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    /// The application log.
    Window,
    /// Git (`scm::gitlog`).
    Git,
    /// A named channel ([`channel_append`]), by its index (channels are never removed).
    Named(usize),
}

static CHANNELS: std::sync::Mutex<Vec<(String, Vec<String>)>> = std::sync::Mutex::new(Vec::new());
static CH_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Lines a named channel keeps.
const CHANNEL_MAX: usize = 5000;

fn channels() -> std::sync::MutexGuard<'static, Vec<(String, Vec<String>)>> {
    CHANNELS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The index of channel `name` (created on first use).
fn channel_index(name: &str) -> usize {
    let mut c = channels();
    match c.iter().position(|(n, _)| n == name) {
        Some(i) => i,
        None => {
            c.push((name.to_string(), Vec::new()));
            c.len() - 1
        }
    }
}

/// Append a line (or several) to the named channel `name` (bounded).
pub fn channel_append(name: &str, line: &str) {
    let i = channel_index(name);
    let mut c = channels();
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

/// The lines of the named channel `name`.
pub fn channel_lines(name: &str) -> Vec<String> {
    channels().iter().find(|(n, _)| n == name).map(|(_, l)| l.clone()).unwrap_or_default()
}

pub fn channel_names() -> Vec<String> {
    channels().iter().map(|(n, _)| n.clone()).collect()
}

/// Show the Output panel with the named channel `name`.
pub fn show_named(wb: &mut Workbench, name: &str) {
    let i = channel_index(name);
    let Some(p) = wb.panel.index_of(ID) else { return };
    wb.panel.active = p;
    wb.panel.visible = true;
    if let Some(mut v) = wb.panel.take(p) {
        if let Some(o) = v.as_any_mut().downcast_mut::<OutputView>() {
            o.channel = Channel::Named(i);
            o.follow = true;
            o.seen = u64::MAX;
        }
        wb.panel.put(p, v);
    }
}

impl Channel {
    pub fn label(self) -> String {
        match self {
            Channel::Window => "Window".into(),
            Channel::Git => "Git".into(),
            Channel::Named(i) => channels().get(i).map(|c| c.0.clone()).unwrap_or_default(),
        }
    }
    fn len(self) -> usize {
        match self {
            Channel::Window => applog::len(),
            Channel::Git => gitlog::len(),
            Channel::Named(i) => channels().get(i).map_or(0, |c| c.1.len()),
        }
    }
    fn lines(self, a: usize, b: usize) -> Vec<String> {
        match self {
            Channel::Window => applog::lines(a, b),
            Channel::Git => gitlog::lines(a, b),
            Channel::Named(i) => channels().get(i).and_then(|c| c.1.get(a..b.min(c.1.len())).map(<[String]>::to_vec)).unwrap_or_default(),
        }
    }
    fn version(self) -> u64 {
        match self {
            Channel::Window => applog::version(),
            Channel::Git => gitlog::version(),
            Channel::Named(_) => CH_VERSION.load(std::sync::atomic::Ordering::Relaxed),
        }
    }
}

/// Show the Output panel with `channel` selected (Git: "Open Git Log", `git.showOutput`).
pub fn show_channel(wb: &mut Workbench, cx: &mut Cx, channel: Channel) {
    let Some(i) = wb.panel.index_of(ID) else { return };
    wb.panel.active = i;
    wb.panel.visible = true;
    if let Some(mut v) = wb.panel.take(i) {
        if let Some(o) = v.as_any_mut().downcast_mut::<OutputView>() {
            o.channel = channel;
            o.follow = true;
            o.seen = u64::MAX;
        }
        wb.panel.put(i, v);
    }
    cx.request_redraw();
}

pub struct OutputView {
    pub channel: Channel,
    /// Where the channel picker was painted.
    picker: Rect,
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
            channel: Channel::Window,
            picker: Rect::ZERO,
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
            content: self.channel.len() as f32 * self.line_h + 8.0,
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
        let v = self.channel.version();
        let changed = v != self.seen;
        if is_showing(wb) {
            self.seen = v;
        }
        changed && is_showing(wb)
    }

    fn paint(&mut self, wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, rect: Rect, _focused: bool) {
        self.seen = self.channel.version();
        let m = wb.m;
        let th = &wb.theme;
        // The channel picker (top right, over the scrollbar's left).
        let label = format!("{}  \u{25BE}", self.channel.label());
        let pl = cx.text().shape(&label, FontId::UI, m.ui_small, th.editor_fg);
        let pw = pl.width() + m.px(16.0);
        self.picker = Rect::new(rect.right() - m.px(18.0) - pw, rect.y + m.px(2.0), pw, m.px(20.0));
        let rect = Rect::new(rect.x, rect.y + m.px(24.0), rect.w, (rect.h - m.px(24.0)).max(0.0));
        self.rect = rect;
        let fs = (m.editor_font - 1.0).max(8.0);
        self.line_h = (fs * 1.4).round();
        let n = self.channel.len();
        let max = (n as f32 * self.line_h + 8.0 - rect.h).max(0.0);
        if self.follow {
            self.scroll = max;
        }
        self.scroll = self.scroll.clamp(0.0, max);
        let range = visible_range(self.scroll, rect.h, self.line_h, n, 0);
        let lines = self.channel.lines(range.start, range.end);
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
        let p = self.picker;
        scene.border(p, 1.0, m.px(6.0), th.menu_border);
        scene.draw_text_line(&pl, Point::new(p.x + m.px(8.0), p.y), p.h);
    }

    fn dump_state(&self) -> serde_json::Value {
        let lines = matches!(self.channel, Channel::Named(_)).then(|| self.channel.lines(0, self.channel.len()));
        serde_json::json!({ "channel": self.channel.label(), "gitLines": gitlog::len(), "gitTail": gitlog::tail(20), "channels": channel_names(), "lines": lines })
    }

    fn event(&mut self, wb: &mut Workbench, ev: &Event, cx: &mut Cx, _rect: Rect) -> bool {
        if let Event::MouseDown { button: MouseButton::Left, pos, .. } = ev
            && self.picker.contains(*pos)
        {
            let mut entries = vec![
                MenuEntry::with_args(&Channel::Window.label(), "ferrum.output.showChannel", serde_json::json!({"channel": "window"})),
                MenuEntry::with_args(&Channel::Git.label(), "git.showOutput", serde_json::Value::Null),
            ];
            for n in channel_names() {
                entries.push(MenuEntry::with_args(&n, "agentCustomizations.showOutput", serde_json::json!({"channel": n})));
            }
            wb.open_context_menu(Point::new(self.picker.x, self.picker.bottom()), entries);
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
