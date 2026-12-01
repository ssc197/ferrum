//! Softbuffer / compositor model harness (ported from the presentation investigation): drives `SoftwareRenderer::render` exactly the way
//! `app.rs::redraw_soft` does, against a model of softbuffer 0.4.8's Wayland backend
//! (two buffers, swap on present, age rules, `resize` that keeps the age and
//! reinterprets the old memory, nothing changes when a frame is not presented) and a
//! model of the compositor that only copies the *damaged* rects of each committed buffer
//! into its own retained texture (what Weston's gl/pixman renderers do for shm buffers).
//! After every frame both the presented buffer and the compositor's view are compared
//! with a from-scratch render.

use super::*;
use crate::geometry::{Point, Rect, Size};
use crate::scene::RectStyle;
use crate::text::{FontId, TextConfig};
use std::sync::{Mutex, MutexGuard, OnceLock};

fn ts() -> MutexGuard<'static, TextSystem> {
    static TS: OnceLock<Mutex<TextSystem>> = OnceLock::new();
    TS.get_or_init(|| Mutex::new(TextSystem::new(TextConfig::default())))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }
}

/// softbuffer::backends::wayland::WaylandBuffer model.
struct SbBuf {
    mem: Vec<u32>,
    w: u32,
    h: u32,
    age: u8,
}

struct Softbuffer {
    bufs: Option<(SbBuf, SbBuf)>,
    size: (u32, u32),
    sentinel: u32,
}

impl Softbuffer {
    fn new_buf(&self, w: u32, h: u32) -> SbBuf {
        let pool = (w * h * 4).next_power_of_two() as usize / 4;
        SbBuf { mem: vec![self.sentinel; pool], w, h, age: 0 }
    }
    fn resize(&mut self, w: u32, h: u32) {
        self.size = (w, h);
    }
    /// `buffer_mut`: back buffer, resized lazily; age kept even when resized (as in 0.4.8).
    fn buffer_mut(&mut self) -> (&mut [u32], u8) {
        let (w, h) = self.size;
        if self.bufs.is_none() {
            self.bufs = Some((self.new_buf(w, h), self.new_buf(w, h)));
        }
        let sentinel = self.sentinel;
        let back = &mut self.bufs.as_mut().unwrap().1;
        if back.w != w || back.h != h {
            let need = (w * h * 4).next_power_of_two() as usize / 4;
            if need > back.mem.len() {
                back.mem.resize(need, sentinel);
            }
            back.w = w;
            back.h = h;
        }
        let n = (w * h) as usize;
        let age = back.age;
        (&mut back.mem[..n], age)
    }
    /// `present_with_damage`: swap, ages.
    fn present(&mut self) {
        let (front, back) = self.bufs.as_mut().unwrap();
        std::mem::swap(front, back);
        front.age = 1;
        if back.age != 0 {
            back.age += 1;
        }
    }
    fn front(&self) -> &SbBuf {
        &self.bufs.as_ref().unwrap().0
    }
}

/// Compositor: retained texture updated only in damaged rects; reset on size change.
struct Compositor {
    tex: Vec<u32>,
    w: u32,
    h: u32,
}

impl Compositor {
    fn commit(&mut self, buf: &[u32], w: u32, h: u32, damage: &[PixelRect]) {
        if (w, h) != (self.w, self.h) {
            // new texture size: full upload
            self.tex = buf[..(w * h) as usize].to_vec();
            self.w = w;
            self.h = h;
            return;
        }
        for r in damage {
            for y in r.y..(r.y + r.h).min(h) {
                let a = (y * w + r.x) as usize;
                let b = (y * w + (r.x + r.w).min(w)) as usize;
                self.tex[a..b].copy_from_slice(&buf[a..b]);
            }
        }
    }
}

#[derive(Clone)]
struct Ed {
    w: u32,
    h: u32,
    scale: f32,
    scroll: usize,
    caret: bool,
    caret_line: usize,
    lines: Vec<String>,
    hover: Option<(f32, f32, usize)>,
    toast: Option<usize>,
    menu: Option<(f32, f32)>,
    sel: Option<(usize, usize)>,
}

