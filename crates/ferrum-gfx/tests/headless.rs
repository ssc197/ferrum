//! Pixel-level checks of the offscreen renderers, and GPU-vs-software agreement.
//! `harness = false`: runs on the main thread (see Cargo.toml). GPU checks are skipped
//! when no GPU adapter is available; software checks always run.
//!
//! `FERRUM_TEST_PNG_DIR=dir` writes every compared image pair there for inspection.

use ferrum_gfx::{
    Backend, Color, Cx, Event, FontId, Headless, Image, Point, Rect, RectStyle, RgbaImage, Scene,
    Size, TextConfig, TextStyle,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn close(a: [u8; 4], b: [u8; 4]) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| (*x as i32 - *y as i32).abs() <= 2)
}

fn main() {
    let _ = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,ferrum_gfx=info"),
    )
    .is_test(true)
    .try_init();
    if std::env::var_os("FERRUM_TEST_CHILD").is_some() {
        // Re-executed with a tiny atlas cap (see `atlas_pressure_in_child`).
        atlas_pressure();
        println!("test atlas_pressure (child) ... ok");
        return;
    }
    let mut sw = Headless::with_backend(TextConfig::default(), Backend::Software)
        .expect("software headless");
    assert_eq!(sw.backend(), Backend::Software);
    let mut gpu = match Headless::with_backend(TextConfig::default(), Backend::Gpu) {
        Ok(h) if h.backend() == Backend::Gpu => Some(h),
        _ => {
            eprintln!("note: no GPU adapter; GPU comparisons skipped");
            None
        }
    };
    let run = |name: &str, f: &mut dyn FnMut()| {
        f();
        println!("test {name} ... ok");
    };
    run("software::rects_clips_layers_text", &mut || {
        rects_clips_layers_text(&mut sw)
    });
    run("software::scale_factor_doubles_pixels", &mut || {
        scale_factor_doubles_pixels(&mut sw)
    });
    if let Some(g) = gpu.as_mut() {
        run("gpu::rects_clips_layers_text", &mut || {
            rects_clips_layers_text(g)
        });
        run("gpu::scale_factor_doubles_pixels", &mut || {
            scale_factor_doubles_pixels(g)
        });
        run("backends_agree", &mut || backends_agree(g, &mut sw));
    }
    run("cx_offscreen_wakes_timers_clipboard", &mut cx_offscreen);
    run("software_retained_headless", &mut || {
        retained_headless(&mut sw)
    });
    if gpu.is_some() {
        drop(gpu.take());
        run("atlas_pressure_in_child", &mut atlas_pressure_in_child);
    }
}

fn rects_clips_layers_text(h: &mut Headless) {
    let img = h
        .render(Size::new(100.0, 60.0), 1.0, |scene, cx| {
            scene.clear_color = Color::rgb(0x102030);
            scene.fill_rect(Rect::new(10.0, 10.0, 20.0, 20.0), Color::rgb(0xff0000));
            // Clipped: only the left half (x < 50) is visible.
            scene.push_clip(Rect::new(40.0, 0.0, 10.0, 60.0));
            scene.fill_rect(Rect::new(40.0, 10.0, 20.0, 20.0), Color::rgb(0x00ff00));
            scene.pop_clip();
            // Layer drawn above a later base-layer rect.
            scene.push_layer();
            scene.fill_rect(Rect::new(70.0, 10.0, 20.0, 20.0), Color::rgb(0x0000ff));
            scene.pop_layer();
            scene.fill_rect(Rect::new(70.0, 10.0, 20.0, 20.0), Color::rgb(0xffffff));
            // Half-transparent white over the clear color: sRGB-space blend like browsers.
            scene.fill_rect(
                Rect::new(0.0, 40.0, 10.0, 10.0),
                Color::WHITE.with_alpha(0.5),
            );
            let line = cx
                .text()
                .shape("Hello", ferrum_gfx::FontId::UI, 14.0, Color::WHITE);
            scene.draw_text(&line, Point::new(20.0, 54.0));
        })
        .expect("render");
    assert_eq!((img.width, img.height), (100, 60));
    assert!(close(img.pixel(0, 0), [0x10, 0x20, 0x30, 255]));
    assert!(close(img.pixel(15, 15), [255, 0, 0, 255]));
    assert!(close(img.pixel(45, 15), [0, 255, 0, 255]));
    assert!(
        close(img.pixel(55, 15), [0x10, 0x20, 0x30, 255]),
        "clip leaked: {:?}",
        img.pixel(55, 15)
    );
    assert!(
        close(img.pixel(80, 15), [0, 0, 255, 255]),
        "layer order: {:?}",
        img.pixel(80, 15)
    );
    let expect = Color::WHITE
        .with_alpha(0.5)
        .over(Color::rgb(0x102030))
        .to_u8();
    assert!(
        close(img.pixel(5, 45), expect),
        "blend {:?} vs {:?}",
        img.pixel(5, 45),
        expect
    );
    // Some text pixels must be bright.
    let mut bright = 0;
    for y in 40..58 {
        for x in 20..70 {
            if img.pixel(x, y)[1] > 200 {
                bright += 1;
            }
        }
    }
    assert!(bright > 20, "text not rendered ({bright} bright px)");
}

