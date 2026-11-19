//! Software-rasterizer timings without a window:
//! `cargo run --release -p ferrum-gfx --example softbench`.
//!
//! Paints an editor-like scene (sidebar, tabs, gutter, ~45-80 syntax-colored lines,
//! current-line highlight, caret, status bar, a popup with shadow) and times full-frame
//! rasterization, a typed character (one line changes + caret moves), a caret blink and
//! a one-line scroll, at 1280x800 @1x and 2560x1440 @2x.

use ferrum_gfx::{
    Color, Cx, FontId, Point, Rect, RectStyle, Scene, Size, SoftwareRenderer, TextConfig, TextStyle,
};
use std::time::{Duration, Instant};

const CODE: &str = r#"impl<'a> Highlighter<'a> {
    pub fn new(theme: &'a Theme, language: Language) -> Result<Self, Error> {
        let parser = Parser::new(language).context("create parser")?;
        let mut spans = Vec::with_capacity(1024); // reused across edits
        for (i, capture) in query.captures(&tree, source.as_bytes()).enumerate() {
            if capture.range.start >= visible.end { break; }
            spans.push(Span { start: capture.range.start, end: capture.range.end, style: i as u16 });
        }
        Ok(Self { theme, parser, spans, version: 0x2a, dirty: false })
    }
}"#;

struct Editor {
    lines: Vec<String>,
    scroll: usize,
    caret_on: bool,
    typed: String,
}

fn runs(line: &str) -> Vec<(std::ops::Range<usize>, TextStyle)> {
    let kw = [
        "impl", "pub", "fn", "let", "mut", "for", "in", "if", "break", "Ok", "Self",
    ];
    let mut out = Vec::new();
    let mut i = 0;
    let b = line.as_bytes();
    while i < b.len() {
        let start = i;
        let c = b[i];
        let style = if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &line[start..i];
            if kw.contains(&w) {
                TextStyle::color(Color::rgb(0x569cd6))
            } else if w.chars().next().is_some_and(|c| c.is_uppercase()) {
                TextStyle::color(Color::rgb(0x4ec9b0))
            } else {
                TextStyle::color(Color::rgb(0x9cdcfe))
            }
        } else if c == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            i = (i + 1).min(b.len());
            TextStyle::color(Color::rgb(0xce9178))
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            i = b.len();
            TextStyle::color(Color::rgb(0x6a9955)).italic()
        } else {
            i += 1;
            TextStyle::color(Color::rgb(0xd4d4d4))
        };
        out.push((start..i, style));
    }
    out
}

