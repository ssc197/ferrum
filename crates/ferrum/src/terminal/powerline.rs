//! Powerline separators (U+E0B0–E0B7) drawn as geometry instead of typeset:
//! solid and outline right / left triangles and half circles that
//! fill the cell exactly, so prompt segments join without seams whatever the font.
//!
//! The renderer has no polygon primitive, so each glyph is rasterised once into an exact
//! [`Image`] (4 × 4 supersampled coverage, tinted with the cell's foreground colour) and
//! kept in a small LRU [`Cache`] keyed by (code point, width px, height px, colour).

use ferrum_gfx::Image;
use std::collections::HashMap;
use std::sync::Arc;

/// Most images kept.

pub const CAPACITY: usize = 256;

/// Whether `ch` is drawn here rather than typeset.
pub fn is_drawn(ch: char) -> bool {
    ('\u{E0B0}'..='\u{E0B7}').contains(&ch)
}

/// Coverage (0–255) of `ch` over a `w` × `h` pixel cell, row-major. `stroke` is the
/// outline width in pixels. Empty for a character that is not drawn here.
pub fn coverage(ch: char, w: u32, h: u32, stroke: f32) -> Vec<u8> {
    if !is_drawn(ch) || w == 0 || h == 0 {
        return Vec::new();
    }
    // Every shape is drawn pointing right (flat side at x = 0, point at x = w) and mirrored
    // for the left-pointing ones, so the two directions match pixel for pixel.
    let left = matches!(ch, '\u{E0B2}' | '\u{E0B3}' | '\u{E0B6}' | '\u{E0B7}');
    let (fw, fh) = (w as f32, h as f32);
    let half = fh / 2.0;
    let s = stroke.max(0.5);
    let inside: Box<dyn Fn(f32, f32) -> bool> = match ch {
        // Solid triangle: |y - h/2| <= (h/2)(1 - x/w).
        '\u{E0B0}' | '\u{E0B2}' => Box::new(move |x, y| (y - half).abs() <= half * (1.0 - x / fw)),
        // Its two sides, a stroke of `s` centred on each, within the cell.
        '\u{E0B1}' | '\u{E0B3}' => {
            let len = (fw * fw + half * half).sqrt();
            Box::new(move |x, y| {
                // Distance from (x, y) to the line through (0, 0) and (w, h/2), mirrored
                // about the middle row for the lower side.
                let dy = half - (y - half).abs();
                (half * x - fw * dy).abs() / len <= s / 2.0
            })
        }
        // Solid half ellipse centred on the left edge: (x/w)^2 + ((y - h/2)/(h/2))^2 <= 1.
        '\u{E0B4}' | '\u{E0B6}' => Box::new(move |x, y| (x / fw).powi(2) + ((y - half) / half).powi(2) <= 1.0),
        // Its outline: inside the ellipse, outside the one `s` smaller.
        _ => {
            let (iw, ih) = ((fw - s).max(0.01), (half - s).max(0.01));
            Box::new(move |x, y| {
                (x / fw).powi(2) + ((y - half) / half).powi(2) <= 1.0 && (x / iw).powi(2) + ((y - half) / ih).powi(2) > 1.0
            })
        }
    };
    const N: u32 = 4;
    let mut out = vec![0u8; (w * h) as usize];
    for py in 0..h {
        for px in 0..w {
            let mut hits = 0;
            for sy in 0..N {
                for sx in 0..N {
                    let x = px as f32 + (sx as f32 + 0.5) / N as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / N as f32;
                    hits += inside(x, y) as u32;
                }
            }
            let ox = if left { w - 1 - px } else { px };
            out[(py * w + ox) as usize] = (hits * 255 / (N * N)) as u8;
        }
    }
    out
}

/// (character, width px, height px, colour, stroke width bits).
type Key = (char, u32, u32, [u8; 4], u32);

/// Built separator images, least recently used first out.
#[derive(Default)]
pub struct Cache {
    map: HashMap<Key, (Arc<Image>, u64)>,
    tick: u64,
}

