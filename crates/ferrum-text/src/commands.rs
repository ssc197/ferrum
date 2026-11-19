//! Editor commands operating on `(&mut Buffer, &mut SelectionSet)`.
//!
//! Every command is multi-cursor aware. Every command that edits produces exactly
//! one undo step (typing and deleting merge with the previous step according to
//! the buffer's grouping rules) and records the selections before/after so undo
//! and redo can restore them. Movement commands never touch the history; they
//! simply change the selections, which also ends any typing group.

use std::ops::Range;

use crate::buffer::{Buffer, IndentStyle, TextEdit};
use crate::chars::{
    self, CharClass, char_class, leading_whitespace_len, next_cluster_boundary, normalize_newlines,
    prev_cluster_boundary,
};
use crate::history::EditKind;
use crate::search::{Finder, SearchOptions};
use crate::buffer::Point;
use crate::selection::{Bias, Selection, SelectionSet, map_offset};

/// Behaviour switches for typing commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditConfig {
    pub auto_indent: bool,
    pub auto_close_brackets: bool,
    pub auto_close_quotes: bool,
    /// Typing an opener/quote with a non-empty selection wraps the selection.
    pub auto_surround: bool,
    /// Bracket pairs used for auto-close, type-over and pair deletion.
    pub pairs: Vec<(char, char)>,
    pub quotes: Vec<char>,
}

impl Default for EditConfig {
    fn default() -> Self {
        EditConfig {
            auto_indent: true,
            auto_close_brackets: true,
            auto_close_quotes: true,
            auto_surround: true,
            pairs: vec![('(', ')'), ('[', ']'), ('{', '}')],
            quotes: vec!['"', '\'', '`'],
        }
    }
}

impl EditConfig {
    fn closer_for(&self, open: char) -> Option<char> {
        if self.quotes.contains(&open) {
            return Some(open);
        }
        self.pairs.iter().find(|p| p.0 == open).map(|p| p.1)
    }

    fn is_closer(&self, c: char) -> bool {
        self.pairs.iter().any(|p| p.1 == c)
    }
}

/// Clipboard payload produced by [`copy`] / [`cut`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardText {
    pub text: String,
    /// Copied from empty selections (whole lines); pasting it with empty
    /// selections inserts above the current line, like VS Code.
    pub whole_line: bool,
}

// ======================================================================= helpers

/// A replacement produced for one selection, with the resulting selection given
/// relative to the start of the replacement in the new text.
struct Change {
    range: Range<usize>,
    text: String,
    /// (anchor, head) relative to `range.start` after the edit; `None` maps the old
    /// selection through the edits.
    sel: Option<(usize, usize)>,
}

impl Change {
    fn new(range: Range<usize>, text: impl Into<String>, anchor: usize, head: usize) -> Self {
        Change { range, text: text.into(), sel: Some((anchor, head)) }
    }

    fn caret_after(range: Range<usize>, text: impl Into<String>) -> Self {
        let text = text.into();
        let n = text.len();
        Change { range, text, sel: Some((n, n)) }
    }
}

/// Apply one optional change per selection as a single undo step.
fn apply_changes(
    buf: &mut Buffer,
    sels: &mut SelectionSet,
    kind: EditKind,
    mut f: impl FnMut(&Buffer, &Selection) -> Option<Change>,
) {
    let before = sels.clone();
    let mut changes: Vec<(usize, Change)> = Vec::with_capacity(before.len());
    for (i, s) in before.iter().enumerate() {
        if let Some(mut c) = f(buf, s) {
            c.text = normalize_newlines(&c.text).into_owned();
            changes.push((i, c));
        }
    }
    if changes.is_empty() {
        return;
    }
    changes.sort_by_key(|(_, c)| (c.range.start, c.range.end));
    let mut kept: Vec<(usize, Change)> = Vec::with_capacity(changes.len());
    for (i, c) in changes {
        if let Some((_, last)) = kept.last()
            && c.range.start < last.range.end
        {
            continue; // overlapping with a previous cursor's change: drop
        }
        kept.push((i, c));
    }
    let edits: Vec<(Range<usize>, &str)> = kept.iter().map(|(_, c)| (c.range.clone(), c.text.as_str())).collect();
    let te = buf.edit_with_selections(&edits, kind, &before);
    let mut new_sels: Vec<Option<Selection>> = vec![None; before.len()];
    let mut delta: isize = 0;
    for (i, c) in &kept {
        let start = (c.range.start as isize + delta) as usize;
        if let Some((a, h)) = c.sel {
            new_sels[*i] = Some(Selection::new(start + a, start + h));
        }
        delta += c.text.len() as isize - c.range.len() as isize;
    }
    let out: Vec<Selection> = before
        .iter()
        .zip(new_sels)
        .map(|(old, new)| new.unwrap_or_else(|| old.map_through(&te)))
        .collect();
    sels.replace(out, before.primary_index());
    sels.clip(buf);
    buf.set_selections_after(sels);
}