fn paint(ed: &Ed, scene: &mut Scene, text: &mut TextSystem) {
    let size = Size::new(ed.w as f32 / ed.scale, ed.h as f32 / ed.scale);
    scene.clear(size, ed.scale);
    scene.clear_color = Color::rgb(0x1f1f1f);
    let (sw, sh) = (size.w, size.h);
    // chrome
    scene.fill_rect(Rect::new(0.0, 0.0, sw, 30.0), Color::rgb(0x181818));
    scene.fill_rect(Rect::new(0.0, 30.0, 48.0, sh - 52.0), Color::rgb(0x181818));
    scene.fill_rect(Rect::new(48.0, 30.0, 250.0, sh - 52.0), Color::rgb(0x181818));
    scene.fill_rect(Rect::new(0.0, sh - 22.0, sw, 22.0), Color::rgb(0x181818));
    let ex = 300.0;
    scene.push_clip(Rect::new(ex, 30.0, sw - ex, sh - 52.0));
    scene.fill_rect(Rect::new(ex, 30.0, sw - ex, sh - 52.0), Color::rgb(0x1f1f1f));
    let lh = 19.0;
    for (row, i) in (ed.scroll..ed.lines.len()).enumerate() {
        let y = 35.0 + row as f32 * lh;
        if y > sh {
            break;
        }
        if let Some((a, b)) = ed.sel
            && i >= a
            && i <= b
        {
            scene.fill_rect(Rect::new(ex + 60.0, y, 300.0, lh), Color::rgba(0x264f78ff));
        }
        if i == ed.caret_line {
            scene.fill_rect(Rect::new(ex, y, sw - ex, lh), Color::rgba(0xffffff0a));
        }
        let n = text.shape(&format!("{:>4}", i + 1), FontId::MONO, 13.0, Color::rgb(0x6e7681));
        scene.draw_text_line(&n, Point::new(ex + 4.0, y), lh);
        let l = text.shape(&ed.lines[i], FontId::MONO, 13.0, Color::rgb(0xcccccc));
        scene.draw_text_line(&l, Point::new(ex + 60.0, y), lh);
        if i == ed.caret_line && ed.caret {
            scene.fill_rect(Rect::new(ex + 60.0 + 7.0 * 5.0, y, 2.0, lh), Color::rgb(0xaeafad));
        }
    }
    scene.pop_clip();
    if let Some((x, y, n)) = ed.hover {
        scene.push_layer();
        let r = Rect::new(x, y, 330.0, 20.0 + 18.0 * n as f32);
        scene.shadow_rounded(r, 4.0, 8.0, Color::rgba(0x00000066));
        scene.rect(r, RectStyle { fill: Color::rgb(0x252526), border_color: Color::rgb(0x454545), border_width: 1.0, radius: 4.0 });
        for k in 0..n {
            let l = text.shape("fn hover_doc(x: u32) -> u32", FontId::MONO, 13.0, Color::rgb(0xcccccc));
            scene.draw_text_line(&l, Point::new(x + 8.0, y + 10.0 + 18.0 * k as f32), 18.0);
        }
        scene.pop_layer();
    }
    if let Some((x, y)) = ed.menu {
        scene.push_layer();
        let r = Rect::new(x, y, 220.0, 180.0);
        scene.shadow_rounded(r, 5.0, 10.0, Color::rgba(0x00000080));
        scene.fill_rounded(r, 5.0, Color::rgb(0x1f1f1f));
        scene.pop_layer();
    }
    if let Some(n) = ed.toast {
        scene.push_layer();
        for k in 0..n {
            let r = Rect::new(sw - 430.0, sh - 30.0 - 54.0 * (k + 1) as f32, 420.0, 48.0);
            scene.shadow_rounded(r, 4.0, 8.0, Color::rgba(0x00000066));
            scene.rect(r, RectStyle { fill: Color::rgb(0x1f1f1f), border_color: Color::rgb(0x2b2b2b), border_width: 1.0, radius: 4.0 });
            let l = text.shape("No language server for Rust: `rust-analyzer` was not found", FontId::UI, 13.0, Color::rgb(0xcccccc));
            scene.draw_text_line(&l, Point::new(r.x + 30.0, r.y + 14.0), 20.0);
        }
        scene.pop_layer();
    }
}

fn fresh(scene: &Scene, text: &mut TextSystem, w: u32, h: u32) -> Vec<u32> {
    let mut r = SoftwareRenderer::new();
    r.set_threads(1);
    let mut fb = vec![0x1234_5678u32; (w * h) as usize];
    r.render(scene, text, &mut fb, w, h, 0);
    fb
}

