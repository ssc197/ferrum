//! CPU software renderer: rasterizes the same [`Scene`] display list as the GPU path
//! into a `u32` framebuffer (premultiplied `0xAARRGGBB`, the layout `softbuffer` and
//! Wayland `XRGB8888`/X11 expect), with tile-based damage tracking.
//!
//! Each frame the scene is flattened (shared [`crate::draw`] code) into items with a
//! pixel bounding box and a content hash. Every 64×64 tile gets a hash of the items
//! touching it, in paint order; tiles whose hash differs from the previous frame are
//! dirty. Only dirty tiles (plus whatever the target buffer is missing, given its age)
//! are re-rasterized: cleared and then every item overlapping them is drawn clipped to
//! the tile region, which produces bit-identical pixels to a from-scratch render.

pub(crate) mod cache;
pub(crate) mod raster;

use crate::draw::{Draw, KIND_LINE, KIND_RECT, KIND_SHADOW, QuadDraw, flatten};
use crate::geometry::Color;
use crate::scene::Scene;
use crate::text::TextSystem;
use cache::{GlyphCache, GlyphData, ImageCache, NO_GLYPH};
use raster::{IRect, Target};
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// Damage tile size in physical pixels.
pub const TILE: u32 = 64;
/// Buffer ages (in frames) for which partial repaint is possible.
const MAX_AGE: usize = 4;

/// A rectangle of physical pixels (used for damage).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Statistics of the last software frame.
#[derive(Clone, Debug, Default)]
pub struct SoftwareStats {
    /// Flattened draw items (quads + glyphs + images).
    pub items: u32,
    pub tiles_total: u32,
    /// Tiles whose content changed since the previous frame.
    pub tiles_dirty: u32,
    /// Tiles actually re-rasterized (dirty ones plus what an older buffer was missing).
    pub tiles_repainted: u32,
    /// Pixels re-rasterized.
    pub pixels_repainted: u64,
    /// The whole frame was repainted (first frame, resize, unknown buffer age).
    pub full_repaint: bool,
    /// Scene flattening, glyph lookup, hashing and tile diff.
    pub prepare: Duration,
    /// Rasterization of the repainted regions.
    pub raster: Duration,
    /// Threads used for rasterization.
    pub threads: u32,
    pub glyphs_cached: u32,
    pub glyph_cache_bytes: u64,
}

#[derive(Clone, Copy)]
enum ItemKind {
    /// Pixel-aligned solid rect: `bbox` is exactly its area.
    Fill(u32),
    Rect {
        q: QuadDraw,
        fill: [f32; 4],
        border: [f32; 4],
    },
    Shadow {
        q: QuadDraw,
        color: [f32; 4],
    },
    Line {
        q: QuadDraw,
        color: [f32; 4],
    },
    Mask {
        glyph: u32,
        x: i32,
        y: i32,
        lut: u32,
    },
    ColorGlyph {
        glyph: u32,
        x: i32,
        y: i32,
        alpha: u32,
    },
    Image {
        image: u32,
        rect: [f32; 4],
        opacity: f32,
    },
}

#[derive(Clone, Copy)]
struct Item {
    bbox: IRect,
    /// Hash of everything that determines the item's pixels (bbox included).
    hash: u64,
    kind: ItemKind,
}

/// FxHash-style word hasher: every step is a bijection of the state for a fixed word,
/// so two item sequences that differ in a single word always hash differently.
#[derive(Default)]
pub(crate) struct Fx(u64);
/// Fast `BuildHasher` for internal maps (glyph keys, colors).
pub(crate) type FxBuild = std::hash::BuildHasherDefault<Fx>;
const K: u64 = 0x517c_c1b7_2722_0a95;
impl Fx {
    #[inline(always)]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(K);
    }
    fn f(&mut self, v: f32) {
        self.add(v.to_bits() as u64);
    }
    fn fs(&mut self, v: &[f32]) {
        for x in v {
            self.f(*x);
        }
    }
    fn color(&mut self, c: Color) {
        self.fs(&[c.r, c.g, c.b, c.a]);
    }
    fn rect(&mut self, r: IRect) {
        self.add(((r.x0 as u32 as u64) << 32) | r.y0 as u32 as u64);
        self.add(((r.x1 as u32 as u64) << 32) | r.y1 as u32 as u64);
    }
}
impl Hasher for Fx {
    fn finish(&self) -> u64 {
        fmix(self.0)
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes.chunks(8) {
            let mut w = [0u8; 8];
            w[..b.len()].copy_from_slice(b);
            self.add(u64::from_le_bytes(w));
        }
    }
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64)
    }
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64)
    }
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64)
    }
    fn write_u64(&mut self, i: u64) {
        self.add(i)
    }
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64)
    }
}