/// Apply arbitrary edits as one undo step, then compute selections from the result.
fn commit(
    buf: &mut Buffer,
    sels: &mut SelectionSet,
    kind: EditKind,
    edits: &[(Range<usize>, String)],
    after: impl FnOnce(&Buffer, &SelectionSet, &[TextEdit]) -> SelectionSet,
) {
    let before = sels.clone();
    let te = buf.edit_with_selections(edits, kind, &before);
    if te.is_empty() {
        return;
    }
    let mut new = after(buf, &before, &te);
    new.clip(buf);
    *sels = new;
    buf.set_selections_after(sels);
}

fn map_all(sels: &SelectionSet, te: &[TextEdit]) -> SelectionSet {
    let mut s = sels.clone();
    s.map_through(te);
    s
}

/// Rows covered by a selection; a multi-line selection ending at column 0 does not
/// include that last row.
fn rows_of(buf: &Buffer, s: &Selection) -> (u32, u32) {
    let a = buf.offset_to_point(s.start());
    let b = buf.offset_to_point(s.end());
    if b.row > a.row && b.col == 0 { (a.row, b.row - 1) } else { (a.row, b.row) }
}

/// Merged, sorted row blocks for all selections. `adjacent` also merges blocks
/// that touch (needed when moving lines).
fn row_blocks(buf: &Buffer, sels: &SelectionSet, adjacent: bool) -> Vec<(u32, u32)> {
    let mut blocks: Vec<(u32, u32)> = Vec::new();
    for s in sels.iter() {
        let (a, b) = rows_of(buf, s);
        if let Some(last) = blocks.last_mut() {
            let touch = if adjacent { a <= last.1 + 1 } else { a <= last.1 };
            if touch {
                last.1 = last.1.max(b);
                continue;
            }
        }
        blocks.push((a, b));
    }
    blocks
}

/// Sorted unique rows covered by all selections.
fn covered_rows(buf: &Buffer, sels: &SelectionSet) -> Vec<u32> {
    let mut rows = Vec::new();
    for (a, b) in row_blocks(buf, sels, false) {
        rows.extend(a..=b);
    }
    rows
}

/// Small text window around `offset` for cluster computations.
fn window(buf: &Buffer, offset: usize) -> (String, usize) {
    const R: usize = 64;
    let s = buf.clip_offset(offset.saturating_sub(R));
    let e = buf.clip_offset_forward(offset + R);
    (buf.slice(s..e).into_owned(), s)
}

/// Offset of the next cluster boundary after `offset` (an offset inside a char
/// counts as that char's start).
pub fn next_boundary(buf: &Buffer, offset: usize) -> usize {
    if offset >= buf.len_bytes() {
        return buf.len_bytes();
    }
    let offset = buf.clip_offset(offset);
    let (w, base) = window(buf, offset);
    base + next_cluster_boundary(&w, offset - base)
}

/// Offset of the previous cluster boundary before `offset` (an offset inside a
/// char counts as that char's end).
pub fn prev_boundary(buf: &Buffer, offset: usize) -> usize {
    if offset == 0 {
        return 0;
    }
    let offset = buf.clip_offset_forward(offset);
    let (w, base) = window(buf, offset);
    base + prev_cluster_boundary(&w, offset - base)
}

/// VS Code `cursorWordStartLeft` target.
pub fn word_left_target(buf: &Buffer, offset: usize) -> usize {
    let offset = buf.clip_offset(offset);
    let p = buf.offset_to_point(offset);
    let off = if p.col == 0 {
        if p.row == 0 {
            return 0;
        }
        buf.line_end(p.row - 1)
    } else {
        offset
    };
    let (text, base) = buf.line_context(off);
    base + chars::prev_word_start(&text, off - base).unwrap_or(0)
}

/// VS Code `cursorWordEndRight` target.
pub fn word_right_target(buf: &Buffer, offset: usize) -> usize {
    let offset = buf.clip_offset(offset);
    let p = buf.offset_to_point(offset);
    let off = if offset == buf.line_end(p.row) {
        if p.row >= buf.max_row() {
            return buf.len_bytes();
        }
        buf.line_start(p.row + 1)
    } else {
        offset
    };
    let (text, base) = buf.line_context(off);
    match chars::next_word_end(&text, off - base) {
        Some(c) => base + c,
        None => base + text.len(),
    }
}

// ======================================================================= typing

/// Auto-close only happens when the next char is one of these (or whitespace /
/// a quote / end of text), like VS Code's `autoCloseBefore`.
const AUTO_CLOSE_BEFORE: &str = ";:.,=}])>";

