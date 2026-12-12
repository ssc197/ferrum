//! Pixel loops of the software rasterizer.
//!
//! Framebuffer pixels are premultiplied `0xAARRGGBB` (`u32`), blended in sRGB space with
//! source-over, exactly like the GPU path's non-sRGB render target. Every routine is a
//! direct port of the matching function in `shader.wgsl` (pixel centers at `+0.5`,
//! top-left fill rule, half-open clip rects), restricted to a region so that rendering
//! a rect of the frame produces bit-identical pixels to rendering the whole frame.

use crate::draw::QuadDraw;
use crate::geometry::Color;

/// Integer pixel rect, half-open `[x0, x1) × [y0, y1)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct IRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl IRect {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn intersect(&self, o: &IRect) -> IRect {
        IRect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    pub fn area(&self) -> u64 {
        if self.is_empty() {
            0
        } else {
            (self.x1 - self.x0) as u64 * (self.y1 - self.y0) as u64
        }
    }

    /// Pixels whose centers lie inside the float rect `[x, y, w, h]` (GPU fill rule).
    pub fn covered(b: [f32; 4]) -> IRect {
        let c = |v: f32| (v - 0.5).ceil().clamp(-1.0e9, 1.0e9) as i32;
        IRect {
            x0: c(b[0]),
            y0: c(b[1]),
            x1: c(b[0] + b[2]),
            y1: c(b[1] + b[3]),
        }
    }

    /// Pixels passing the shader's clip test (`p >= clip.xy && p < clip.zw`).
    pub fn clip(c: [f32; 4]) -> IRect {
        Self::covered([c[0], c[1], c[2] - c[0], c[3] - c[1]])
    }
}

/// Rows `[y0, y0 + rows)` of a framebuffer with `stride` pixels per row.
pub(crate) struct Target<'a> {
    pub px: &'a mut [u32],
    pub stride: usize,
    pub y0: i32,
}

impl Target<'_> {
    #[inline(always)]
    pub fn row(&mut self, y: i32, x0: i32, x1: i32) -> &mut [u32] {
        let start = (y - self.y0) as usize * self.stride;
        &mut self.px[start + x0 as usize..start + x1 as usize]
    }
}

/// Every byte of `p` times `a / 255`, rounded (exact for all inputs).
#[inline(always)]
pub(crate) fn mul_div255(p: u32, a: u32) -> u32 {
    let mut rb = (p & 0x00ff_00ff) * a + 0x0080_0080;
    rb = ((rb + ((rb >> 8) & 0x00ff_00ff)) >> 8) & 0x00ff_00ff;
    let mut ag = ((p >> 8) & 0x00ff_00ff) * a + 0x0080_0080;
    ag = (ag + ((ag >> 8) & 0x00ff_00ff)) & 0xff00_ff00;
    rb | ag
}

/// Premultiplied source-over.
#[inline(always)]
pub(crate) fn over(dst: u32, src: u32) -> u32 {
    src + mul_div255(dst, 255 - (src >> 24))
}

/// Straight sRGB color -> premultiplied floats `[r, g, b, a]` in 0..1.
pub(crate) fn premul(c: Color) -> [f32; 4] {
    [c.r * c.a, c.g * c.a, c.b * c.a, c.a]
}

/// Premultiplied floats -> packed ARGB (rounded; keeps `rgb <= a`).
#[inline(always)]
pub(crate) fn pack(c: [f32; 4]) -> u32 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let a = q(c[3]);
    (a << 24) | (q(c[0]).min(a) << 16) | (q(c[1]).min(a) << 8) | q(c[2]).min(a)
}

#[inline(always)]
fn scale4(c: [f32; 4], k: f32) -> [f32; 4] {
    [c[0] * k, c[1] * k, c[2] * k, c[3] * k]
}

/// Fill a span with a packed premultiplied color.
#[inline]
pub(crate) fn fill_span(row: &mut [u32], src: u32) {
    match src >> 24 {
        255 => row.fill(src),
        0 if src == 0 => {}
        _ => {
            for d in row {
                *d = over(*d, src);
            }
        }
    }
}

#[inline(always)]
fn blend(d: &mut u32, c: [f32; 4]) {
    let s = pack(c);
    if s != 0 {
        *d = over(*d, s);
    }
}

