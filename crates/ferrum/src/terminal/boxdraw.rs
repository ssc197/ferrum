//! Box-drawing (U+2500..U+257F) and block-element (U+2580..U+259F) characters drawn as
//! rectangles so they connect seamlessly regardless of the font's glyph metrics.

/// A primitive inside one cell, in cell-relative logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Prim {
    /// Filled rect; `alpha` scales the foreground alpha (shade blocks).
    Rect { x: f32, y: f32, w: f32, h: f32, alpha: f32 },
    Line { x0: f32, y0: f32, x1: f32, y1: f32, width: f32 },
}

pub fn is_primitive_char(c: char) -> bool {
    ('\u{2500}'..='\u{259F}').contains(&c)
}

/// Arm weights: (up, down, left, right); 0 none, 1 light, 2 heavy, 3 double.
const ARMS: [[u8; 4]; 128] = [
    // 2500
    [0, 0, 1, 1], [0, 0, 2, 2], [1, 1, 0, 0], [2, 2, 0, 0],
    [0, 0, 1, 1], [0, 0, 2, 2], [1, 1, 0, 0], [2, 2, 0, 0],
    [0, 0, 1, 1], [0, 0, 2, 2], [1, 1, 0, 0], [2, 2, 0, 0],
    [0, 1, 0, 1], [0, 1, 0, 2], [0, 2, 0, 1], [0, 2, 0, 2],
    // 2510
    [0, 1, 1, 0], [0, 1, 2, 0], [0, 2, 1, 0], [0, 2, 2, 0],
    [1, 0, 0, 1], [1, 0, 0, 2], [2, 0, 0, 1], [2, 0, 0, 2],
    [1, 0, 1, 0], [1, 0, 2, 0], [2, 0, 1, 0], [2, 0, 2, 0],
    [1, 1, 0, 1], [1, 1, 0, 2], [2, 1, 0, 1], [1, 2, 0, 1],
    // 2520
    [2, 2, 0, 1], [2, 1, 0, 2], [1, 2, 0, 2], [2, 2, 0, 2],
    [1, 1, 1, 0], [1, 1, 2, 0], [2, 1, 1, 0], [1, 2, 1, 0],
    [2, 2, 1, 0], [2, 1, 2, 0], [1, 2, 2, 0], [2, 2, 2, 0],
    [0, 1, 1, 1], [0, 1, 2, 1], [0, 1, 1, 2], [0, 1, 2, 2],
    // 2530
    [0, 2, 1, 1], [0, 2, 2, 1], [0, 2, 1, 2], [0, 2, 2, 2],
    [1, 0, 1, 1], [1, 0, 2, 1], [1, 0, 1, 2], [1, 0, 2, 2],
    [2, 0, 1, 1], [2, 0, 2, 1], [2, 0, 1, 2], [2, 0, 2, 2],
    [1, 1, 1, 1], [1, 1, 2, 1], [1, 1, 1, 2], [1, 1, 2, 2],
    // 2540
    [2, 1, 1, 1], [1, 2, 1, 1], [2, 2, 1, 1], [2, 1, 2, 1],
    [2, 1, 1, 2], [1, 2, 2, 1], [1, 2, 1, 2], [2, 1, 2, 2],
    [1, 2, 2, 2], [2, 2, 2, 1], [2, 2, 1, 2], [2, 2, 2, 2],
    [0, 0, 1, 1], [0, 0, 2, 2], [1, 1, 0, 0], [2, 2, 0, 0],
    // 2550
    [0, 0, 3, 3], [3, 3, 0, 0], [0, 1, 0, 3], [0, 3, 0, 1],
    [0, 3, 0, 3], [0, 1, 3, 0], [0, 3, 1, 0], [0, 3, 3, 0],
    [1, 0, 0, 3], [3, 0, 0, 1], [3, 0, 0, 3], [1, 0, 3, 0],
    [3, 0, 1, 0], [3, 0, 3, 0], [1, 1, 0, 3], [3, 3, 0, 1],
    // 2560
    [3, 3, 0, 3], [1, 1, 3, 0], [3, 3, 1, 0], [3, 3, 3, 0],
    [0, 1, 3, 3], [0, 3, 1, 1], [0, 3, 3, 3], [1, 0, 3, 3],
    [3, 0, 1, 1], [3, 0, 3, 3], [1, 1, 3, 3], [3, 3, 1, 1],
    [3, 3, 3, 3], [0, 1, 0, 1], [0, 1, 1, 0], [1, 0, 1, 0],
    // 2570
    [1, 0, 0, 1], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0],
    [0, 0, 1, 0], [1, 0, 0, 0], [0, 0, 0, 1], [0, 1, 0, 0],
    [0, 0, 2, 0], [2, 0, 0, 0], [0, 0, 0, 2], [0, 2, 0, 0],
    [0, 0, 1, 2], [1, 2, 0, 0], [0, 0, 2, 1], [2, 1, 0, 0],
];