fn scale_factor_doubles_pixels(h: &mut Headless) {
    let img = h
        .render(Size::new(20.0, 10.0), 2.0, |scene, _| {
            scene.clear_color = Color::BLACK;
            scene.fill_rect(Rect::new(5.0, 0.0, 5.0, 10.0), Color::WHITE);
        })
        .expect("render");
    assert_eq!((img.width, img.height), (40, 20));
    assert!(close(img.pixel(9, 5), [0, 0, 0, 255]));
    assert!(close(img.pixel(10, 5), [255, 255, 255, 255]));
    assert!(close(img.pixel(19, 5), [255, 255, 255, 255]));
    assert!(close(img.pixel(20, 5), [0, 0, 0, 255]));
}

// ------------------------------------------------------------------ backend agreement

struct Diff {
    within: f64,
    max: u8,
}

fn diff(a: &RgbaImage, b: &RgbaImage) -> Diff {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut ok = 0usize;
    let mut max = 0u8;
    for (p, q) in a.data.chunks(4).zip(b.data.chunks(4)) {
        let d = p
            .iter()
            .zip(q)
            .map(|(x, y)| x.abs_diff(*y))
            .max()
            .unwrap_or(0);
        if d <= 3 {
            ok += 1;
        }
        max = max.max(d);
    }
    Diff {
        within: ok as f64 / (a.data.len() / 4) as f64,
        max,
    }
}

fn gradient_image(w: u32, h: u32) -> Arc<Image> {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[
                (x * 255 / w.max(2).saturating_sub(1).max(1)) as u8,
                (y * 255 / h.max(2).saturating_sub(1).max(1)) as u8,
                ((x + y) * 40 % 256) as u8,
                if (x / 3 + y / 3) % 2 == 0 { 255 } else { 160 },
            ]);
        }
    }
    Image::from_rgba(w, h, rgba).expect("image")
}

type SceneFn = Box<dyn Fn(&mut Scene, &mut Cx)>;

