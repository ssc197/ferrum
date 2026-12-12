//! Compact encoding of one terminal row (the `cells` of a `TermRowW`).
//!
//! ```text
//! row   = run_count:u16 run* zw_count:u16 zw*
//! run   = fg:color bg:color flags:u16 n:u16 text_len:u16 text[text_len]   (n chars of UTF-8)
//! zw    = col:u16 len:u16 utf8        (zero-width combining chars after column `col`)
//! color = 0 fg | 1 bg | 2 ansi:u8 | 3 indexed:u8 | 4 r:u8 g:u8 b:u8
//! ```
//!
//! Cells after the last run are blank (space, default colors, no flags), so a mostly
//! empty screen costs a few bytes per row and a full 80x24 screen of plain text about 2 KB.

use crate::wire::{DecodeError, Reader, Result, Wire};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorW {
    Fg,
    Bg,
    Ansi(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// A cell as the encoder sees it.
#[derive(Clone, Copy, Debug)]
pub struct CellRef<'a> {
    pub ch: char,
    pub zerowidth: &'a [char],
    pub fg: ColorW,
    pub bg: ColorW,
    pub flags: u16,
}

/// A decoded cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellW {
    pub ch: char,
    pub zerowidth: Vec<char>,
    pub fg: ColorW,
    pub bg: ColorW,
    pub flags: u16,
}

impl Default for CellW {
    fn default() -> Self {
        CellW { ch: ' ', zerowidth: Vec::new(), fg: ColorW::Fg, bg: ColorW::Bg, flags: 0 }
    }
}

fn put_color(c: ColorW, w: &mut Vec<u8>) {
    match c {
        ColorW::Fg => w.push(0),
        ColorW::Bg => w.push(1),
        ColorW::Ansi(i) => w.extend_from_slice(&[2, i]),
        ColorW::Indexed(i) => w.extend_from_slice(&[3, i]),
        ColorW::Rgb(r, g, b) => w.extend_from_slice(&[4, r, g, b]),
    }
}

fn get_color(r: &mut Reader<'_>) -> Result<ColorW> {
    Ok(match u8::get(r)? {
        0 => ColorW::Fg,
        1 => ColorW::Bg,
        2 => ColorW::Ansi(u8::get(r)?),
        3 => ColorW::Indexed(u8::get(r)?),
        4 => ColorW::Rgb(u8::get(r)?, u8::get(r)?, u8::get(r)?),
        _ => return Err(DecodeError::Invalid("color")),
    })
}

fn blank(c: &CellRef<'_>) -> bool {
    c.ch == ' ' && c.zerowidth.is_empty() && c.fg == ColorW::Fg && c.bg == ColorW::Bg && c.flags == 0
}