fn rect(x: f32, y: f32, w: f32, h: f32) -> Prim {
    Prim::Rect { x, y, w, h, alpha: 1.0 }
}

/// Primitives for `c` in a `w` x `h` cell, or `None` if `c` is not handled here.
pub fn cell_prims(c: char, w: f32, h: f32) -> Option<Vec<Prim>> {
    let u = c as u32;
    if !(0x2500..=0x259F).contains(&u) {
        return None;
    }
    if u >= 0x2580 {
        return Some(block(u, w, h));
    }
    if (0x2571..=0x2573).contains(&u) {
        let t = (w / 8.0).round().max(1.0);
        let mut v = Vec::new();
        if u != 0x2572 {
            v.push(Prim::Line { x0: 0.0, y0: h, x1: w, y1: 0.0, width: t });
        }
        if u != 0x2571 {
            v.push(Prim::Line { x0: 0.0, y0: 0.0, x1: w, y1: h, width: t });
        }
        return Some(v);
    }
    Some(lines(ARMS[(u - 0x2500) as usize], w, h))
}

fn lines(arms: [u8; 4], w: f32, h: f32) -> Vec<Prim> {
    let tl = (h / 14.0).round().max(1.0); // light thickness
    let th = (tl * 2.0).max(tl + 1.0); // heavy
    let d = tl; // double-line offset from center
    let cx = (w * 0.5).floor();
    let cy = (h * 0.5).floor();
    let thick = |wt: u8| if wt == 2 { th } else { tl };
    // Index: 0 up, 1 down, 2 left, 3 right.
    let (up, down, left, right) = (arms[0], arms[1], arms[2], arms[3]);
    let mut out = Vec::with_capacity(6);

    // Half extent of the perpendicular arms as seen from an axis.
    let half_of = |a: u8, b: u8| -> f32 {
        let one = |wt: u8| match wt {
            0 => 0.0,
            3 => d + tl * 0.5,
            2 => th * 0.5,
            _ => tl * 0.5,
        };
        one(a).max(one(b))
    };
    let own_half = |wt: u8| thick(wt) * 0.5;

    for (idx, &wt) in arms.iter().enumerate() {
        if wt == 0 {
            continue;
        }
        let vertical = idx < 2;
        // dir: +1 toward the cell's far edge (down / right), -1 up / left.
        let dir = if idx == 1 || idx == 3 { 1.0 } else { -1.0 };
        let (opp, p_neg, p_pos, p_a, p_b) = if vertical {
            (if idx == 0 { down } else { up }, left, right, left, right)
        } else {
            (if idx == 2 { right } else { left }, up, down, up, down)
        };
        let perp_half = half_of(p_a, p_b);
        let offsets: &[f32] = if wt == 3 { &[-1.0, 1.0] } else { &[0.0] };
        let t = if wt == 3 { tl } else { thick(wt) };
        for &side in offsets {
            let o = side * d;
            // Where does the arm begin, relative to the center, along its axis.
            let start = if side != 0.0 && (if side > 0.0 { p_pos } else { p_neg }) == 3 {
                dir * (d - tl * 0.5)
            } else if opp != 0 {
                -dir * own_half(wt).max(0.5)
            } else if perp_half > 0.0 {
                -dir * perp_half
            } else {
                -dir * own_half(wt)
            };
            if vertical {
                let x = cx + o - t * 0.5;
                let (y0, y1) = if dir < 0.0 { (0.0, cy + start) } else { (cy + start, h) };
                let (y0, y1) = (y0.round().max(0.0), y1.round().min(h));
                out.push(rect(x.round(), y0, t, (y1 - y0).max(0.0)));
            } else {
                let y = cy + o - t * 0.5;
                let (x0, x1) = if dir < 0.0 { (0.0, cx + start) } else { (cx + start, w) };
                let (x0, x1) = (x0.round().max(0.0), x1.round().min(w));
                out.push(rect(x0, y.round(), (x1 - x0).max(0.0), t));
            }
        }
    }
    out
}

