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

/// `--forge`: the chrome (frame, side bar and editor panels, 30
/// explorer rows with file marks, 5 tabs, ~40 code lines, status text), drawn either flat
/// (today's touching regions with 1 px borders) or as Forge's floating panels (a square
/// opaque fill, content, then corner masks clipped to four 12 x 12 squares).
struct Forge {
    floating: bool,
    caret_on: bool,
    typed: String,
    hover_row: usize,
    /// A 600 x 330 quick-input-like popup at the top: `None`, or
    /// drawn plain, or as a floating panel with its shadow.
    popup: Popup,
    /// Text typed into the popup's input.
    popup_text: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Popup {
    None,
    /// The earlier form: `shadow_rounded(r + (0, 3), radius 6, blur 12)` and a radius-6 rect.
    Main,
    /// The ring-clipped radius-0 shadow (level 2: y 18, blur 48, 55 %), a radius-14 rect
    /// and the interior's opaque fill (`view_kit::popup_box`).
    Forge,
    /// The floating panel without the shadow (the popup's own cost).
    ForgeNoShadow,
}

impl Forge {
    fn panel_finish(scene: &mut Scene, rect: Rect, r: f32, frame: Color, border: Color) {
        let ring = (r * 0.5).ceil();
        for c in [
            Rect::new(rect.x, rect.y, r, r),
            Rect::new(rect.right() - r, rect.y, r, r),
            Rect::new(rect.x, rect.bottom() - r, r, r),
            Rect::new(rect.right() - r, rect.bottom() - r, r, r),
        ] {
            scene.push_clip(c);
            scene.rect(rect.inset(-ring), RectStyle { fill: Color::TRANSPARENT, border_color: frame, border_width: ring, radius: r + ring });
            scene.border(rect, 1.0, r, border);
            scene.pop_clip();
        }
        let (iw, ih) = (rect.w - 2.0 * r, rect.h - 2.0 * r);
        scene.fill_rect(Rect::new(rect.x + r, rect.y, iw, 1.0), border);
        scene.fill_rect(Rect::new(rect.x + r, rect.bottom() - 1.0, iw, 1.0), border);
        scene.fill_rect(Rect::new(rect.x, rect.y + r, 1.0, ih), border);
        scene.fill_rect(Rect::new(rect.right() - 1.0, rect.y + r, 1.0, ih), border);
    }

    fn paint(&self, scene: &mut Scene, cx: &mut Cx, lines: &[String]) {
        let size = scene.size();
        let frame = Color::rgb(0x0f0d0b);
        let border = Color::rgb(0x231f1a);
        let (side_bg, ed_bg) = (Color::rgb(0x171411), Color::rgb(0x141210));
        scene.clear_color = frame;
        let (title_h, status_h, gap) = if self.floating { (38.0, 30.0, 8.0) } else { (30.0, 22.0, 0.0) };
        let act_w = if self.floating { 44.0 } else { 48.0 };
        let main = Rect::new(0.0, title_h, size.w, size.h - title_h - status_h);
        let side = Rect::new(gap + act_w + gap, main.y, 248.0, main.h);
        let ex = side.right() + gap;
        let editor = Rect::new(ex, main.y, size.w - ex - gap, main.h);
        if !self.floating {
            scene.fill_rect(Rect::new(0.0, 0.0, size.w, title_h), frame);
            scene.fill_rect(Rect::new(0.0, main.y, act_w, main.h), frame);
        }
        let menus = cx.text().shape("File  Edit  Selection  View  Go  Terminal  Help", FontId::UI, 13.0, Color::rgb(0x9a9186));
        scene.draw_text_line(&menus, Point::new(50.0, 0.0), title_h);
        // side bar panel
        scene.fill_rect(side, side_bg);
        scene.push_clip(side);
        for i in 0..30 {
            let y = side.y + 40.0 + i as f32 * 26.0;
            let row = Rect::new(side.x + 8.0, y, side.w - 16.0, 26.0);
            if i == self.hover_row {
                scene.fill_rounded(row, 6.0, Color::rgb(0x1d1915));
            }
            scene.fill_rounded(Rect::new(row.x + 8.0 + 3.0, y + 10.0, 6.0, 6.0), 2.0, Color::rgb(0xd08a5a));
            let l = cx.text().shape(&format!("module_{i}/file_{i}.rs"), FontId::UI, 13.0, Color::rgb(0xb8afa4));
            scene.draw_text_line(&l, Point::new(row.x + 26.0, y), 26.0);
        }
        scene.pop_clip();
        if self.floating {
            Self::panel_finish(scene, side, 12.0, frame, border);
        } else {
            scene.fill_rect(Rect::new(side.right() - 1.0, side.y, 1.0, side.h), border);
        }
        // editor panel: tabs, ~40 code lines, caret
        scene.fill_rect(editor, ed_bg);
        scene.push_clip(editor);
        for i in 0..5 {
            let r = Rect::new(editor.x + 8.0 + i as f32 * 122.0, editor.y + 8.0, 120.0, 32.0);
            if i == 0 {
                scene.fill_rounded(r, 8.0, Color::rgb(0x1d1915));
                scene.fill_rounded(Rect::new(r.x + 12.0, r.bottom() - 2.0, r.w - 24.0, 2.0), 1.0, Color::rgb(0xc8551f));
            }
            let l = cx.text().shape(&format!("tab_{i}.rs"), FontId::UI, 13.0, Color::rgb(0x938a7f));
            scene.draw_text_line(&l, Point::new(r.x + 12.0, r.y), r.h);
        }
        scene.fill_rect(Rect::new(editor.x, editor.y + 40.0, editor.w, 1.0), Color::rgb(0x221e19));
        let lh = 22.0;
        let top = editor.y + 40.0 + 28.0 + 4.0;
        for vi in 0..40 {
            let y = top + vi as f32 * lh;
            if y > editor.bottom() {
                break;
            }
            if vi == 7 {
                scene.fill_rect(Rect::new(editor.x + 56.0, y, editor.w - 56.0, lh), Color::rgb(0x1c1814));
            }
            let num = cx.text().shape(&format!("{:>4}", vi + 1), FontId::MONO, 13.5, Color::rgb(0x938a7f));
            scene.draw_text_line(&num, Point::new(editor.x + 4.0, y), lh);
            let mut s = lines[vi % lines.len()].clone();
            if vi == 7 {
                s.push_str(&self.typed);
            }
            let line = cx.text().shape_line(&s, FontId::MONO, 13.5, &runs(&s));
            scene.draw_text_line(&line, Point::new(editor.x + 74.0, y), lh);
            if vi == 7 && self.caret_on {
                scene.fill_rect(Rect::new(editor.x + 74.0 + line.width(), y + 2.0, 2.0, 18.0), Color::rgb(0xc8551f));
            }
        }
        scene.pop_clip();
        if self.floating {
            Self::panel_finish(scene, editor, 12.0, frame, border);
        }
        let st = cx.text().shape("main  ↓0 ↑1   0 problems        Ln 21, Col 49   Spaces 4   UTF-8   LF   Rust", FontId::UI, 12.0, Color::rgb(0x938a7f));
        scene.draw_text_line(&st, Point::new(62.0, size.h - status_h), status_h);
        self.paint_popup(scene, cx);
    }