/// Type `text` at every selection. A single `"\n"` goes through [`newline`]; a
/// single opener/quote/closer applies auto-close, auto-surround and type-over.
pub fn insert_text(buf: &mut Buffer, sels: &mut SelectionSet, text: &str, cfg: &EditConfig) {
    sels.clip(buf);
    if text == "\n" || text == "\r\n" {
        newline(buf, sels, cfg);
        return;
    }
    let text = normalize_newlines(text).into_owned();
    let mut it = text.chars();
    let single = match (it.next(), it.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    };
    apply_changes(buf, sels, EditKind::Insert, |buf, s| {
        let r = s.range();
        if let Some(ch) = single {
            let is_quote = cfg.quotes.contains(&ch);
            let auto = if is_quote { cfg.auto_close_quotes } else { cfg.auto_close_brackets };
            let next = buf.char_at(s.head);
            let prev = buf.char_before(s.start());
            // type-over a closer (or closing quote) that is already there
            if s.is_empty() && auto && (cfg.is_closer(ch) || is_quote) && next == Some(ch) {
                let n = ch.len_utf8();
                return Some(Change { range: s.head..s.head, text: String::new(), sel: Some((n, n)) });
            }
            if let Some(close) = cfg.closer_for(ch) {
                if !s.is_empty() && cfg.auto_surround && auto {
                    let inner = buf.slice(r.clone()).into_owned();
                    let n = ch.len_utf8();
                    let t = format!("{ch}{inner}{close}");
                    let (a, h) = if s.is_reversed() { (n + inner.len(), n) } else { (n, n + inner.len()) };
                    return Some(Change::new(r, t, a, h));
                }
                let next_ok = next.is_none_or(|c| c.is_whitespace() || AUTO_CLOSE_BEFORE.contains(c) || cfg.quotes.contains(&c));
                let prev_ok = !is_quote || prev.is_none_or(|c| char_class(c) != CharClass::Word && c != ch);
                if auto && s.is_empty() && next_ok && prev_ok {
                    let n = ch.len_utf8();
                    return Some(Change::new(r, format!("{ch}{close}"), n, n));
                }
            }
        }
        Some(Change::caret_after(r, text.clone()))
    });
}

/// Insert a newline with auto-indent: copies the current line's indentation, adds
/// one level after `{ [ ( :`, and splits an empty bracket pair onto three lines.
pub fn newline(buf: &mut Buffer, sels: &mut SelectionSet, cfg: &EditConfig) {
    sels.clip(buf);
    let unit = buf.indent_unit();
    apply_changes(buf, sels, EditKind::Insert, |buf, s| {
        let r = s.range();
        if !cfg.auto_indent {
            return Some(Change::caret_after(r, "\n"));
        }
        // Only the indentation and the last non-blank char before the caret are
        // needed: never materialize the (possibly huge) line.
        let ls = buf.line_start(buf.row_of(r.start));
        let head = buf.rope().byte_slice(ls..r.start);
        let indent: String = head.chars().take_while(|&c| chars::is_indent_whitespace(c)).collect();
        let indent = indent.as_str();
        let last = head.chars_at(head.len_chars()).reversed().find(|c| !c.is_whitespace());
        let opens = matches!(last, Some('{' | '[' | '(' | ':'));
        let next = buf.char_at(r.end);
        let between = match (last, next) {
            (Some(o), Some(c)) => cfg.pairs.iter().any(|p| p.0 == o && p.1 == c),
            _ => false,
        };
        if between {
            let first = format!("\n{indent}{unit}");
            let n = first.len();
            return Some(Change::new(r, format!("{first}\n{indent}"), n, n));
        }
        let extra = if opens { unit.as_str() } else { "" };
        Some(Change::caret_after(r, format!("\n{indent}{extra}")))
    });
}

/// Insert one indentation level at each caret (spaces up to the next tab stop), or
/// indent the lines when any selection spans several lines.
pub fn tab(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    if sels.iter().any(|s| buf.row_of(s.start()) != buf.row_of(s.end())) {
        indent_lines(buf, sels);
        return;
    }
    let style = buf.indent;
    apply_changes(buf, sels, EditKind::Insert, |buf, s| {
        let text = match style {
            IndentStyle::Tabs => "\t".to_string(),
            IndentStyle::Spaces(n) => {
                let n = n.max(1);
                let col = buf.display_col_of(s.start());
                " ".repeat((n - col % n) as usize)
            }
        };
        Some(Change::caret_after(s.range(), text))
    });
}

// ======================================================================= deleting

/// Backspace: deletes the selection, else an empty auto-closed pair around the
/// caret, else back to the previous tab stop inside leading spaces, else one cluster.
pub fn backspace(buf: &mut Buffer, sels: &mut SelectionSet, cfg: &EditConfig) {
    sels.clip(buf);
    let style = buf.indent;
    apply_changes(buf, sels, EditKind::Delete, |buf, s| {
        if !s.is_empty() {
            return Some(Change::new(s.range(), "", 0, 0));
        }
        let off = s.head;
        if off == 0 {
            return None;
        }
        let prev = buf.char_before(off);
        let next = buf.char_at(off);
        if let (Some(p), Some(n)) = (prev, next) {
            let pair = (cfg.auto_close_brackets && cfg.pairs.iter().any(|x| x.0 == p && x.1 == n))
                || (cfg.auto_close_quotes && p == n && cfg.quotes.contains(&p));
            if pair {
                let start = off - p.len_utf8();
                return Some(Change::new(start..off + n.len_utf8(), "", 0, 0));
            }
        }
        let pt = buf.offset_to_point(off);
        if let IndentStyle::Spaces(n) = style
            && pt.col > 0
        {
            let line_start = buf.line_start(pt.row);
            if buf.rope().byte_slice(line_start..off).bytes().all(|b| b == b' ') {
                let n = n.max(1) as usize;
                let col = pt.col as usize;
                let target = (col - 1) / n * n;
                return Some(Change::new(line_start + target..off, "", 0, 0));
            }
        }
        let start = prev_boundary(buf, off);
        Some(Change::new(start..off, "", 0, 0))
    });
}

