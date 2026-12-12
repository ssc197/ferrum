//! Render snapshot types: designed so the app's paint pass does no locking and can
//! skip unchanged lines via [`RenderBuf::line_gen`] / [`RenderBuf::dirty`].

use bitflags::bitflags;

/// Unresolved terminal color; the app themes it through a [`Palette`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermColor {
    /// The default foreground.
    Foreground,
    /// The default background.
    Background,
    /// One of the 16 ANSI colors (0..=15).
    Ansi(u8),
    /// 256-color palette index (16..=255; lower values are normalised to `Ansi`).
    Indexed(u8),
    Rgb(u8, u8, u8),
}

bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
    pub struct CellFlags: u16 {
        const BOLD = 1 << 0;
        const ITALIC = 1 << 1;
        const UNDERLINE = 1 << 2;
        const DOUBLE_UNDERLINE = 1 << 3;
        const CURLY_UNDERLINE = 1 << 4;
        const DOTTED_UNDERLINE = 1 << 5;
        const DASHED_UNDERLINE = 1 << 6;
        const STRIKETHROUGH = 1 << 7;
        const INVERSE = 1 << 8;
        const DIM = 1 << 9;
        const HIDDEN = 1 << 10;
        /// First half of a double-width character (draw the glyph over two cells).
        const WIDE = 1 << 11;
        /// Second half of a wide char; draw nothing.
        const WIDE_SPACER = 1 << 12;
        /// Cell carries an OSC 8 hyperlink.
        const LINK = 1 << 13;
        /// Row soft-wraps into the next one (set on the last cell of the row).
        const WRAPLINE = 1 << 14;
        const ANY_UNDERLINE = Self::UNDERLINE.bits() | Self::DOUBLE_UNDERLINE.bits()
            | Self::CURLY_UNDERLINE.bits() | Self::DOTTED_UNDERLINE.bits()
            | Self::DASHED_UNDERLINE.bits();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    /// Zero-width combining characters following `ch`.
    pub zerowidth: Option<Box<[char]>>,
    pub fg: TermColor,
    pub bg: TermColor,
    pub flags: CellFlags,
}

impl Default for Cell {
    fn default() -> Self {
        Cell {
            ch: ' ',
            zerowidth: None,
            fg: TermColor::Foreground,
            bg: TermColor::Background,
            flags: CellFlags::empty(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
    /// Unfocused-style outline block (requested by some applications).
    HollowBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Cursor {
    /// Viewport row / column. Meaningless when `!visible`.
    pub row: usize,
    pub col: usize,
    pub shape: CursorShape,
    /// False when hidden by the app (DECTCEM) or scrolled out of the viewport.
    pub visible: bool,
    pub blinking: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TermFlags {
    pub alt_screen: bool,
    /// Any mouse reporting mode is enabled (the app should forward mouse events).
    pub mouse_mode: bool,
    pub bracketed_paste: bool,
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub focus_reporting: bool,
}

/// Reusable snapshot buffer. Keep one per terminal view and pass it to
/// [`crate::Terminal::snapshot`] every frame; allocations are reused.
#[derive(Default, Debug)]
pub struct RenderBuf {
    pub cols: usize,
    pub rows: usize,
    /// Row-major, `rows * cols` cells.
    pub cells: Vec<Cell>,
    /// Per-row generation: bumped whenever the row's content, selection or cursor
    /// presence changed since the previous snapshot. Use as a shaping-cache key.
    pub line_gen: Vec<u64>,
    /// Rows that changed in the latest snapshot.
    pub dirty: Vec<bool>,
    /// The whole view changed shape (first snapshot / resize): repaint everything.
    pub all_dirty: bool,
    /// Per row: inclusive selected column range, if any.
    pub selection: Vec<Option<(usize, usize)>>,
    pub cursor: Cursor,
    pub flags: TermFlags,
    pub scroll_offset: usize,
    pub total_lines: usize,
    /// Global counter, bumped by each snapshot that changed anything.
    pub generation: u64,
}

impl RenderBuf {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn row(&self, row: usize) -> &[Cell] {
        &self.cells[row * self.cols..(row + 1) * self.cols]
    }

    pub fn cell(&self, row: usize, col: usize) -> &Cell {
        &self.cells[row * self.cols + col]
    }

    /// Plain text of a row (spacers skipped, trailing blanks trimmed).
    pub fn row_text(&self, row: usize) -> String {
        let mut s = String::with_capacity(self.cols);
        for c in self.row(row) {
            if c.flags.contains(CellFlags::WIDE_SPACER) {
                continue;
            }
            s.push(c.ch);
            if let Some(z) = &c.zerowidth {
                s.extend(z.iter());
            }
        }
        s.truncate(s.trim_end().len());
        s
    }

    pub fn any_dirty(&self) -> bool {
        self.all_dirty || self.dirty.iter().any(|d| *d)
    }
}

/// Theme colors used to resolve [`TermColor`]s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    pub ansi: [[u8; 4]; 16],
    pub fg: [u8; 4],
    pub bg: [u8; 4],
}

impl Default for Palette {
    /// A dark theme in the spirit of common IDE defaults.
    fn default() -> Self {
        let c = |r, g, b| [r, g, b, 255];
        Palette {
            ansi: [
                c(0, 0, 0),
                c(205, 49, 49),
                c(13, 188, 121),
                c(229, 229, 16),
                c(36, 114, 200),
                c(188, 63, 188),
                c(17, 168, 205),
                c(229, 229, 229),
                c(102, 102, 102),
                c(241, 76, 76),
                c(35, 209, 139),
                c(245, 245, 67),
                c(59, 142, 234),
                c(214, 112, 214),
                c(41, 184, 219),
                c(255, 255, 255),
            ],
            fg: c(204, 204, 204),
            bg: c(30, 30, 30),
        }
    }
}

impl Palette {
    pub fn resolve(&self, color: TermColor) -> [u8; 4] {
        match color {
            TermColor::Foreground => self.fg,
            TermColor::Background => self.bg,
            TermColor::Ansi(i) => self.ansi[(i & 15) as usize],
            TermColor::Indexed(i) => self.indexed(i),
            TermColor::Rgb(r, g, b) => [r, g, b, 255],
        }
    }

    /// xterm 256-color lookup (0..=15 from the theme, 16..=231 cube, 232.. ramp).
    pub fn indexed(&self, i: u8) -> [u8; 4] {
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let n = i - 16;
                let lvl = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                [lvl(n / 36), lvl((n / 6) % 6), lvl(n % 6), 255]
            }
            _ => {
                let v = 8 + (i - 232) * 10;
                [v, v, v, 255]
            }
        }
    }

    /// Resolves a cell's final (fg, bg): applies inverse, dim and hidden.
    pub fn resolve_cell(&self, cell: &Cell) -> ([u8; 4], [u8; 4]) {
        let mut fg = self.resolve(cell.fg);
        let mut bg = self.resolve(cell.bg);
        if cell.flags.contains(CellFlags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if cell.flags.contains(CellFlags::DIM) {
            for i in 0..3 {
                fg[i] = ((fg[i] as u16 * 2 + bg[i] as u16) / 3) as u8;
            }
        }
        if cell.flags.contains(CellFlags::HIDDEN) {
            fg = bg;
        }
        (fg, bg)
    }
}
