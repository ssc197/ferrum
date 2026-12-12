//! The Ferrum mark: the one source of its geometry. The app draws it as
//! an exact-size [`Image`] (the scene has no polygon primitive); `examples/gen_icons.rs`
//! writes the SVG, PNG and `.ico` files from the same data, and a test checks that the
//! committed files match.
//!
//! Art is on a 200 × 200 canvas: a rust ingot (rounded square), an ivory "F", and a spark.
//! The 16 px variant is drawn on a 16 × 16 pixel grid instead so every edge lands on a pixel
//! boundary.

use ferrum_gfx::Image;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Which drawing of the mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mark {
    /// Ingot, edge, F and spark: 48 px and larger (app icon, welcome page, About).
    Full,
    /// Ingot and F: 20–40 px (the title bar at 2x, 32 px icon frames).
    Simple,
    /// The pixel-grid drawing for 16 px (and 24 px, scaled by 1.5).
    Hinted16,
    /// F and spark without the ingot, for dark surfaces.
    Mono,
}

/// Rust, the ingot.
pub const RUST: [u8; 3] = [0xB7, 0x41, 0x0E];
/// The F and spark.
pub const IVORY: [u8; 3] = [0xF7, 0xEF, 0xE6];
/// The F of the monochrome mark.
pub const MONO_IVORY: [u8; 3] = [0xF3, 0xED, 0xE4];
/// The spark's opacity in the full mark.
pub const SPARK_ALPHA: f32 = 0.55;
/// The ingot edge (full mark): black at 18 %, 2 units wide, centred on the ingot's outline.
pub const EDGE_ALPHA: f32 = 0.18;

/// The ingot: `x, y, w, h, radius` on the 200-unit canvas.
pub const INGOT: [f32; 5] = [8.0, 8.0, 184.0, 184.0, 44.0];
/// `M66 50h76l-10 22H90v22h40l-9 21H90v35H66z`.
pub const F: [(f32, f32); 10] = [
    (66.0, 50.0),
    (142.0, 50.0),
    (132.0, 72.0),
    (90.0, 72.0),
    (90.0, 94.0),
    (130.0, 94.0),
    (121.0, 115.0),
    (90.0, 115.0),
    (90.0, 150.0),
    (66.0, 150.0),
];
/// `M150 150h-22l14-30h22z`.
pub const SPARK: [(f32, f32); 4] = [(150.0, 150.0), (128.0, 150.0), (142.0, 120.0), (164.0, 120.0)];

/// The 16-unit ingot: `x, y, w, h, radius`.
pub const INGOT16: [f32; 5] = [1.0, 1.0, 14.0, 14.0, 3.5];
/// `M5 4h7l-1 2H7v2h3.5l-1 2H7v2H5z`.
pub const F16: [(f32, f32); 10] = [
    (5.0, 4.0),
    (12.0, 4.0),
    (11.0, 6.0),
    (7.0, 6.0),
    (7.0, 8.0),
    (10.5, 8.0),
    (9.5, 10.0),
    (7.0, 10.0),
    (7.0, 12.0),
    (5.0, 12.0),
];

/// Which mark the icon file of `px` pixels uses (16 and 24 hinted, 32 simple,
/// 48 and up full).
pub fn mark_for_icon(px: u32) -> Mark {
    match px {
        0..=24 => Mark::Hinted16,
        25..=40 => Mark::Simple,
        _ => Mark::Full,
    }
}

/// The title-bar mark at `px` physical pixels: the hinted drawing when that is exactly 16,
/// else the simple one.
pub fn title_mark(px: u32) -> Mark {
    if px == 16 { Mark::Hinted16 } else { Mark::Simple }
}

/// One filled shape in canvas units, with its colour and opacity.
enum Shape<'a> {
    RoundRect([f32; 5]),
    /// The band between the rect grown and shrunk by `half` (a centred stroke).
    RoundRectStroke([f32; 5], f32),
    Polygon(&'a [(f32, f32)]),
}

struct Layer<'a> {
    shape: Shape<'a>,
    rgb: [u8; 3],
    alpha: f32,
}

