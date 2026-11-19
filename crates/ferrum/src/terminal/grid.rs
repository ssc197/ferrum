//! Terminal grid rendering: per-row caches (merged background rects, shaped text runs,
//! box-drawing primitives) rebuilt only when `RenderBuf::line_gen` says a row changed.

use super::boxdraw::{self, Prim};
use ferrum_gfx::{Color, FontId, Point, Rect, Scene, ShapedLine, TextStyle, TextSystem};
use ferrum_term::{CellFlags, Palette, RenderBuf, TermColor};
use std::sync::Arc;

/// Everything a cached row depends on besides the cells themselves.
#[derive(Clone)]
pub struct GridStyle {
    pub font: FontId,
    pub size: f32,
    /// Cell advance (may be fractional).
    pub cw: f32,
    /// Cell height (integral).
    pub ch: f32,
    pub pal: Palette,
    /// Bumped whenever any field above changes; invalidates every cached row.
    pub epoch: u64,
}

#[derive(Default)]
pub struct RowCache {
    pub lgen: u64,
    pub epoch: u64,
    pub valid: bool,
    /// Merged background rects: (x0, x1, color), relative to the grid origin.
    pub bgs: Vec<(f32, f32, Color)>,
    /// Shaped text runs: (x, line).
    pub texts: Vec<(f32, Arc<ShapedLine>)>,
    /// Box / block primitives: (cell x, cell width, prim, color).
    pub prims: Vec<(f32, Prim, Color)>,
}

pub fn col(c: [u8; 4]) -> Color {
    Color::from_u8(c)
}

/// X of the left edge of column `c`, snapped so neighbours share edges exactly.
pub fn edge(c: usize, cw: f32) -> f32 {
    (c as f32 * cw).round()
}

/// Characters that may share a shaped run with neighbours without risking font
/// fallback metric drift: printable ASCII and Latin.
fn run_safe(ch: char) -> bool {
    ch == ' ' || ch.is_ascii_graphic() || ('\u{A0}'..='\u{24F}').contains(&ch)
}