/// Encode one row (at most `u16::MAX` cells are meaningful).
pub fn encode_row(cells: &[CellRef<'_>], out: &mut Vec<u8>) {
    let len = cells.iter().rposition(|c| !blank(c)).map_or(0, |i| i + 1).min(u16::MAX as usize);
    let cells = &cells[..len];
    let count_at = out.len();
    out.extend_from_slice(&[0, 0]);
    let mut runs: u16 = 0;
    let mut i = 0;
    let mut text = String::new();
    while i < cells.len() {
        let a = cells[i];
        let mut j = i;
        text.clear();
        while j < cells.len() && j - i < u16::MAX as usize {
            let c = cells[j];
            if c.fg != a.fg || c.bg != a.bg || c.flags != a.flags {
                break;
            }
            if text.len() + 4 > u16::MAX as usize {
                break;
            }
            text.push(c.ch);
            j += 1;
        }
        put_color(a.fg, out);
        put_color(a.bg, out);
        out.extend_from_slice(&a.flags.to_le_bytes());
        out.extend_from_slice(&((j - i) as u16).to_le_bytes());
        out.extend_from_slice(&(text.len() as u16).to_le_bytes());
        out.extend_from_slice(text.as_bytes());
        runs += 1;
        i = j;
    }
    out[count_at..count_at + 2].copy_from_slice(&runs.to_le_bytes());
    let zw: Vec<(usize, &[char])> = cells.iter().enumerate().filter(|(_, c)| !c.zerowidth.is_empty()).map(|(i, c)| (i, c.zerowidth)).collect();
    out.extend_from_slice(&(zw.len() as u16).to_le_bytes());
    for (col, chars) in zw {
        let s: String = chars.iter().take(16).collect();
        out.extend_from_slice(&(col as u16).to_le_bytes());
        out.extend_from_slice(&(s.len() as u16).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
}

/// Decode a row into exactly `cols` cells (`set(col, cell)` is called for every column).
pub fn decode_row(b: &[u8], cols: usize, mut set: impl FnMut(usize, CellW)) -> Result<()> {
    let mut r = Reader::new(b);
    let runs = u16::get(&mut r)?;
    let mut col = 0usize;
    let mut row: Vec<CellW> = Vec::with_capacity(cols.min(4096));
    for _ in 0..runs {
        let fg = get_color(&mut r)?;
        let bg = get_color(&mut r)?;
        let flags = u16::get(&mut r)?;
        let n = u16::get(&mut r)? as usize;
        let tl = u16::get(&mut r)? as usize;
        let text = std::str::from_utf8(r.take(tl)?).map_err(|_| DecodeError::Invalid("utf-8"))?;
        let mut got = 0;
        for ch in text.chars() {
            got += 1;
            if col < cols {
                row.push(CellW { ch, zerowidth: Vec::new(), fg, bg, flags });
            }
            col += 1;
        }
        if got != n {
            return Err(DecodeError::Invalid("run length"));
        }
    }
    let zws = u16::get(&mut r)?;
    for _ in 0..zws {
        let c = u16::get(&mut r)? as usize;
        let l = u16::get(&mut r)? as usize;
        let s = std::str::from_utf8(r.take(l)?).map_err(|_| DecodeError::Invalid("utf-8"))?;
        if let Some(cell) = row.get_mut(c) {
            cell.zerowidth = s.chars().take(16).collect();
        }
    }
    for (i, c) in row.into_iter().enumerate() {
        set(i, c);
    }
    for i in col.min(cols)..cols {
        set(i, CellW::default());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let zw = ['\u{301}'];
        let cells: Vec<CellRef> = "héllo   x  "
            .chars()
            .enumerate()
            .map(|(i, ch)| CellRef {
                ch,
                zerowidth: if i == 1 { &zw } else { &[] },
                fg: if i < 5 { ColorW::Rgb(1, 2, 3) } else { ColorW::Fg },
                bg: ColorW::Bg,
                flags: if i == 8 { 1 } else { 0 },
            })
            .collect();
        let mut b = Vec::new();
        encode_row(&cells, &mut b);
        let mut out = vec![CellW::default(); 12];
        decode_row(&b, 12, |i, c| out[i] = c).unwrap();
        for (i, c) in cells.iter().enumerate() {
            assert_eq!(out[i].ch, c.ch);
            assert_eq!(out[i].fg, c.fg);
            assert_eq!(out[i].flags, c.flags);
            assert_eq!(out[i].zerowidth, c.zerowidth.to_vec());
        }
        assert_eq!(out[11], CellW::default());
        // Narrower target: extra cells dropped, no panic.
        decode_row(&b, 3, |i, _| assert!(i < 3)).unwrap();
        // Blank row: 4 bytes.
        let blank: Vec<CellRef> = (0..80).map(|_| CellRef { ch: ' ', zerowidth: &[], fg: ColorW::Fg, bg: ColorW::Bg, flags: 0 }).collect();
        let mut e = Vec::new();
        encode_row(&blank, &mut e);
        assert_eq!(e.len(), 4);
    }
}