/// Solid fill of an integer rect (already intersected with clip and region).
pub(crate) fn fill(t: &mut Target, reg: IRect, src: u32) {
    for y in reg.y0..reg.y1 {
        fill_span(t.row(y, reg.x0, reg.x1), src);
    }
}

// ---------------------------------------------------------------- rects

#[inline(always)]
fn sd_round_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - hx + r;
    let qy = py.abs() - hy + r;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Half-width of `{ sd_round_box <= k }` (k <= 0) on the row at `|y| = dy`.
fn level_extent(hx: f32, hy: f32, r: f32, k: f32, dy: f32) -> Option<f32> {
    let (ex, ey, er) = (hx + k, hy + k, (r + k).max(0.0));
    if ex <= 0.0 || ey <= 0.0 || dy > ey {
        return None;
    }
    let cy = ey - er;
    if dy <= cy {
        return Some(ex);
    }
    let t = dy - cy;
    Some(ex - er + (er * er - t * t).max(0.0).sqrt())
}

/// `fs_quad` kind 0: filled / bordered / rounded rect.
pub(crate) fn rect(t: &mut Target, reg: IRect, q: &QuadDraw, fill: [f32; 4], border: [f32; 4]) {
    let (hx, hy) = (q.rect[2] * 0.5, q.rect[3] * 0.5);
    let (cx, cy) = (q.rect[0] + hx, q.rect[1] + hy);
    let r = q.params[0].min(hx.min(hy));
    let bw = q.params[1];
    let (ihx, ihy) = (hx - bw, hy - bw);
    let has_inner = bw > 0.0 && ihx > 0.0 && ihy > 0.0;
    let ri = (r - bw).max(0.0);
    let fill_px = pack(fill);
    let border_px = pack(border);
    const EPS: f32 = 1.0e-3;
    let eval = |px: f32, py: f32| -> [f32; 4] {
        let d = sd_round_box(px, py, hx, hy, r);
        let outer = (0.5 - d).clamp(0.0, 1.0);
        let mut c = fill;
        if bw > 0.0 {
            let mut tt = 1.0;
            if has_inner {
                let di = sd_round_box(px, py, ihx, ihy, ri);
                tt = (0.5 + di).clamp(0.0, 1.0);
            }
            c = [
                fill[0] + (border[0] - fill[0]) * tt,
                fill[1] + (border[1] - fill[1]) * tt,
                fill[2] + (border[2] - fill[2]) * tt,
                fill[3] + (border[3] - fill[3]) * tt,
            ];
        }
        scale4(c, outer)
    };
    for y in reg.y0..reg.y1 {
        let py = y as f32 + 0.5 - cy;
        let dy = py.abs();
        // Span of pixels with full coverage and a single color.
        let solid = if bw <= 0.0 {
            level_extent(hx, hy, r, -0.5, dy).map(|e| (e, fill_px))
        } else if !has_inner || dy - ihy >= 0.5 {
            level_extent(hx, hy, r, -0.5, dy).map(|e| (e, border_px))
        } else {
            match (
                level_extent(hx, hy, r, -0.5, dy),
                level_extent(ihx, ihy, ri, -0.5, dy),
            ) {
                (Some(a), Some(b)) => Some((a.min(b), fill_px)),
                _ => None,
            }
        };
        let (sx0, sx1, scol) = match solid {
            Some((e, c)) if e > EPS => {
                let a = ((cx - e + EPS) - 0.5).ceil() as i32;
                let b = ((cx + e - EPS) - 0.5).floor() as i32 + 1;
                (
                    a.clamp(reg.x0, reg.x1),
                    b.clamp(reg.x0, reg.x1).max(a.clamp(reg.x0, reg.x1)),
                    c,
                )
            }
            _ => (reg.x1, reg.x1, 0),
        };
        let row = t.row(y, reg.x0, reg.x1);
        let base = reg.x0;
        for x in reg.x0..sx0 {
            blend(&mut row[(x - base) as usize], eval(x as f32 + 0.5 - cx, py));
        }
        if sx1 > sx0 {
            fill_span(&mut row[(sx0 - base) as usize..(sx1 - base) as usize], scol);
        }
        for x in sx1.max(sx0)..reg.x1 {
            blend(&mut row[(x - base) as usize], eval(x as f32 + 0.5 - cx, py));
        }
    }
}

