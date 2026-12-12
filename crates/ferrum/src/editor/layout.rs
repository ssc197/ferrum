//! Per-line layout: tab expansion, highlight runs, long-line windowing and
//! byte-column <-> x mapping.

use crate::docs::LineSpans;
use crate::theme::UiTheme;
use ferrum_gfx::{FontId, ShapedLine, TextStyle, TextSystem};
use ferrum_text::Buffer;
use ferrum_text::chars::char_width;
use std::ops::Range;
use std::sync::Arc;

/// Lines longer than this are shaped only around the visible window.
pub const LONG_LINE: usize = 8 * 1024;

/// One expanded tab inside the shaped window.
#[derive(Clone, Copy, Debug)]
struct TabSpan {
    /// Byte column of the tab (relative to the window start).
    col: u32,
    len: u32,
}

/// Layout of one visible line.
#[derive(Clone, Debug)]
pub struct LineLayout {
    pub row: u32,
    /// Visual row within the line (word wrap; 0 otherwise).
    pub sub: u32,
    /// Visual row in the view (folds and wrap applied).
    pub vrow: u64,
    /// Byte column where this visual row ends (`len` for the line's last row).
    pub seg_end: usize,
    /// The line's last visual row.
    pub last: bool,
    /// A row of a wrapped line (`win` is the row's text, `win_x` its indent).
    pub wrapped: bool,
    /// Absolute byte offset of the line start.
    pub line_start: usize,
    /// Byte length of the line (without `\n`).
    pub len: usize,
    /// Byte column where the shaped window starts / ends (0..len for normal lines).
    pub win: Range<usize>,
    /// x (px, relative to the text origin) of `win.start`.
    pub win_x: f32,
    pub shaped: Arc<ShapedLine>,
    tabs: Vec<TabSpan>,
    /// Display width (in columns) of leading whitespace, None for blank lines.
    pub indent_cols: Option<u32>,
    adv: f32,
}

fn disp_index_in(tabs: &[TabSpan], win: &Range<usize>, col: usize) -> usize {
    let c = col.clamp(win.start, win.end) - win.start;
    let mut extra: i64 = 0;
    for t in tabs {
        if (t.col as usize) < c {
            extra += t.len as i64 - 1;
        } else {
            break;
        }
    }
    (c as i64 + extra) as usize
}

impl LineLayout {
    fn disp_index(&self, col: usize) -> usize {
        disp_index_in(&self.tabs, &self.win, col)
    }

    /// x of byte column `col` (relative to the text origin, before horizontal scroll).
    pub fn x_of(&self, col: usize) -> f32 {
        if col < self.win.start {
            return col as f32 * self.adv;
        }
        if col > self.win.end {
            return self.win_x + self.shaped.width() + (col - self.win.end) as f32 * self.adv;
        }
        self.win_x + self.shaped.x_for_index(self.disp_index(col))
    }

    /// End-of-line x.
    pub fn end_x(&self) -> f32 {
        self.x_of(self.len)
    }

    /// Byte column closest to `x`.
    pub fn col_at_x(&self, x: f32) -> usize {
        if self.wrapped && x <= self.win_x {
            return self.win.start;
        }
        if x <= self.win_x && self.win.start > 0 {
            return ((x / self.adv).max(0.0) as usize).min(self.win.start);
        }
        let di = self.shaped.index_for_x(x - self.win_x);
        // Map display index back to a byte column.
        let mut disp_acc = 0usize; // display index of current byte
        let mut col = 0usize;
        let mut ti = 0;
        let text = self.shaped.text();
        let wlen = self.win.end - self.win.start;
        while col < wlen {
            let tab = self.tabs.get(ti).filter(|t| t.col as usize == col);
            let w = match tab {
                Some(t) => t.len as usize,
                None => text[disp_acc..]
                    .chars()
                    .next()
                    .map(char::len_utf8)
                    .unwrap_or(1),
            };
            if disp_acc + w > di {
                // Inside a tab: snap to the nearest side.
                if tab.is_some() && di - disp_acc > w / 2 {
                    return self.win.start + col + 1;
                }
                return self.win.start + col;
            }
            disp_acc += w;
            col += if tab.is_some() {
                ti += 1;
                1
            } else {
                w
            };
        }
        self.win.start + wlen
    }
}