fn layers(mark: Mark) -> (f32, Vec<Layer<'static>>) {
    let ingot = |r| Layer { shape: Shape::RoundRect(r), rgb: RUST, alpha: 1.0 };
    match mark {
        Mark::Full => (
            200.0,
            vec![
                ingot(INGOT),
                Layer { shape: Shape::RoundRectStroke(INGOT, 1.0), rgb: [0, 0, 0], alpha: EDGE_ALPHA },
                Layer { shape: Shape::Polygon(&F), rgb: IVORY, alpha: 1.0 },
                Layer { shape: Shape::Polygon(&SPARK), rgb: IVORY, alpha: SPARK_ALPHA },
            ],
        ),
        Mark::Simple => (200.0, vec![ingot(INGOT), Layer { shape: Shape::Polygon(&F), rgb: IVORY, alpha: 1.0 }]),
        Mark::Hinted16 => (16.0, vec![ingot(INGOT16), Layer { shape: Shape::Polygon(&F16), rgb: IVORY, alpha: 1.0 }]),
        Mark::Mono => (
            200.0,
            vec![
                Layer { shape: Shape::Polygon(&F), rgb: MONO_IVORY, alpha: 1.0 },
                Layer { shape: Shape::Polygon(&SPARK), rgb: RUST, alpha: 1.0 },
            ],
        ),
    }
}

fn in_round_rect(r: [f32; 5], x: f32, y: f32) -> bool {
    let [rx, ry, w, h, rad] = r;
    if x < rx || y < ry || x > rx + w || y > ry + h {
        return false;
    }
    let rad = rad.min(w * 0.5).min(h * 0.5);
    let cx = x.clamp(rx + rad, rx + w - rad);
    let cy = y.clamp(ry + rad, ry + h - rad);
    let (dx, dy) = (x - cx, y - cy);
    dx * dx + dy * dy <= rad * rad
}