fn first_diff(a: &[u32], b: &[u32], w: u32) -> Option<(u32, u32, u32, u32, usize)> {
    let n = a.iter().zip(b).filter(|(x, y)| x != y).count();
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| (i as u32 % w, i as u32 / w, a[i], b[i], n))
}

/// `use_plan`: present exactly like `app.rs::redraw_soft` does: through
/// `crate::app::present_plan`, with full-surface commits for the frames owed after a window
/// change (resize / scale / re-created buffers).
fn run(seed: u64, frames: usize, sentinel: u32, threads: usize, verbose: bool) -> Result<(), String> {
    run_with(seed, frames, sentinel, threads, verbose, false)
}

fn run_with(seed: u64, frames: usize, sentinel: u32, threads: usize, verbose: bool, use_plan: bool) -> Result<(), String> {
    let mut owed = 0u32;
    let mut text = ts();
    let mut rng = Rng(seed | 1);
    let sizes = [(1283u32, 757u32), (1280, 800), (900, 600), (1283, 757), (641, 383)];
    let scales = [1.0f32, 1.25, 1.0, 1.5];
    let mut ed = Ed {
        w: 1283,
        h: 757,
        scale: 1.0,
        scroll: 0,
        caret: true,
        caret_line: 3,
        lines: (0..200).map(|i| format!("let line_{i} = compute({i}) + {};", i * 7)).collect(),
        hover: None,
        toast: None,
        menu: None,
        sel: None,
    };
    let mut r = SoftwareRenderer::new();
    r.set_threads(threads);
    r.parallel_min_pixels = if threads > 1 { 0 } else { u64::MAX };
    let mut sb = Softbuffer { bufs: None, size: (0, 0), sentinel };
    let mut comp = Compositor { tex: Vec::new(), w: 0, h: 0 };
    let mut scene = Scene::new(Size::new(1.0, 1.0), 1.0);
    let mut log: Vec<String> = Vec::new();
    for f in 0..frames {
        // mutate
        let mut ev = String::new();
        for _ in 0..1 + rng.pick(2) {
            match rng.pick(16) {
                0..=3 => {
                    ed.caret = !ed.caret;
                    ev += "blink ";
                }
                4 => {
                    let l = ed.caret_line;
                    ed.lines[l].push('x');
                    ev += "type ";
                }
                5 => {
                    ed.scroll = (ed.scroll + rng.pick(7)).saturating_sub(3).min(150);
                    ev += "scroll ";
                }
                6 => {
                    ed.hover = if ed.hover.is_some() { None } else { Some((300.0 + rng.pick(600) as f32, 40.0 + rng.pick(400) as f32, 1 + rng.pick(6))) };
                    ev += "hover ";
                }
                7 => {
                    ed.toast = match ed.toast { None => Some(1), Some(3) => None, Some(n) => Some(n + 1) };
                    ev += "toast ";
                }
                8 => {
                    ed.menu = if ed.menu.is_some() { None } else { Some((rng.pick(900) as f32, rng.pick(500) as f32)) };
                    ev += "menu ";
                }
                9 => {
                    ed.sel = if ed.sel.is_some() { None } else { let a = rng.pick(30); Some((a, a + rng.pick(8))) };
                    ev += "sel ";
                }
                10 => {
                    if rng.chance(0.3) {
                        let s = sizes[rng.pick(sizes.len())];
                        ed.w = s.0;
                        ed.h = s.1;
                        ev += &format!("resize{}x{} ", s.0, s.1);
                    }
                }
                11 => {
                    if rng.chance(0.2) {
                        ed.scale = scales[rng.pick(scales.len())];
                        ev += &format!("scale{} ", ed.scale);
                    }
                }
                12 => {
                    ed.caret_line = rng.pick(40);
                    ev += "caretmove ";
                }
                _ => ev += "none ",
            }
        }
        // occasionally: compositor-side reallocation (age 0 buffers) — softbuffer
        // only does this on surface re-creation; model it as dropping the pool.
        if rng.chance(0.01) {
            sb.bufs = None;
            ev += "realloc ";
        }
        // occasionally a skipped/occluded frame: no buffer_mut at all
        if rng.chance(0.05) {
            log.push(format!("{f}: {ev} (occluded skip)"));
            continue;
        }
        sb.resize(ed.w, ed.h);
        paint(&ed, &mut scene, &mut text);
        let (w, h) = (ed.w, ed.h);
        let (buf, age) = sb.buffer_mut();
        let damage = r.render(&scene, &mut text, buf, w, h, age).to_vec();
        let st = r.stats().clone();
        if use_plan && (ev.contains("resize") || ev.contains("scale") || ev.contains("realloc")) {
            owed = crate::app::FULL_PRESENT_FRAMES;
        }
        let plan = if use_plan {
            crate::app::present_plan(damage.is_empty(), &mut owed, false)
        } else if damage.is_empty() {
            crate::app::PresentPlan::Skip
        } else {
            crate::app::PresentPlan::Partial
        };
        let presented = plan != crate::app::PresentPlan::Skip;
        let damage = if plan == crate::app::PresentPlan::Full { vec![PixelRect { x: 0, y: 0, w, h }] } else { damage };
        let want = fresh(&scene, &mut text, w, h);
        // The buffer just rendered must match regardless of presentation.
        let back_now = &sb.bufs.as_ref().unwrap().1.mem[..(w * h) as usize];
        if let Some(d) = first_diff(back_now, &want, w) {
            log.push(format!("{f}: {ev} age={age}"));
            return Err(format!("seed {seed} frame {f}: rendered buffer differs at ({},{}) got {:08x} want {:08x} ({} px)\n{}", d.0, d.1, d.2, d.3, d.4, log.join("\n")));
        }
        if presented {
            sb.present();
            let front = sb.front();
            comp.commit(&front.mem, w, h, &damage);
        }
        log.push(format!("{f}: {ev} age={age} full={} dirty={} rep={} presented={presented}", st.full_repaint, st.tiles_dirty, st.tiles_repainted));
        if verbose {
            eprintln!("{}", log.last().unwrap());
        }
        if comp.w == w
            && comp.h == h
            && let Some(d) = first_diff(&comp.tex, &want, w)
        {
            return Err(format!("seed {seed} frame {f}: COMPOSITOR view differs at ({},{}) got {:08x} want {:08x} ({} px)\n{}", d.0, d.1, d.2, d.3, d.4, log.join("\n")));
        }
    }
    Ok(())
}

