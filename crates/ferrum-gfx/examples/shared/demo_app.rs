//! The demo application shared by `demo` (windowed) and `shot` (headless PNG).

use ferrum_gfx::ui::{
    ScrollMetrics, Scrollbar, ScrollbarStyle, SmoothScroll, TextInput, visible_range,
};
use ferrum_gfx::{
    AppHandler, Color, CursorIcon, Cx, Event, FontId, Image, Key, MouseButton, Point, Rect,
    RectStyle, Scene, Size, TextStyle,
};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const FONT_SIZE: f32 = 14.0;
pub const LINE_H: f32 = 19.0;
const TIMER_SCROLL: u64 = 1;
const TIMER_EXIT: u64 = 2;
const TIMER_AUTOSCROLL: u64 = 3;
const TIMER_CLIPBOARD: u64 = 4;

const BG: Color = Color::rgb(0x1f1f1f);
const SIDEBAR: Color = Color::rgb(0x181818);
const ACTIVITY: Color = Color::rgb(0x181818);
const BORDER: Color = Color::rgb(0x2b2b2b);
const TAB_INACTIVE: Color = Color::rgb(0x181818);
const STATUS: Color = Color::rgb(0x181818);
const FG: Color = Color::rgb(0xcccccc);
const FG_DIM: Color = Color::rgb(0x9d9d9d);
const ACCENT: Color = Color::rgb(0x0078d4);

const SNIPPET: &str = r#"// Ferrum demo: a syntax-colored, virtualised, clipped scrolling region.
use std::collections::HashMap;

/// A tiny rope-ish buffer used for the demo.
pub struct Buffer {
    lines: Vec<String>,
    dirty: bool, // 'dirty' flag
}

impl Buffer {
    pub fn new(text: &str) -> Self {
        let lines = text.lines().map(|l| l.to_string()).collect();
        Self { lines, dirty: false }
    }

    pub fn insert(&mut self, row: usize, col: usize, s: &str) -> Result<(), String> {
        let line = self.lines.get_mut(row).ok_or("row out of range")?;
        if col > line.len() { return Err(format!("col {} > {}", col, line.len())); }
        line.insert_str(col, s);
        self.dirty = true;
        Ok(())
    }
}

fn main() {
    let mut counts: HashMap<&str, u32> = HashMap::new();
    for word in "the quick brown fox jumps over the lazy dog".split(' ') {
        *counts.entry(word).or_insert(0) += 1;
    }
    let total = 0x2a + 3.14_f64 as i32; // numbers
    println!("{total} words: {:?} — ünïcödé, 世界, emoji 🦀", counts);
}
"#;

fn color_of(kind: u8) -> Color {
    match kind {
        1 => Color::rgb(0x569cd6), // keyword
        2 => Color::rgb(0xc586c0), // control keyword
        3 => Color::rgb(0xce9178), // string
        4 => Color::rgb(0x6a9955), // comment
        5 => Color::rgb(0xb5cea8), // number
        6 => Color::rgb(0x4ec9b0), // type
        7 => Color::rgb(0xdcdcaa), // function
        8 => Color::rgb(0x9cdcfe), // variable
        _ => Color::rgb(0xd4d4d4),
    }
}

/// Deliberately tiny tokenizer, just enough to produce realistic color runs.
pub fn highlight(line: &str) -> Vec<(Range<usize>, TextStyle)> {
    const KW: &[&str] = &[
        "pub", "struct", "impl", "fn", "let", "mut", "use", "self", "Self", "const", "as", "in",
        "mod", "enum",
    ];
    const CTRL: &[&str] = &["for", "if", "return", "match", "while", "loop", "else"];
    let b = line.as_bytes();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let c = b[i];
        let kind;
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            i = b.len();
            kind = 4;
        } else if c == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
            kind = 3;
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_') {
                i += 1;
            }
            kind = 5;
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &line[start..i];
            kind = if KW.contains(&w) {
                1
            } else if CTRL.contains(&w) {
                2
            } else if w.as_bytes()[0].is_ascii_uppercase() {
                6
            } else if b.get(i) == Some(&b'(') || b.get(i) == Some(&b'!') {
                7
            } else {
                8
            };
        } else {
            i += 1;
            while i < b.len() && !line.is_char_boundary(i) {
                i += 1;
            }
            kind = 0;
        }
        let mut style = TextStyle::color(color_of(kind));
        if kind == 4 {
            style.italic = true;
        }
        runs.push((start..i, style));
    }
    runs
}