fn scenes() -> Vec<(&'static str, Size, SceneFn)> {
    let img_a = gradient_image(16, 16);
    let img_b = gradient_image(37, 23);
    let mut v: Vec<(&'static str, Size, SceneFn)> = Vec::new();
    v.push((
        "text",
        Size::new(420.0, 200.0),
        Box::new(|scene, cx| {
            scene.clear_color = Color::rgb(0x1e1e1e);
            let lines = [
                ("fn main() { let x = 42; }", FontId::MONO, 13.0),
                ("Hello, Ferrum — proportional UI text", FontId::UI, 13.0),
                ("Ünïcödé ✓ ÅÉÎõü ßøæ", FontId::UI, 15.0),
                ("small 11px mono text //", FontId::MONO, 11.0),
                ("Large heading", FontId::UI, 26.0),
            ];
            let mut y = 6.0;
            for (i, (s, f, sz)) in lines.iter().enumerate() {
                let styles = [
                    TextStyle::color(Color::rgb(0xd4d4d4)),
                    TextStyle::color(Color::rgb(0x569cd6)).bold(),
                    TextStyle::color(Color::rgb(0xce9178)).italic(),
                    TextStyle::color(Color::rgba(0xffffff99)).underline(),
                    TextStyle::color(Color::rgb(0x4ec9b0)),
                ];
                let n = s.len();
                let mid = (0..=n / 2)
                    .rev()
                    .find(|&i| s.is_char_boundary(i))
                    .unwrap_or(0);
                let runs = [(0..mid, styles[i]), (mid..n, styles[(i + 1) % 5])];
                let line = cx.text().shape_line(s, *f, *sz, &runs);
                scene.draw_text_line(&line, Point::new(8.0, y), sz * 1.5);
                y += sz * 1.5 + 2.0;
            }
            // Dark text on a light panel.
            scene.fill_rect(Rect::new(250.0, 150.0, 160.0, 40.0), Color::rgb(0xf3f3f3));
            let l = cx
                .text()
                .shape("dark on light", FontId::UI, 13.0, Color::rgb(0x333333));
            scene.draw_text_line(&l, Point::new(258.0, 150.0), 40.0);
        }),
    ));
    v.push((
        "shapes",
        Size::new(360.0, 240.0),
        Box::new(|scene, _| {
            scene.clear_color = Color::rgb(0x252526);
            scene.fill_rounded(
                Rect::new(10.0, 10.0, 100.0, 60.0),
                8.0,
                Color::rgb(0x0e639c),
            );
            scene.rect(
                Rect::new(130.0, 10.0, 100.0, 60.0),
                RectStyle {
                    fill: Color::rgba(0x3c3c3cff),
                    border_color: Color::rgb(0x007fd4),
                    border_width: 1.0,
                    radius: 4.0,
                },
            );
            scene.rect(
                Rect::new(250.0, 10.0, 90.0, 60.0),
                RectStyle {
                    fill: Color::TRANSPARENT,
                    border_color: Color::rgba(0xffcc00cc),
                    border_width: 3.0,
                    radius: 20.0,
                },
            );
            scene.stroke_rect(Rect::new(10.5, 90.3, 80.0, 40.0), 1.0, Color::WHITE);
            scene.fill_rounded(
                Rect::new(110.0, 90.0, 40.0, 40.0),
                20.0,
                Color::rgb(0xc586c0),
            );
            scene.fill_rect(Rect::new(170.2, 90.6, 0.6, 30.0), Color::WHITE); // sub-pixel
            scene.line(
                Point::new(190.0, 90.0),
                Point::new(340.0, 130.0),
                1.5,
                Color::rgb(0x4ec9b0),
            );
            scene.line(
                Point::new(190.0, 135.0),
                Point::new(340.0, 135.0),
                1.0,
                Color::WHITE,
            );
            // Alpha stacks.
            for i in 0..5 {
                scene.fill_rect(
                    Rect::new(10.0 + i as f32 * 25.0, 150.0, 60.0, 60.0),
                    Color::new(1.0, 0.3 * i as f32 / 4.0, 0.2, 0.35),
                );
            }
            scene.fill_rounded(
                Rect::new(200.0, 150.0, 140.0, 70.0),
                12.0,
                Color::rgba(0x00ff0040),
            );
        }),
    ));
    v.push((
        "shadows_layers_clips",
        Size::new(400.0, 260.0),
        Box::new(|scene, cx| {
            scene.clear_color = Color::rgb(0x1e1e1e);
            for i in 0..12 {
                let l = cx.text().shape(
                    &format!("{i:>2}  base layer content line"),
                    FontId::MONO,
                    13.0,
                    Color::rgb(0x9cdcfe),
                );
                scene.draw_text_line(&l, Point::new(6.0, i as f32 * 20.0), 20.0);
            }
            // Clipped scrolling region.
            scene.push_clip(Rect::new(250.0, 20.0, 120.0, 90.5));
            scene.fill_rect(Rect::new(240.0, 0.0, 200.0, 200.0), Color::rgb(0x333366));
            let l = cx.text().shape(
                "clipped text that overflows",
                FontId::UI,
                14.0,
                Color::WHITE,
            );
            scene.draw_text(&l, Point::new(255.0, 112.0));
            scene.push_clip(Rect::new(260.0, 30.0, 50.0, 40.0));
            scene.fill_rounded(
                Rect::new(240.0, 20.0, 100.0, 100.0),
                30.0,
                Color::rgb(0xff8800),
            );
            scene.pop_clip();
            scene.pop_clip();
            // Popup with shadow on a layer.
            scene.push_layer();
            scene.shadow_rounded(
                Rect::new(60.0, 60.0, 220.0, 120.0),
                6.0,
                16.0,
                Color::rgba(0x00000099),
            );
            scene.shadow(
                Rect::new(300.0, 160.0, 70.0, 70.0),
                6.0,
                Color::rgba(0x000000cc),
            );
            scene.rect(
                Rect::new(60.0, 60.0, 220.0, 120.0),
                RectStyle {
                    fill: Color::rgb(0x252526),
                    border_color: Color::rgb(0x454545),
                    border_width: 1.0,
                    radius: 6.0,
                },
            );
            let l = cx.text().shape(
                "popup above everything",
                FontId::UI,
                13.0,
                Color::rgb(0xcccccc),
            );
            scene.draw_text_line(&l, Point::new(72.0, 70.0), 22.0);
            scene.fill_rect(Rect::new(61.0, 100.0, 218.0, 22.0), Color::rgb(0x04395e));
            scene.pop_layer();
            scene.fill_rect(Rect::new(300.0, 160.0, 70.0, 70.0), Color::rgb(0x6a9955));
        }),
    ));
    v.push((
        "images",
        Size::new(300.0, 160.0),
        Box::new(move |scene, cx| {
            scene.clear_color = Color::rgb(0x202020);
            scene.image(Rect::new(10.0, 10.0, 16.0, 16.0), &img_a);
            scene.image(Rect::new(40.0, 10.0, 64.0, 64.0), &img_a);
            scene.image_with_opacity(Rect::new(120.0, 10.0, 74.0, 46.0), &img_b, 0.5);
            scene.image(Rect::new(210.0, 10.0, 20.0, 12.0), &img_b);
            scene.push_clip(Rect::new(10.0, 90.0, 40.0, 30.0));
            scene.image(Rect::new(0.0, 80.0, 80.0, 80.0), &img_b);
            scene.pop_clip();
            let l = cx
                .text()
                .shape("emoji 🙂 ✓", FontId::UI, 18.0, Color::WHITE);
            scene.draw_text(&l, Point::new(90.0, 120.0));
            let l = cx
                .text()
                .shape("faded 🙂", FontId::UI, 18.0, Color::WHITE.with_alpha(0.4));
            scene.draw_text(&l, Point::new(190.0, 120.0));
        }),
    ));
    v
}

fn backends_agree(gpu: &mut Headless, sw: &mut Headless) {
    let dir = std::env::var_os("FERRUM_TEST_PNG_DIR").map(std::path::PathBuf::from);
    for (name, size, f) in scenes() {
        for scale in [1.0f32, 1.25, 2.0] {
            let a = gpu
                .render(size, scale, |s, cx| f(s, cx))
                .expect("gpu render");
            let b = sw.render(size, scale, |s, cx| f(s, cx)).expect("sw render");
            if let Some(d) = &dir {
                let _ = std::fs::create_dir_all(d);
                let _ = a.save_png(d.join(format!("{name}@{scale}-gpu.png")));
                let _ = b.save_png(d.join(format!("{name}@{scale}-sw.png")));
            }
            let d = diff(&a, &b);
            println!(
                "  {name} @{scale}x: {:.3}% of pixels within ±3/255, max error {}",
                d.within * 100.0,
                d.max
            );
            assert!(
                d.within >= 0.99,
                "{name} @{scale}: only {:.3}% within tolerance",
                d.within * 100.0
            );
            assert!(d.max <= 24, "{name} @{scale}: max error {}", d.max);
        }
    }
}

// ------------------------------------------------------------------ offscreen Cx

fn cx_offscreen() {
    let mut cx = Cx::offscreen(TextConfig::default(), Size::new(320.0, 200.0), 1.5);
    assert_eq!(cx.size(), Size::new(320.0, 200.0));
    assert_eq!(cx.scale_factor(), 1.5);
    assert!(cx.is_headless());
    // Waker: callable from another thread, observable here.
    assert!(!cx.take_wake());
    let w = cx.waker();
    std::thread::spawn(move || w())
        .join()
        .expect("waker thread");
    assert!(cx.take_wake());
    assert!(!cx.take_wake(), "wake flag is cleared");
    let w = cx.waker();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        w();
    });
    assert!(cx.wait_wake(Duration::from_secs(5)));
    t.join().expect("join");
    assert!(!cx.wait_wake(Duration::from_millis(1)));
    // Timers advance manually.
    let now = Instant::now();
    cx.request_timer(Duration::from_millis(500), 2);
    cx.request_timer(Duration::from_millis(100), 1);
    assert!(cx.pump_timers(now).is_empty());
    assert!(
        cx.next_timer_deadline()
            .is_some_and(|d| d >= now + Duration::from_millis(100))
    );
    assert_eq!(cx.pump_timers(now + Duration::from_secs(1)), vec![1, 2]);
    assert!(cx.next_timer_deadline().is_none());
    // In-process clipboard; async request delivers ClipboardText + a wake.
    cx.clipboard_set("copied");
    assert_eq!(cx.clipboard_get().as_deref(), Some("copied"));
    cx.clipboard_request();
    assert!(cx.wait_wake(Duration::from_secs(5)));
    assert_eq!(
        cx.take_events(),
        vec![Event::ClipboardText("copied".into())]
    );
    // Shaping works without any renderer.
    let l = cx.text().shape("abc", FontId::MONO, 13.0, Color::WHITE);
    assert!(l.width() > 0.0);
}