#[test]
fn wb_softbuffer_model_white_sentinel() {
    let n: u64 = std::env::var("WB_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let frames: usize = std::env::var("WB_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(80);
    let mut fails = Vec::new();
    for seed in 1..=n {
        for (sentinel, threads) in [(0xffff_ffffu32, 1usize), (0x0000_0000, 4)] {
            if let Err(e) = run(seed * 7919 + threads as u64, frames, sentinel, threads, false) {
                fails.push(e);
            }
        }
        if fails.len() > 2 {
            break;
        }
    }
    if !fails.is_empty() {
        let short: Vec<String> = fails.iter().map(|e| e.lines().next().unwrap_or("").to_string()).collect();
        panic!("{} failures:\n{}\n---- first full log:\n{}", fails.len(), short.join("\n"), fails[0]);
    }
}

/// Same model, presenting through `present_plan`: full-surface commits after every window
/// change keep the compositor's retained texture identical to a from-scratch render.
#[test]
fn present_plan_keeps_the_compositor_texture_exact() {
    let n: u64 = std::env::var("WB_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let frames: usize = std::env::var("WB_FRAMES").ok().and_then(|v| v.parse().ok()).unwrap_or(80);
    for seed in 1..=n {
        for (sentinel, threads) in [(0xffff_ffffu32, 1usize), (0x0000_0000, 4)] {
            if let Err(e) = run_with(seed * 104729 + threads as u64, frames, sentinel, threads, false, true) {
                panic!("{e}");
            }
        }
    }
}

/// A Forge panel (square opaque fill, content, corner masks clipped to
/// four 12 x 12 squares): its interior tiles start at the panel's fill (nothing under it is
/// drawn there), and a caret blink inside it dirties one tile.
#[test]
fn forge_panel_interior_starts_at_its_occluder_and_a_blink_dirties_one_tile() {
    let (w, h) = (640u32, 480u32);
    let frame = Color::rgb(0x0f0d0b);
    let panel = Rect::new(60.0, 38.0, 500.0, 400.0);
    let paint = |scene: &mut Scene, caret: bool| {
        scene.clear(Size::new(w as f32, h as f32), 1.0);
        scene.clear_color = frame;
        scene.fill_rect(Rect::new(0.0, 0.0, w as f32, 30.0), Color::rgb(0x201c18));
        scene.fill_rect(panel, Color::rgb(0x141210));
        scene.push_clip(panel);
        for i in 0..12 {
            let y = panel.y + 20.0 + i as f32 * 22.0;
            scene.fill_rect(Rect::new(panel.x + 70.0, y + 6.0, 120.0 + i as f32 * 9.0, 10.0), Color::rgb(0xd9d2c7));
        }
        if caret {
            scene.fill_rect(Rect::new(200.0, 140.0, 2.0, 18.0), Color::rgb(0xc8551f));
        }
        scene.pop_clip();
        let r = 12.0;
        for c in [
            Rect::new(panel.x, panel.y, r, r),
            Rect::new(panel.right() - r, panel.y, r, r),
            Rect::new(panel.x, panel.bottom() - r, r, r),
            Rect::new(panel.right() - r, panel.bottom() - r, r, r),
        ] {
            scene.push_clip(c);
            scene.rect(panel.inset(-6.0), RectStyle { fill: Color::TRANSPARENT, border_color: frame, border_width: 6.0, radius: 18.0 });
            scene.border(panel, 1.0, r, Color::rgb(0x231f1a));
            scene.pop_clip();
        }
    };
    let mut r = SoftwareRenderer::new();
    r.set_threads(1);
    let mut fb = vec![0u32; (w * h) as usize];
    let mut scene = Scene::new(Size::new(w as f32, h as f32), 1.0);
    paint(&mut scene, true);
    r.render(&scene, &mut ts(), &mut fb, w, h, 0);
    // Tile (128..192, 128..192) lies inside the panel: drawing starts after the panel's
    // fill (after the title bar strip), so neither the clear nor the strip is drawn.
    let (first, n) = r.occluder_start(128, 128, 192, 192);
    assert_eq!(first, 2, "{first} of {n}");
    // A corner tile is not covered by the fill: it starts from the clear.
    assert_eq!(r.occluder_start(0, 0, 64, 64).0, 0);
    paint(&mut scene, false);
    r.render(&scene, &mut ts(), &mut fb, w, h, 1);
    assert_eq!(r.stats().tiles_dirty, 1, "{:?}", r.stats());
}

/// A popup's ring shadow never reaches the tiles inside the popup
/// (they start at the popup's interior fill, its occluder), only the ring around it.
#[test]
fn popup_ring_shadow_stays_out_of_the_popup_interior() {
    let (w, h) = (1024u32, 640u32);
    let popup = Rect::new(212.0, 6.0, 600.0, 330.0);
    let (radius, fill) = (14.0, Color::rgb(0x1a1714));
    let paint = |scene: &mut Scene| {
        scene.clear(Size::new(w as f32, h as f32), 1.0);
        scene.fill_rect(Rect::new(0.0, 0.0, w as f32, h as f32), Color::rgb(0x141210));
        for i in 0..24 {
            scene.fill_rect(Rect::new(40.0, 20.0 + i as f32 * 22.0, 300.0 + i as f32 * 11.0, 10.0), Color::rgb(0xd9d2c7));
        }
        scene.push_layer();
        scene.ring_shadow(popup, radius, 18.0, 4.0, 48.0, Color::rgba(0x0000008c));
        scene.rect(popup, RectStyle { fill, border_color: Color::rgb(0x2e2822), border_width: 1.0, radius });
        scene.fill_rect(popup.inset(radius), fill);
        scene.pop_layer();
    };
    let mut r = SoftwareRenderer::new();
    r.set_threads(1);
    let mut fb = vec![0u32; (w * h) as usize];
    let mut scene = Scene::new(Size::new(w as f32, h as f32), 1.0);
    paint(&mut scene);
    r.render(&scene, &mut ts(), &mut fb, w, h, 0);
    // a tile well inside the popup: no shadow item, drawing starts after the interior fill
    assert_eq!(r.shadows_in(256, 64, 320, 128), 0);
    let (first, n) = r.occluder_start(256, 64, 320, 128);
    assert!(first >= n - 2, "the interior starts at the popup's fill: {first} of {n}");
    // the ring below the popup has all four strips' worth of shadow (at least one)
    assert!(r.shadows_in(256, 340, 320, 400) >= 1);
    // the strips never overlap the interior
    let s = popup.translate(Point::new(0.0, 18.0)).inset(4.0);
    for strip in crate::scene::ring_strips(popup, radius, s, 48.0) {
        assert!(strip.intersect(&popup.inset(radius)).is_empty(), "{strip:?}");
    }
}