/// Delete the selection or the cluster after the caret.
pub fn delete_forward(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    apply_changes(buf, sels, EditKind::Delete, |buf, s| {
        if !s.is_empty() {
            return Some(Change::new(s.range(), "", 0, 0));
        }
        if s.head >= buf.len_bytes() {
            return None;
        }
        Some(Change::new(s.head..next_boundary(buf, s.head), "", 0, 0))
    });
}

/// Ctrl+Backspace.
pub fn delete_word_left(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    apply_changes(buf, sels, EditKind::Other, |buf, s| {
        if !s.is_empty() {
            return Some(Change::new(s.range(), "", 0, 0));
        }
        let off = s.head;
        let p = buf.offset_to_point(off);
        if p.col == 0 {
            return (off > 0).then(|| Change::new(off - 1..off, "", 0, 0));
        }
        let line_start = buf.line_start(p.row);
        let before = buf.rope().byte_slice(line_start..off);
        let ws = before.bytes_at(before.len_bytes()).reversed().take_while(|&b| b == b' ' || b == b'\t').count();
        let start = if ws >= 2 { off - ws } else { word_left_target(buf, off) };
        Some(Change::new(start..off, "", 0, 0))
    });
}

/// Ctrl+Delete.
pub fn delete_word_right(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    apply_changes(buf, sels, EditKind::Other, |buf, s| {
        if !s.is_empty() {
            return Some(Change::new(s.range(), "", 0, 0));
        }
        let off = s.head;
        let p = buf.offset_to_point(off);
        let line_end = buf.line_end(p.row);
        if off == line_end {
            return (off < buf.len_bytes()).then(|| Change::new(off..off + 1, "", 0, 0));
        }
        let ws = buf.rope().byte_slice(off..line_end).bytes().take_while(|&b| b == b' ' || b == b'\t').count();
        let end = if ws >= 2 { off + ws } else { word_right_target(buf, off) };
        Some(Change::new(off..end, "", 0, 0))
    });
}

/// Delete the lines touched by each selection (Ctrl+Shift+K). The caret keeps its
/// column on the line that moves up.
pub fn delete_line(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let blocks = row_blocks(buf, sels, true);
    let max = buf.max_row();
    let mut edits = Vec::new();
    for &(a, b) in &blocks {
        let r = if b < max {
            buf.line_start(a)..buf.line_start(b + 1)
        } else if a > 0 {
            buf.line_end(a - 1)..buf.len_bytes()
        } else {
            0..buf.len_bytes()
        };
        edits.push((r, String::new()));
    }
    let cols: Vec<u32> = sels.iter().map(|s| buf.offset_to_point(s.head).col).collect();
    commit(buf, sels, EditKind::Other, &edits, |buf, before, te| {
        let out: Vec<Selection> = before
            .iter()
            .zip(cols)
            .map(|(s, col)| {
                let o = map_offset(s.head, te, Bias::Left);
                let row = buf.row_of(o);
                Selection::cursor(buf.point_to_offset(Point::new(row, col)))
            })
            .collect();
        SelectionSet::from_vec(out, before.primary_index())
    });
}

// ======================================================================= movement

fn move_each(buf: &Buffer, sels: &mut SelectionSet, select: bool, mut f: impl FnMut(&Buffer, &Selection) -> (usize, Option<u32>)) {
    let out: Vec<Selection> = sels
        .iter()
        .map(|s| {
            let (head, goal) = f(buf, s);
            if select { Selection { anchor: s.anchor, head, goal_col: goal } } else { Selection::cursor(head).with_goal(goal) }
        })
        .collect();
    let p = sels.primary_index();
    sels.replace(out, p);
}

pub fn move_left(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| {
        if !select && !s.is_empty() { (s.start(), None) } else { (prev_boundary(buf, s.head), None) }
    });
}

pub fn move_right(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| {
        if !select && !s.is_empty() { (s.end(), None) } else { (next_boundary(buf, s.head), None) }
    });
}

fn vertical(buf: &Buffer, s: &Selection, delta: i64) -> (usize, Option<u32>) {
    let p = buf.offset_to_point(s.head);
    let goal = s.goal_col.unwrap_or_else(|| buf.display_col_of(s.head));
    let target = p.row as i64 + delta;
    if target < 0 {
        return (0, Some(goal));
    }
    if target > buf.max_row() as i64 {
        return (buf.len_bytes(), Some(goal));
    }
    (buf.offset_at_display_col(target as u32, goal), Some(goal))
}

pub fn move_up(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| vertical(buf, s, -1));
}

pub fn move_down(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| vertical(buf, s, 1));
}

/// Move up by `lines` (the viewport height).
pub fn page_up(buf: &Buffer, sels: &mut SelectionSet, lines: u32, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| {
        let row = buf.offset_to_point(s.head).row;
        if row == 0 {
            return (0, s.goal_col);
        }
        vertical(buf, s, -(lines.min(row) as i64))
    });
}