/// The software Headless keeps one retained framebuffer and repaints only changes.
fn retained_headless(sw: &mut Headless) {
    let size = Size::new(400.0, 300.0);
    let paint = |scene: &mut Scene, cx: &mut Cx, caret: bool| {
        scene.clear_color = Color::rgb(0x1e1e1e);
        for i in 0..14 {
            let l = cx
                .text()
                .shape(&format!("line {i}"), FontId::MONO, 13.0, Color::WHITE);
            scene.draw_text_line(&l, Point::new(4.0, i as f32 * 20.0), 20.0);
        }
        if caret {
            scene.fill_rect(Rect::new(100.0, 41.0, 2.0, 18.0), Color::WHITE);
        }
    };
    let a = sw
        .render(size, 1.0, |s, cx| paint(s, cx, false))
        .expect("render");
    let b = sw
        .render(size, 1.0, |s, cx| paint(s, cx, true))
        .expect("render");
    let st = sw.software_stats().expect("software stats");
    assert_eq!(st.tiles_dirty, 1, "caret should touch one tile");
    assert_eq!(b.pixel(100, 50), [255, 255, 255, 255]);
    let c = sw
        .render(size, 1.0, |s, cx| paint(s, cx, false))
        .expect("render");
    assert_eq!(
        a.data, c.data,
        "retained buffer after caret off equals the first frame"
    );
}