type Runs = Vec<(Range<usize>, TextStyle)>;

pub struct DemoApp {
    lines: Vec<(String, Runs)>,
    scroll: SmoothScroll,
    scrollbar: Scrollbar,
    input: TextInput,
    last_event: String,
    editor_rect: Rect,
    track_rect: Rect,
    icon: Option<Arc<Image>>,
    hover_tab: Option<usize>,
    started: Instant,
    /// (frames, total, max) of measured frame times (skipping the first frame).
    frame_stats: (u32, Duration, Duration),
    /// Summed acquire / paint / render / present.
    timing_sum: [Duration; 4],
    autoscroll: u32,
}

impl Default for DemoApp {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoApp {
    pub fn new() -> Self {
        let mut lines = Vec::new();
        let snippet: Vec<&str> = SNIPPET.lines().collect();
        for i in 0..400 {
            let l = snippet[i % snippet.len()];
            let l = if i % snippet.len() == 0 {
                format!("{l} (block {})", i / snippet.len() + 1)
            } else {
                l.to_string()
            };
            let runs = highlight(&l);
            lines.push((l, runs));
        }
        // A procedurally generated 32x32 icon to exercise the image path.
        let mut px = Vec::with_capacity(32 * 32 * 4);
        for y in 0..32u32 {
            for x in 0..32u32 {
                let dx = x as f32 - 15.5;
                let dy = y as f32 - 15.5;
                let d = (dx * dx + dy * dy).sqrt();
                let a = ((15.5 - d).clamp(0.0, 1.0) * 255.0) as u8;
                px.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, 220, a]);
            }
        }
        let mut input =
            TextInput::new().with_placeholder("Type to search (try ctrl+a, ctrl+c, ctrl+v)...");
        input.set_focused(true);
        Self {
            lines,
            scroll: SmoothScroll::new(0.0),
            scrollbar: Scrollbar::vertical(),
            input,
            last_event: "none".into(),
            editor_rect: Rect::ZERO,
            track_rect: Rect::ZERO,
            icon: Image::from_rgba(32, 32, px),
            hover_tab: None,
            started: Instant::now(),
            frame_stats: (0, Duration::ZERO, Duration::ZERO),
            timing_sum: [Duration::ZERO; 4],
            autoscroll: 0,
        }
    }

    /// Put the demo in a representative state for screenshots.
    #[allow(dead_code)]
    pub fn prepare_screenshot(&mut self) {
        self.input.set_text("palette query");
        self.input.set_selection(8, 13);
        self.scroll.jump(LINE_H * 3.0);
        self.last_event = "KeyDown { key: Char('p'), mods: ctrl+shift }".into();
    }

    fn metrics(&self) -> ScrollMetrics {
        ScrollMetrics {
            viewport: self.editor_rect.h,
            content: self.lines.len() as f32 * LINE_H + self.editor_rect.h * 0.5,
            offset: self.scroll.value(),
        }
    }

    fn layout(size: Size) -> (Rect, Rect, Rect, Rect, Rect) {
        let full = Rect::from_origin_size(Point::ZERO, size);
        let (main, status) = full.split_bottom(22.0);
        let (activity, rest) = main.split_left(48.0);
        let (sidebar, editor_col) = rest.split_left(240.0);
        let (tabs, editor) = editor_col.split_top(35.0);
        let _ = activity;
        (sidebar, tabs, editor, status, activity)
    }
}

