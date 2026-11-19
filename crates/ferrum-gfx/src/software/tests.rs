//! Damage-tracking tests of the software renderer (no GPU needed).

use super::*;
use crate::geometry::{Point, Rect, Size};
use crate::scene::RectStyle;
use crate::text::{FontId, TextConfig, TextStyle};
use std::sync::{Mutex, MutexGuard, OnceLock};

fn ts() -> MutexGuard<'static, TextSystem> {
    static TS: OnceLock<Mutex<TextSystem>> = OnceLock::new();
    TS.get_or_init(|| Mutex::new(TextSystem::new(TextConfig::default())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Tiny deterministic RNG (xorshift64*).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn f(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.next() >> 40) as f32 / (1u64 << 24) as f32 * (hi - lo)
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[derive(Clone, Debug)]
enum Op {
    Fill(Rect, Color),
    Rounded(Rect, f32, Color),
    Border(Rect, f32, f32, Color),
    Shadow(Rect, f32, f32, Color),
    Line(Point, Point, f32, Color),
    Text(String, Point, Color, f32),
    Clip(Rect),
    Unclip,
    Layer,
    Unlayer,
}

fn random_op(r: &mut Rng, w: f32, h: f32) -> Op {
    let rect = |r: &mut Rng| {
        let x = r.f(-20.0, w);
        let y = r.f(-20.0, h);
        Rect::new(x, y, r.f(0.5, w * 0.5), r.f(0.5, h * 0.5))
    };
    let color = |r: &mut Rng| {
        Color::new(
            r.f(0.0, 1.0),
            r.f(0.0, 1.0),
            r.f(0.0, 1.0),
            [1.0, 0.5, 0.25, 0.9][r.pick(4)],
        )
    };
    match r.pick(10) {
        0 | 1 => Op::Fill(rect(r), color(r)),
        2 => Op::Rounded(rect(r), r.f(0.0, 20.0), color(r)),
        3 => Op::Border(rect(r), r.f(0.5, 4.0), r.f(0.0, 10.0), color(r)),
        4 => Op::Shadow(rect(r), r.f(0.0, 16.0), r.f(0.0, 8.0), color(r)),
        5 => Op::Line(
            Point::new(r.f(0.0, w), r.f(0.0, h)),
            Point::new(r.f(0.0, w), r.f(0.0, h)),
            r.f(0.5, 3.0),
            color(r),
        ),
        6 | 7 => {
            let words = [
                "fn main()",
                "let x = 42;",
                "héllo wörld",
                "Ünïcode ✓",
                "tiles",
            ];
            Op::Text(
                words[r.pick(words.len())].to_string(),
                Point::new(r.f(-10.0, w), r.f(0.0, h)),
                color(r),
                [11.0, 13.0, 16.0][r.pick(3)],
            )
        }
        8 => {
            if r.pick(2) == 0 {
                Op::Clip(rect(r))
            } else {
                Op::Unclip
            }
        }
        _ => {
            if r.pick(2) == 0 {
                Op::Layer
            } else {
                Op::Unlayer
            }
        }
    }
}

fn build(scene: &mut Scene, text: &mut TextSystem, ops: &[Op], size: Size, scale: f32) {
    scene.clear(size, scale);
    scene.clear_color = Color::rgb(0x1e1e1e);
    for op in ops {
        match op {
            Op::Fill(r, c) => scene.fill_rect(*r, *c),
            Op::Rounded(r, rad, c) => scene.fill_rounded(*r, *rad, *c),
            Op::Border(r, bw, rad, c) => scene.rect(
                *r,
                RectStyle {
                    fill: c.with_alpha(0.3),
                    border_color: *c,
                    border_width: *bw,
                    radius: *rad,
                },
            ),
            Op::Shadow(r, rad, blur, c) => scene.shadow_rounded(*r, *rad, *blur, *c),
            Op::Line(a, b, wd, c) => scene.line(*a, *b, *wd, *c),
            Op::Text(s, p, c, sz) => {
                let line = text.shape_line(
                    s,
                    FontId::MONO,
                    *sz,
                    &[(0..s.len(), TextStyle::color(*c).underline())],
                );
                scene.draw_text(&line, *p);
            }
            Op::Clip(r) => scene.push_clip(*r),
            Op::Unclip => scene.pop_clip(),
            Op::Layer => scene.push_layer(),
            Op::Unlayer => scene.pop_layer(),
        }
    }
}

fn render_fresh(scene: &Scene, text: &mut TextSystem, w: u32, h: u32, threads: usize) -> Vec<u32> {
    let mut r = SoftwareRenderer::new();
    r.set_threads(threads);
    r.parallel_min_pixels = 0;
    let mut fb = vec![0u32; (w * h) as usize];
    r.render(scene, text, &mut fb, w, h, 0);
    fb
}

#[test]
fn identical_frames_dirty_nothing() {
    let mut text = ts();
    let size = Size::new(300.0, 200.0);
    let mut r = SoftwareRenderer::new();
    let mut fb = vec![0u32; 300 * 200];
    let mut scene = Scene::new(size, 1.0);
    let mut rng = Rng(7);
    let ops: Vec<Op> = (0..60).map(|_| random_op(&mut rng, 300.0, 200.0)).collect();
    build(&mut scene, &mut text, &ops, size, 1.0);
    let d = r.render(&scene, &mut text, &mut fb, 300, 200, 0).len();
    assert!(d > 0);
    assert!(r.stats().full_repaint);
    build(&mut scene, &mut text, &ops, size, 1.0);
    let d = r.render(&scene, &mut text, &mut fb, 300, 200, 1);
    assert!(d.is_empty(), "identical frame produced damage {d:?}");
    assert_eq!(r.stats().tiles_dirty, 0);
    assert_eq!(r.stats().pixels_repainted, 0);
}

#[test]
fn one_rect_dirties_only_its_tiles() {
    let mut text = ts();
    let size = Size::new(640.0, 384.0);
    let (w, h) = (640u32, 384u32);
    let mut r = SoftwareRenderer::new();
    let mut fb = vec![0u32; (w * h) as usize];
    let mut scene = Scene::new(size, 1.0);
    let paint = |scene: &mut Scene, text: &mut TextSystem, caret: Option<Rect>| {
        scene.clear(size, 1.0);
        scene.fill_rect(Rect::new(0.0, 0.0, 640.0, 384.0), Color::rgb(0x202020));
        for i in 0..20 {
            let line = text.shape(
                &format!("line {i} of text"),
                FontId::MONO,
                13.0,
                Color::WHITE,
            );
            scene.draw_text_line(&line, Point::new(10.0, i as f32 * 19.0), 19.0);
        }
        if let Some(c) = caret {
            scene.fill_rect(c, Color::WHITE);
        }
    };
    paint(&mut scene, &mut text, None);
    r.render(&scene, &mut text, &mut fb, w, h, 0);
    // Caret inside tile (2, 1): x 130..132, y 70..88.
    let caret = Rect::new(130.0, 70.0, 2.0, 18.0);
    paint(&mut scene, &mut text, Some(caret));
    let damage = r.render(&scene, &mut text, &mut fb, w, h, 1).to_vec();
    assert_eq!(
        r.stats().tiles_dirty,
        1,
        "caret should dirty exactly one tile"
    );
    assert_eq!(
        damage,
        vec![PixelRect {
            x: 128,
            y: 64,
            w: 64,
            h: 64
        }]
    );
    assert_eq!(r.stats().pixels_repainted, 64 * 64);
    assert_eq!(fb[75 * w as usize + 130], 0xffff_ffff);
    // Blink off again: same single tile.
    paint(&mut scene, &mut text, None);
    r.render(&scene, &mut text, &mut fb, w, h, 1);
    assert_eq!(r.stats().tiles_dirty, 1);
    assert_eq!(fb, render_fresh(&scene, &mut text, w, h, 1));
    // Editing one line (typing a char) dirties only the tiles of that line's row band.
    scene.clear(size, 1.0);
    scene.fill_rect(Rect::new(0.0, 0.0, 640.0, 384.0), Color::rgb(0x202020));
    for i in 0..20 {
        let s = if i == 5 {
            "line 5 of text!".to_string()
        } else {
            format!("line {i} of text")
        };
        let line = text.shape(&s, FontId::MONO, 13.0, Color::WHITE);
        scene.draw_text_line(&line, Point::new(10.0, i as f32 * 19.0), 19.0);
    }
    r.render(&scene, &mut text, &mut fb, w, h, 1);
    assert!(
        r.stats().tiles_dirty <= 2,
        "typing dirtied {} tiles",
        r.stats().tiles_dirty
    );
    assert_eq!(fb, render_fresh(&scene, &mut text, w, h, 1));
}

/// Random scene mutations; the retained framebuffers (single-buffered with age 1 and a
/// simulated double-buffered swapchain with age 2) must equal a from-scratch render.
#[test]
fn fuzz_retained_equals_fresh() {
    let mut text = ts();
    let (w, h) = (257u32, 190u32);
    let mut rng = Rng(0x1234_5678);
    let (mut partial, mut clean) = (0, 0);
    for scale in [1.0f32, 1.25, 2.0] {
        let size = Size::new(w as f32 / scale, h as f32 / scale);
        let mut single = SoftwareRenderer::new();
        let mut fb1 = vec![0u32; (w * h) as usize];
        let mut double = SoftwareRenderer::new();
        double.set_threads(3);
        double.parallel_min_pixels = 0;
        let mut bufs = [vec![0u32; (w * h) as usize], vec![0u32; (w * h) as usize]];
        let mut ages = [0u8, 0u8];
        let mut back = 0usize;
        let mut ops: Vec<Op> = (0..40)
            .map(|_| random_op(&mut rng, size.w, size.h))
            .collect();
        let mut scene = Scene::new(size, scale);
        for frame in 0..40 {
            // Mutate: replace, insert, delete or keep (identical frames are part of the test).
            for _ in 0..rng.pick(4) {
                match rng.pick(4) {
                    0 if !ops.is_empty() => {
                        let i = rng.pick(ops.len());
                        ops[i] = random_op(&mut rng, size.w, size.h);
                    }
                    1 => {
                        let i = rng.pick(ops.len() + 1);
                        ops.insert(i, random_op(&mut rng, size.w, size.h));
                    }
                    2 if !ops.is_empty() => {
                        let i = rng.pick(ops.len());
                        ops.remove(i);
                    }
                    _ => {}
                }
            }
            build(&mut scene, &mut text, &ops, size, scale);
            single.render(
                &scene,
                &mut text,
                &mut fb1,
                w,
                h,
                if frame == 0 { 0 } else { 1 },
            );
            // Double buffering: render into the back buffer with its age, then "present".
            double.render(&scene, &mut text, &mut bufs[back], w, h, ages[back]);
            let st = double.stats();
            if !st.full_repaint && st.tiles_repainted > 0 && st.tiles_repainted < st.tiles_total {
                partial += 1;
            }
            if st.tiles_dirty == 0 {
                clean += 1;
            }
            ages[back] = 1;
            let front = 1 - back;
            if ages[front] != 0 {
                ages[front] += 1;
            }
            back = front;
            let fresh = render_fresh(&scene, &mut text, w, h, 1);
            let presented = &bufs[1 - back];
            for (name, got) in [("single", &fb1), ("double", presented)] {
                if *got != fresh {
                    let i = got
                        .iter()
                        .zip(&fresh)
                        .position(|(a, b)| a != b)
                        .unwrap_or(0);
                    panic!(
                        "{name} buffer differs at scale {scale} frame {frame} pixel ({}, {}): {:08x} vs {:08x}",
                        i as u32 % w,
                        i as u32 / w,
                        got[i],
                        fresh[i]
                    );
                }
            }
        }
    }
    assert!(
        partial > 20,
        "too few partial repaints exercised ({partial})"
    );
    assert!(clean > 3, "too few identical frames exercised ({clean})");
}

#[test]
fn threads_match_single_threaded() {
    let mut text = ts();
    let (w, h) = (700u32, 520u32);
    let size = Size::new(w as f32, h as f32);
    let mut rng = Rng(99);
    let ops: Vec<Op> = (0..150)
        .map(|_| random_op(&mut rng, size.w, size.h))
        .collect();
    let mut scene = Scene::new(size, 1.0);
    build(&mut scene, &mut text, &ops, size, 1.0);
    let a = render_fresh(&scene, &mut text, w, h, 1);
    let mut r = SoftwareRenderer::new();
    r.set_threads(4);
    r.parallel_min_pixels = 0;
    let mut b = vec![0u32; (w * h) as usize];
    r.render(&scene, &mut text, &mut b, w, h, 0);
    assert_eq!(r.stats().threads, 4);
    assert!(a == b, "multi-threaded raster differs");
}

#[test]
fn resize_and_unknown_age_repaint_everything() {
    let mut text = ts();
    let mut r = SoftwareRenderer::new();
    let mut scene = Scene::new(Size::new(100.0, 100.0), 1.0);
    scene.fill_rect(Rect::new(10.0, 10.0, 20.0, 20.0), Color::WHITE);
    let mut fb = vec![0u32; 200 * 100];
    r.render(&scene, &mut text, &mut fb, 100, 100, 0);
    r.render(&scene, &mut text, &mut fb, 100, 100, 0);
    assert!(r.stats().full_repaint, "age 0 must repaint everything");
    assert_eq!(r.stats().tiles_dirty, 0, "but nothing changed on screen");
    r.render(&scene, &mut text, &mut fb, 200, 100, 1);
    assert!(r.stats().full_repaint);
    assert_eq!(r.stats().tiles_dirty, r.stats().tiles_total);
}

#[test]
fn merge_tiles_rects() {
    // 3x3 tiles, 150x150 px: an L shape.
    let set = [true, true, false, true, true, false, true, false, false];
    let rects = merge_tiles(&set, 3, 3, 150, 150);
    let area: u64 = rects.iter().map(|r| r.area()).sum();
    assert_eq!(area, 128 * 128 + 64 * 22);
    assert!(rects.contains(&IRect::new(0, 0, 128, 128)));
    assert!(rects.contains(&IRect::new(0, 128, 64, 150)));
}