// ---------------------------------------------------------------- shadows

#[inline(always)]
fn erf(x: f32) -> f32 {
    // Same polynomial as the shader's `erf2` (sign(0) cases give 0 either way).
    let s = x.signum();
    let a = x.abs();
    let mut r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    r *= r;
    s - s / (r * r)
}

#[inline(always)]
fn gaussian(x: f32, sigma: f32) -> f32 {
    (-(x * x) / (2.0 * sigma * sigma)).exp() / (2.506_628_3 * sigma)
}

/// `fs_quad` kind 1: Evan Wallace's analytic blurred rounded rect (4 vertical samples).
pub(crate) fn shadow(t: &mut Target, reg: IRect, q: &QuadDraw, color: [f32; 4]) {
    let sigma = q.params[2].max(0.5);
    let (hx, hy) = (q.rect[2] * 0.5, q.rect[3] * 0.5);
    let (cx, cy) = (q.rect[0] + hx, q.rect[1] + hy);
    let r = q.params[0].min(hx.min(hy));
    let k = std::f32::consts::FRAC_1_SQRT_2 / sigma;
    // Shaded color per 8-bit coverage (shadow alpha is smooth, 8 bits are plenty).
    let mut lut = [0u32; 256];
    for (i, e) in lut.iter_mut().enumerate() {
        *e = pack(scale4(color, i as f32 / 255.0));
    }
    let a8 = |a: f32| (a.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
    // Column factor for rows where every sample lies in the straight band (curved = hx):
    // there the shader's sum factors into column(x) * row(y).
    let n = (reg.x1 - reg.x0).max(0) as usize;
    let mut straight_x = Vec::with_capacity(n);
    for x in reg.x0..reg.x1 {
        let px = x as f32 + 0.5 - cx;
        straight_x.push(0.5 * (erf((px + hx) * k) - erf((px - hx) * k)));
    }
    for y in reg.y0..reg.y1 {
        let py = y as f32 + 0.5 - cy;
        let low = py - hy;
        let high = py + hy;
        let start = (-3.0 * sigma).clamp(low, high);
        let end = (3.0 * sigma).clamp(low, high);
        let step = (end - start) / 4.0;
        let mut ys = start + step * 0.5;
        let mut w = [0.0f32; 4];
        let mut curved = [0.0f32; 4];
        let mut straight = true;
        for i in 0..4 {
            let yy = py - ys;
            let delta = (hy - r - yy.abs()).min(0.0);
            if delta < 0.0 {
                straight = false;
            }
            curved[i] = hx - r + (r * r - delta * delta).max(0.0).sqrt();
            w[i] = gaussian(ys, sigma) * step;
            ys += step;
        }
        let row = t.row(y, reg.x0, reg.x1);
        if straight {
            let wsum = w[0] + w[1] + w[2] + w[3];
            for (d, sx) in row.iter_mut().zip(&straight_x) {
                let s = lut[a8(sx * wsum)];
                if s != 0 {
                    *d = over(*d, s);
                }
            }
        } else {
            for (i, d) in row.iter_mut().enumerate() {
                let px = (reg.x0 + i as i32) as f32 + 0.5 - cx;
                let mut v = 0.0;
                for j in 0..4 {
                    let c = curved[j];
                    v += 0.5 * (erf((px + c) * k) - erf((px - c) * k)) * w[j];
                }
                let s = lut[a8(v)];
                if s != 0 {
                    *d = over(*d, s);
                }
            }
        }
    }
}

// ---------------------------------------------------------------- lines

/// `fs_quad` kind 2: diagonal segment with butt caps.
pub(crate) fn line(t: &mut Target, reg: IRect, q: &QuadDraw, color: [f32; 4]) {
    let (ax, ay, bx, by) = (q.rect[0], q.rect[1], q.rect[2], q.rect[3]);
    let th = q.params[2];
    let l = ((bx - ax) * (bx - ax) + (by - ay) * (by - ay))
        .sqrt()
        .max(0.0001);
    let (dx, dy) = ((bx - ax) / l, (by - ay) / l);
    let (mx, my) = ((ax + bx) * 0.5, (ay + by) * 0.5);
    for y in reg.y0..reg.y1 {
        let row = t.row(y, reg.x0, reg.x1);
        let py = y as f32 + 0.5 - my;
        for (i, d) in row.iter_mut().enumerate() {
            let px = (reg.x0 + i as i32) as f32 + 0.5 - mx;
            let qx = (dx * px + dy * py).abs() - l * 0.5;
            let qy = (-dy * px + dx * py).abs() - th * 0.5;
            let ox = qx.max(0.0);
            let oy = qy.max(0.0);
            let sd = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0);
            let a = (0.5 - sd).clamp(0.0, 1.0);
            if a > 0.0 {
                blend(d, scale4(color, a));
            }
        }
    }
}