impl AppHandler for DemoApp {
    fn init(&mut self, cx: &mut Cx) {
        if let Some(secs) = std::env::var("FERRUM_DEMO_EXIT_AFTER")
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
        {
            cx.request_timer(Duration::from_secs_f64(secs), TIMER_EXIT);
        }
        // Background work pattern: a thread finishes something and wakes the UI thread.
        if !cx.is_headless() {
            let waker = cx.waker();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                waker();
            });
        }
        // FERRUM_DEMO_CLIPBOARD=1 round-trips the system clipboard once the window is up.
        if std::env::var_os("FERRUM_DEMO_CLIPBOARD").is_some() {
            cx.request_timer(Duration::from_millis(700), TIMER_CLIPBOARD);
        }
        // FERRUM_DEMO_AUTOSCROLL=N scrolls N frames (one per 16ms) for frame-time measurement.
        if let Some(n) = std::env::var("FERRUM_DEMO_AUTOSCROLL")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        {
            self.autoscroll = n;
            cx.request_timer(Duration::from_millis(500), TIMER_AUTOSCROLL);
        }
        let m = cx.text().monospace_metrics(FontId::MONO, FONT_SIZE);
        let mono = cx.text().resolved_family(FontId::MONO).map(str::to_string);
        let ui = cx.text().resolved_family(FontId::UI).map(str::to_string);
        log::info!(
            "mono font: {mono:?} advance={:.3} natural line height={}; ui font: {ui:?}",
            m.advance,
            m.line_height
        );
        if let Some(g) = cx.gpu_info() {
            log::info!("adapter: {g}");
        }
    }

    fn event(&mut self, ev: Event, cx: &mut Cx) {
        if !matches!(
            ev,
            Event::Timer(TIMER_SCROLL | TIMER_AUTOSCROLL) | Event::MouseMove { .. }
        ) {
            let mut s = format!("{ev:?}");
            s.truncate(90);
            self.last_event = s;
            cx.request_redraw();
        }
        let resp = self.input.event(&ev, cx);
        if resp.submitted {
            self.last_event = format!("Submitted: {:?}", self.input.text());
        }
        let style = ScrollbarStyle::default();
        match ev {
            Event::CloseRequested => cx.quit(),
            Event::Wake => log::info!(
                "woken by background thread after {:?}",
                self.started.elapsed()
            ),
            Event::Timer(TIMER_EXIT) => {
                let (n, total, max) = self.frame_stats;
                if n > 0 {
                    let avg = |d: Duration| d.as_secs_f64() * 1000.0 / n as f64;
                    let [a, p, r, pr] = self.timing_sum;
                    log::info!(
                        "frame time over {n} frames: avg {:.3} ms, max {:.3} ms (acquire {:.3}, paint {:.3}, render {:.3}, present {:.3})",
                        avg(total),
                        max.as_secs_f64() * 1000.0,
                        avg(a),
                        avg(p),
                        avg(r),
                        avg(pr)
                    );
                }
                log::info!(
                    "live Rust heap at exit: {:.1} MB",
                    crate::heap_bytes() as f64 / 1e6
                );
                cx.quit()
            }
            Event::Timer(TIMER_CLIPBOARD) => {
                let before = cx.clipboard_get();
                let probe = format!("ferrum clipboard probe {}", std::process::id());
                cx.clipboard_set(probe.clone());
                let t = Instant::now();
                let after = cx.clipboard_get();
                log::info!(
                    "clipboard: before={before:?} after={after:?} roundtrip_ok={} ({:?})",
                    after.as_deref() == Some(&probe),
                    t.elapsed()
                );
            }
            Event::Timer(TIMER_AUTOSCROLL) => {
                if self.autoscroll > 0 {
                    self.autoscroll -= 1;
                    let max = self.metrics().max_offset();
                    let v = (self.scroll.value() + 23.0) % max.max(1.0);
                    self.scroll.jump(v);
                    cx.request_redraw();
                    cx.request_timer(Duration::from_millis(16), TIMER_AUTOSCROLL);
                }
            }
            Event::KeyDown {
                key: Key::Escape, ..
            } if !self.input.is_focused() => cx.quit(),
            Event::Scroll {
                delta,
                pos,
                precise,
                ..
            } if self.editor_rect.contains(pos) => {
                let max = self.metrics().max_offset();
                if precise {
                    let v = (self.scroll.value() + delta.y).clamp(0.0, max);
                    self.scroll.jump(v);
                } else {
                    self.scroll.scroll_by(delta.y, max, Instant::now());
                    if self.scroll.tick(Instant::now()) {
                        cx.request_timer(SmoothScroll::FRAME, TIMER_SCROLL);
                    }
                }
                cx.request_redraw();
            }
            Event::Timer(TIMER_SCROLL) => {
                if self.scroll.tick(Instant::now()) {
                    cx.request_timer(SmoothScroll::FRAME, TIMER_SCROLL);
                }
                cx.request_redraw();
            }
            Event::MouseDown {
                button: MouseButton::Left,
                pos,
                ..
            } => {
                let m = self.metrics();
                if let Some(off) = self.scrollbar.mouse_down(pos, self.track_rect, m, &style) {
                    self.scroll.jump(off);
                    cx.request_redraw();
                }
            }
            Event::MouseMove { pos, .. } => {
                let m = self.metrics();
                let was = self.scrollbar.hovered;
                if let Some(off) = self.scrollbar.mouse_move(pos, self.track_rect, m, &style) {
                    self.scroll.jump(off);
                    cx.request_redraw();
                }
                if was != self.scrollbar.hovered {
                    cx.request_redraw();
                }
                let icon = if self.input.rect().contains(pos)
                    || (self.editor_rect.contains(pos) && !self.track_rect.contains(pos))
                {
                    CursorIcon::Text
                } else {
                    CursorIcon::Default
                };
                cx.set_cursor(icon);
                let size = cx.size();
                let (_, tabs, ..) = Self::layout(size);
                let ht = if tabs.contains(pos) {
                    Some(((pos.x - tabs.x) / 160.0) as usize)
                } else {
                    None
                };
                if ht != self.hover_tab {
                    self.hover_tab = ht;
                    cx.request_redraw();
                }
            }
            Event::MouseUp {
                button: MouseButton::Left,
                ..
            } if self.scrollbar.mouse_up() => cx.request_redraw(),
            _ => {}
        }
    }

    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx) {
        let frame_start = Instant::now();
        let ft = cx.last_frame_time();
        if cx.frame_count() > 1 {
            let (n, total, max) = &mut self.frame_stats;
            *n += 1;
            *total += ft;
            *max = (*max).max(ft);
            let t = cx.last_frame_timings();
            for (acc, d) in self
                .timing_sum
                .iter_mut()
                .zip([t.acquire, t.paint, t.render, t.present])
            {
                *acc += d;
            }
        }
        let size = scene.size();
        scene.clear_color = BG;
        let (sidebar, tabs, editor, status, activity) = Self::layout(size);
        let mono = FontId::MONO;
        let ui = FontId::UI;

        // ---- chrome backgrounds
        scene.fill_rect(activity, ACTIVITY);
        scene.fill_rect(
            Rect::new(activity.right() - 1.0, activity.y, 1.0, activity.h),
            BORDER,
        );
        scene.fill_rect(sidebar, SIDEBAR);
        scene.fill_rect(
            Rect::new(sidebar.right() - 1.0, sidebar.y, 1.0, sidebar.h),
            BORDER,
        );
        scene.fill_rect(tabs, TAB_INACTIVE);
        scene.fill_rect(status, STATUS);
        scene.fill_rect(Rect::new(status.x, status.y, status.w, 1.0), BORDER);
        // Activity bar "icons": rounded squares, the first one active with an accent bar.
        for i in 0..5 {
            let r = Rect::new(
                activity.x + 12.0,
                activity.y + 12.0 + i as f32 * 48.0,
                24.0,
                24.0,
            );
            if i == 0 {
                scene.fill_rect(Rect::new(activity.x, r.y - 12.0, 2.0, 48.0), ACCENT);
            }
            scene.border(r, 1.5, 5.0, if i == 0 { FG } else { FG_DIM });
        }
        if let Some(icon) = &self.icon {
            scene.image(
                Rect::new(activity.x + 12.0, activity.bottom() - 40.0, 24.0, 24.0),
                icon,
            );
        }
        // Tabs
        let names = ["main.rs", "buffer.rs", "Cargo.toml"];
        for (i, name) in names.iter().enumerate() {
            let r = Rect::new(tabs.x + i as f32 * 160.0, tabs.y, 160.0, tabs.h);
            let active = i == 0;
            if active {
                scene.fill_rect(r, BG);
                scene.fill_rect(Rect::new(r.x, r.y, r.w, 1.0), ACCENT);
            } else if self.hover_tab == Some(i) {
                scene.fill_rect(r, Color::rgb(0x1f1f1f));
            }
            scene.fill_rect(Rect::new(r.right() - 1.0, r.y, 1.0, r.h), BORDER);
            let l = cx
                .text()
                .shape(name, ui, 13.0, if active { Color::WHITE } else { FG_DIM });
            scene.draw_text_line(&l, Point::new(r.x + 14.0, r.y), r.h);
        }
        scene.fill_rect(Rect::new(tabs.x, tabs.bottom() - 1.0, tabs.w, 1.0), BORDER);

        // Sidebar: title + file tree + a panel with rounded rects.
        let title = cx.text().shape("EXPLORER", ui, 11.0, FG_DIM);
        scene.draw_text_line(&title, Point::new(sidebar.x + 20.0, sidebar.y), 35.0);
        let files = [
            "src",
            "  app.rs",
            "  geometry.rs",
            "  renderer.rs",
            "  text.rs",
            "Cargo.toml",
            "README.md",
        ];
        for (i, f) in files.iter().enumerate() {
            let r = Rect::new(
                sidebar.x,
                sidebar.y + 35.0 + i as f32 * 22.0,
                sidebar.w - 1.0,
                22.0,
            );
            if i == 2 {
                scene.fill_rect(r, Color::rgba(0x37373dff));
                scene.stroke_rect(r, 1.0, ACCENT);
            }
            let l = cx.text().shape(f, ui, 13.0, FG);
            scene.draw_text_line(&l, Point::new(r.x + 20.0, r.y), r.h);
        }
        // Cards showing shapes.
        let card = Rect::new(sidebar.x + 16.0, sidebar.y + 210.0, sidebar.w - 32.0, 120.0);
        scene.shadow_rounded(
            card.translate(Point::new(0.0, 3.0)),
            8.0,
            12.0,
            Color::rgba(0x00000099),
        );
        scene.rect(
            card,
            RectStyle {
                fill: Color::rgb(0x252526),
                border_color: Color::rgb(0x454545),
                border_width: 1.0,
                radius: 8.0,
            },
        );
        let swatches = [
            Color::rgb(0xe51400),
            Color::rgb(0xf9a825),
            Color::rgb(0x2ea043),
            Color::rgb(0x0078d4),
            Color::rgb(0xc586c0),
        ];
        for (i, c) in swatches.iter().enumerate() {
            let r = Rect::new(card.x + 12.0 + i as f32 * 37.0, card.y + 12.0, 30.0, 30.0);
            scene.fill_rounded(r, 15.0 * (i as f32 / 4.0), *c);
        }
        scene.line(
            Point::new(card.x + 12.0, card.y + 100.0),
            Point::new(card.right() - 12.0, card.y + 56.0),
            2.0,
            Color::rgb(0x4ec9b0),
        );
        scene.line(
            Point::new(card.x + 12.0, card.y + 108.0),
            Point::new(card.right() - 12.0, card.y + 108.0),
            1.0,
            FG_DIM,
        );
        let semi = Rect::new(card.x + 40.0, card.y + 52.0, 120.0, 40.0);
        scene.fill_rounded(semi, 6.0, Color::rgba(0xffffff26));
        let cjk = cx.text().shape("Ünïcode 世界 ✓", ui, 13.0, FG);
        scene.draw_text_line(&cjk, Point::new(semi.x + 8.0, semi.y), semi.h);

        // ---- editor: clipped, virtualised, scrolling region
        let gutter_w = 60.0;
        self.editor_rect = editor;
        self.track_rect = Rect::new(editor.right() - 14.0, editor.y, 14.0, editor.h);
        let offset = self.scroll.value().clamp(0.0, self.metrics().max_offset());
        let range = visible_range(offset, editor.h, LINE_H, self.lines.len(), 1);
        let text_x = editor.x + gutter_w + 10.0;
        scene.push_clip(editor);
        let cur_line = 10usize;
        // Backgrounds first (one quad batch), then text (one glyph batch).
        let cur_y = editor.y + cur_line as f32 * LINE_H - offset;
        scene.stroke_rect(
            Rect::new(editor.x + gutter_w, cur_y, editor.w - gutter_w, LINE_H),
            1.0,
            Color::rgb(0x282828),
        );
        let sel_y = editor.y + 12.0 * LINE_H - offset;
        let adv = cx.text().monospace_metrics(mono, FONT_SIZE).advance;
        scene.fill_rect(
            Rect::new(text_x + 8.0 * adv, sel_y, 20.0 * adv, LINE_H),
            Color::rgb(0x264f78),
        );
        for i in range.clone() {
            let y = editor.y + i as f32 * LINE_H - offset;
            let num = format!("{:>4}", i + 1);
            let col = if i == cur_line {
                Color::rgb(0xcccccc)
            } else {
                Color::rgb(0x6e7681)
            };
            let n = cx.text().shape(&num, mono, FONT_SIZE, col);
            scene.draw_text_line(
                &n,
                Point::new(editor.x + gutter_w - 8.0 - n.width(), y),
                LINE_H,
            );
            let (text, runs) = &self.lines[i];
            let l = cx.text().shape_line(text, mono, FONT_SIZE, runs);
            scene.draw_text_line(&l, Point::new(text_x, y), LINE_H);
        }
        // Caret
        scene.fill_rect(
            Rect::new((text_x + 4.0 * adv).round(), cur_y, 2.0, LINE_H),
            Color::rgb(0xaeafad),
        );
        scene.pop_clip();
        // Scrollbar + top shadow when scrolled.
        if offset > 0.0 {
            scene.push_clip(editor);
            scene.shadow(
                Rect::new(editor.x - 10.0, editor.y - 6.0, editor.w + 20.0, 6.0),
                6.0,
                Color::rgba(0x000000aa),
            );
            scene.pop_clip();
        }
        let m = ScrollMetrics {
            offset,
            ..self.metrics()
        };
        self.scrollbar
            .paint(scene, self.track_rect, m, &ScrollbarStyle::default());

        // ---- popup layer: command-palette-like box with a TextInput, above everything
        scene.push_layer();
        let pw = 560.0_f32.min(size.w - 40.0);
        let pal = Rect::new(editor.x + (editor.w - pw) * 0.5, editor.y + 8.0, pw, 170.0);
        scene.shadow_rounded(
            pal.translate(Point::new(0.0, 4.0)),
            6.0,
            16.0,
            Color::rgba(0x000000b0),
        );
        scene.rect(
            pal,
            RectStyle {
                fill: Color::rgb(0x222222),
                border_color: Color::rgb(0x454545),
                border_width: 1.0,
                radius: 6.0,
            },
        );
        self.input.paint(
            scene,
            cx,
            Rect::new(pal.x + 8.0, pal.y + 8.0, pal.w - 16.0, 26.0),
        );
        let items = [
            ("File: Open File...", "ctrl+o"),
            ("View: Toggle Terminal", "ctrl+`"),
            ("Preferences: Open Keyboard Shortcuts", "ctrl+k ctrl+s"),
            ("Go to Line/Column...", "ctrl+g"),
        ];
        for (i, (label, key)) in items.iter().enumerate() {
            let r = Rect::new(
                pal.x + 4.0,
                pal.y + 42.0 + i as f32 * 30.0,
                pal.w - 8.0,
                28.0,
            );
            if i == 0 {
                scene.fill_rounded(r, 3.0, Color::rgb(0x04395e));
            }
            let l = cx.text().shape(label, ui, 13.0, FG);
            scene.draw_text_line(&l, Point::new(r.x + 10.0, r.y), r.h);
            // Keybinding "keycaps".
            let mut x = r.right() - 10.0;
            for part in key.split(' ').rev() {
                let k = cx.text().shape(part, ui, 11.0, FG);
                let cap = Rect::new(
                    x - k.width() - 10.0,
                    r.y + 5.0,
                    k.width() + 10.0,
                    r.h - 10.0,
                );
                scene.rect(
                    cap,
                    RectStyle {
                        fill: Color::rgba(0x80808026),
                        border_color: Color::rgba(0x33333399),
                        border_width: 1.0,
                        radius: 3.0,
                    },
                );
                scene.draw_text_line(&k, Point::new(cap.x + 5.0, cap.y), cap.h);
                x = cap.x - 4.0;
            }
        }
        scene.pop_layer();

        // ---- status line (last event + frame time)
        let paint_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        let gpu = cx
            .gpu_info()
            .map(|g| g.name.clone())
            .unwrap_or_else(|| "headless".into());
        let stats = cx.render_stats();
        let st = cx.text().stats();
        let msg = format!(
            "  frame {:.2} ms (paint {:.2} ms) · {} quads {} glyphs {} draws · lines cached {} · {} · last: {}",
            ft.as_secs_f64() * 1000.0,
            paint_ms,
            stats.quads,
            stats.glyphs,
            stats.draw_calls,
            st.cached_lines,
            gpu,
            self.last_event
        );
        let l = cx.text().shape(&msg, ui, 12.0, FG);
        scene.push_clip(status);
        scene.draw_text_line(&l, Point::new(status.x + 4.0, status.y), status.h);
        scene.pop_clip();
    }
}