/// Move down by `lines` (the viewport height).
pub fn page_down(buf: &Buffer, sels: &mut SelectionSet, lines: u32, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| {
        let row = buf.offset_to_point(s.head).row;
        if row >= buf.max_row() {
            return (buf.len_bytes(), s.goal_col);
        }
        vertical(buf, s, lines.min(buf.max_row() - row) as i64)
    });
}

pub fn move_word_left(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| (word_left_target(buf, s.head), None));
}

pub fn move_word_right(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| (word_right_target(buf, s.head), None));
}

/// Smart Home: first non-whitespace char, or column 0 when already there.
pub fn move_line_start(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| {
        let p = buf.offset_to_point(s.head);
        let start = buf.line_start(p.row);
        let first = buf.first_non_whitespace_col(p.row);
        if p.col as usize == first { (start, None) } else { (start + first, None) }
    });
}

pub fn move_line_end(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, s| (buf.line_end(buf.row_of(s.head)), Some(u32::MAX)));
}

pub fn move_doc_start(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |_, _| (0, None));
    if !select {
        sels.collapse_to_primary();
    }
}

pub fn move_doc_end(buf: &Buffer, sels: &mut SelectionSet, select: bool) {
    sels.clip(buf);
    move_each(buf, sels, select, |buf, _| (buf.len_bytes(), None));
    if !select {
        sels.collapse_to_primary();
    }
}

// ======================================================================= selection

pub fn select_all(buf: &Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    sels.set_single(Selection::new(0, buf.len_bytes()));
}

/// Expand each selection to whole lines (including the newline); repeating extends
/// by one more line.
pub fn select_line(buf: &Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let max = buf.max_row();
    let end_of = |row: u32| if row < max { buf.line_start(row + 1) } else { buf.len_bytes() };
    let out: Vec<Selection> = sels
        .iter()
        .map(|s| {
            let a = buf.offset_to_point(s.start());
            let b = buf.offset_to_point(s.end());
            let full = !s.is_empty() && a.col == 0 && (b.col == 0 || s.end() == buf.len_bytes());
            let start = buf.line_start(a.row);
            let end = if full {
                if b.col == 0 { end_of(b.row) } else { s.end() }
            } else {
                end_of(b.row)
            };
            Selection::new(start, end)
        })
        .collect();
    let p = sels.primary_index();
    sels.replace(out, p);
}

/// Select the word under each caret (non-empty selections are kept).
pub fn select_word(buf: &Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let out: Vec<Selection> = sels
        .iter()
        .map(|s| {
            if !s.is_empty() {
                return *s;
            }
            match buf.word_range_at(s.head) {
                Some(r) => Selection::new(r.start, r.end),
                None => *s,
            }
        })
        .collect();
    let p = sels.primary_index();
    sels.replace(out, p);
}

/// Ctrl+D. With only carets: select the word under each. Otherwise add the next
/// occurrence (case-sensitive, wrapping) of the primary selection's text that is
/// not already selected, and make it primary. Returns false when nothing changed.
pub fn add_next_occurrence(buf: &Buffer, sels: &mut SelectionSet) -> bool {
    sels.clip(buf);
    if sels.iter().all(Selection::is_empty) {
        let before = sels.clone();
        select_word(buf, sels);
        return *sels != before;
    }
    let primary = sels.primary();
    let needle = if primary.is_empty() {
        match buf.word_range_at(primary.head) {
            Some(r) => buf.slice(r).into_owned(),
            None => return false,
        }
    } else {
        buf.slice(primary.range()).into_owned()
    };
    let Ok(finder) = Finder::new(&needle, SearchOptions { case_sensitive: true, whole_word: false, regex: false }) else {
        return false;
    };
    let mut from = primary.end();
    let mut wrapped = false;
    loop {
        let Some(m) = finder.find_next(buf, from) else { return false };
        if m.start < from {
            if wrapped {
                return false;
            }
            wrapped = true;
        }
        let taken = sels.iter().any(|s| s.start() < m.end && m.start < s.end());
        if !taken {
            sels.push(Selection::new(m.start, m.end));
            return true;
        }
        if wrapped && m.start >= primary.start() {
            return false;
        }
        from = m.end;
        if from >= buf.len_bytes() {
            from = 0;
            if wrapped {
                return false;
            }
            wrapped = true;
        }
    }
}

/// Ctrl+Shift+L: select every occurrence of the primary selection's text (or of
/// the word under the caret).
pub fn select_all_occurrences(buf: &Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let primary = sels.primary();
    let (range, whole_word) = if primary.is_empty() {
        match buf.word_range_at(primary.head) {
            Some(r) => (r, true),
            None => return,
        }
    } else {
        (primary.range(), false)
    };
    let needle = buf.slice(range.clone()).into_owned();
    let Ok(finder) = Finder::new(&needle, SearchOptions { case_sensitive: true, whole_word, regex: false }) else {
        return;
    };
    let matches = finder.find_all(buf);
    if matches.is_empty() {
        return;
    }
    let p = matches.iter().position(|m| m.start <= range.start && range.start < m.end.max(m.start + 1)).unwrap_or(0);
    let out = matches.into_iter().map(|m| Selection::new(m.start, m.end)).collect();
    sels.replace(out, p);
}

