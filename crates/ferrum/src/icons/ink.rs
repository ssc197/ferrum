//! The redrawn icons (icon redraw): shapes after the VS Code codicons of the same name, each
//! simplified to what stays clear at 16 px. Drawn on a 16 x 16 cell grid mapped into the
//! icon's box; every edge is snapped to the device pixel grid and the stroke is a whole
//! number of device pixels (1 at 1x, 2 at 1.5x and 2x), so a 1 px line is crisp at 1x and
//! still clean at 1.5x and 2x. A cell coordinate names the cell: `hl(1, 11, 3)` is the
//! horizontal bar over cells 1 to 10 of row 3. Only `Scene` primitives: no font, no image.

use ferrum_gfx::{Color, Point, Rect, Scene};

/// Pixel-snapped drawing on the 16-cell grid of a box.
pub struct Ink<'a> {
    pub scene: &'a mut Scene,
    c: Color,
    /// Device pixels per logical pixel.
    k: f32,
    /// The stroke in logical px: a whole number of device pixels.
    w: f32,
    ox: f32,
    oy: f32,
    /// A cell in logical px (the box over its cells, 16 unless `with_grid` says otherwise).
    u: f32,
}

impl<'a> Ink<'a> {
    /// The square box of side `min(r.w, r.h)` centred in `r`.
    pub fn new(scene: &'a mut Scene, r: Rect, c: Color) -> Self {
        Self::with_grid(scene, r, c, 16.0, 1.0)
    }

    /// The same box divided into `cells` a side, with a stroke of about `stroke` logical px
    /// (rounded to whole device pixels).
    pub fn with_grid(scene: &'a mut Scene, r: Rect, c: Color, cells: f32, stroke: f32) -> Self {
        let s = r.w.min(r.h);
        let k = scene.scale_factor().max(0.5);
        let snap = |v: f32| (v * k).round() / k;
        let wdev = (k * stroke).round().max(1.0);
        Ink { c, k, w: wdev / k, ox: snap(r.x + (r.w - s) * 0.5), oy: snap(r.y + (r.h - s) * 0.5), u: s / cells, scene }
    }

    /// Paint `f` with everything outside the cells `x0..x1` by `y0..y1` cut off.
    pub fn clipped(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, f: impl FnOnce(&mut Self)) {
        let r = Rect::new(self.ex(x0), self.ey(y0), self.ex(x1) - self.ex(x0), self.ey(y1) - self.ey(y0));
        self.scene.push_clip(r);
        f(self);
        self.scene.pop_clip();
    }

    /// A box edge at grid `g`, on a device pixel boundary.
    fn e(&self, g: f32, o: f32) -> f32 {
        ((o + g * self.u) * self.k).round() / self.k
    }

    fn ex(&self, g: f32) -> f32 {
        self.e(g, self.ox)
    }

    fn ey(&self, g: f32) -> f32 {
        self.e(g, self.oy)
    }

    /// The centre of a stroke through grid `g`: a stroke of whole device pixels whose edges
    /// land on pixel boundaries.
    fn cen(&self, g: f32, o: f32) -> f32 {
        let wdev = self.w * self.k;
        let v = (o + g * self.u) * self.k;
        ((v - wdev * 0.5).round() + wdev * 0.5) / self.k
    }

    fn cx(&self, g: f32) -> f32 {
        self.cen(g, self.ox)
    }

    fn cy(&self, g: f32) -> f32 {
        self.cen(g, self.oy)
    }

    /// The point at grid (x, y) for a diagonal or round stroke.
    pub fn at(&self, x: f32, y: f32) -> Point {
        Point::new(self.ox + x * self.u, self.oy + y * self.u)
    }

    /// Horizontal bar over cells `x0..x1` of row `row`.
    pub fn hl(&mut self, x0: f32, x1: f32, row: f32) {
        let y = self.cy(row + 0.5);
        let (a, b) = (self.ex(x0), self.ex(x1));
        self.scene.line(Point::new(a, y), Point::new(b, y), self.w, self.c);
    }

    /// Vertical bar over cells `y0..y1` of column `col`.
    pub fn vl(&mut self, col: f32, y0: f32, y1: f32) {
        let x = self.cx(col + 0.5);
        let (a, b) = (self.ey(y0), self.ey(y1));
        self.scene.line(Point::new(x, a), Point::new(x, b), self.w, self.c);
    }