impl Cache {
    /// The image of `ch` for a cell of `w` × `h` physical pixels in `color` (straight
    /// RGBA); `stroke` is the outline width in physical pixels. None for a character that
    /// is not drawn here or an empty cell.
    pub fn get(&mut self, ch: char, w: u32, h: u32, stroke: f32, color: [u8; 4]) -> Option<Arc<Image>> {
        if !is_drawn(ch) || w == 0 || h == 0 {
            return None;
        }
        self.tick += 1;
        let key = (ch, w, h, color, stroke.to_bits());
        if let Some((img, used)) = self.map.get_mut(&key) {
            *used = self.tick;
            return Some(img.clone());
        }
        let cov = coverage(ch, w, h, stroke);
        let mut rgba = Vec::with_capacity(cov.len() * 4);
        for a in cov {
            rgba.extend_from_slice(&[color[0], color[1], color[2], ((a as u32 * color[3] as u32 + 127) / 255) as u8]);
        }
        let img = Image::from_rgba_exact(w, h, rgba)?;
        if self.map.len() >= CAPACITY
            && let Some(old) = self.map.iter().min_by_key(|(_, (_, used))| *used).map(|(k, _)| *k)
        {
            self.map.remove(&old);
        }
        self.map.insert(key, (img.clone(), self.tick));
        Some(img)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 9;
    const H: u32 = 22;

    fn covered(cov: &[u8], x: u32, y: u32) -> bool {
        cov[(y * W + x) as usize] > 0
    }

    /// Rows of `col` that have any coverage.
    fn rows(cov: &[u8], col: u32) -> Vec<u32> {
        (0..H).filter(|&y| covered(cov, col, y)).collect()
    }

    #[test]
    fn only_the_eight_separators_are_drawn() {
        for c in '\u{E0B0}'..='\u{E0B7}' {
            assert!(is_drawn(c), "{c:?}");
        }
        for c in ['\u{E0A0}', '\u{E0AF}', '\u{E0B8}', '>', '\u{2500}'] {
            assert!(!is_drawn(c), "{c:?}");
            assert!(coverage(c, W, H, 1.0).is_empty());
        }
    }

    #[test]
    fn each_separator_fills_its_cell_edge_to_edge() {
        let (top, mid, bottom) = (0, H / 2, H - 1);
        for c in '\u{E0B0}'..='\u{E0B7}' {
            let cov = coverage(c, W, H, 1.0);
            assert_eq!(cov.len(), (W * H) as usize, "{c:?}");
            let right = matches!(c, '\u{E0B0}' | '\u{E0B1}' | '\u{E0B4}' | '\u{E0B5}');
            let (base, tip) = if right { (0, W - 1) } else { (W - 1, 0) };
            // The flat side touches the top and bottom edges of the cell.
            let b = rows(&cov, base);
            assert!(b.contains(&top) && b.contains(&bottom), "{c:?}: base column rows {b:?}");
            // The point reaches the opposite edge at the middle.
            let t = rows(&cov, tip);
            assert!(t.contains(&mid) || t.contains(&(mid - 1)), "{c:?}: tip column rows {t:?}");
            assert!(!t.contains(&top) && !t.contains(&bottom), "{c:?}: tip column rows {t:?}");
            let solid = matches!(c, '\u{E0B0}' | '\u{E0B2}' | '\u{E0B4}' | '\u{E0B6}');
            // Solid glyphs cover the whole base edge; outlines are hollow there.
            assert_eq!(b.len() == H as usize, solid, "{c:?}: base column rows {b:?}");
            assert_eq!(covered(&cov, base, mid), solid, "{c:?}");
            if solid {
                assert_eq!(cov[(mid * W + base) as usize], 255, "{c:?}: fully covered at the base");
            }
        }
    }

    #[test]
    fn left_separators_mirror_the_right_ones() {
        for (r, l) in [('\u{E0B0}', '\u{E0B2}'), ('\u{E0B1}', '\u{E0B3}'), ('\u{E0B4}', '\u{E0B6}'), ('\u{E0B5}', '\u{E0B7}')] {
            let (a, b) = (coverage(r, W, H, 1.0), coverage(l, W, H, 1.0));
            for y in 0..H {
                for x in 0..W {
                    assert_eq!(a[(y * W + x) as usize], b[(y * W + W - 1 - x) as usize], "{r:?}/{l:?} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn the_outline_is_one_stroke_wide() {
        let thin = coverage('\u{E0B1}', W, H, 1.0).iter().map(|&a| a as u32).sum::<u32>();
        let thick = coverage('\u{E0B1}', W, H, 2.0).iter().map(|&a| a as u32).sum::<u32>();
        assert!(thick > thin * 3 / 2, "{thin} {thick}");
        // A one-pixel stroke inks about one pixel per row (two arms over the height).
        let per_row = thin as f32 / 255.0 / H as f32;
        assert!((0.8..2.0).contains(&per_row), "{per_row}");
    }

    #[test]
    fn images_are_tinted_and_cached() {
        let mut c = Cache::default();
        let red = [200, 85, 31, 255];
        let a = c.get('\u{E0B0}', W, H, 1.0, red).expect("image");
        assert_eq!((a.width(), a.height()), (W, H));
        let b = c.get('\u{E0B0}', W, H, 1.0, red).expect("image");
        assert!(Arc::ptr_eq(&a, &b), "built once");
        assert!(!Arc::ptr_eq(&a, &c.get('\u{E0B0}', W, H, 1.0, [0, 0, 255, 255]).unwrap()));
        assert!(!Arc::ptr_eq(&a, &c.get('\u{E0B0}', W + 1, H, 1.0, red).unwrap()));
        assert!(c.get('x', W, H, 1.0, red).is_none());
        assert!(c.get('\u{E0B0}', 0, H, 1.0, red).is_none());
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn the_cache_keeps_the_most_recently_used_256() {
        let mut c = Cache::default();
        let first = c.get('\u{E0B0}', W, H, 1.0, [0, 0, 0, 255]).unwrap();
        for i in 0..300u32 {
            c.get('\u{E0B0}', W, H, 1.0, [i as u8, (i >> 8) as u8, 1, 255]);
            // Keep the first one in use.
            let again = c.get('\u{E0B0}', W, H, 1.0, [0, 0, 0, 255]).unwrap();
            assert!(Arc::ptr_eq(&first, &again), "evicted while in use ({i})");
            assert!(c.len() <= CAPACITY);
        }
        assert_eq!(c.len(), CAPACITY);
    }
}