fn add_cursor_vertical(buf: &Buffer, sels: &mut SelectionSet, delta: i64) {
    let mut out: Vec<Selection> = sels.as_slice().to_vec();
    let mut new_primary = None;
    for (i, s) in sels.iter().enumerate() {
        let p = buf.offset_to_point(s.head);
        let target = p.row as i64 + delta;
        if target < 0 || target > buf.max_row() as i64 {
            continue;
        }
        let goal = s.goal_col.unwrap_or_else(|| buf.display_col_of(s.head));
        let off = buf.offset_at_display_col(target as u32, goal);
        out.push(Selection::cursor(off).with_goal(Some(goal)));
        if i == sels.primary_index() {
            new_primary = Some(out.len() - 1);
        }
    }
    let p = new_primary.unwrap_or(sels.primary_index());
    sels.replace(out, p);
}

/// Ctrl+Alt+Up.
pub fn add_cursor_above(buf: &Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    add_cursor_vertical(buf, sels, -1);
}

/// Ctrl+Alt+Down.
pub fn add_cursor_below(buf: &Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    add_cursor_vertical(buf, sels, 1);
}

// ======================================================================= line ops

/// Indent every non-empty line touched by the selections by one level.
pub fn indent_lines(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let unit = buf.indent_unit();
    let edits: Vec<(Range<usize>, String)> = covered_rows(buf, sels)
        .into_iter()
        .filter(|&r| buf.line_len(r) > 0)
        .map(|r| {
            let s = buf.line_start(r);
            (s..s, unit.clone())
        })
        .collect();
    commit(buf, sels, EditKind::Other, &edits, |_, before, te| map_all(before, te));
}

/// Remove up to one level of indentation from every line touched.
pub fn outdent_lines(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let width = buf.indent.width(buf.tab_width) as usize;
    let edits: Vec<(Range<usize>, String)> = covered_rows(buf, sels)
        .into_iter()
        .filter_map(|r| {
            let line = buf.line(r);
            let n = if line.starts_with('\t') {
                1
            } else {
                let spaces = line.bytes().take(width).take_while(|&b| b == b' ').count();
                if spaces < width && line.as_bytes().get(spaces) == Some(&b'\t') { spaces + 1 } else { spaces }
            };
            (n > 0).then(|| {
                let s = buf.line_start(r);
                (s..s + n, String::new())
            })
        })
        .collect();
    commit(buf, sels, EditKind::Other, &edits, |_, before, te| map_all(before, te));
}

/// Toggle a line comment (`prefix` like `"//"` or `"#"`) on all touched lines. If
/// every non-blank line is commented, uncomment; otherwise comment at the minimum
/// indentation.
pub fn toggle_line_comment(buf: &mut Buffer, sels: &mut SelectionSet, prefix: &str) {
    sels.clip(buf);
    if prefix.is_empty() {
        return;
    }
    // One definition of whitespace throughout: indentation is spaces/tabs only
    // (`chars::leading_whitespace_len`), and a line is blank when it is nothing
    // but indentation. Per line only (indent length, text right after it) is read.
    struct LineHead {
        row: u32,
        ws: usize,
        blank: bool,
        /// Up to `prefix.len() + 1` bytes after the indentation.
        after: String,
    }
    let heads: Vec<LineHead> = covered_rows(buf, sels)
        .into_iter()
        .map(|row| {
            let ls = buf.line_start(row);
            let line = buf.line_slice(row);
            let ws = line.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
            let end = buf.clip_offset_forward(ls + (ws + prefix.len() + 1).min(line.len_bytes())) - ls;
            let after = line.byte_slice(ws..end.clamp(ws, line.len_bytes())).to_string();
            LineHead { row, ws, blank: ws == line.len_bytes(), after }
        })
        .collect();
    let non_blank: Vec<&LineHead> = heads.iter().filter(|h| !h.blank).collect();
    let targets: Vec<&LineHead> = if non_blank.is_empty() { heads.iter().collect() } else { non_blank };
    let all_commented = targets.iter().all(|h| h.after.starts_with(prefix));
    let mut edits = Vec::new();
    if all_commented && !targets.iter().all(|h| h.blank) {
        for h in &targets {
            let mut n = prefix.len();
            if h.after[n..].starts_with(' ') {
                n += 1;
            }
            let s = buf.line_start(h.row) + h.ws;
            edits.push((s..s + n, String::new()));
        }
    } else {
        let min_ws = targets.iter().map(|h| h.ws).min().unwrap_or(0);
        for h in &targets {
            let s = buf.line_start(h.row) + min_ws;
            edits.push((s..s, format!("{prefix} ")));
        }
    }
    commit(buf, sels, EditKind::Other, &edits, |_, before, te| map_all(before, te));
}