    /// The outline of the cells `x0..x1` by `y0..y1` (inside that box), square or rounded.
    pub fn rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let r = Rect::new(self.ex(x0), self.ey(y0), self.ex(x1) - self.ex(x0), self.ey(y1) - self.ey(y0));
        self.scene.border(r, self.w, radius * self.u, self.c);
    }

    /// The solid cells `x0..x1` by `y0..y1`.
    pub fn fill(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let r = Rect::new(self.ex(x0), self.ey(y0), self.ex(x1) - self.ex(x0), self.ey(y1) - self.ey(y0));
        if radius > 0.0 {
            self.scene.fill_rounded(r, radius * self.u, self.c);
        } else {
            self.scene.fill_rect(r, self.c);
        }
    }

    /// A stroke between two grid points (centres, in cells).
    pub fn ln(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        let (a, b) = (self.at(x0, y0), self.at(x1, y1));
        self.scene.line(a, b, self.w, self.c);
    }

    /// A thicker stroke (`mul` strokes wide).
    pub fn ln_w(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, mul: f32) {
        let (a, b) = (self.at(x0, y0), self.at(x1, y1));
        self.scene.line(a, b, self.w * mul, self.c);
    }

    /// A solid shape given by its half width (in cells) at every row: scanlines of one device
    /// pixel between grid rows `y0` and `y1`; `x_at(y)` is `(left, right)` in cells.
    pub fn scan(&mut self, y0: f32, y1: f32, x_at: impl Fn(f32) -> Option<(f32, f32)>) {
        let (top, bot) = (self.oy + y0 * self.u, self.oy + y1 * self.u);
        let row = 1.0 / self.k;
        let mut y = (top * self.k).round() / self.k;
        let end = (bot * self.k).round() / self.k;
        while y < end - 0.001 {
            let gy = (y + row * 0.5 - self.oy) / self.u;
            if let Some((l, r)) = x_at(gy) {
                let (xa, xb) = (self.ox + l * self.u, self.ox + r * self.u);
                let (xa, xb) = ((xa * self.k).round() / self.k, (xb * self.k).round() / self.k);
                if xb > xa {
                    self.scene.fill_rect(Rect::new(xa, y, xb - xa, row), self.c);
                }
            }
            y += row;
        }
    }
}

/// Codicon `copy`: two sheets, the back one up and to the left, only its uncovered edges
/// drawn. The box is the standard 16 px one (callers give the 16 px box).
pub fn copy(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.rect(5.0, 5.0, 15.0, 15.0, 0.0);
    k.hl(1.0, 11.0, 1.0);
    k.vl(1.0, 2.0, 10.0);
    k.vl(10.0, 2.0, 5.0);
    k.hl(1.0, 5.0, 10.0);
}

/// Codicon `collapse-all`: the front box with its minus, the back box's edges behind it.
pub fn collapse_all(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.rect(1.0, 5.0, 11.0, 15.0, 0.0);
    k.hl(3.0, 9.0, 10.0);
    k.hl(5.0, 15.0, 1.0);
    k.vl(5.0, 2.0, 5.0);
    k.vl(14.0, 2.0, 10.0);
    k.hl(11.0, 14.0, 10.0);
}

/// Codicons `replace` (one row: a match, an arrow, the replacement) and `replace-all` (the
/// same row twice, stacked): they differ by the second row.
pub fn replace(scene: &mut Scene, r: Rect, c: Color, all: bool) {
    let mut k = Ink::new(scene, r, c);
    let rows: &[f32] = if all { &[1.0, 9.0] } else { &[4.0] };
    for &y in rows {
        let h = if all { 6.0 } else { 8.0 };
        let mid = y + h * 0.5;
        k.rect(1.0, y, 6.0, y + h, 0.0);
        // the arrow
        k.hl(7.0, 11.0, mid - 0.5);
        k.ln(9.0, mid - 2.0, 11.5, mid);
        k.ln(9.0, mid + 2.0, 11.5, mid);
        // the replacement: solid
        k.fill(12.0, y + 1.0, 15.0, y + h - 1.0, 0.0);
    }
}