// ---------------------------------------------------------------- glyphs & images

/// Coverage-mask glyph blended through a per-color lookup table (`lut[m]` = packed
/// premultiplied color at mask value `m`, contrast boost included).
pub(crate) fn mask(
    t: &mut Target,
    reg: IRect,
    origin: (i32, i32),
    w: u32,
    data: &[u8],
    lut: &[u32; 256],
) {
    let w = w as usize;
    let n = (reg.x1 - reg.x0) as usize;
    for y in reg.y0..reg.y1 {
        let off = (y - origin.1) as usize * w + (reg.x0 - origin.0) as usize;
        let m = &data[off..off + n];
        let row = t.row(y, reg.x0, reg.x1);
        for (d, &m) in row.iter_mut().zip(m) {
            if m != 0 {
                let s = lut[m as usize];
                *d = if s >> 24 == 255 { s } else { over(*d, s) };
            }
        }
    }
}

/// Build the mask lookup table for one text color (`fs_glyph` kind 0).
pub(crate) fn mask_lut(color: Color, contrast: f32) -> [u32; 256] {
    let pc = premul(color);
    let lum = 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let k = contrast * lum;
    let mut lut = [0u32; 256];
    for (m, e) in lut.iter_mut().enumerate() {
        let mf = m as f32 / 255.0;
        let a = mf * (k + 1.0) / (mf * k + 1.0);
        *e = pack(scale4(pc, a));
    }
    lut
}

/// Premultiplied color glyph (emoji), faded by the text alpha (`alpha` 0..=255).
pub(crate) fn color_glyph(
    t: &mut Target,
    reg: IRect,
    origin: (i32, i32),
    w: u32,
    data: &[u32],
    alpha: u32,
) {
    let w = w as usize;
    let n = (reg.x1 - reg.x0) as usize;
    for y in reg.y0..reg.y1 {
        let off = (y - origin.1) as usize * w + (reg.x0 - origin.0) as usize;
        let src = &data[off..off + n];
        let row = t.row(y, reg.x0, reg.x1);
        for (d, &s) in row.iter_mut().zip(src) {
            let s = if alpha == 255 {
                s
            } else {
                mul_div255(s, alpha)
            };
            if s != 0 {
                *d = over(*d, s);
            }
        }
    }
}

