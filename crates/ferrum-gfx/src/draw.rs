//! Backend-neutral flattening of [`Scene`] primitives into physical-pixel draw items.
//!
//! Both the GPU renderer and the software rasterizer consume exactly these items, so
//! pixel snapping, line handling, shadow extents, glyph culling and glyph subpixel
//! binning are identical between backends.

use crate::geometry::{Color, Rect};
use crate::scene::{Image, Prim, QuadKind, TextPrim};
use cosmic_text::CacheKey;
use std::sync::Arc;

/// Quad kinds (matches `params.w` in the shader).
pub(crate) const KIND_RECT: f32 = 0.0;
pub(crate) const KIND_SHADOW: f32 = 1.0;
pub(crate) const KIND_LINE: f32 = 2.0;

/// One SDF quad, exactly as uploaded to the GPU (physical px).
#[derive(Clone, Copy, Debug)]
pub(crate) struct QuadDraw {
    /// Rasterized area `[x, y, w, h]`.
    pub bounds: [f32; 4],
    /// Shape rect `[x, y, w, h]`, or segment `[x0, y0, x1, y1]` for diagonal lines.
    pub rect: [f32; 4],
    /// `[x0, y0, x1, y1]`.
    pub clip: [f32; 4],
    pub color: Color,
    pub border_color: Color,
    /// radius, border width, blur sigma | line width, kind.
    pub params: [f32; 4],
}

/// One glyph: the rasterization key plus the integer pen position the key was binned to.
/// The glyph image is placed at `(x + placement.left, y - placement.top)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GlyphDraw {
    pub key: CacheKey,
    pub x: i32,
    pub y: i32,
    pub clip: [f32; 4],
    pub color: Color,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageDraw<'a> {
    pub image: &'a Arc<Image>,
    /// Snapped destination `[x, y, w, h]`.
    pub rect: [f32; 4],
    pub clip: [f32; 4],
    pub opacity: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Draw<'a> {
    Quad(QuadDraw),
    Glyph(GlyphDraw),
    Image(ImageDraw<'a>),
}

/// Physical clip rect `[x0, y0, x1, y1]` for a logical clip.
pub(crate) fn clip_px(c: &Rect, s: f32) -> [f32; 4] {
    if *c == Rect::INFINITE {
        [-1.0e9, -1.0e9, 1.0e9, 1.0e9]
    } else {
        [
            (c.x * s).round(),
            (c.y * s).round(),
            (c.right() * s).round(),
            (c.bottom() * s).round(),
        ]
    }
}

/// Snap a logical rect to physical pixel edges (keeps sub-pixel rects unsnapped).
pub(crate) fn snap_rect(r: &Rect, s: f32) -> [f32; 4] {
    let (x0, y0, x1, y1) = (r.x * s, r.y * s, r.right() * s, r.bottom() * s);
    let (sx0, sx1) = if x1 - x0 >= 1.0 {
        (x0.round(), x1.round().max(x0.round() + 1.0))
    } else {
        (x0, x1)
    };
    let (sy0, sy1) = if y1 - y0 >= 1.0 {
        (y0.round(), y1.round().max(y0.round() + 1.0))
    } else {
        (y0, y1)
    };
    [sx0, sy0, sx1 - sx0, sy1 - sy0]
}