impl Editor {
    fn paint(&self, scene: &mut Scene, cx: &mut Cx) {
        let size = scene.size();
        scene.clear_color = Color::rgb(0x1e1e1e);
        // Activity bar + sidebar.
        scene.fill_rect(Rect::new(0.0, 0.0, 48.0, size.h), Color::rgb(0x333333));
        scene.fill_rect(Rect::new(48.0, 0.0, 250.0, size.h), Color::rgb(0x252526));
        for i in 0..30 {
            let l = cx.text().shape(
                &format!("src/module_{i}/file_{i}.rs"),
                FontId::UI,
                13.0,
                Color::rgb(0xcccccc),
            );
            scene.draw_text_line(&l, Point::new(64.0, 40.0 + i as f32 * 22.0), 22.0);
        }
        // Tabs.
        scene.fill_rect(
            Rect::new(298.0, 0.0, size.w - 298.0, 35.0),
            Color::rgb(0x252526),
        );
        for i in 0..5 {
            let r = Rect::new(298.0 + i as f32 * 140.0, 0.0, 139.0, 35.0);
            scene.fill_rect(r, Color::rgb(if i == 0 { 0x1e1e1e } else { 0x2d2d2d }));
            let l = cx
                .text()
                .shape(&format!("tab_{i}.rs"), FontId::UI, 13.0, Color::WHITE);
            scene.draw_text_line(&l, Point::new(r.x + 12.0, 0.0), 35.0);
        }
        // Editor body.
        let top = 35.0;
        let lh = 19.0;
        let body = Rect::new(298.0, top, size.w - 298.0, size.h - top - 22.0);
        scene.push_clip(body);
        let visible = (body.h / lh).ceil() as usize + 1;
        let caret_row = 7;
        for vi in 0..visible {
            let row = self.scroll + vi;
            let y = top + vi as f32 * lh;
            if row == caret_row {
                scene.fill_rect(Rect::new(body.x, y, body.w, lh), Color::rgba(0xffffff0a));
            }
            let num = cx.text().shape(
                &format!("{:>4}", row + 1),
                FontId::MONO,
                13.0,
                Color::rgb(0x858585),
            );
            scene.draw_text_line(&num, Point::new(body.x + 4.0, y), lh);
            let mut s = self.lines[row % self.lines.len()].clone();
            if row == caret_row {
                s.push_str(&self.typed);
            }
            let line = cx.text().shape_line(&s, FontId::MONO, 13.0, &runs(&s));
            scene.draw_text_line(&line, Point::new(body.x + 60.0, y), lh);
            if row == caret_row && self.caret_on {
                let x = body.x + 60.0 + line.width();
                scene.fill_rect(Rect::new(x, y, 2.0, lh), Color::rgb(0xaeafad));
            }
        }
        scene.pop_clip();
        // Popup (hover) with shadow.
        scene.push_layer();
        let pop = Rect::new(size.w - 520.0, 120.0, 420.0, 110.0);
        scene.shadow_rounded(pop, 4.0, 8.0, Color::rgba(0x0000005c));
        scene.rect(
            pop,
            RectStyle {
                fill: Color::rgb(0x252526),
                border_color: Color::rgb(0x454545),
                border_width: 1.0,
                radius: 4.0,
            },
        );
        let l = cx.text().shape(
            "fn new(theme: &Theme) -> Result<Self>",
            FontId::MONO,
            13.0,
            Color::WHITE,
        );
        scene.draw_text_line(&l, Point::new(pop.x + 10.0, pop.y + 8.0), 22.0);
        scene.pop_layer();
        // Status bar.
        scene.fill_rect(
            Rect::new(0.0, size.h - 22.0, size.w, 22.0),
            Color::rgb(0x007acc),
        );
        let l = cx.text().shape(
            "Ln 8, Col 42  Spaces: 4  UTF-8  LF  Rust",
            FontId::UI,
            12.0,
            Color::WHITE,
        );
        scene.draw_text_line(&l, Point::new(size.w - 330.0, size.h - 22.0), 22.0);
    }
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn main() {
    let mut cx = Cx::offscreen(TextConfig::default(), Size::new(1280.0, 800.0), 1.0);
    let lines: Vec<String> = CODE.lines().map(String::from).collect();
    let mut ed = Editor {
        lines,
        scroll: 0,
        caret_on: true,
        typed: String::new(),
    };
    for (logical, scale) in [
        (Size::new(1280.0, 800.0), 1.0f32),
        (Size::new(1280.0, 720.0), 2.0),
    ] {
        let (w, h) = ((logical.w * scale) as u32, (logical.h * scale) as u32);
        let mut fb = vec![0u32; (w * h) as usize];
        let mut scene = Scene::new(logical, scale);
        let mut frame =
            |r: &mut SoftwareRenderer, ed: &Editor, cx: &mut Cx, fb: &mut Vec<u32>, age: u8| {
                scene.clear(logical, scale);
                let t0 = Instant::now();
                ed.paint(&mut scene, cx);
                let t1 = Instant::now();
                r.render(&scene, cx.text(), fb, w, h, age);
                (t1 - t0, t1.elapsed(), r.stats().clone())
            };
        println!("== {w}x{h} @{scale}x");
        for threads in [1usize, 4] {
            let mut r = SoftwareRenderer::new();
            r.set_threads(threads);
            // Warm caches (glyph rasterization, shaping).
            frame(&mut r, &ed, &mut cx, &mut fb, 0);
            let mut full = Vec::new();
            let mut prep = Vec::new();
            for _ in 0..20 {
                let (_, t, st) = frame(&mut r, &ed, &mut cx, &mut fb, 0);
                full.push(t);
                prep.push(st.prepare);
            }
            println!(
                "  full frame, {threads} thread(s): {:?} (of which prepare {:?}; {} items)",
                median(full),
                median(prep),
                r.stats().items
            );
            if threads != 4 {
                continue;
            }
            // Typing: the caret line grows by one char per frame (age 1 = retained buffer).
            let mut typing = Vec::new();
            let mut tiles = Vec::new();
            for i in 0..30 {
                ed.typed.push((b'a' + (i % 26) as u8) as char);
                let (_, t, st) = frame(&mut r, &ed, &mut cx, &mut fb, 1);
                typing.push(t);
                tiles.push(st.tiles_repainted);
            }
            tiles.sort();
            println!(
                "  typed char (single-line damage, age 1): {:?}, tiles repainted median {} of {}",
                median(typing),
                tiles[tiles.len() / 2],
                r.stats().tiles_total
            );
            // Double-buffered presentation repaints this frame's + last frame's damage.
            let mut typing2 = Vec::new();
            for i in 0..30 {
                ed.typed.push((b'a' + (i % 26) as u8) as char);
                let (_, t, _) = frame(&mut r, &ed, &mut cx, &mut fb, 2);
                typing2.push(t);
            }
            println!(
                "  typed char (age 2, double-buffered shm): {:?}",
                median(typing2)
            );
            ed.typed.clear();
            frame(&mut r, &ed, &mut cx, &mut fb, 0);
            let mut blink = Vec::new();
            for _ in 0..30 {
                ed.caret_on = !ed.caret_on;
                let (_, t, st) = frame(&mut r, &ed, &mut cx, &mut fb, 1);
                blink.push(t);
                tiles.push(st.tiles_repainted);
            }
            println!(
                "  caret blink: {:?} ({} tiles)",
                median(blink),
                r.stats().tiles_repainted
            );
            let mut scroll = Vec::new();
            for i in 0..20 {
                ed.scroll = i % 3;
                let (_, t, _) = frame(&mut r, &ed, &mut cx, &mut fb, 1);
                scroll.push(t);
            }
            ed.scroll = 0;
            println!(
                "  scroll by one line: {:?} ({} of {} tiles repainted)",
                median(scroll),
                r.stats().tiles_repainted,
                r.stats().tiles_total
            );
        }
    }
}