fn block(u: u32, w: f32, h: f32) -> Vec<Prim> {
    let fr = |x0: f32, y0: f32, x1: f32, y1: f32| rect((x0 * w).round(), (y0 * h).round(), ((x1 - x0) * w).round(), ((y1 - y0) * h).round());
    let shade = |a: f32| Prim::Rect { x: 0.0, y: 0.0, w, h, alpha: a };
    match u {
        0x2580 => vec![fr(0.0, 0.0, 1.0, 0.5)],
        0x2581..=0x2588 => {
            let n = (u - 0x2580) as f32 / 8.0;
            vec![fr(0.0, 1.0 - n, 1.0, 1.0)]
        }
        0x2589..=0x258F => {
            let n = (0x2590 - u) as f32 / 8.0;
            vec![fr(0.0, 0.0, n, 1.0)]
        }
        0x2590 => vec![fr(0.5, 0.0, 1.0, 1.0)],
        0x2591 => vec![shade(0.25)],
        0x2592 => vec![shade(0.5)],
        0x2593 => vec![shade(0.75)],
        0x2594 => vec![fr(0.0, 0.0, 1.0, 0.125)],
        0x2595 => vec![fr(0.875, 0.0, 1.0, 1.0)],
        _ => {
            // Quadrants U+2596..U+259F as bitmasks: UL=1, UR=2, LL=4, LR=8.
            let mask = match u {
                0x2596 => 4,
                0x2597 => 8,
                0x2598 => 1,
                0x2599 => 1 | 4 | 8,
                0x259A => 1 | 8,
                0x259B => 1 | 2 | 4,
                0x259C => 1 | 2 | 8,
                0x259D => 2,
                0x259E => 2 | 4,
                _ => 2 | 4 | 8,
            };
            let mut v = Vec::new();
            if mask & 1 != 0 {
                v.push(fr(0.0, 0.0, 0.5, 0.5));
            }
            if mask & 2 != 0 {
                v.push(fr(0.5, 0.0, 1.0, 0.5));
            }
            if mask & 4 != 0 {
                v.push(fr(0.0, 0.5, 0.5, 1.0));
            }
            if mask & 8 != 0 {
                v.push(fr(0.5, 0.5, 1.0, 1.0));
            }
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_whole_range() {
        for u in 0x2500..=0x259Fu32 {
            let c = char::from_u32(u).unwrap();
            let p = cell_prims(c, 9.0, 18.0).expect("handled");
            if !(0x2571..=0x2573).contains(&u) {
                assert!(!p.is_empty(), "{u:x}");
            }
        }
        assert!(cell_prims('a', 9.0, 18.0).is_none());
    }

    #[test]
    fn horizontal_line_spans_cell() {
        let p = cell_prims('\u{2500}', 9.0, 18.0).unwrap();
        let (mut min, mut max) = (f32::MAX, f32::MIN);
        for q in p {
            if let Prim::Rect { x, w, .. } = q {
                min = min.min(x);
                max = max.max(x + w);
            }
        }
        assert_eq!((min, max), (0.0, 9.0));
    }
}