#[derive(Clone, Copy, PartialEq)]
struct RunStyle {
    fg: [u8; 4],
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

struct Run {
    start: usize,
    text: String,
    style: RunStyle,
}

fn flush(run: Option<Run>, rc: &mut RowCache, st: &GridStyle, text: &mut TextSystem) {
    let Some(mut run) = run else { return };
    if !run.style.underline && !run.style.strike {
        let t = run.text.trim_end_matches(' ').len();
        run.text.truncate(t);
    }
    if run.text.is_empty() {
        return;
    }
    let s = run.style;
    let ts = TextStyle { color: col(s.fg), bold: s.bold, italic: s.italic, underline: s.underline, strikethrough: s.strike };
    let line = text.shape_line(&run.text, st.font, st.size, &[(0..run.text.len(), ts)]);
    rc.texts.push((run.start as f32 * st.cw, line));
}

/// Rebuild the cache of `row` from the snapshot.
pub fn build_row(rc: &mut RowCache, buf: &RenderBuf, row: usize, st: &GridStyle, text: &mut TextSystem) {
    rc.bgs.clear();
    rc.texts.clear();
    rc.prims.clear();
    rc.lgen = buf.line_gen[row];
    rc.epoch = st.epoch;
    rc.valid = true;
    let cells = buf.row(row);
    let pal = &st.pal;

    // Backgrounds, merged per run of equal color.
    if !cells.is_empty() {
        let n = cells.len();
        let (mut start, mut cc) = (0usize, pal.resolve_cell(&cells[0]).1);
        for c in 1..=n {
            let b = cells.get(c).map(|cell| pal.resolve_cell(cell).1);
            if b != Some(cc) {
                if cc != pal.bg {
                    rc.bgs.push((edge(start, st.cw), edge(c, st.cw), col(cc)));
                }
                if let Some(b) = b {
                    start = c;
                    cc = b;
                }
            }
        }
    }

    // Text and primitives.
    let mut run: Option<Run> = None;
    for (c, cell) in cells.iter().enumerate() {
        if cell.flags.contains(CellFlags::WIDE_SPACER) {
            continue;
        }
        let ch = cell.ch;
        let mut fg_t = cell.fg;
        // Bold text uses the bright variant of the base 8 colors.
        if cell.flags.contains(CellFlags::BOLD)
            && let TermColor::Ansi(i) = fg_t
            && i < 8
        {
            fg_t = TermColor::Ansi(i + 8);
        }
        let mut tmp = cell.clone();
        tmp.fg = fg_t;
        let (fg, _) = pal.resolve_cell(&tmp);
        let underline = cell.flags.intersects(CellFlags::ANY_UNDERLINE);
        let strike = cell.flags.contains(CellFlags::STRIKETHROUGH);
        let blank = ch == ' ' && cell.zerowidth.is_none();

        if blank && !underline && !strike {
            if let Some(r) = run.as_mut() {
                r.text.push(' ');
            }
            continue;
        }
        if cell.flags.contains(CellFlags::HIDDEN) && blank {
            continue;
        }
        if boxdraw::is_primitive_char(ch) {
            flush(run.take(), rc, st, text);
            let x0 = edge(c, st.cw);
            let pw = edge(c + 1, st.cw) - x0;
            if let Some(ps) = boxdraw::cell_prims(ch, pw, st.ch) {
                for p in ps {
                    rc.prims.push((x0, p, col(fg)));
                }
            }
            continue;
        }
        let style = RunStyle {
            fg,
            bold: cell.flags.contains(CellFlags::BOLD),
            italic: cell.flags.contains(CellFlags::ITALIC),
            underline,
            strike,
        };
        let special = cell.flags.contains(CellFlags::WIDE) || !run_safe(ch);
        let push_cell = |s: &mut String| {
            s.push(ch);
            if let Some(z) = &cell.zerowidth {
                s.extend(z.iter());
            }
        };
        if special {
            flush(run.take(), rc, st, text);
            let mut t = String::new();
            push_cell(&mut t);
            flush(Some(Run { start: c, text: t, style }), rc, st, text);
            continue;
        }
        match run.as_mut() {
            Some(r) if r.style == style => push_cell(&mut r.text),
            _ => {
                flush(run.take(), rc, st, text);
                let mut t = String::new();
                push_cell(&mut t);
                run = Some(Run { start: c, text: t, style });
            }
        }
    }
    flush(run.take(), rc, st, text);
}

/// Paint one cached row at (`ox`, `y`).
pub fn paint_row(scene: &mut Scene, rc: &RowCache, ox: f32, y: f32, st: &GridStyle, sel: Option<(usize, usize, Color)>, extra: Option<(usize, usize, Color)>) {
    for (x0, x1, c) in &rc.bgs {
        scene.fill_rect(Rect::new(ox + x0, y, x1 - x0, st.ch), *c);
    }
    for (a, b, c) in [sel, extra].into_iter().flatten() {
        let x0 = edge(a, st.cw);
        let x1 = edge(b + 1, st.cw);
        scene.fill_rect(Rect::new(ox + x0, y, x1 - x0, st.ch), c);
    }
    for (x, line) in &rc.texts {
        scene.draw_text_line(line, Point::new(ox + x, y), st.ch);
    }
    for (x0, p, c) in &rc.prims {
        match *p {
            Prim::Rect { x, y: py, w, h, alpha } => {
                let mut cc = *c;
                cc.a *= alpha;
                scene.fill_rect(Rect::new(ox + x0 + x, y + py, w, h), cc);
            }
            Prim::Line { x0: lx0, y0, x1, y1, width } => {
                scene.line(
                    Point::new(ox + x0 + lx0, y + y0),
                    Point::new(ox + x0 + x1, y + y1),
                    width,
                    *c,
                );
            }
        }
    }
}
