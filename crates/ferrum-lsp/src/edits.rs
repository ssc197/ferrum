//! Helpers for applying LSP `TextEdit` lists independent of any buffer type.

use std::cmp::Ordering;

use lsp_types::{Position, Range, TextEdit};

use crate::PositionEncoding;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlapError {
    /// Indices (into the input slice) of two overlapping edits.
    pub first: usize,
    pub second: usize,
}

impl std::fmt::Display for OverlapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "text edits {} and {} overlap", self.first, self.second)
    }
}
impl std::error::Error for OverlapError {}

fn pos_key(p: Position) -> (u32, u32) {
    (p.line, p.character)
}

/// The edit with an inverted range (start after end) swapped into order.
fn normalized(e: &TextEdit) -> TextEdit {
    if pos_key(e.range.start) <= pos_key(e.range.end) {
        e.clone()
    } else {
        TextEdit::new(Range::new(e.range.end, e.range.start), e.new_text.clone())
    }
}

/// Order edits so they can be applied one after another to the *original*
/// coordinates: last position first. Edits starting at the same position
/// (pure insertions) keep LSP semantics: the final text contains them in
/// array order, which means they are applied in reverse array order.
/// Inverted ranges (start after end) are swapped into order in the result.
/// Returns `Err` if any two edits overlap.
///
/// This compares positions as written; it cannot know the document, so two
/// positions that both lie past the end of a line are considered distinct.
/// [`apply_edits`] compares the clamped offsets instead.
pub fn sort_edits_descending(edits: &[TextEdit]) -> Result<Vec<TextEdit>, OverlapError> {
    let norm: Vec<TextEdit> = edits.iter().map(normalized).collect();
    let mut idx: Vec<usize> = (0..norm.len()).collect();
    idx.sort_by(|&a, &b| {
        let (ea, eb) = (&norm[a], &norm[b]);
        pos_key(ea.range.start)
            .cmp(&pos_key(eb.range.start))
            .then_with(|| pos_key(ea.range.end).cmp(&pos_key(eb.range.end)))
            .then(a.cmp(&b))
    });
    for w in idx.windows(2) {
        let (a, b) = (&norm[w[0]], &norm[w[1]]);
        if pos_key(b.range.start) < pos_key(a.range.end) {
            return Err(OverlapError { first: w[0], second: w[1] });
        }
    }
    Ok(idx.into_iter().rev().map(|i| norm[i].clone()).collect())
}

/// Convert an LSP position to a byte offset in `text`. Positions past the end
/// of a line clamp to the line end (before a `\r\n`); lines past the end clamp
/// to `text.len()`. A column inside a multi-unit character rounds up to the
/// end of that character. The result is always a char boundary.
pub fn position_to_offset(text: &str, pos: Position, enc: PositionEncoding) -> usize {
    let mut line_start = 0;
    for _ in 0..pos.line {
        match text[line_start..].find('\n') {
            Some(i) => line_start += i + 1,
            None => return text.len(),
        }
    }
    offset_in_line(text, line_start, pos.character, enc)
}

fn offset_in_line(text: &str, line_start: usize, character: u32, enc: PositionEncoding) -> usize {
    let rest = &text[line_start..];
    let line_len = rest.find('\n').unwrap_or(rest.len());
    let line = &rest[..line_len];
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut units = 0u32;
    for (i, ch) in line.char_indices() {
        if units >= character {
            return line_start + i;
        }
        units = units.saturating_add(match enc {
            PositionEncoding::Utf8 => ch.len_utf8() as u32,
            PositionEncoding::Utf16 => ch.len_utf16() as u32,
            PositionEncoding::Utf32 => 1,
        });
    }
    line_start + line.len()
}