// ------------------------------------------------------------------ GPU atlas pressure

/// Re-run this binary with a tiny glyph-atlas cap so the GPU eviction/repack and the
/// multi-pass fallback are exercised in a fresh process (env set before any thread).
fn atlas_pressure_in_child() {
    let exe = std::env::current_exe().expect("current exe");
    let out = std::process::Command::new(exe)
        .env("FERRUM_TEST_CHILD", "atlas")
        .env("FERRUM_ATLAS_MAX", "256")
        .output()
        .expect("spawn child");
    print!("{}", String::from_utf8_lossy(&out.stdout));
    assert!(
        out.status.success(),
        "atlas child failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn atlas_pressure() {
    let mut gpu = match Headless::with_backend(TextConfig::default(), Backend::Gpu) {
        Ok(h) if h.backend() == Backend::Gpu => h,
        _ => return,
    };
    let mut sw = Headless::with_backend(TextConfig::default(), Backend::Software).expect("sw");
    // ~190 distinct glyphs at 40px need far more than a 256x256 atlas.
    let text: String = (0x21u8..0x7f)
        .map(|b| b as char)
        .chain("ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõöøùúûüýþÿ".chars())
        .collect();
    let chars: Vec<char> = text.chars().collect();
    let build = |scene: &mut Scene, cx: &mut Cx| {
        scene.clear_color = Color::rgb(0x101010);
        for (row, chunk) in chars.chunks(24).enumerate() {
            let s: String = chunk.iter().collect();
            let l = cx.text().shape(&s, FontId::MONO, 40.0, Color::WHITE);
            scene.draw_text(&l, Point::new(4.0, 44.0 + row as f32 * 50.0));
        }
        // One glyph larger than the whole atlas: must be dropped, not loop forever.
        let big = cx
            .text()
            .shape("W", FontId::UI, 400.0, Color::rgb(0xff0000));
        scene.draw_text(&big, Point::new(700.0, 380.0));
    };
    let size = Size::new(1100.0, 460.0);
    for frame in 0..3 {
        let t = Instant::now();
        let a = gpu.render(size, 1.0, build).expect("gpu");
        let el = t.elapsed();
        let b = sw.render(size, 1.0, build).expect("sw");
        // Compare only the left part (the oversized glyph is GPU-dropped by design).
        let crop = |im: &RgbaImage| RgbaImage {
            width: 680,
            height: im.height,
            data: im
                .data
                .chunks((im.width * 4) as usize)
                .flat_map(|r| r[..680 * 4].to_vec())
                .collect(),
        };
        let d = diff(&crop(&a), &crop(&b));
        println!(
            "  atlas pressure frame {frame}: {:.3}% within ±3, max {}, gpu frame {el:?}",
            d.within * 100.0,
            d.max
        );
        assert!(d.within >= 0.99, "glyphs lost under atlas pressure");
    }
}
