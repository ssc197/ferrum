//! Display list rebuilt every frame. Buffers are kept across frames (cleared, not freed).
//!
//! Ordering: layers are drawn in creation order (`push_layer` creates a layer above
//! everything created so far), and within a layer primitives draw in painter's order.
//! Consecutive primitives of the same kind are batched into one draw call, so paint
//! backgrounds first, then text, then carets/overlays for the fewest draw calls.

use crate::geometry::{Color, Point, Rect, Size};
use crate::text::ShapedLine;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// An RGBA8 image (sRGB, straight alpha) that can be drawn with [`Scene::image`].
/// Uploaded to the GPU on first use and cached by id.
#[derive(Debug)]
pub struct Image {
    id: u64,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    /// Drawn at its own pixel size on whole pixels, the software renderer copies it
    /// without filtering ([`Image::from_rgba_exact`]).
    exact: bool,
}

impl Image {
    /// Like [`Image::from_rgba`], for an image meant to be drawn 1:1 on whole physical
    /// pixels (the minimap's bands): the software renderer copies it unfiltered then.
    pub fn from_rgba_exact(width: u32, height: u32, rgba: Vec<u8>) -> Option<Arc<Image>> {
        let img = Self::from_rgba(width, height, rgba)?;
        let mut img = Arc::try_unwrap(img).ok()?;
        img.exact = true;
        Some(Arc::new(img))
    }
    pub(crate) fn exact(&self) -> bool {
        self.exact
    }
    /// `rgba.len()` must equal `width * height * 4`; returns None otherwise.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Arc<Image>> {
        if width == 0 || height == 0 || rgba.len() != (width as usize) * (height as usize) * 4 {
            return None;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Some(Arc::new(Image {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            rgba,
            exact: false,
        }))
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub(crate) fn id(&self) -> u64 {
        self.id
    }
    pub(crate) fn rgba(&self) -> &[u8] {
        &self.rgba
    }
}

/// One painted item ([`Scene::inspect`]).
#[derive(Clone, Debug)]
pub enum Painted {
    Text { layer: usize, text: String, origin: Point, size: f32, width: f32, color: Option<Color>, clip: Rect },
    Rect { layer: usize, rect: Rect, style: RectStyle, clip: Rect },
    /// An image drawn with [`Scene::image`]: its own size in pixels, the rect it fills, its
    /// opacity.
    Image { layer: usize, rect: Rect, width: u32, height: u32, opacity: f32, clip: Rect },
    Shadow { layer: usize, rect: Rect, blur: f32, clip: Rect },
    Line { layer: usize, p0: Point, p1: Point, width: f32, color: Color, clip: Rect },
}

/// Full rect styling for [`Scene::rect`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RectStyle {
    pub fill: Color,
    pub border_color: Color,
    pub border_width: f32,
    pub radius: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum QuadKind {
    Rect,
    Shadow { blur: f32 },
    Line { p0: Point, p1: Point, width: f32 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Quad {
    pub rect: Rect,
    pub style: RectStyle,
    pub kind: QuadKind,
    pub clip: Rect,
}

#[derive(Clone, Debug)]
pub(crate) struct TextPrim {
    pub line: Arc<ShapedLine>,
    /// Left end of the baseline.
    pub origin: Point,
    pub color: Option<Color>,
    pub clip: Rect,
}

#[derive(Clone, Debug)]
pub(crate) struct ImagePrim {
    pub image: Arc<Image>,
    pub rect: Rect,
    pub clip: Rect,
    pub opacity: f32,
}

#[derive(Clone, Debug)]
pub(crate) enum Prim {
    Quad(Quad),
    Text(TextPrim),
    Image(ImagePrim),
}

#[derive(Default, Debug)]
pub(crate) struct Layer {
    pub prims: Vec<Prim>,
}

/// The per-frame display list.
#[derive(Debug)]
pub struct Scene {
    pub(crate) layers: Vec<Layer>,
    used_layers: usize,
    /// (layer index, clip stack depth at push time).
    layer_stack: Vec<(usize, usize)>,
    clip_stack: Vec<Rect>,
    size: Size,
    scale: f32,
    /// Background the frame is cleared to.
    pub clear_color: Color,
}

impl Scene {
    /// A scene for a viewport of `size` logical pixels at `scale` physical px per logical px.
    pub fn new(size: Size, scale: f32) -> Self {
        let mut s = Self {
            layers: Vec::new(),
            used_layers: 0,
            layer_stack: Vec::new(),
            clip_stack: Vec::new(),
            size,
            scale,
            clear_color: Color::BLACK,
        };
        s.clear(size, scale);
        s
    }

    /// Reset for a new frame, keeping allocations.
    pub fn clear(&mut self, size: Size, scale: f32) {
        for l in &mut self.layers[..self.used_layers] {
            l.prims.clear();
        }
        if self.layers.is_empty() {
            self.layers.push(Layer::default());
        }
        self.used_layers = 1;
        self.layer_stack.clear();
        self.layer_stack.push((0, 0));
        self.clip_stack.clear();
        self.size = size;
        self.scale = scale.max(0.01);
    }

    /// Logical viewport size.
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn scale_factor(&self) -> f32 {
        self.scale
    }
    pub fn bounds(&self) -> Rect {
        Rect::from_origin_size(Point::ZERO, self.size)
    }

    pub(crate) fn used_layers(&self) -> &[Layer] {
        &self.layers[..self.used_layers]
    }

    /// Number of primitives recorded (for diagnostics).
    pub fn len(&self) -> usize {
        self.used_layers().iter().map(|l| l.prims.len()).sum()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the scene draws, for audits and tests (script `dump-painted`): every text line,
    /// every filled or outlined rect and every image, in paint order, with its layer index.
    pub fn inspect(&self) -> Vec<Painted> {
        let mut out = Vec::new();
        for (li, l) in self.used_layers().iter().enumerate() {
            for p in &l.prims {
                match p {
                    Prim::Text(t) => out.push(Painted::Text {
                        layer: li,
                        text: t.line.text.to_string(),
                        origin: t.origin,
                        size: t.line.font_size,
                        width: t.line.width(),
                        color: t.color.or_else(|| t.line.styles.first().map(|s| s.color)),
                        clip: t.clip,
                    }),
                    Prim::Quad(q) if q.kind == QuadKind::Rect => out.push(Painted::Rect { layer: li, rect: q.rect, style: q.style, clip: q.clip }),
                    Prim::Quad(q) => {
                        match q.kind {
                            QuadKind::Shadow { blur } => out.push(Painted::Shadow { layer: li, rect: q.rect, blur, clip: q.clip }),
                            QuadKind::Line { p0, p1, width } => out.push(Painted::Line { layer: li, p0, p1, width, color: q.style.fill, clip: q.clip }),
                            _ => {}
                        }
                    }
                    Prim::Image(im) => out.push(Painted::Image {
                        layer: li,
                        rect: im.rect,
                        width: im.image.width(),
                        height: im.image.height(),
                        opacity: im.opacity,
                        clip: im.clip,
                    }),
                }
            }
        }
        out
    }

    // ----- clip & layers -----

    /// Current clip rect (intersection of the stack), or the infinite rect.
    pub fn current_clip(&self) -> Rect {
        self.clip_stack.last().copied().unwrap_or(Rect::INFINITE)
    }

    /// Push a clip, intersected with the current one.
    pub fn push_clip(&mut self, rect: Rect) {
        let c = self.current_clip().intersect(&rect);
        self.clip_stack.push(c);
    }

    /// Pop the last `push_clip`. Never pops past the current layer's base.
    pub fn pop_clip(&mut self) {
        let floor = match self.layer_stack.last() {
            Some(&(idx, depth)) if idx != 0 || self.layer_stack.len() > 1 => depth + 1,
            _ => 0,
        };
        if self.clip_stack.len() > floor {
            self.clip_stack.pop();
        }
    }

    /// Start a new layer drawn above everything painted so far (and above every
    /// earlier layer). Use for popups, menus, hovers. The clip stack is reset for the
    /// layer (popups are not clipped by the panel that opened them); it is restored
    /// on `pop_layer`.
    pub fn push_layer(&mut self) {
        if self.used_layers == self.layers.len() {
            self.layers.push(Layer::default());
        }
        let idx = self.used_layers;
        self.used_layers += 1;
        self.layer_stack.push((idx, self.clip_stack.len()));
        self.clip_stack.push(Rect::INFINITE);
    }

    pub fn pop_layer(&mut self) {
        if self.layer_stack.len() > 1
            && let Some((_, depth)) = self.layer_stack.pop()
        {
            // Drop clips pushed inside the layer plus the layer's base clip.
            self.clip_stack.truncate(depth);
        }
    }

    fn push(&mut self, p: Prim) {
        let idx = self.layer_stack.last().map(|l| l.0).unwrap_or(0);
        self.layers[idx].prims.push(p);
    }

    fn quad(&mut self, rect: Rect, style: RectStyle, kind: QuadKind, cull: Rect) {
        let clip = self.current_clip();
        if clip.is_empty() || !cull.intersects(&clip) {
            return;
        }
        self.push(Prim::Quad(Quad {
            rect,
            style,
            kind,
            clip,
        }));
    }

    // ----- shapes -----

    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        if color.a <= 0.0 || rect.is_empty() {
            return;
        }
        self.quad(
            rect,
            RectStyle {
                fill: color,
                ..Default::default()
            },
            QuadKind::Rect,
            rect,
        );
    }

    pub fn fill_rounded(&mut self, rect: Rect, radius: f32, color: Color) {
        if color.a <= 0.0 || rect.is_empty() {
            return;
        }
        self.quad(
            rect,
            RectStyle {
                fill: color,
                radius,
                ..Default::default()
            },
            QuadKind::Rect,
            rect,
        );
    }

    /// Outline drawn *inside* `rect`.
    pub fn stroke_rect(&mut self, rect: Rect, width: f32, color: Color) {
        self.border(rect, width, 0.0, color);
    }

    /// Rounded outline drawn inside `rect`.
    pub fn border(&mut self, rect: Rect, width: f32, radius: f32, color: Color) {
        if color.a <= 0.0 || rect.is_empty() || width <= 0.0 {
            return;
        }
        let style = RectStyle {
            fill: Color::TRANSPARENT,
            border_color: color,
            border_width: width,
            radius,
        };
        self.quad(rect, style, QuadKind::Rect, rect);
    }

    /// Fill + border + radius in one primitive.
    pub fn rect(&mut self, rect: Rect, style: RectStyle) {
        if rect.is_empty()
            || (style.fill.a <= 0.0 && (style.border_color.a <= 0.0 || style.border_width <= 0.0))
        {
            return;
        }
        self.quad(rect, style, QuadKind::Rect, rect);
    }

    /// Straight line segment with butt caps.
    pub fn line(&mut self, p0: Point, p1: Point, width: f32, color: Color) {
        if color.a <= 0.0 || width <= 0.0 {
            return;
        }
        let hw = width * 0.5 + 1.0;
        let bb = Rect::from_points(p0, p1).inset(-hw);
        self.quad(
            bb,
            RectStyle {
                fill: color,
                ..Default::default()
            },
            QuadKind::Line { p0, p1, width },
            bb,
        );
    }

    /// Soft drop shadow of a (square-cornered) rect. Draw it before the rect itself.
    pub fn shadow(&mut self, rect: Rect, blur: f32, color: Color) {
        self.shadow_rounded(rect, 0.0, blur, color);
    }

    /// The drop shadow of a popup: a radius-0 shadow (the rasteriser
    /// draws it row-separably) of `popup` moved down `dy` and inset `inset` (standing in for
    /// the rounded corners), drawn four times, each clipped to one strip of the ring around
    /// `popup.inset(radius)`. No shadow pixel is computed under the popup's opaque interior,
    /// and tiles inside it do not contain the shadow at all.
    pub fn ring_shadow(&mut self, popup: Rect, radius: f32, dy: f32, inset: f32, blur: f32, color: Color) {
        if color.a <= 0.0 || popup.is_empty() {
            return;
        }
        let s = popup.translate(Point::new(0.0, dy)).inset(inset);
        for strip in ring_strips(popup, radius, s, blur) {
            if strip.is_empty() {
                continue;
            }
            self.push_clip(strip);
            self.shadow(s, blur, color);
            self.pop_clip();
        }
    }

    /// Soft drop shadow of a rounded rect (offset the rect yourself for a directional shadow).
    pub fn shadow_rounded(&mut self, rect: Rect, radius: f32, blur: f32, color: Color) {
        if color.a <= 0.0 || rect.is_empty() {
            return;
        }
        let blur = blur.max(0.0);
        let bb = rect.inset(-blur * 1.5 - 1.0);
        self.quad(
            rect,
            RectStyle {
                fill: color,
                radius,
                ..Default::default()
            },
            QuadKind::Shadow { blur },
            bb,
        );
    }

    // ----- text & images -----

    /// Draw a shaped line with its run colors. `origin` is the left end of the baseline.
    pub fn draw_text(&mut self, line: &Arc<ShapedLine>, origin: Point) {
        self.text_prim(line, origin, None);
    }

    /// Draw a shaped line overriding every run's color.
    pub fn draw_text_color(&mut self, line: &Arc<ShapedLine>, origin: Point, color: Color) {
        self.text_prim(line, origin, Some(color));
    }

    /// Draw a shaped line vertically centered in a line box starting at `top_left`.
    pub fn draw_text_line(&mut self, line: &Arc<ShapedLine>, top_left: Point, line_height: f32) {
        let origin = Point::new(top_left.x, top_left.y + line.baseline_in(line_height));
        self.text_prim(line, origin, None);
    }

    fn text_prim(&mut self, line: &Arc<ShapedLine>, origin: Point, color: Option<Color>) {
        if line.glyphs.is_empty() && line.decorations.is_empty() {
            return;
        }
        let clip = self.current_clip();
        let bb = Rect::new(
            origin.x - 2.0,
            origin.y - line.ascent() * 1.5,
            line.width() + 4.0,
            (line.ascent() + line.descent()) * 2.0,
        );
        if clip.is_empty() || !bb.intersects(&clip) {
            return;
        }
        self.push(Prim::Text(TextPrim {
            line: line.clone(),
            origin,
            color,
            clip,
        }));
    }

    /// Draw an image stretched to `rect` (bilinear filtered).
    pub fn image(&mut self, rect: Rect, image: &Arc<Image>) {
        self.image_with_opacity(rect, image, 1.0);
    }

    pub fn image_with_opacity(&mut self, rect: Rect, image: &Arc<Image>, opacity: f32) {
        let clip = self.current_clip();
        if rect.is_empty() || clip.is_empty() || !rect.intersects(&clip) || opacity <= 0.0 {
            return;
        }
        self.push(Prim::Image(ImagePrim {
            image: image.clone(),
            rect,
            clip,
            opacity,
        }));
    }
}

/// The four clip strips of [`Scene::ring_shadow`] (above, below, left, right): the area the
/// shadow of `shadow` (blur `blur`) can reach, minus `popup.inset(radius)`.
pub fn ring_strips(popup: Rect, radius: f32, shadow: Rect, blur: f32) -> [Rect; 4] {
    let inner = popup.inset(radius.min(popup.w * 0.5).min(popup.h * 0.5).max(0.0));
    let ext = shadow.inset(-blur.max(0.0) * 1.5 - 1.0).union(&popup);
    let h = |a: f32, b: f32| (b - a).max(0.0);
    [
        Rect::new(ext.x, ext.y, ext.w, h(ext.y, inner.y)),
        Rect::new(ext.x, inner.bottom(), ext.w, h(inner.bottom(), ext.bottom())),
        Rect::new(ext.x, inner.y, h(ext.x, inner.x), inner.h),
        Rect::new(inner.right(), inner.y, h(inner.right(), ext.right()), inner.h),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_stack_nesting() {
        let mut s = Scene::new(Size::new(100.0, 100.0), 1.0);
        assert_eq!(s.current_clip(), Rect::INFINITE);
        s.push_clip(Rect::new(10.0, 10.0, 50.0, 50.0));
        s.push_clip(Rect::new(30.0, 0.0, 100.0, 20.0));
        assert_eq!(s.current_clip(), Rect::new(30.0, 10.0, 30.0, 10.0));
        s.pop_clip();
        assert_eq!(s.current_clip(), Rect::new(10.0, 10.0, 50.0, 50.0));
        s.pop_clip();
        assert_eq!(s.current_clip(), Rect::INFINITE);
        s.pop_clip(); // extra pop is harmless
        assert_eq!(s.current_clip(), Rect::INFINITE);
    }

    #[test]
    fn culling_and_layers() {
        let mut s = Scene::new(Size::new(100.0, 100.0), 1.0);
        s.push_clip(Rect::new(0.0, 0.0, 10.0, 10.0));
        s.fill_rect(Rect::new(50.0, 50.0, 5.0, 5.0), Color::WHITE); // culled
        s.fill_rect(Rect::new(5.0, 5.0, 5.0, 5.0), Color::WHITE);
        s.fill_rect(Rect::new(5.0, 5.0, 5.0, 5.0), Color::TRANSPARENT); // invisible
        assert_eq!(s.len(), 1);
        s.push_layer();
        // Popups are not clipped by the parent clip.
        s.fill_rect(Rect::new(50.0, 50.0, 5.0, 5.0), Color::WHITE);
        s.push_clip(Rect::new(0.0, 0.0, 1.0, 1.0));
        s.pop_layer();
        // Back to the parent's clip.
        assert_eq!(s.current_clip(), Rect::new(0.0, 0.0, 10.0, 10.0));
        s.fill_rect(Rect::new(1.0, 1.0, 1.0, 1.0), Color::WHITE);
        assert_eq!(s.used_layers().len(), 2);
        assert_eq!(s.used_layers()[0].prims.len(), 2);
        assert_eq!(s.used_layers()[1].prims.len(), 1);
        s.clear(Size::new(10.0, 10.0), 2.0);
        assert!(s.is_empty());
        assert_eq!(s.current_clip(), Rect::INFINITE);
        assert_eq!(s.scale_factor(), 2.0);
    }
}