/// Toggle a block comment around each selection. Carets get `open|close`.
/// A selection already wrapped (inside or immediately around) is unwrapped.
pub fn toggle_block_comment(buf: &mut Buffer, sels: &mut SelectionSet, open: &str, close: &str) {
    sels.clip(buf);
    if open.is_empty() || close.is_empty() {
        return;
    }
    apply_changes(buf, sels, EditKind::Other, |buf, s| {
        let r = s.range();
        if s.is_empty() {
            return Some(Change::new(r, format!("{open}{close}"), open.len(), open.len()));
        }
        let text = buf.slice(r.clone()).into_owned();
        let trimmed = text.trim();
        if trimmed.len() >= open.len() + close.len() && trimmed.starts_with(open) && trimmed.ends_with(close) {
            let lead = text.len() - text.trim_start().len();
            let inner = &trimmed[open.len()..trimmed.len() - close.len()];
            let inner = inner.strip_prefix(' ').unwrap_or(inner);
            let inner = inner.strip_suffix(' ').unwrap_or(inner);
            let new_text = format!("{}{}{}", &text[..lead], inner, &text[lead + trimmed.len()..]);
            let n = new_text.len();
            return Some(Change::new(r, new_text, 0, n));
        }
        // Wrapped from outside: `/* |sel| */`
        let pre_start = r.start.saturating_sub(open.len() + 1);
        let pre = buf.slice(pre_start..r.start);
        let post = buf.slice(r.end..(r.end + close.len() + 1).min(buf.len_bytes()));
        let pre_len = if pre.ends_with(&format!("{open} ")) {
            open.len() + 1
        } else if pre.ends_with(open) {
            open.len()
        } else {
            0
        };
        let post_len = if post.starts_with(&format!(" {close}")) {
            close.len() + 1
        } else if post.starts_with(close) {
            close.len()
        } else {
            0
        };
        if pre_len > 0 && post_len > 0 {
            let start = r.start - pre_len;
            let end = r.end + post_len;
            return Some(Change::new(start..end, text.clone(), 0, text.len()));
        }
        let new_text = format!("{open} {text} {close}");
        let a = open.len() + 1;
        Some(Change::new(r, new_text, a, a + text.len()))
    });
}

/// Shift+Alt+Up / Shift+Alt+Down: copy the touched lines above/below. The
/// selections end up on the copy in the direction of the command.
pub fn duplicate_lines(buf: &mut Buffer, sels: &mut SelectionSet, down: bool) {
    sels.clip(buf);
    let blocks = row_blocks(buf, sels, false);
    let max = buf.max_row();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    for &(a, b) in &blocks {
        let start = buf.line_start(a);
        if b < max {
            let text = buf.slice(start..buf.line_start(b + 1)).into_owned();
            edits.push((start..start, text));
        } else {
            let end = buf.len_bytes();
            let text = format!("\n{}", buf.slice(start..end));
            edits.push((end..end, text));
        }
    }
    let block_of: Vec<usize> = sels.iter().map(|s| block_index(&blocks, rows_of(buf, s).0)).collect();
    let lens: Vec<usize> = edits.iter().map(|(_, t)| t.len()).collect();
    commit(buf, sels, EditKind::Other, &edits, |_, before, _| {
        let out: Vec<Selection> = before
            .iter()
            .zip(&block_of)
            .map(|(s, &bi)| {
                let shift: usize = lens[..bi].iter().sum::<usize>() + if down { lens[bi] } else { 0 };
                Selection::new(s.anchor + shift, s.head + shift)
            })
            .collect();
        SelectionSet::from_vec(out, before.primary_index())
    });
}

fn block_index(blocks: &[(u32, u32)], row: u32) -> usize {
    blocks.iter().position(|&(a, b)| a <= row && row <= b).unwrap_or(0)
}

/// Alt+Up / Alt+Down: move the touched lines one row.
pub fn move_lines(buf: &mut Buffer, sels: &mut SelectionSet, down: bool) {
    sels.clip(buf);
    let blocks = row_blocks(buf, sels, true);
    let max = buf.max_row();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    // (first row, last row, byte delta for selections in the block)
    let mut moves: Vec<(u32, u32, isize)> = Vec::new();
    for &(a, b) in &blocks {
        if down {
            if b >= max {
                continue;
            }
            let block = buf.slice(buf.line_start(a)..buf.line_end(b)).into_owned();
            let next = buf.line(b + 1).into_owned();
            let range = buf.line_start(a)..buf.line_end(b + 1);
            moves.push((a, b, next.len() as isize + 1));
            edits.push((range, format!("{next}\n{block}")));
        } else {
            if a == 0 {
                continue;
            }
            let block = buf.slice(buf.line_start(a)..buf.line_end(b)).into_owned();
            let prev = buf.line(a - 1).into_owned();
            let range = buf.line_start(a - 1)..buf.line_end(b);
            moves.push((a, b, -(prev.len() as isize + 1)));
            edits.push((range, format!("{block}\n{prev}")));
        }
    }
    let deltas: Vec<isize> = sels
        .iter()
        .map(|s| {
            let row = rows_of(buf, s).0;
            moves.iter().find(|m| m.0 <= row && row <= m.1).map_or(0, |m| m.2)
        })
        .collect();
    commit(buf, sels, EditKind::Other, &edits, |_, before, _| {
        let out: Vec<Selection> = before
            .iter()
            .zip(&deltas)
            .map(|(s, &d)| {
                let f = |o: usize| (o as isize + d) as usize;
                Selection::new(f(s.anchor), f(s.head))
            })
            .collect();
        SelectionSet::from_vec(out, before.primary_index())
    });
}