/// Emit the draw items of one primitive in painter's order. Stops at the first error.
pub(crate) fn flatten<'a, E>(
    prim: &'a Prim,
    s: f32,
    f: &mut impl FnMut(Draw<'a>) -> Result<(), E>,
) -> Result<(), E> {
    match prim {
        Prim::Quad(q) => {
            let clip = clip_px(&q.clip, s);
            let d = match q.kind {
                QuadKind::Rect => {
                    let r = snap_rect(&q.rect, s);
                    let bw = if q.style.border_width > 0.0 {
                        (q.style.border_width * s).round().max(1.0)
                    } else {
                        0.0
                    };
                    QuadDraw {
                        bounds: [r[0] - 1.0, r[1] - 1.0, r[2] + 2.0, r[3] + 2.0],
                        rect: r,
                        clip,
                        color: q.style.fill,
                        border_color: q.style.border_color,
                        params: [q.style.radius * s, bw, 0.0, KIND_RECT],
                    }
                }
                QuadKind::Shadow { blur } => {
                    let sigma = (blur * s * 0.5).max(0.0);
                    let r = [q.rect.x * s, q.rect.y * s, q.rect.w * s, q.rect.h * s];
                    let m = sigma * 3.0 + 1.0;
                    QuadDraw {
                        bounds: [r[0] - m, r[1] - m, r[2] + 2.0 * m, r[3] + 2.0 * m],
                        rect: r,
                        clip,
                        color: q.style.fill,
                        border_color: Color::TRANSPARENT,
                        params: [q.style.radius * s, 0.0, sigma, KIND_SHADOW],
                    }
                }
                QuadKind::Line { p0, p1, width } => {
                    if p0.y == p1.y || p0.x == p1.x {
                        // Axis-aligned: draw as a pixel-snapped rect for crispness.
                        let rect = if p0.y == p1.y {
                            Rect::new(
                                p0.x.min(p1.x),
                                p0.y - width * 0.5,
                                (p1.x - p0.x).abs(),
                                width,
                            )
                        } else {
                            Rect::new(
                                p0.x - width * 0.5,
                                p0.y.min(p1.y),
                                width,
                                (p1.y - p0.y).abs(),
                            )
                        };
                        let mut r = snap_rect(&rect, s);
                        r[2] = r[2].max(1.0);
                        r[3] = r[3].max(1.0);
                        QuadDraw {
                            bounds: r,
                            rect: r,
                            clip,
                            color: q.style.fill,
                            border_color: Color::TRANSPARENT,
                            params: [0.0, 0.0, 0.0, KIND_RECT],
                        }
                    } else {
                        QuadDraw {
                            bounds: [q.rect.x * s, q.rect.y * s, q.rect.w * s, q.rect.h * s],
                            rect: [p0.x * s, p0.y * s, p1.x * s, p1.y * s],
                            clip,
                            color: q.style.fill,
                            border_color: Color::TRANSPARENT,
                            params: [0.0, 0.0, (width * s).max(1.0), KIND_LINE],
                        }
                    }
                }
            };
            f(Draw::Quad(d))
        }
        Prim::Text(t) => flatten_text(t, s, clip_px(&t.clip, s), f),
        Prim::Image(im) => f(Draw::Image(ImageDraw {
            image: &im.image,
            rect: snap_rect(&im.rect, s),
            clip: clip_px(&im.clip, s),
            opacity: im.opacity,
        })),
    }
}

fn flatten_text<'a, E>(
    t: &'a TextPrim,
    s: f32,
    clip: [f32; 4],
    f: &mut impl FnMut(Draw<'a>) -> Result<(), E>,
) -> Result<(), E> {
    let line = &t.line;
    let base_y = (t.origin.y * s).round();
    let ox = t.origin.x * s;
    let fs = line.font_size * s;
    for g in &line.glyphs {
        let x = ox + g.x * s;
        if x > clip[2] || x + (g.w * s).max(fs) < clip[0] {
            continue;
        }
        let y = base_y + (g.y * s).round();
        let (key, xi, yi) = CacheKey::new(g.font_id, g.glyph_id, fs, (x, y), g.weight, g.flags);
        let color = t.color.unwrap_or(line.styles[g.style as usize].color);
        f(Draw::Glyph(GlyphDraw {
            key,
            x: xi,
            y: yi,
            clip,
            color,
        }))?;
    }
    for d in &line.decorations {
        let color = t.color.unwrap_or(d.color);
        let th = (d.thickness * s).round().max(1.0);
        let y = base_y + (d.y * s).round();
        let x0 = (ox + d.x * s).round();
        let x1 = (ox + (d.x + d.w) * s).round();
        let r = [x0, y, (x1 - x0).max(1.0), th];
        f(Draw::Quad(QuadDraw {
            bounds: r,
            rect: r,
            clip,
            color,
            border_color: Color::TRANSPARENT,
            params: [0.0, 0.0, 0.0, KIND_RECT],
        }))?;
    }
    Ok(())
}