/// Codicon `sync` (`rot`: turns of 1/12, the spinning variant): two arrows chasing each
/// other round a circle.
pub fn sync(scene: &mut Scene, r: Rect, c: Color, rot: f32) {
    let mut k = Ink::new(scene, r, c);
    let (cx, cy, rad) = (8.0f32, 8.0f32, 5.0f32);
    for half in [0.0f32, std::f32::consts::PI] {
        let a0 = rot + half + 0.18 * std::f32::consts::PI;
        let a1 = rot + half + 0.88 * std::f32::consts::PI;
        let n = 9;
        for i in 0..n {
            let t0 = a0 + (a1 - a0) * i as f32 / n as f32;
            let t1 = a0 + (a1 - a0) * (i + 1) as f32 / n as f32;
            k.ln(cx + rad * t0.cos(), cy + rad * t0.sin(), cx + rad * t1.cos(), cy + rad * t1.sin());
        }
        // the head at the end: two arms back along the circle's tangent, opened ±40 degrees
        let tip = (cx + rad * a1.cos(), cy + rad * a1.sin());
        let (tx, ty) = (-a1.sin(), a1.cos());
        for s in [-1.0f32, 1.0] {
            let (ca, sa) = ((0.7f32).cos(), s * (0.7f32).sin());
            let (bx, by) = (-(tx * ca - ty * sa), -(tx * sa + ty * ca));
            k.ln(tip.0, tip.1, tip.0 + bx * 3.4, tip.1 + by * 3.4);
        }
    }
}

/// Codicon `clear-all`: three lines, shorter downwards, and a cross.
pub fn clear_all(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.hl(1.0, 12.0, 2.0);
    k.hl(1.0, 8.0, 6.0);
    k.hl(1.0, 5.0, 10.0);
    k.ln(9.5, 8.5, 14.5, 13.5);
    k.ln(14.5, 8.5, 9.5, 13.5);
}

/// Codicon `discard`: an arrow that turns back.
pub fn discard(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.ln(2.5, 6.5, 6.5, 2.5);
    k.ln(2.5, 6.5, 6.5, 10.5);
    k.hl(3.0, 11.0, 6.0);
    k.ln(11.0, 6.5, 13.5, 9.0);
    k.vl(13.0, 9.0, 11.0);
    k.ln(13.5, 11.0, 11.5, 13.0);
    k.hl(6.0, 12.0, 12.0);
}

/// Codicon `remote`: two chevrons pointing at each other, offset.
pub fn remote(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.ln(2.5, 2.5, 6.5, 6.0);
    k.ln(6.5, 6.0, 2.5, 9.5);
    k.ln(13.5, 6.5, 9.5, 10.0);
    k.ln(9.5, 10.0, 13.5, 13.5);
}

/// A person (head, shoulders) with a plus: Live Share.
pub fn live_share(scene: &mut Scene, r: Rect, c: Color) {
    live_share_with(Ink::new(scene, r, c));
}

/// `live_share` on a prepared 16-cell grid.
pub fn live_share_with(mut k: Ink) {
    k.rect(3.0, 1.0, 9.0, 7.0, 3.0);
    // the shoulders: a rounded body cut off by the box
    k.scene.push_clip(Rect::new(k.ox, k.oy, 16.0 * k.u, 16.0 * k.u));
    k.rect(1.0, 9.0, 11.0, 20.0, 5.0);
    k.scene.pop_clip();
    k.hl(11.0, 16.0, 4.0);
    k.vl(13.0, 2.0, 7.0);
}

/// Codicon `trash`: lid with its handle, the can with two ribs.
pub fn trash(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.hl(1.0, 15.0, 3.0);
    k.hl(6.0, 10.0, 1.0);
    k.vl(6.0, 2.0, 3.0);
    k.vl(9.0, 2.0, 3.0);
    k.vl(3.0, 4.0, 14.0);
    k.vl(12.0, 4.0, 14.0);
    k.hl(3.0, 13.0, 14.0);
    k.vl(6.0, 6.0, 12.0);
    k.vl(9.0, 6.0, 12.0);
}

/// A solid four-pointed star of radius `rad` cells at (`cx`, `cy`): an astroid, concave sides.
fn star(k: &mut Ink, cx: f32, cy: f32, rad: f32) {
    k.scan(cy - rad, cy + rad, |y| {
        let dy = ((y - cy).abs() / rad).min(1.0);
        let hw = rad * (1.0 - dy.powf(0.6)).max(0.0).powf(1.0 / 0.6);
        (hw > 0.05).then_some((cx - hw, cx + hw))
    });
}

/// Customize: a wrench (an open jaw at the upper right, a solid handle) and a small spark.
pub fn customize(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    // the jaw: a ring open towards the upper right
    let (cx, cy, rad) = (10.0f32, 6.0f32, 3.6f32);
    let (a0, a1) = (0.35 * std::f32::consts::PI, 1.85 * std::f32::consts::PI);
    let n = 12;
    for i in 0..n {
        let t0 = a0 + (a1 - a0) * i as f32 / n as f32;
        let t1 = a0 + (a1 - a0) * (i + 1) as f32 / n as f32;
        k.ln(cx + rad * t0.cos(), cy + rad * t0.sin(), cx + rad * t1.cos(), cy + rad * t1.sin());
    }
    k.ln_w(8.2, 8.0, 2.5, 13.5, 2.0);
    star(&mut k, 12.5, 12.5, 2.8);
}