/// Ctrl+J: join each touched line range (or the caret's line with the next one),
/// replacing the line break and surrounding indentation with one space.
pub fn join_lines(buf: &mut Buffer, sels: &mut SelectionSet) {
    sels.clip(buf);
    let max = buf.max_row();
    let mut rows: Vec<u32> = Vec::new();
    for s in sels.iter() {
        let a = buf.offset_to_point(s.start()).row;
        let b = buf.offset_to_point(s.end()).row;
        let last = if b > a { b - 1 } else { a };
        for r in a..=last {
            if r < max && rows.last() != Some(&r) {
                rows.push(r);
            }
        }
    }
    rows.dedup();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    for &r in &rows {
        let line = buf.line(r);
        let next = buf.line(r + 1);
        let trailing = line.len() - line.trim_end_matches([' ', '\t']).len();
        let lead = leading_whitespace_len(&next);
        // a whitespace-only line may already be consumed by the previous join
        let prev_end = edits.last().map_or(0, |(r, _): &(Range<usize>, String)| r.end);
        let start = (buf.line_end(r) - trailing).max(prev_end);
        let end = (buf.line_start(r + 1) + lead).max(start);
        let sep = if chars::is_blank(&next) || chars::is_blank(&line) || next[lead..].starts_with(')') { "" } else { " " };
        edits.push((start..end, sep.to_string()));
    }
    // where each join lands in the new text
    let mut new_starts = Vec::with_capacity(edits.len());
    let mut delta: isize = 0;
    for (r, t) in &edits {
        new_starts.push((r.start as isize + delta) as usize);
        delta += t.len() as isize - r.len() as isize;
    }
    let caret_rows: Vec<Option<usize>> = sels
        .iter()
        .map(|s| s.is_empty().then(|| rows.binary_search(&buf.row_of(s.head)).ok()).flatten())
        .collect();
    commit(buf, sels, EditKind::Other, &edits, |_, before, te| {
        let out: Vec<Selection> = before
            .iter()
            .zip(&caret_rows)
            .map(|(s, join)| match join {
                // a caret moves to the join point of its line
                Some(i) => Selection::cursor(new_starts[*i]),
                None => s.map_through(te),
            })
            .collect();
        SelectionSet::from_vec(out, before.primary_index())
    });
}

// ======================================================================= clipboard

/// Copy: selected text joined with `\n`; with only carets, the whole lines.
pub fn copy(buf: &Buffer, sels: &SelectionSet) -> ClipboardText {
    let mut clipped = sels.clone();
    clipped.clip(buf);
    let sels = &clipped;
    if sels.iter().all(Selection::is_empty) {
        let mut text = String::new();
        let mut last_row = None;
        for s in sels.iter() {
            let row = buf.row_of(s.head);
            if last_row == Some(row) {
                continue;
            }
            last_row = Some(row);
            text.push_str(&buf.line(row));
            text.push('\n');
        }
        return ClipboardText { text, whole_line: true };
    }
    let parts: Vec<String> = sels.iter().filter(|s| !s.is_empty()).map(|s| buf.slice(s.range()).into_owned()).collect();
    ClipboardText { text: parts.join("\n"), whole_line: false }
}

/// Cut: like [`copy`], then deletes the selections (or the whole lines).
pub fn cut(buf: &mut Buffer, sels: &mut SelectionSet) -> ClipboardText {
    sels.clip(buf);
    let clip = copy(buf, sels);
    if clip.whole_line {
        delete_line(buf, sels);
    } else {
        apply_changes(buf, sels, EditKind::Other, |_, s| (!s.is_empty()).then(|| Change::new(s.range(), "", 0, 0)));
    }
    clip
}

/// Paste. When the text has exactly one line per selection (and there are several
/// selections) each selection gets its own line. Whole-line clipboard content
/// pasted at carets is inserted above the caret's line.
pub fn paste(buf: &mut Buffer, sels: &mut SelectionSet, text: &str, whole_line: bool) {
    sels.clip(buf);
    let text = normalize_newlines(text).into_owned();
    if text.is_empty() {
        return;
    }
    let body = text.strip_suffix('\n').unwrap_or(&text);
    let lines: Vec<&str> = body.split('\n').collect();
    let distribute = sels.len() > 1 && lines.len() == sels.len();
    let mut idx = 0usize;
    // Whole-line pastes go above the caret's line once per row; other carets on
    // that row are mapped through the insertion (selections are sorted).
    let mut last_row: Option<u32> = None;
    buf.break_undo_group();
    apply_changes(buf, sels, EditKind::Other, |buf, s| {
        let i = idx;
        idx += 1;
        if distribute {
            return Some(Change::caret_after(s.range(), lines[i]));
        }
        if whole_line && s.is_empty() {
            let row = buf.row_of(s.head);
            if last_row == Some(row) {
                return None;
            }
            last_row = Some(row);
            let ls = buf.line_start(row);
            let mut t = text.clone();
            if !t.ends_with('\n') {
                t.push('\n');
            }
            let off = s.head - ls + t.len();
            return Some(Change::new(ls..ls, t, off, off));
        }
        Some(Change::caret_after(s.range(), text.clone()))
    });
    buf.break_undo_group();
}