/// Final avalanche so tile combination sees well-mixed item hashes.
#[inline(always)]
fn fmix(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// CPU rasterizer for [`Scene`]s with damage tracking. Never touches a GPU.
///
/// Keep one instance per target (window or offscreen buffer): it remembers the
/// previous frame's tiles to repaint only what changed.
pub struct SoftwareRenderer {
    glyphs: GlyphCache,
    images: ImageCache,
    items: Vec<Item>,
    luts: Vec<[u32; 256]>,
    lut_map: HashMap<[u32; 4], u32, FxBuild>,
    tiles: Vec<u64>,
    prev_tiles: Vec<u64>,
    size: (u32, u32),
    /// Dirty tile sets of previous frames, newest first.
    history: VecDeque<Vec<bool>>,
    damage: Vec<PixelRect>,
    /// Regions re-rasterized by the last `render` (superset of `damage`).
    repainted: Vec<IRect>,
    frame: u64,
    stats: SoftwareStats,
    threads: usize,
    /// Repaints smaller than this stay single-threaded.
    parallel_min_pixels: u64,
    /// Text contrast boost (same meaning as the GPU path's).
    pub text_contrast: f32,
}

impl Default for SoftwareRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareRenderer {
    pub fn new() -> Self {
        let threads = std::env::var("FERRUM_RASTER_THREADS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
                    .min(4)
            })
            .max(1);
        Self {
            glyphs: GlyphCache::default(),
            images: ImageCache::default(),
            items: Vec::new(),
            luts: Vec::new(),
            lut_map: HashMap::default(),
            tiles: Vec::new(),
            prev_tiles: Vec::new(),
            size: (0, 0),
            history: VecDeque::new(),
            damage: Vec::new(),
            repainted: Vec::new(),
            frame: 0,
            stats: SoftwareStats::default(),
            threads,
            parallel_min_pixels: 1 << 20,
            text_contrast: crate::DEFAULT_TEXT_CONTRAST,
        }
    }

    /// Maximum rasterization threads (1 = single-threaded). Defaults to
    /// `min(available_parallelism, 4)` or `FERRUM_RASTER_THREADS`.
    pub fn set_threads(&mut self, n: usize) {
        self.threads = n.max(1);
    }

    pub fn stats(&self) -> &SoftwareStats {
        &self.stats
    }

    /// Damage of the last frame relative to the frame before it.
    pub fn damage(&self) -> &[PixelRect] {
        &self.damage
    }

    /// Pixel regions re-rasterized by the last `render`.
    pub(crate) fn repainted(&self) -> &[IRect] {
        &self.repainted
    }

    /// The index of the first item drawn for the device-pixel region `x0..x1, y0..y1` of
    /// the last frame (after its occluder), and the number of items in that frame.
    #[cfg(test)]
    pub(crate) fn occluder_start(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> (usize, usize) {
        (occluder(&self.items, 0, IRect::new(x0, y0, x1, y1)).0, self.items.len())
    }

    /// How many shadow items of the last frame touch the device-pixel region
    /// `x0..x1, y0..y1` (after clipping).
    #[cfg(test)]
    pub(crate) fn shadows_in(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> usize {
        let reg = IRect::new(x0, y0, x1, y1);
        self.items.iter().filter(|it| matches!(it.kind, ItemKind::Shadow { .. }) && !it.bbox.intersect(&reg).is_empty()).count()
    }

    /// Forget the previous frame: the next `render` repaints everything.
    pub fn invalidate(&mut self) {
        self.prev_tiles.clear();
        self.history.clear();
    }

    /// Render `scene` into `pixels` (`width * height` premultiplied `0xAARRGGBB`, row
    /// stride `width`). `age` is the buffer age: 0 = unknown content (full repaint),
    /// `n` = the buffer holds the frame rendered `n` calls ago (1 = the previous one).
    /// Returns the damage relative to the previous frame (what changed on screen); an
    /// empty slice means the frame is identical and need not be presented.
    pub fn render(
        &mut self,
        scene: &Scene,
        text: &mut TextSystem,
        pixels: &mut [u32],
        width: u32,
        height: u32,
        age: u8,
    ) -> &[PixelRect] {
        let t0 = Instant::now();
        let (w, h) = (width as usize, height as usize);
        assert!(pixels.len() >= w * h, "framebuffer too small");
        self.frame += 1;
        self.prepare(scene, text, width, height);

        // ---- tiles
        let (tw, th) = (
            width.div_ceil(TILE) as usize,
            height.div_ceil(TILE) as usize,
        );
        let ntiles = tw * th;
        let mut seed = Fx(0x243f_6a88_85a3_08d3);
        seed.color(scene.clear_color);
        seed.f(self.text_contrast);
        seed.add(((width as u64) << 32) | height as u64);
        self.tiles.clear();
        self.tiles.resize(ntiles, fmix(seed.0));
        for it in &self.items {
            let h = it.hash;
            let (tx0, ty0) = (
                it.bbox.x0 as usize / TILE as usize,
                it.bbox.y0 as usize / TILE as usize,
            );
            let tx1 = (it.bbox.x1 as usize - 1) / TILE as usize;
            let ty1 = (it.bbox.y1 as usize - 1) / TILE as usize;
            for ty in ty0..=ty1 {
                for t in &mut self.tiles[ty * tw + tx0..=ty * tw + tx1] {
                    *t = (t.rotate_left(5) ^ h).wrapping_mul(K);
                }
            }
        }
        let resized = self.size != (width, height);
        let full_dirty = resized || self.prev_tiles.len() != ntiles;
        let dirty: Vec<bool> = if full_dirty {
            vec![true; ntiles]
        } else {
            self.tiles
                .iter()
                .zip(&self.prev_tiles)
                .map(|(a, b)| a != b)
                .collect()
        };
        if resized {
            self.history.clear();
        }
        let age = age as usize;
        let full_repaint = full_dirty || age == 0 || age - 1 > self.history.len();
        let repaint: Vec<bool> = if full_repaint {
            vec![true; ntiles]
        } else {
            let mut r = dirty.clone();
            for hist in self.history.iter().take(age - 1) {
                for (a, b) in r.iter_mut().zip(hist) {
                    *a |= *b;
                }
            }
            r
        };
        let regions = merge_tiles(&repaint, tw, th, width, height);
        self.damage = merge_tiles(&dirty, tw, th, width, height)
            .into_iter()
            .map(|r| PixelRect {
                x: r.x0 as u32,
                y: r.y0 as u32,
                w: (r.x1 - r.x0) as u32,
                h: (r.y1 - r.y0) as u32,
            })
            .collect();
        let tiles_dirty = dirty.iter().filter(|d| **d).count() as u32;
        let tiles_repainted = repaint.iter().filter(|d| **d).count() as u32;
        self.history.push_front(dirty);
        self.history.truncate(MAX_AGE);
        std::mem::swap(&mut self.tiles, &mut self.prev_tiles);
        self.size = (width, height);
        let t1 = Instant::now();

        // ---- raster
        let pixels_repainted: u64 = regions.iter().map(|r| r.area()).sum();
        let clear = raster::pack(raster::premul(scene.clear_color));
        // Spawning band threads costs ~0.1-0.3 ms; it only pays off for large repaints.
        let threads = if pixels_repainted > self.parallel_min_pixels {
            self.threads.min(h.div_ceil(TILE as usize)).max(1)
        } else {
            1
        };
        let ctx = RasterCtx {
            items: &self.items,
            glyphs: &self.glyphs,
            images: &self.images,
            luts: &self.luts,
            clear,
        };
        let px = &mut pixels[..w * h];
        if threads <= 1 {
            let mut t = Target {
                px,
                stride: w,
                y0: 0,
            };
            ctx.raster(
                &mut t,
                &regions,
                IRect::new(0, 0, width as i32, height as i32),
            );
        } else {
            // Horizontal bands of whole tile rows, balanced by repainted area.
            let bands = split_bands(&regions, th, threads, height);
            std::thread::scope(|s| {
                let mut rest = px;
                let mut y = 0usize;
                for (y0, y1) in bands {
                    let (band, tail) = std::mem::take(&mut rest).split_at_mut((y1 - y0) * w);
                    rest = tail;
                    debug_assert_eq!(y, y0);
                    y = y1;
                    let ctx = &ctx;
                    let regions = &regions;
                    s.spawn(move || {
                        let mut t = Target {
                            px: band,
                            stride: w,
                            y0: y0 as i32,
                        };
                        ctx.raster(
                            &mut t,
                            regions,
                            IRect::new(0, y0 as i32, width as i32, y1 as i32),
                        );
                    });
                }
            });
        }
        let t2 = Instant::now();
        self.repainted = regions;
        self.glyphs.maintain(self.frame);
        self.images.maintain();
        text.end_frame();
        self.stats = SoftwareStats {
            items: self.items.len() as u32,
            tiles_total: ntiles as u32,
            tiles_dirty,
            tiles_repainted,
            pixels_repainted,
            full_repaint,
            prepare: t1 - t0,
            raster: t2 - t1,
            threads: threads as u32,
            glyphs_cached: self.glyphs.len() as u32,
            glyph_cache_bytes: self.glyphs.bytes() as u64,
        };
        log::debug!(
            "software frame {}: {} items, {}/{} tiles dirty, {} repainted ({} px), prepare {:?}, raster {:?} ({} threads)",
            self.frame,
            self.stats.items,
            tiles_dirty,
            ntiles,
            tiles_repainted,
            pixels_repainted,
            self.stats.prepare,
            self.stats.raster,
            threads
        );
        &self.damage
    }

    fn lut(&mut self, color: Color) -> u32 {
        let key = [
            color.r.to_bits(),
            color.g.to_bits(),
            color.b.to_bits(),
            color.a.to_bits(),
        ];
        if let Some(&i) = self.lut_map.get(&key) {
            return i;
        }
        let i = self.luts.len() as u32;
        self.luts.push(raster::mask_lut(color, self.text_contrast));
        self.lut_map.insert(key, i);
        i
    }

    fn prepare(&mut self, scene: &Scene, text: &mut TextSystem, width: u32, height: u32) {
        self.items.clear();
        if self.luts.len() > 256 {
            self.luts.clear();
            self.lut_map.clear();
        }
        let screen = IRect::new(0, 0, width as i32, height as i32);
        let s = scene.scale_factor();
        let frame = self.frame;
        let mut items = std::mem::take(&mut self.items);
        for layer in scene.used_layers() {
            for prim in &layer.prims {
                let _ = flatten::<()>(prim, s, &mut |d| {
                    self.push(d, text, screen, frame, &mut items);
                    Ok(())
                });
            }
        }
        self.items = items;
    }

    fn push(
        &mut self,
        d: Draw<'_>,
        text: &mut TextSystem,
        screen: IRect,
        frame: u64,
        items: &mut Vec<Item>,
    ) {
        match d {
            Draw::Quad(q) => {
                let clip = IRect::clip(q.clip).intersect(&screen);
                let kind = q.params[3];
                let aligned = kind == KIND_RECT
                    && q.params[0] <= 0.0
                    && q.params[1] <= 0.0
                    && q.rect.iter().all(|v| v.fract() == 0.0);
                if aligned {
                    let c = raster::pack(raster::premul(q.color));
                    let bbox = IRect::covered(q.rect).intersect(&clip);
                    if c != 0 && !bbox.is_empty() {
                        let mut h = Fx(1);
                        h.rect(bbox);
                        h.add(c as u64);
                        items.push(Item {
                            bbox,
                            hash: fmix(h.0),
                            kind: ItemKind::Fill(c),
                        });
                    }
                    return;
                }
                let bbox = IRect::covered(q.bounds).intersect(&clip);
                if bbox.is_empty() {
                    return;
                }
                let mut h = Fx(2);
                h.rect(bbox);
                h.fs(&q.bounds);
                h.fs(&q.rect);
                h.fs(&q.params);
                h.color(q.color);
                h.color(q.border_color);
                let hash = fmix(h.0);
                let k = if kind == KIND_SHADOW {
                    ItemKind::Shadow {
                        q,
                        color: raster::premul(q.color),
                    }
                } else if kind == KIND_LINE {
                    ItemKind::Line {
                        q,
                        color: raster::premul(q.color),
                    }
                } else {
                    let fill = raster::premul(q.color);
                    let border = raster::premul(q.border_color);
                    if fill[3] <= 0.0 && (q.params[1] <= 0.0 || border[3] <= 0.0) {
                        return;
                    }
                    ItemKind::Rect { q, fill, border }
                };
                items.push(Item {
                    bbox,
                    hash,
                    kind: k,
                });
            }
            Draw::Glyph(g) => {
                let idx = self.glyphs.lookup(text, g.key, frame);
                if idx == NO_GLYPH {
                    return;
                }
                let Some(gl) = self.glyphs.get(idx) else {
                    return;
                };
                let (x, y) = (g.x + gl.left, g.y - gl.top);
                let bbox = IRect::new(x, y, x + gl.w as i32, y + gl.h as i32)
                    .intersect(&IRect::clip(g.clip))
                    .intersect(&screen);
                if bbox.is_empty() {
                    return;
                }
                let is_color = matches!(gl.data, GlyphData::Color(_));
                let mut h = Fx(3);
                h.rect(bbox);
                g.key.hash(&mut h);
                h.add(((x as u32 as u64) << 32) | y as u32 as u64);
                h.color(g.color);
                let hash = fmix(h.0);
                let kind = if is_color {
                    let alpha = (g.color.a.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
                    if alpha == 0 {
                        return;
                    }
                    ItemKind::ColorGlyph {
                        glyph: idx,
                        x,
                        y,
                        alpha,
                    }
                } else {
                    if g.color.a <= 0.0 {
                        return;
                    }
                    ItemKind::Mask {
                        glyph: idx,
                        x,
                        y,
                        lut: self.lut(g.color),
                    }
                };
                items.push(Item { bbox, hash, kind });
            }
            Draw::Image(im) => {
                let bbox = IRect::covered(im.rect)
                    .intersect(&IRect::clip(im.clip))
                    .intersect(&screen);
                if bbox.is_empty() {
                    return;
                }
                let idx = self.images.lookup(im.image);
                let mut h = Fx(4);
                h.rect(bbox);
                h.add(im.image.id());
                h.fs(&im.rect);
                h.f(im.opacity);
                items.push(Item {
                    bbox,
                    hash: fmix(h.0),
                    kind: ItemKind::Image {
                        image: idx,
                        rect: im.rect,
                        opacity: im.opacity,
                    },
                });
            }
        }
    }
}

/// Occlusion: rasterising `reg` starts after the last opaque fill that covers it whole
/// (the editor background or a floating panel's fill, usually), skipping the clear and
/// everything under it. Returns that start index and the base colour.
fn occluder(items: &[Item], clear: u32, reg: IRect) -> (usize, u32) {
    let mut first = 0;
    let mut base = clear;
    for (i, it) in items.iter().enumerate() {
        if let ItemKind::Fill(c) = it.kind
            && c >> 24 == 255
            && it.bbox.intersect(&reg) == reg
        {
            first = i + 1;
            base = c;
        }
    }
    (first, base)
}

struct RasterCtx<'a> {
    items: &'a [Item],
    glyphs: &'a GlyphCache,
    images: &'a ImageCache,
    luts: &'a [[u32; 256]],
    clear: u32,
}

impl RasterCtx<'_> {
    /// Repaint every region (restricted to `band`) of the target.
    fn raster(&self, t: &mut Target, regions: &[IRect], band: IRect) {
        for r in regions {
            let reg = r.intersect(&band);
            if reg.is_empty() {
                continue;
            }
            let (first, base) = occluder(self.items, self.clear, reg);
            raster::fill(t, reg, base);
            for it in &self.items[first..] {
                let a = it.bbox.intersect(&reg);
                if a.is_empty() {
                    continue;
                }
                self.draw(t, a, it);
            }
        }
    }

    fn draw(&self, t: &mut Target, a: IRect, it: &Item) {
        match &it.kind {
            ItemKind::Fill(c) => raster::fill(t, a, *c),
            ItemKind::Rect { q, fill, border } => raster::rect(t, a, q, *fill, *border),
            ItemKind::Shadow { q, color } => raster::shadow(t, a, q, *color),
            ItemKind::Line { q, color } => raster::line(t, a, q, *color),
            ItemKind::Mask { glyph, x, y, lut } => {
                if let Some(g) = self.glyphs.get(*glyph)
                    && let GlyphData::Mask(d) = &g.data
                {
                    raster::mask(t, a, (*x, *y), g.w, d, &self.luts[*lut as usize]);
                }
            }
            ItemKind::ColorGlyph { glyph, x, y, alpha } => {
                if let Some(g) = self.glyphs.get(*glyph)
                    && let GlyphData::Color(d) = &g.data
                {
                    raster::color_glyph(t, a, (*x, *y), g.w, d, *alpha);
                }
            }
            ItemKind::Image {
                image,
                rect,
                opacity,
            } => {
                if let Some(im) = self.images.get(*image) {
                    raster::image(t, a, *rect, &im.data, im.w, im.h, *opacity, im.exact);
                }
            }
        }
    }
}

/// Merge a tile bitmap into rectangles (row runs, then vertically identical runs).
fn merge_tiles(set: &[bool], tw: usize, th: usize, width: u32, height: u32) -> Vec<IRect> {
    let mut out = Vec::new();
    // Open rects: (tx0, tx1, ty0) extending down to the current row.
    let mut open: Vec<(usize, usize, usize)> = Vec::new();
    let mut next: Vec<(usize, usize, usize)> = Vec::new();
    let to_px = |tx0: usize, tx1: usize, ty0: usize, ty1: usize| {
        IRect::new(
            (tx0 as u32 * TILE) as i32,
            (ty0 as u32 * TILE) as i32,
            ((tx1 as u32 * TILE).min(width)) as i32,
            ((ty1 as u32 * TILE).min(height)) as i32,
        )
    };
    for ty in 0..th {
        next.clear();
        let row = &set[ty * tw..(ty + 1) * tw];
        let mut tx = 0;
        while tx < tw {
            if !row[tx] {
                tx += 1;
                continue;
            }
            let start = tx;
            while tx < tw && row[tx] {
                tx += 1;
            }
            match open.iter().position(|o| o.0 == start && o.1 == tx) {
                Some(i) => next.push(open.swap_remove(i)),
                None => next.push((start, tx, ty)),
            }
        }
        for o in open.drain(..) {
            out.push(to_px(o.0, o.1, o.2, ty));
        }
        std::mem::swap(&mut open, &mut next);
    }
    for o in open {
        out.push(to_px(o.0, o.1, o.2, th));
    }
    out
}

/// Split the frame into `n` bands of whole tile rows with similar repaint area.
fn split_bands(regions: &[IRect], th: usize, n: usize, height: u32) -> Vec<(usize, usize)> {
    let mut row_area = vec![0u64; th];
    for r in regions {
        for (ty, a) in row_area.iter_mut().enumerate() {
            let band = IRect::new(
                r.x0,
                (ty as u32 * TILE) as i32,
                r.x1,
                ((ty as u32 + 1) * TILE).min(height) as i32,
            );
            *a += r.intersect(&band).area();
        }
    }
    let total: u64 = row_area.iter().sum();
    let mut bands = Vec::with_capacity(n);
    let mut acc = 0u64;
    let mut start = 0usize;
    for (ty, a) in row_area.iter().enumerate() {
        acc += a;
        let k = bands.len() as u64 + 1;
        if bands.len() + 1 < n && acc * n as u64 >= total * k && ty + 1 < th {
            let y1 = ((ty + 1) as u32 * TILE) as usize;
            bands.push((start, y1));
            start = y1;
        }
    }
    bands.push((start, height as usize));
    bands.retain(|b| b.1 > b.0);
    bands
}

/// Convert rows `[x0, x1)` of `region` from premultiplied ARGB to straight-alpha RGBA
/// bytes (PNG order) in `out` (both `width` pixels wide).
pub(crate) fn to_rgba_region(px: &[u32], out: &mut [u8], width: usize, region: IRect) {
    for y in region.y0 as usize..region.y1 as usize {
        let (x0, x1) = (region.x0 as usize, region.x1 as usize);
        let src = &px[y * width + x0..y * width + x1];
        let dst = &mut out[(y * width + x0) * 4..(y * width + x1) * 4];
        for (&p, d) in src.iter().zip(dst.as_chunks_mut::<4>().0) {
            let a = p >> 24;
            let mut c = [(p >> 16) & 0xff, (p >> 8) & 0xff, p & 0xff];
            if a != 255 && a != 0 {
                for v in &mut c {
                    *v = ((*v * 255 + a / 2) / a).min(255);
                }
            }
            d.copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, a as u8]);
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod wb_tests;