/// Bilinear-filtered premultiplied image stretched to `rect` (`fs_glyph` kind 2).
#[allow(clippy::too_many_arguments)]
pub(crate) fn image(
    t: &mut Target,
    reg: IRect,
    rect: [f32; 4],
    data: &[u32],
    iw: u32,
    ih: u32,
    opacity: f32,
    exact: bool,
) {
    let (iw, ih) = (iw as usize, ih as usize);
    // A pixel-exact image at its own size on whole pixels (the minimap's bands): a copy,
    // no filtering.
    if exact
        && opacity >= 1.0
        && (rect[2] - iw as f32).abs() < 1e-3
        && (rect[3] - ih as f32).abs() < 1e-3
        && rect[0].fract() == 0.0
        && rect[1].fract() == 0.0
    {
        let (ox, oy) = (rect[0] as i32, rect[1] as i32);
        for y in reg.y0..reg.y1 {
            let sy = (y - oy) as usize;
            if sy >= ih {
                continue;
            }
            let row = t.row(y, reg.x0, reg.x1);
            let src = &data[sy * iw..(sy + 1) * iw];
            for (i, d) in row.iter_mut().enumerate() {
                let sx = (reg.x0 + i as i32 - ox) as usize;
                let Some(&s) = src.get(sx) else { continue };
                if s >> 24 == 255 {
                    *d = s;
                } else if s != 0 {
                    *d = over(*d, s);
                }
            }
        }
        return;
    }
    let ch = |p: u32, s: u32| ((p >> s) & 0xff) as f32;
    let sample = |sx: f32, sy: f32| -> [f32; 4] {
        let sx = sx.clamp(0.0, (iw - 1) as f32);
        let sy = sy.clamp(0.0, (ih - 1) as f32);
        let (x0, y0) = (sx.floor() as usize, sy.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(iw - 1), (y0 + 1).min(ih - 1));
        let (fx, fy) = (sx - x0 as f32, sy - y0 as f32);
        let p = [
            data[y0 * iw + x0],
            data[y0 * iw + x1],
            data[y1 * iw + x0],
            data[y1 * iw + x1],
        ];
        let wts = [
            (1.0 - fx) * (1.0 - fy),
            fx * (1.0 - fy),
            (1.0 - fx) * fy,
            fx * fy,
        ];
        let mut out = [0.0f32; 4];
        for (shift, o) in [(16u32, 0usize), (8, 1), (0, 2), (24, 3)] {
            out[o] = (ch(p[0], shift) * wts[0]
                + ch(p[1], shift) * wts[1]
                + ch(p[2], shift) * wts[2]
                + ch(p[3], shift) * wts[3])
                / 255.0;
        }
        out
    };
    for y in reg.y0..reg.y1 {
        let cyf = (y as f32 + 0.5 - rect[1]) / rect[3];
        let sy = cyf * (ih as f32 - 1.0);
        let row = t.row(y, reg.x0, reg.x1);
        for (i, d) in row.iter_mut().enumerate() {
            let cxf = ((reg.x0 + i as i32) as f32 + 0.5 - rect[0]) / rect[2];
            let sx = cxf * (iw as f32 - 1.0);
            blend(d, scale4(sample(sx, sy), opacity));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_div255_exact() {
        for p in [0u32, 1, 127, 128, 200, 254, 255] {
            for a in 0..=255u32 {
                let want = ((p * a) as f32 / 255.0).round() as u32;
                let got = mul_div255(p * 0x0101_0101, a);
                for s in [0, 8, 16, 24] {
                    assert_eq!((got >> s) & 0xff, want, "p={p} a={a}");
                }
            }
        }
    }

    #[test]
    fn over_identity() {
        assert_eq!(over(0xff12_3456, 0), 0xff12_3456);
        assert_eq!(over(0xff12_3456, 0xff00_0000), 0xff00_0000);
    }

    #[test]
    fn color_glyph_fades_with_text_alpha() {
        // 2x1 premultiplied glyph: opaque red, half-transparent green.
        let data = [0xffff_0000u32, 0x8000_8000];
        let mut px = vec![0xff00_00ffu32; 2];
        let mut t = Target {
            px: &mut px,
            stride: 2,
            y0: 0,
        };
        color_glyph(&mut t, IRect::new(0, 0, 2, 1), (0, 0), 2, &data, 255);
        assert_eq!(px[0], 0xffff_0000);
        // green 0x80 over blue: blue * (1 - 0x80/255) = 0x7f.
        assert_eq!(px[1], 0xff00_807f);
        let mut px = vec![0xff00_0000u32; 1];
        let mut t = Target {
            px: &mut px,
            stride: 1,
            y0: 0,
        };
        color_glyph(&mut t, IRect::new(0, 0, 1, 1), (0, 0), 2, &data, 128);
        assert_eq!(px[0], 0xff80_0000);
    }

    #[test]
    fn covered_rule() {
        // [10, 20) exactly.
        assert_eq!(
            IRect::covered([10.0, 0.0, 10.0, 1.0]),
            IRect::new(10, 0, 20, 1)
        );
        // Center of pixel 10 is 10.5: a rect starting at 10.5 still covers it.
        assert_eq!(IRect::covered([10.5, 0.0, 1.0, 1.0]).x0, 10);
        assert_eq!(IRect::covered([10.6, 0.0, 1.0, 1.0]).x0, 11);
    }
}