/// Inputs for laying out lines of one view.
pub struct LayoutParams<'a> {
    pub font: FontId,
    pub size: f32,
    pub adv: f32,
    pub tab_width: u32,
    pub theme: &'a UiTheme,
    /// Visible horizontal span in px (relative to the text origin), for long lines.
    pub view_x: Range<f32>,
}

/// One visual row of a wrapped line: its byte range, the line's display column at its
/// start (tab stops), and its indent in px.
#[derive(Clone, Debug)]
pub struct Seg {
    pub range: Range<usize>,
    pub start_col: u32,
    pub indent_px: f32,
}

/// Lay out `row`. `spans` are cached highlight spans (byte columns).
pub fn layout_line(
    ts: &mut TextSystem,
    buf: &Buffer,
    row: u32,
    spans: Option<&LineSpans>,
    p: &LayoutParams<'_>,
    seg: Option<&Seg>,
) -> LineLayout {
    let line_start = buf.line_start(row);
    let len = buf.line_len(row);
    let (win, win_x) = if let Some(sg) = seg {
        (sg.range.start.min(len)..sg.range.end.min(len), sg.indent_px)
    } else if len > LONG_LINE {
        let first = ((p.view_x.start / p.adv).max(0.0) as usize).saturating_sub(64);
        let cols = ((p.view_x.end - p.view_x.start) / p.adv) as usize + 256;
        let s = buf.clip_offset(line_start + first.min(len)) - line_start;
        let e = buf.clip_offset(line_start + (first + cols * 4).min(len)) - line_start;
        (s..e.max(s), s as f32 * p.adv)
    } else {
        (0..len, 0.0)
    };
    let raw = buf.slice(line_start + win.start..line_start + win.end);
    // Expand tabs to the next tab stop (display columns count wide chars as 2).
    let mut tabs = Vec::new();
    let has_tab = raw.contains('\t');
    let mut indent_cols = None;
    let display: std::borrow::Cow<'_, str> = if has_tab {
        let mut s = String::with_capacity(raw.len() + 16);
        let mut colw: u32 = match seg {
            Some(sg) => sg.start_col,
            None => (win.start as u32) % p.tab_width.max(1),
        };
        for (i, ch) in raw.char_indices() {
            if ch == '\t' {
                let n = p.tab_width.max(1) - (colw % p.tab_width.max(1));
                tabs.push(TabSpan {
                    col: i as u32,
                    len: n,
                });
                for _ in 0..n {
                    s.push(' ');
                }
                colw += n;
            } else {
                s.push(ch);
                colw += char_width(ch);
            }
        }
        std::borrow::Cow::Owned(s)
    } else {
        std::borrow::Cow::Borrowed(raw.as_ref())
    };
    if win.start == 0 {
        let lead = display.len() - display.trim_start_matches(' ').len();
        if lead < display.len() {
            indent_cols = Some(lead as u32);
        }
    }
    let fg = p.theme.editor_fg;
    let mut runs: Vec<(Range<usize>, TextStyle)> = Vec::new();
    let mut pos = 0usize;
    if let Some(sp) = spans {
        for &(s, e, scope) in sp.iter() {
            let (s, e) = (s as usize, e as usize);
            if e <= win.start || s >= win.end {
                continue;
            }
            let ds = disp_index_in(&tabs, &win, s.max(win.start));
            let de = disp_index_in(&tabs, &win, e.min(win.end));
            if ds > pos {
                runs.push((pos..ds, TextStyle::color(fg)));
            }
            if de > ds.max(pos) {
                runs.push((ds.max(pos)..de, p.theme.token(scope)));
                pos = de;
            }
        }
    }
    if pos < display.len() {
        runs.push((pos..display.len(), TextStyle::color(fg)));
    }
    let shaped = ts.shape_line(&display, p.font, p.size, &runs);
    LineLayout {
        row,
        sub: 0,
        vrow: row as u64,
        seg_end: if seg.is_some() { win.end } else { len },
        last: seg.is_none() || win.end >= len,
        wrapped: seg.is_some(),
        line_start,
        len,
        win,
        win_x,
        shaped,
        tabs,
        indent_cols,
        adv: p.adv,
    }
}