fn in_polygon(p: &[(f32, f32)], x: f32, y: f32) -> bool {
    let mut inside = false;
    let mut j = p.len() - 1;
    for i in 0..p.len() {
        let (xi, yi) = p[i];
        let (xj, yj) = p[j];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn covers(s: &Shape, x: f32, y: f32) -> bool {
    match s {
        Shape::RoundRect(r) => in_round_rect(*r, x, y),
        Shape::RoundRectStroke([rx, ry, w, h, rad], half) => {
            let outer = [rx - half, ry - half, w + 2.0 * half, h + 2.0 * half, rad + half];
            let inner = [rx + half, ry + half, w - 2.0 * half, h - 2.0 * half, (rad - half).max(0.0)];
            in_round_rect(outer, x, y) && !in_round_rect(inner, x, y)
        }
        Shape::Polygon(p) => in_polygon(p, x, y),
    }
}

/// Samples per pixel along each axis.
const SS: u32 = 4;

/// Rasterise `mark` at `px` × `px` physical pixels: 4 × 4 supersampling of the shapes
/// composited in order, straight-alpha RGBA (sRGB values, no gamma-correct blending, like
/// the SVG renderers it is compared with).
pub fn rasterize(mark: Mark, px: u32) -> Vec<u8> {
    let (canvas, layers) = layers(mark);
    raster(canvas, &layers, px)
}

fn raster(canvas: f32, layers: &[Layer], px: u32) -> Vec<u8> {
    let px = px.max(1);
    let unit = canvas / px as f32;
    let mut out = vec![0u8; (px * px * 4) as usize];
    for y in 0..px {
        for x in 0..px {
            // premultiplied accumulation over the samples
            let mut acc = [0f32; 4];
            for sy in 0..SS {
                for sx in 0..SS {
                    let ux = (x as f32 + (sx as f32 + 0.5) / SS as f32) * unit;
                    let uy = (y as f32 + (sy as f32 + 0.5) / SS as f32) * unit;
                    let mut c = [0f32; 4];
                    for l in layers {
                        if covers(&l.shape, ux, uy) {
                            let a = l.alpha;
                            for i in 0..3 {
                                c[i] = l.rgb[i] as f32 / 255.0 * a + c[i] * (1.0 - a);
                            }
                            c[3] = a + c[3] * (1.0 - a);
                        }
                    }
                    for i in 0..4 {
                        acc[i] += c[i];
                    }
                }
            }
            let n = (SS * SS) as f32;
            let a = acc[3] / n;
            let o = ((y * px + x) * 4) as usize;
            if a > 0.0 {
                for i in 0..3 {
                    out[o + i] = ((acc[i] / n / a) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
            out[o + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// The empty editor's watermark: the F in `ink` and the spark, `px` × `px` (the monochrome mark
/// with a colour of the caller's choice, which a theme gives: the fixed ivory of
/// [`Mark::Mono`] vanishes on a light editor).
pub fn watermark(px: u32, ink: [u8; 3]) -> Arc<Image> {
    type Cache = HashMap<(u32, [u8; 3]), Arc<Image>>;
    static CACHE: Mutex<Option<Cache>> = Mutex::new(None);
    let px = px.clamp(1, 1024);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new)
        .entry((px, ink))
        .or_insert_with(|| {
            let layers = vec![Layer { shape: Shape::Polygon(&F), rgb: ink, alpha: 1.0 }, Layer { shape: Shape::Polygon(&SPARK), rgb: RUST, alpha: 1.0 }];
            Image::from_rgba_exact(px, px, raster(200.0, &layers, px)).expect("mark image has px * px * 4 bytes")
        })
        .clone()
}

/// Built mark images by `(mark, px)`.
type ImageCache = HashMap<(Mark, u32), Arc<Image>>;

/// The mark as an image of `px` × `px` physical pixels, built once per `(mark, px)`.
pub fn image(mark: Mark, px: u32) -> Arc<Image> {
    static CACHE: Mutex<Option<ImageCache>> = Mutex::new(None);
    let px = px.clamp(1, 1024);
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    map.entry((mark, px))
        .or_insert_with(|| {
            Image::from_rgba_exact(px, px, rasterize(mark, px)).expect("mark image has px * px * 4 bytes")
        })
        .clone()
}

fn hex(c: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

fn path(p: &[(f32, f32)]) -> String {
    let mut s = String::new();
    for (i, (x, y)) in p.iter().enumerate() {
        s.push_str(&format!("{}{} {}", if i == 0 { "M" } else { "L" }, x, y));
    }
    s.push('Z');
    s
}

fn rect(r: [f32; 5], attrs: &str) -> String {
    format!(r#"<rect x="{}" y="{}" width="{}" height="{}" rx="{}" {attrs}/>"#, r[0], r[1], r[2], r[3], r[4])
}

/// The SVG of `mark`, as committed under `assets/brand/`.
pub fn svg(mark: Mark) -> String {
    let (canvas, body) = match mark {
        Mark::Full => (
            200,
            vec![
                rect(INGOT, &format!(r#"fill="{}""#, hex(RUST))),
                rect(INGOT, &format!(r##"fill="none" stroke="#000" stroke-opacity="{EDGE_ALPHA}" stroke-width="2""##)),
                format!(r#"<path d="{}" fill="{}"/>"#, path(&F), hex(IVORY)),
                format!(r#"<path d="{}" fill="{}" fill-opacity="{SPARK_ALPHA}"/>"#, path(&SPARK), hex(IVORY)),
            ],
        ),
        Mark::Simple => (
            200,
            vec![
                rect(INGOT, &format!(r#"fill="{}""#, hex(RUST))),
                format!(r#"<path d="{}" fill="{}"/>"#, path(&F), hex(IVORY)),
            ],
        ),
        Mark::Hinted16 => (
            16,
            vec![
                rect(INGOT16, &format!(r#"fill="{}""#, hex(RUST))),
                format!(r#"<path d="{}" fill="{}"/>"#, path(&F16), hex(IVORY)),
            ],
        ),
        Mark::Mono => (
            200,
            vec![
                format!(r#"<path d="{}" fill="{}"/>"#, path(&F), hex(MONO_IVORY)),
                format!(r#"<path d="{}" fill="{}"/>"#, path(&SPARK), hex(RUST)),
            ],
        ),
    };
    let mut s = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{canvas}\" height=\"{canvas}\" viewBox=\"0 0 {canvas} {canvas}\">\n"
    );
    for b in body {
        s.push_str("  ");
        s.push_str(&b);
        s.push('\n');
    }
    s.push_str("</svg>\n");
    s
}

/// The sizes of `assets/brand/png/ferrum-<n>.png`.
pub const PNG_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];
/// The frames of `crates/ferrum/windows/ferrum.ico`.
pub const ICO_SIZES: [u32; 7] = [16, 24, 32, 48, 64, 128, 256];

/// The PNG file of the icon at `px` (the mark [`mark_for_icon`] picks).
pub fn icon_png(px: u32) -> Vec<u8> {
    ferrum_gfx::clipimage::encode_png(px, px, &rasterize(mark_for_icon(px), px)).expect("PNG encoding of an in-memory image")
}

/// An `.ico` container with one PNG-compressed frame per size (`ICONDIR`, one
/// `ICONDIRENTRY` each, then the PNG payloads; Vista and later read PNG frames).
pub fn ico(sizes: &[u32]) -> Vec<u8> {
    let pngs: Vec<Vec<u8>> = sizes.iter().map(|&s| icon_png(s)).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&s, png) in sizes.iter().zip(&pngs) {
        let b = if s >= 256 { 0 } else { s as u8 }; // 0 means 256
        out.extend_from_slice(&[b, b, 0, 0]); // width, height, palette, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for png in pngs {
        out.extend_from_slice(&png);
    }
    out
}

/// The frames of an `.ico` file: `(width, height, PNG bytes)`.
pub fn ico_frames(ico: &[u8]) -> Vec<(u32, u32, &[u8])> {
    let n = ico.get(4..6).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize);
    (0..n)
        .filter_map(|i| {
            let e = ico.get(6 + 16 * i..22 + 16 * i)?;
            let dim = |b: u8| if b == 0 { 256 } else { b as u32 };
            let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
            let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
            Some((dim(e[0]), dim(e[1]), ico.get(off..off + size)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn px(img: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [img[i], img[i + 1], img[i + 2], img[i + 3]]
    }

    fn decode(png: &[u8]) -> (u32, Vec<u8>) {
        let (w, h, rgba) = ferrum_gfx::clipimage::png_thumbnail(png, 4096).expect("PNG decodes");
        assert_eq!(w, h);
        (w, rgba)
    }

    /// 4.2: the stem starts exactly at x = 5 and the ingot is solid at x = 1.
    #[test]
    fn the_16px_frame_is_on_the_pixel_grid() {
        let img = rasterize(Mark::Hinted16, 16);
        assert_eq!(px(&img, 16, 5, 4), [0xF7, 0xEF, 0xE6, 255]);
        assert_eq!(px(&img, 16, 1, 8), [0xB7, 0x41, 0x0E, 255]);
        assert_eq!(px(&img, 16, 4, 8), [0xB7, 0x41, 0x0E, 255], "left of the stem is ingot");
        assert_eq!(px(&img, 16, 6, 11), [0xF7, 0xEF, 0xE6, 255], "stem down to the foot");
        assert_eq!(px(&img, 16, 6, 12), [0xB7, 0x41, 0x0E, 255], "below the foot");
        assert_eq!(px(&img, 16, 0, 8)[3], 0, "outside the ingot");
        assert_eq!(px(&img, 16, 15, 15)[3], 0);
        // Every pixel is either fully one colour or an edge pixel of a cut or a corner.
        let partial = (0..256).filter(|i| ![0, 255].contains(&img[i * 4 + 3])).count();
        assert!(partial <= 16, "{partial} partly covered pixels");
    }

    #[test]
    fn marks_have_their_shapes() {
        let full = rasterize(Mark::Full, 200);
        assert_eq!(px(&full, 200, 100, 30), [0xB7, 0x41, 0x0E, 255], "ingot");
        assert_eq!(px(&full, 200, 70, 100), [0xF7, 0xEF, 0xE6, 255], "F stem");
        // spark: ivory at 55 % over rust
        let s = px(&full, 200, 146, 140);
        let want = |i: usize| (IVORY[i] as f32 * 0.55 + RUST[i] as f32 * 0.45).round() as u8;
        for i in 0..3 {
            assert!((s[i] as i32 - want(i) as i32).abs() <= 1, "spark {s:?}");
        }
        assert_eq!(px(&full, 200, 2, 100)[3], 0);
        // the edge darkens the ingot's outline
        let edge = px(&full, 200, 8, 100);
        assert!(edge[0] < RUST[0] && edge[3] == 255, "{edge:?}");
        let simple = rasterize(Mark::Simple, 200);
        assert_eq!(px(&simple, 200, 146, 140), [0xB7, 0x41, 0x0E, 255], "no spark");
        let mono = rasterize(Mark::Mono, 200);
        assert_eq!(px(&mono, 200, 100, 30)[3], 0, "no ingot");
        assert_eq!(px(&mono, 200, 70, 100), [0xF3, 0xED, 0xE4, 255]);
        assert_eq!(px(&mono, 200, 146, 140), [0xB7, 0x41, 0x0E, 255]);
    }

    #[test]
    fn images_are_built_once() {
        let a = image(Mark::Simple, 18);
        let b = image(Mark::Simple, 18);
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!((a.width(), a.height()), (18, 18));
        assert!(!Arc::ptr_eq(&a, &image(Mark::Simple, 36)));
        assert_eq!(title_mark(16), Mark::Hinted16);
        assert_eq!(title_mark(18), Mark::Simple);
        assert_eq!(title_mark(32), Mark::Simple);
    }

    #[test]
    fn ico_round_trips() {
        let ico = ico(&ICO_SIZES);
        let frames = ico_frames(&ico);
        assert_eq!(frames.iter().map(|f| f.0).collect::<Vec<_>>(), ICO_SIZES);
        for (w, h, png) in frames {
            assert_eq!(w, h);
            assert_eq!(decode(png).1, rasterize(mark_for_icon(w), w));
        }
    }

    /// 4.3: the committed files are what the generator writes now (same pixels, same SVG
    /// text), so the art and the files cannot drift. Regenerate with
    /// `cargo run -p ferrum --example gen_icons`.
    #[test]
    fn committed_icons_match_the_generator() {
        let root = repo();
        let brand = root.join("assets/brand");
        for (mark, file) in [
            (Mark::Full, "ferrum.svg"),
            (Mark::Simple, "ferrum-simple.svg"),
            (Mark::Hinted16, "ferrum-16.svg"),
            (Mark::Mono, "ferrum-mono.svg"),
        ] {
            let on_disk = std::fs::read_to_string(brand.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
            assert_eq!(on_disk, svg(mark), "{file} is stale: run the generator");
        }
        for s in PNG_SIZES {
            let f = brand.join(format!("png/ferrum-{s}.png"));
            let bytes = std::fs::read(&f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
            let (w, rgba) = decode(&bytes);
            assert_eq!(w, s);
            assert!(rgba == rasterize(mark_for_icon(s), s), "{} is stale: run the generator", f.display());
        }
        let ico_bytes = std::fs::read(root.join("crates/ferrum/windows/ferrum.ico")).expect("ferrum.ico");
        let frames = ico_frames(&ico_bytes);
        assert_eq!(frames.iter().map(|f| f.0).collect::<Vec<_>>(), ICO_SIZES, "ferrum.ico frames");
        for (w, _, png) in frames {
            assert!(decode(png).1 == rasterize(mark_for_icon(w), w), "ferrum.ico frame {w} is stale");
        }
        // the 16 px frame is the hinted one
        let (_, f16) = decode(ico_frames(&ico_bytes)[0].2);
        assert_eq!(px(&f16, 16, 5, 4), [0xF7, 0xEF, 0xE6, 255]);
        assert_eq!(px(&f16, 16, 1, 8), [0xB7, 0x41, 0x0E, 255]);
    }
}