/// The agents' spark: a four-pointed star, solid.
pub fn agent_spark(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    star(&mut k, 8.0, 8.0, 7.6);
}

/// Codicons `layout-sidebar-left` / `-right` / `layout-panel` and their `-off` forms: the
/// window frame; the region is solid when shown and only its divider when hidden.
pub fn layout(scene: &mut Scene, r: Rect, c: Color, part: LayoutPart, on: bool) {
    let mut k = Ink::new(scene, r, c);
    k.rect(1.0, 2.0, 15.0, 14.0, 0.0);
    let (x0, y0, x1, y1) = match part {
        LayoutPart::Left => (1.0, 2.0, 6.0, 14.0),
        LayoutPart::Right => (10.0, 2.0, 15.0, 14.0),
        LayoutPart::Panel => (1.0, 9.0, 15.0, 14.0),
    };
    if on {
        k.fill(x0, y0, x1, y1, 0.0);
    } else {
        match part {
            LayoutPart::Left => k.vl(x1 - 1.0, y0 + 1.0, y1 - 1.0),
            LayoutPart::Right => k.vl(x0, y0 + 1.0, y1 - 1.0),
            LayoutPart::Panel => k.hl(x0 + 1.0, x1 - 1.0, y0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayoutPart {
    Left,
    Right,
    Panel,
}

/// The queue's "Send Now": an arrow up to a bar (it goes ahead of the queue), not the
/// composer's plain up arrow in its round button.
pub fn send_now(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.hl(3.0, 13.0, 1.0);
    k.vl(8.0, 4.0, 15.0);
    k.ln(4.0, 8.5, 8.5, 4.0);
    k.ln(13.0, 8.5, 8.5, 4.0);
}

/// A play triangle (a solid one: Customize rows' Test).
pub fn play(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.scan(1.5, 14.5, |y| {
        let t = 1.0 - ((y - 8.0).abs() / 6.5).min(1.0);
        Some((4.0, 4.0 + 10.0 * t)).filter(|(a, b)| b - a > 0.3)
    });
}

/// Three solid dots (a row's "More Actions...").
pub fn dots(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    for x in [1.0, 6.5, 12.0] {
        k.fill(x, 6.5, x + 3.0, 9.5, 1.5);
    }
}

/// Codicon `new-file`: a page with its folded corner and a plus.
pub fn new_file(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.hl(2.0, 7.0, 1.0);
    k.ln(7.0, 1.5, 10.0, 4.5);
    k.vl(9.0, 5.0, 8.0);
    k.vl(2.0, 2.0, 15.0);
    k.hl(2.0, 9.0, 14.0);
    k.hl(10.0, 15.0, 10.0);
    k.vl(12.0, 8.0, 13.0);
}

/// Codicon `new-folder`: a folder with its tab and a plus.
pub fn new_folder(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    k.hl(1.0, 5.0, 2.0);
    k.hl(5.0, 10.0, 4.0);
    k.ln(5.0, 2.5, 6.0, 4.0);
    k.vl(1.0, 3.0, 14.0);
    k.hl(1.0, 9.0, 14.0);
    k.vl(10.0, 5.0, 8.0);
    k.hl(10.0, 15.0, 10.0);
    k.vl(12.0, 8.0, 13.0);
}

/// Codicon `refresh`: a circle open at the upper right that ends in an arrow head.
pub fn refresh(scene: &mut Scene, r: Rect, c: Color) {
    let mut k = Ink::new(scene, r, c);
    let (cx, cy, rad) = (8.0f32, 8.5f32, 5.2f32);
    let (a0, a1) = (-0.30 * std::f32::consts::PI, 1.60 * std::f32::consts::PI);
    let n = 14;
    // counter-clockwise from the upper right round to the right
    for i in 0..n {
        let t0 = a0 + (a1 - a0) * i as f32 / n as f32;
        let t1 = a0 + (a1 - a0) * (i + 1) as f32 / n as f32;
        k.ln(cx + rad * t0.cos(), cy + rad * t0.sin(), cx + rad * t1.cos(), cy + rad * t1.sin());
    }
    // the head at the start (upper right), pointing along the circle, clockwise
    let tip = (cx + rad * a0.cos(), cy + rad * a0.sin());
    k.ln(tip.0, tip.1, tip.0 + 4.0, tip.1 - 0.4);
    k.ln(tip.0, tip.1, tip.0 + 0.4, tip.1 + 4.0 - 0.8);
}
