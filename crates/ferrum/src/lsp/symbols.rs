//! Symbol / completion-kind glyphs (vector, like codicons), kind names and colors.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use ferrum_gfx::{Color, Point, Rect, Scene};

/// Glyph codes: LSP `SymbolKind` numbers (1..=26) plus completion-only kinds.
pub const KEYWORD: u8 = 101;
pub const SNIPPET: u8 = 102;
pub const TEXT: u8 = 103;
pub const VALUE: u8 = 104;
pub const COLOR: u8 = 105;
pub const REFERENCE: u8 = 106;
pub const FOLDER: u8 = 107;

/// `CompletionItemKind` → glyph code.
pub fn completion_glyph(kind: u32) -> u8 {
    match kind {
        1 => TEXT,
        2 => 6,
        3 => 12,
        4 => 9,
        5 => 8,
        6 => 13,
        7 => 5,
        8 => 11,
        9 => 2,
        10 => 7,
        11 | 12 => VALUE,
        13 => 10,
        14 => KEYWORD,
        15 => SNIPPET,
        16 => COLOR,
        17 => 1,
        18 => REFERENCE,
        19 => FOLDER,
        20 => 22,
        21 => 14,
        22 => 23,
        23 => 24,
        24 => 25,
        25 => 26,
        _ => TEXT,
    }
}

pub fn symbol_kind_name(k: u8) -> &'static str {
    match k {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type parameter",
        KEYWORD => "keyword",
        SNIPPET => "snippet",
        VALUE => "value",
        COLOR => "color",
        REFERENCE => "reference",
        FOLDER => "folder",
        _ => "text",
    }
}

/// VS Code's default symbol icon colors (dark / light).
pub fn glyph_color(k: u8, dark: bool, fg: Color) -> Color {
    let (purple, blue, orange) = if dark {
        (Color::rgb(0xb180d7), Color::rgb(0x75beff), Color::rgb(0xee9d28))
    } else {
        (Color::rgb(0x652d90), Color::rgb(0x007acc), Color::rgb(0xd67e00))
    };
    match k {
        6 | 9 | 12 => purple,
        7 | 8 | 13 | 11 | 22 => blue,
        5 | 10 | 24 => orange,
        _ => fg,
    }
}

pub fn draw_lightbulb(scene: &mut Scene, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let cx = r.x + r.w * 0.5;
    let cy = r.y + r.h * 0.5;
    let rr = 0.27 * s;
    let bulb = Rect::new(cx - rr, cy - 0.42 * s, rr * 2.0, rr * 2.0);
    scene.fill_rounded(bulb, rr, c);
    scene.fill_rect(Rect::new(cx - 0.13 * s, cy - 0.02 * s, 0.26 * s, 0.22 * s), c);
    scene.fill_rect(Rect::new(cx - 0.12 * s, cy + 0.24 * s, 0.24 * s, 0.06 * s), c);
    scene.fill_rect(Rect::new(cx - 0.08 * s, cy + 0.33 * s, 0.16 * s, 0.06 * s), c);
}