    fn paint_popup(&self, scene: &mut Scene, cx: &mut Cx) {
        if self.popup == Popup::None {
            return;
        }
        let size = scene.size();
        let (fill, border) = (Color::rgb(0x1a1714), Color::rgb(0x2e2822));
        let r = Rect::new(((size.w - 600.0) * 0.5).round(), 6.0, 600.0, 330.0);
        scene.push_layer();
        match self.popup {
            Popup::Main => {
                scene.shadow_rounded(r.translate(Point::new(0.0, 3.0)), 6.0, 12.0, Color::rgba(0x00000066));
                scene.rect(r, RectStyle { fill, border_color: border, border_width: 1.0, radius: 6.0 });
            }
            _ => {
                if self.popup == Popup::Forge {
                    scene.ring_shadow(r, 14.0, 18.0, 4.0, 48.0, Color::rgba(0x0000008c));
                }
                scene.rect(r, RectStyle { fill, border_color: border, border_width: 1.0, radius: 14.0 });
                scene.fill_rect(r.inset(14.0), fill);
            }
        }
        let input = Rect::new(r.x + 8.0, r.y + 8.0, r.w - 16.0, 36.0);
        scene.rect(input, RectStyle { fill: Color::rgb(0x141210), border_color: Color::rgb(0xe07b4c), border_width: 1.0, radius: 8.0 });
        let t = cx.text().shape(&format!(">{}", self.popup_text), FontId::UI, 13.0, Color::rgb(0xe9e3da));
        scene.draw_text_line(&t, Point::new(input.x + 12.0, input.y), input.h);
        for i in 0..10 {
            let row = Rect::new(r.x + 8.0, input.bottom() + 4.0 + i as f32 * 28.0, r.w - 16.0, 28.0);
            if i == 1 {
                scene.fill_rounded(row, 6.0, Color::rgb(0x2a221c));
            }
            let l = cx.text().shape(&format!("View: Toggle Something Number {i}"), FontId::UI, 13.0, Color::rgb(0xe9e3da));
            scene.draw_text_line(&l, Point::new(row.x + 10.0, row.y), row.h);
            let k = cx.text().shape("Ctrl Shift P", FontId::UI, 12.0, Color::rgb(0x938a7f));
            scene.draw_text_line(&k, Point::new(row.right() - 10.0 - k.width(), row.y), row.h);
        }
        scene.pop_layer();
    }
}

fn forge_main() {
    let mut cx = Cx::offscreen(TextConfig::default(), Size::new(1440.0, 900.0), 1.0);
    let lines: Vec<String> = CODE.lines().map(String::from).collect();
    for (logical, scale) in [(Size::new(1440.0, 900.0), 1.0f32), (Size::new(1440.0, 900.0), 2.0)] {
        let (w, h) = ((logical.w * scale) as u32, (logical.h * scale) as u32);
        let mut fb = vec![0u32; (w * h) as usize];
        let mut scene = Scene::new(logical, scale);
        println!("== {w}x{h} @{scale}x, 1 raster thread");
        for floating in [false, true] {
            let mut ed = Forge { floating, caret_on: true, typed: String::new(), hover_row: 99, popup: Popup::None, popup_text: String::new() };
            let mut r = SoftwareRenderer::new();
            r.set_threads(1);
            let mut frame = |r: &mut SoftwareRenderer, ed: &Forge, cx: &mut Cx, age: u8| {
                scene.clear(logical, scale);
                let t0 = Instant::now();
                ed.paint(&mut scene, cx, &lines);
                r.render(&scene, cx.text(), &mut fb, w, h, age);
                (t0.elapsed(), r.stats().clone())
            };
            frame(&mut r, &ed, &mut cx, 0);
            let full = median((0..20).map(|_| frame(&mut r, &ed, &mut cx, 0).0).collect());
            let mut typed = Vec::new();
            let mut tiles = Vec::new();
            for i in 0..30 {
                ed.typed.push((b'a' + (i % 26) as u8) as char);
                let (t, st) = frame(&mut r, &ed, &mut cx, 1);
                typed.push(t);
                tiles.push(st.tiles_repainted);
            }
            tiles.sort();
            let typed_tiles = tiles[tiles.len() / 2];
            let mut blink = Vec::new();
            let mut btiles = 0;
            for _ in 0..30 {
                ed.caret_on = !ed.caret_on;
                let (t, st) = frame(&mut r, &ed, &mut cx, 1);
                blink.push(t);
                btiles = st.tiles_repainted;
            }
            let mut hover = Vec::new();
            for i in 0..30 {
                ed.hover_row = i % 30;
                hover.push(frame(&mut r, &ed, &mut cx, 1).0);
            }
            println!(
                "  {:>8}: full {:?}; typed char {:?} ({} tiles); caret blink {:?} ({} tiles); explorer hover {:?}",
                if floating { "forge" } else { "flat" },
                full,
                median(typed),
                typed_tiles,
                median(blink),
                btiles,
                median(hover)
            );
            if !floating {
                continue;
            }
            // Opening a 600 x 330 popup over the Forge chrome: the
            // frame that shows it (incremental: only its tiles), typing in it, and a caret
            // blink in the editor under it, for each way of drawing the popup.
            ed.hover_row = 99;
            ed.caret_on = true;
            for kind in [Popup::ForgeNoShadow, Popup::Main, Popup::Forge] {
                let mut open = Vec::new();
                let mut otiles = 0;
                let mut close = Vec::new();
                for _ in 0..21 {
                    ed.popup = Popup::None;
                    frame(&mut r, &ed, &mut cx, 1);
                    ed.popup = kind;
                    let (t, st) = frame(&mut r, &ed, &mut cx, 1);
                    open.push(t);
                    otiles = st.tiles_repainted;
                    ed.popup = Popup::None;
                    close.push(frame(&mut r, &ed, &mut cx, 1).0);
                }
                ed.popup = kind;
                frame(&mut r, &ed, &mut cx, 1);
                let mut ptyped = Vec::new();
                let mut ptiles = Vec::new();
                for i in 0..30 {
                    ed.popup_text.push((b'a' + (i % 26) as u8) as char);
                    let (t, st) = frame(&mut r, &ed, &mut cx, 1);
                    ptyped.push(t);
                    ptiles.push(st.tiles_repainted);
                }
                ed.popup_text.clear();
                ptiles.sort();
                let mut pblink = Vec::new();
                for _ in 0..30 {
                    ed.caret_on = !ed.caret_on;
                    pblink.push(frame(&mut r, &ed, &mut cx, 1).0);
                }
                ed.caret_on = true;
                println!(
                    "    popup {:>13}: open {:?} ({} tiles); close {:?}; typing in it {:?} ({} tiles); caret blink under it {:?}",
                    match kind {
                        Popup::Main => "plain",
                        Popup::Forge => "floating",
                        Popup::ForgeNoShadow => "no shadow",
                        Popup::None => "",
                    },
                    median(open),
                    otiles,
                    median(close),
                    median(ptyped),
                    ptiles[ptiles.len() / 2],
                    median(pblink)
                );
                ed.popup = Popup::None;
                frame(&mut r, &ed, &mut cx, 1);
            }
        }
    }
}

fn main() {
    if std::env::args().any(|a| a == "--forge") {
        forge_main();
        return;
    }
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