/// Apply edits to a string (convenience for tests / non-buffer consumers).
///
/// All positions refer to the original `text` and are clamped to it per the
/// LSP spec (see [`position_to_offset`]); inverted ranges are swapped. Edits
/// whose clamped ranges overlap are rejected with [`OverlapError`] (indices
/// into `edits`); touching ranges are fine, and insertions at one position
/// appear in array order. Never panics.
pub fn apply_edits(
    text: &str,
    edits: &[TextEdit],
    enc: PositionEncoding,
) -> Result<String, OverlapError> {
    // byte offset of the start of every line, computed once
    let mut starts = vec![0usize];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let offset = |p: Position| match starts.get(p.line as usize) {
        Some(&ls) => offset_in_line(text, ls, p.character, enc),
        None => text.len(),
    };
    let mut spans: Vec<(usize, usize, usize)> = edits
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let (a, b) = (offset(e.range.start), offset(e.range.end));
            (a.min(b), a.max(b), i)
        })
        .collect();
    spans.sort_unstable();
    for w in spans.windows(2) {
        if w[1].0 < w[0].1 {
            return Err(OverlapError { first: w[0].2, second: w[1].2 });
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for (s, e, i) in spans {
        out.push_str(&text[pos..s]);
        out.push_str(&edits[i].new_text);
        pos = e;
    }
    out.push_str(&text[pos..]);
    Ok(out)
}

/// Compare ranges by start then end.
pub fn cmp_range(a: &Range, b: &Range) -> Ordering {
    pos_key(a.start).cmp(&pos_key(b.start)).then(pos_key(a.end).cmp(&pos_key(b.end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(sl: u32, sc: u32, el: u32, ec: u32, t: &str) -> TextEdit {
        TextEdit::new(Range::new(Position::new(sl, sc), Position::new(el, ec)), t.into())
    }

    #[test]
    fn descending_order() {
        let s = sort_edits_descending(&[e(0, 0, 0, 1, "a"), e(2, 0, 2, 1, "c"), e(1, 0, 1, 1, "b")])
            .unwrap();
        let t: Vec<_> = s.iter().map(|x| x.new_text.as_str()).collect();
        assert_eq!(t, ["c", "b", "a"]);
    }

    #[test]
    fn overlap_detected_and_adjacent_ok() {
        assert!(sort_edits_descending(&[e(0, 0, 0, 5, "a"), e(0, 3, 0, 8, "b")]).is_err());
        assert!(sort_edits_descending(&[e(0, 0, 0, 5, "a"), e(0, 5, 0, 8, "b")]).is_ok());
        // insertion inside a replaced range overlaps
        assert!(sort_edits_descending(&[e(0, 0, 0, 5, "a"), e(0, 2, 0, 2, "b")]).is_err());
    }

    #[test]
    fn same_position_inserts_keep_array_order() {
        let out = apply_edits("xy", &[e(0, 1, 0, 1, "A"), e(0, 1, 0, 1, "B")], PositionEncoding::Utf16)
            .unwrap();
        assert_eq!(out, "xABy");
    }

    #[test]
    fn apply_with_utf16() {
        // "😀" is 2 UTF-16 units
        let out = apply_edits("😀ab\nc", &[e(0, 2, 0, 3, "X"), e(1, 0, 1, 1, "Y")], PositionEncoding::Utf16)
            .unwrap();
        assert_eq!(out, "😀Xb\nY");
        let out = apply_edits("😀ab", &[e(0, 4, 0, 5, "X")], PositionEncoding::Utf8).unwrap();
        assert_eq!(out, "😀Xb");
    }

    #[test]
    fn clamping() {
        assert_eq!(position_to_offset("ab\ncd", Position::new(0, 99), PositionEncoding::Utf16), 2);
        assert_eq!(position_to_offset("ab\ncd", Position::new(9, 0), PositionEncoding::Utf16), 5);
        assert_eq!(position_to_offset("ab\r\ncd", Position::new(0, 99), PositionEncoding::Utf16), 2);
    }

    fn apply(text: &str, edits: &[TextEdit]) -> Result<String, OverlapError> {
        apply_edits(text, edits, PositionEncoding::Utf16)
    }

    #[test]
    fn overlap_is_an_error_with_indices() {
        let err = apply("0123456789", &[e(0, 6, 0, 8, "x"), e(0, 0, 0, 5, "a"), e(0, 4, 0, 7, "b")]).unwrap_err();
        assert_eq!((err.first, err.second), (1, 2)); // edits[1] and edits[2] overlap
        // identical non-empty ranges overlap; identical insertions do not
        assert!(apply("abc", &[e(0, 0, 0, 2, "x"), e(0, 0, 0, 2, "y")]).is_err());
        assert!(apply("abc", &[e(0, 1, 0, 1, "x"), e(0, 1, 0, 1, "y")]).is_ok());
        // nested range, far-apart overlap via an enclosing edit
        assert!(apply("0123456789", &[e(0, 0, 0, 9, "x"), e(0, 3, 0, 4, "y"), e(0, 6, 0, 7, "z")]).is_err());
        // multi-line overlap
        assert!(apply("a\nb\nc", &[e(0, 0, 1, 1, "x"), e(1, 0, 2, 1, "y")]).is_err());
        // touching is fine
        assert_eq!(apply("abcd", &[e(0, 0, 0, 2, "X"), e(0, 2, 0, 4, "Y")]).unwrap(), "XY");
        // insertion at the start or end of a replaced range is fine
        assert_eq!(apply("abcd", &[e(0, 1, 0, 3, "X"), e(0, 1, 0, 1, "<"), e(0, 3, 0, 3, ">")]).unwrap(), "a<X>d");
    }

    #[test]
    fn positions_past_end_of_line_clamp() {
        assert_eq!(apply("ab\ncd", &[e(0, 99, 0, 120, "X")]).unwrap(), "abX\ncd");
        assert_eq!(apply("ab\r\ncd", &[e(0, 99, 0, 99, "X")]).unwrap(), "abX\r\ncd");
        // range ending past the line end does not eat the newline
        assert_eq!(apply("ab\ncd", &[e(0, 1, 0, 50, "")]).unwrap(), "a\ncd");
        // line past the end clamps to end of text
        assert_eq!(apply("ab\ncd", &[e(9, 0, 9, 5, "X")]).unwrap(), "ab\ncdX");
        assert_eq!(apply("ab\n", &[e(1, 7, 1, 7, "X")]).unwrap(), "ab\nX");
        assert_eq!(apply("", &[e(0, 0, 0, 0, "X"), e(5, 5, 6, 6, "Y")]).unwrap(), "XY");
        // extreme values must not overflow or panic
        let big = e(u32::MAX, u32::MAX, u32::MAX, u32::MAX, "Z");
        assert_eq!(apply("ab", &[big]).unwrap(), "abZ");
        assert_eq!(apply("é😀x", &[e(0, u32::MAX, 0, u32::MAX, "Z")]).unwrap(), "é😀xZ");
    }

    #[test]
    fn clamped_positions_are_compared_after_clamping() {
        // both end at line end once clamped, so they only touch
        assert_eq!(apply("abc", &[e(0, 1, 0, 99, "X"), e(0, 3, 0, 3, "Y")]).unwrap(), "aXY");
        // two past-the-end insertions keep array order
        assert_eq!(apply("abc", &[e(0, 50, 0, 50, "1"), e(0, 9, 0, 9, "2")]).unwrap(), "abc12");
        // a clamped range that now covers a later edit overlaps it
        assert!(apply("abc\ndef", &[e(0, 1, 5, 0, "X"), e(1, 1, 1, 2, "Y")]).is_err());
    }

    #[test]
    fn inverted_ranges_are_swapped() {
        assert_eq!(apply("abcdef", &[e(0, 4, 0, 1, "X")]).unwrap(), "aXef");
        assert_eq!(apply("a\nb\nc", &[e(2, 1, 0, 1, "")]).unwrap(), "a");
        let s = sort_edits_descending(&[e(0, 4, 0, 1, "X")]).unwrap();
        assert_eq!(s[0].range, Range::new(Position::new(0, 1), Position::new(0, 4)));
        // an inverted range still overlaps what it covers
        assert!(apply("abcdef", &[e(0, 4, 0, 1, "X"), e(0, 2, 0, 3, "Y")]).is_err());
        assert!(sort_edits_descending(&[e(0, 4, 0, 1, "X"), e(0, 2, 0, 3, "Y")]).is_err());
    }

    #[test]
    fn mid_character_columns_do_not_panic() {
        // column 1 is inside the surrogate pair of the emoji (UTF-16)
        let out = apply("😀b", &[e(0, 1, 0, 1, "X")]).unwrap();
        assert_eq!(out, "😀Xb");
        let out = apply_edits("é", &[e(0, 1, 0, 1, "X")], PositionEncoding::Utf8).unwrap();
        assert_eq!(out, "éX");
        for enc in [PositionEncoding::Utf8, PositionEncoding::Utf16, PositionEncoding::Utf32] {
            for c in 0..8 {
                let _ = apply_edits("é😀日x", &[e(0, c, 0, c + 1, "-")], enc).unwrap();
            }
        }
    }

    #[test]
    fn empty_edit_list_and_big_batches() {
        assert_eq!(apply("abc", &[]).unwrap(), "abc");
        let text: String = (0..20_000).map(|i| format!("line {i}\n")).collect();
        let edits: Vec<TextEdit> = (0..20_000).map(|i| e(i, 0, i, 4, "LINE")).collect();
        let out = apply(&text, &edits).unwrap();
        assert!(out.starts_with("LINE 0\nLINE 1\n") && out.len() == text.len());
        // Scaling instead of a wall-clock bound: double the batch must cost about double (a
        // quadratic apply would cost 4x). Fastest of several runs, retried, so load cannot fail it.
        let half_text: String = (0..10_000).map(|i| format!("line {i}\n")).collect();
        let half: Vec<TextEdit> = (0..10_000).map(|i| e(i, 0, i, 4, "LINE")).collect();
        let best = |f: &dyn Fn()| {
            (0..3)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed()
                })
                .min()
                .unwrap()
        };
        let ok = (0..5).any(|_| {
            let (a, b) = (best(&|| drop(apply(&half_text, &half).unwrap())), best(&|| drop(apply(&text, &edits).unwrap())));
            b <= a.mul_f64(3.4) + std::time::Duration::from_millis(3)
        });
        assert!(ok, "apply_edits does not scale linearly with the batch");
    }
}