/// Draw glyph `k` centered in `r` with color `c`.
pub fn draw_symbol(scene: &mut Scene, k: u8, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let cx = r.x + r.w * 0.5;
    let cy = r.y + r.h * 0.5;
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 12.0).clamp(1.0, 2.0);
    let rect = |x: f32, y: f32, w: f32, h: f32| Rect::new(cx + x * s, cy + y * s, w * s, h * s);
    match k {
        // method / function / constructor: a cube
        6 | 9 | 12 => {
            let pts = [p(0.0, -0.38), p(0.34, -0.19), p(0.34, 0.2), p(0.0, 0.39), p(-0.34, 0.2), p(-0.34, -0.19)];
            for i in 0..6 {
                scene.line(pts[i], pts[(i + 1) % 6], lw, c);
            }
            scene.line(p(-0.34, -0.19), p(0.0, 0.0), lw, c);
            scene.line(p(0.34, -0.19), p(0.0, 0.0), lw, c);
            scene.line(p(0.0, 0.0), p(0.0, 0.39), lw, c);
        }
        // variable: box in brackets
        13 => {
            scene.border(rect(-0.16, -0.12, 0.32, 0.24), lw, 1.0, c);
            scene.line(p(-0.36, -0.3), p(-0.36, 0.3), lw, c);
            scene.line(p(-0.36, -0.3), p(-0.27, -0.3), lw, c);
            scene.line(p(-0.36, 0.3), p(-0.27, 0.3), lw, c);
            scene.line(p(0.36, -0.3), p(0.36, 0.3), lw, c);
            scene.line(p(0.36, -0.3), p(0.27, -0.3), lw, c);
            scene.line(p(0.36, 0.3), p(0.27, 0.3), lw, c);
        }
        // field / property: tilted box
        7 | 8 | 20 => {
            let pts = [p(0.0, -0.34), p(0.34, -0.12), p(0.0, 0.1), p(-0.34, -0.12)];
            for i in 0..4 {
                scene.line(pts[i], pts[(i + 1) % 4], lw, c);
            }
            scene.line(p(-0.34, -0.12), p(-0.34, 0.14), lw, c);
            scene.line(p(-0.34, 0.14), p(0.0, 0.36), lw, c);
            scene.line(p(0.0, 0.36), p(0.34, 0.14), lw, c);
            scene.line(p(0.34, 0.14), p(0.34, -0.12), lw, c);
            scene.line(p(0.0, 0.1), p(0.0, 0.36), lw, c);
        }
        // class: three linked boxes
        5 => {
            scene.border(rect(-0.38, -0.12, 0.26, 0.26), lw, 1.0, c);
            scene.border(rect(0.12, -0.38, 0.26, 0.22), lw, 1.0, c);
            scene.border(rect(0.12, 0.16, 0.26, 0.22), lw, 1.0, c);
            scene.line(p(-0.12, 0.0), p(0.0, 0.0), lw, c);
            scene.line(p(0.0, -0.27), p(0.0, 0.27), lw, c);
            scene.line(p(0.0, -0.27), p(0.12, -0.27), lw, c);
            scene.line(p(0.0, 0.27), p(0.12, 0.27), lw, c);
        }
        // struct: 2x2 grid
        23 | 19 => {
            scene.border(rect(-0.36, -0.36, 0.72, 0.72), lw, 1.0, c);
            scene.line(p(0.0, -0.36), p(0.0, 0.36), lw, c);
            scene.line(p(-0.36, 0.0), p(0.36, 0.0), lw, c);
        }
        // enum / enum member
        10 | 22 => {
            scene.border(rect(-0.38, -0.34, 0.4, 0.32), lw, 1.0, c);
            scene.border(rect(-0.1, 0.02, 0.48, 0.32), lw, 1.0, c);
            scene.line(p(0.04, 0.13), p(0.26, 0.13), lw, c);
            scene.line(p(0.04, 0.23), p(0.26, 0.23), lw, c);
        }
        // interface: lollipop
        11 => {
            let rr = 0.18 * s;
            scene.border(Rect::new(cx + 0.06 * s, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.line(p(-0.4, 0.0), p(0.06, 0.0), lw, c);
        }
        // module / namespace / package: braces
        2..=4 => {
            for sign in [-1.0f32, 1.0] {
                let x = 0.3 * sign;
                let xi = 0.18 * sign;
                scene.line(p(x, -0.36), p(xi, -0.36), lw, c);
                scene.line(p(xi, -0.36), p(xi, -0.08), lw, c);
                scene.line(p(xi, -0.08), p(0.38 * sign, 0.0), lw, c);
                scene.line(p(0.38 * sign, 0.0), p(xi, 0.08), lw, c);
                scene.line(p(xi, 0.08), p(xi, 0.36), lw, c);
                scene.line(p(xi, 0.36), p(x, 0.36), lw, c);
            }
        }
        // constant
        14 | 16 | 17 | 21 => {
            scene.border(rect(-0.36, -0.28, 0.72, 0.56), lw, 1.0, c);
            scene.line(p(-0.18, -0.07), p(0.18, -0.07), lw, c);
            scene.line(p(-0.18, 0.09), p(0.18, 0.09), lw, c);
        }
        // type parameter: T
        26 => {
            scene.line(p(-0.3, -0.32), p(0.3, -0.32), lw * 1.2, c);
            scene.line(p(0.0, -0.32), p(0.0, 0.36), lw * 1.2, c);
        }
        // event: bolt
        24 => {
            scene.line(p(0.12, -0.4), p(-0.2, 0.04), lw, c);
            scene.line(p(-0.2, 0.04), p(0.16, 0.0), lw, c);
            scene.line(p(0.16, 0.0), p(-0.12, 0.4), lw, c);
        }
        // operator
        25 => {
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
        }
        // file
        1 => {
            scene.border(rect(-0.28, -0.38, 0.56, 0.76), lw, 1.0, c);
            scene.line(p(-0.14, -0.1), p(0.14, -0.1), lw, c);
            scene.line(p(-0.14, 0.08), p(0.14, 0.08), lw, c);
        }
        FOLDER => {
            scene.border(rect(-0.38, -0.22, 0.76, 0.56), lw, 1.0, c);
            scene.line(p(-0.38, -0.3), p(-0.06, -0.3), lw, c);
        }
        KEYWORD => {
            scene.border(rect(-0.38, -0.2, 0.76, 0.42), lw, 1.0, c);
            for x in [-0.2f32, 0.0, 0.2] {
                scene.fill_rect(Rect::new(cx + x * s - lw * 0.5, cy + 0.06 * s, lw * 1.5, lw), c);
            }
        }
        SNIPPET => {
            scene.border(rect(-0.34, -0.34, 0.68, 0.68), lw, 1.0, c.with_alpha(c.a * 0.6));
            scene.line(p(-0.16, -0.08), p(0.16, -0.08), lw, c);
            scene.line(p(-0.16, 0.1), p(0.06, 0.1), lw, c);
        }
        COLOR => {
            let rr = 0.34 * s;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.fill_rounded(Rect::new(cx - rr * 0.4, cy - rr * 0.4, rr * 0.8, rr * 0.8), rr * 0.4, c);
        }
        REFERENCE => {
            scene.line(p(-0.3, 0.3), p(0.3, -0.3), lw, c);
            scene.line(p(0.3, -0.3), p(0.04, -0.3), lw, c);
            scene.line(p(0.3, -0.3), p(0.3, -0.04), lw, c);
        }
        // text / string / value / array / unknown: lines
        _ => {
            scene.line(p(-0.32, -0.22), p(0.32, -0.22), lw, c);
            scene.line(p(-0.32, 0.0), p(0.32, 0.0), lw, c);
            scene.line(p(-0.32, 0.22), p(0.12, 0.22), lw, c);
        }
    }
}
