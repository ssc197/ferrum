//! Character classification, grapheme-ish cluster boundaries, word runs and
//! display-column helpers. All functions operate on `&str` with byte indices.

/// VS Code's default `editor.wordSeparators`.
pub const DEFAULT_WORD_SEPARATORS: &str = "`~!@#$%^&*()-=+[{]}\\|;:'\",.<>/?";

const ZWJ: char = '\u{200D}';

/// Character class used for word navigation (VS Code semantics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CharClass {
    Whitespace,
    /// A member of the word-separator set (punctuation).
    Separator,
    /// Anything else (letters, digits, `_`, non-ASCII symbols...).
    Word,
}

/// Classify a char according to the default word separators.
#[inline]
pub fn char_class(c: char) -> CharClass {
    if c == ' ' || c == '\t' || c == '\n' || c == '\r' || (c as u32 > 127 && c.is_whitespace()) {
        CharClass::Whitespace
    } else if c.is_ascii() && DEFAULT_WORD_SEPARATORS.contains(c) {
        CharClass::Separator
    } else {
        CharClass::Word
    }
}

/// True for chars that attach to the preceding char (combining marks,
/// variation selectors, emoji modifiers, tags). ZWJ is handled separately.
#[inline]
pub fn is_extend(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2
        | 0x05C4..=0x05C5 | 0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670
        | 0x06D6..=0x06DC | 0x06DF..=0x06E4 | 0x0900..=0x0903 | 0x093A..=0x094F
        | 0x0951..=0x0957 | 0x0962..=0x0963 | 0x0981..=0x0983 | 0x09BC..=0x09D7
        | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
        | 0x200C | 0x20D0..=0x20FF | 0x302A..=0x302F | 0x3099..=0x309A | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
}

#[inline]
fn is_regional_indicator(c: char) -> bool {
    matches!(c as u32, 0x1F1E6..=0x1F1FF)
}

#[inline]
fn char_at(s: &str, i: usize) -> Option<char> {
    s.get(i..).and_then(|t| t.chars().next())
}

#[inline]
fn prev_char_start(s: &str, i: usize) -> usize {
    s[..floor_char_boundary(s, i)].char_indices().next_back().map_or(0, |(j, _)| j)
}

/// Largest char boundary `<= i` (clamped to `s.len()`).
#[inline]
pub(crate) fn floor_char_boundary(s: &str, i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    let mut i = i;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Smallest char boundary `>= i` (clamped to `s.len()`).
#[inline]
pub(crate) fn ceil_char_boundary(s: &str, i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    let mut i = i;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Next cluster boundary strictly after `i` (or `s.len()`). An `i` inside a char
/// is treated as the start of that char.
///
/// This approximates extended grapheme clusters without tables: a base char plus
/// following combining marks / variation selectors / emoji modifiers, ZWJ
/// sequences, and regional-indicator pairs (flags).
pub fn next_cluster_boundary(s: &str, i: usize) -> usize {
    let i = floor_char_boundary(s, i);
    let Some(c) = char_at(s, i) else { return s.len() };
    let mut j = i + c.len_utf8();
    if c == '\n' {
        return j;
    }
    if is_regional_indicator(c)
        && let Some(n) = char_at(s, j)
        && is_regional_indicator(n)
    {
        j += n.len_utf8();
    }
    while let Some(n) = char_at(s, j) {
        if is_extend(n) {
            j += n.len_utf8();
        } else if n == ZWJ {
            j += n.len_utf8();
            if let Some(m) = char_at(s, j)
                && m != '\n'
            {
                j += m.len_utf8();
            }
        } else {
            break;
        }
    }
    j
}

/// Previous cluster boundary strictly before `i` (or 0). An `i` inside a char is
/// treated as the end of that char.
pub fn prev_cluster_boundary(s: &str, i: usize) -> usize {
    if i == 0 {
        return 0;
    }
    let i = ceil_char_boundary(s, i);
    let mut j = prev_char_start(s, i);
    while let Some(c) = char_at(s, j) {
        if c == '\n' {
            break;
        }
        if (is_extend(c) || c == ZWJ) && j > 0 {
            let p = prev_char_start(s, j);
            if char_at(s, p) == Some('\n') {
                break;
            }
            j = p;
            continue;
        }
        if j > 0 {
            let p = prev_char_start(s, j);
            if char_at(s, p) == Some(ZWJ) && p > 0 {
                j = prev_char_start(s, p);
                continue;
            }
        }
        if is_regional_indicator(c) {
            let mut k = j;
            let mut n = 0usize;
            while k > 0 {
                let p = prev_char_start(s, k);
                if char_at(s, p).is_some_and(is_regional_indicator) {
                    n += 1;
                    k = p;
                } else {
                    break;
                }
            }
            if n % 2 == 1 {
                j = prev_char_start(s, j);
            }
        }
        break;
    }
    j
}

/// Display width of a char in columns (tabs are handled by callers).
#[inline]
pub fn char_width(c: char) -> u32 {
    let u = c as u32;
    if u < 0x300 {
        return if c.is_control() { 0 } else { 1 };
    }
    if is_extend(c) || c == ZWJ || u == 0x200B {
        return 0;
    }
    if matches!(u,
        0x1100..=0x115F | 0x231A..=0x231B | 0x2329..=0x232A | 0x23E9..=0x23EC | 0x23F0 | 0x23F3
        | 0x25FD..=0x25FE | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1
        | 0x26AA..=0x26AB | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4 | 0x26EA
        | 0x26F2..=0x26F3 | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A..=0x270B | 0x2728
        | 0x274C | 0x274E | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF
        | 0x2B1B..=0x2B1C | 0x2B50 | 0x2B55 | 0x2E80..=0x303E | 0x3041..=0x33FF
        | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F004 | 0x1F0CF | 0x1F18E | 0x1F191..=0x1F19A
        | 0x1F200..=0x1F251 | 0x1F300..=0x1F64F | 0x1F680..=0x1F6FF | 0x1F7E0..=0x1F7EB
        | 0x1F900..=0x1F9FF | 0x1FA70..=0x1FAFF | 0x20000..=0x3FFFD)
    {
        2
    } else {
        1
    }
}

/// Display column of `byte_col` within `line` (tabs expand to the next multiple
/// of `tab_width`, wide chars count 2, combining marks 0). `byte_col` is clamped.
pub fn display_col(line: &str, byte_col: usize, tab_width: u32) -> u32 {
    let tab_width = tab_width.max(1);
    let mut col = 0u32;
    for (i, c) in line.char_indices() {
        if i >= byte_col {
            break;
        }
        col = advance_col(col, c, tab_width);
    }
    col
}

/// The display column after `c` at column `col` (tabs go to the next stop; `tab_width` >= 1).
#[inline]
pub fn advance_col(col: u32, c: char, tab_width: u32) -> u32 {
    if c == '\t' { (col / tab_width + 1) * tab_width } else { col + char_width(c) }
}

/// Inverse of [`display_col`]: the byte column whose display column is closest to
/// `target` (ties go left). Never splits a cluster's base char from its marks.
/// Returns at most `line.len()` (ignoring a trailing `\n` if present).
pub fn byte_col_at_display_col(line: &str, target: u32, tab_width: u32) -> usize {
    let tab_width = tab_width.max(1);
    let line = line.strip_suffix('\n').unwrap_or(line);
    let mut col = 0u32;
    let mut i = 0usize;
    while i < line.len() {
        if col >= target {
            return i;
        }
        let next = next_cluster_boundary(line, i);
        let mut after = col;
        for c in line[i..next].chars() {
            after = advance_col(after, c, tab_width);
        }
        if after > target {
            return if target - col <= after - target { i } else { next };
        }
        col = after;
        i = next;
    }
    line.len()
}

/// Byte length of the leading whitespace (spaces/tabs) of `line`.
///
/// This is the crate's single definition of *indentation* whitespace (as in VS
/// Code): only `' '` and `'\t'`. Other Unicode whitespace (U+3000, NBSP, form
/// feed...) is content, never indentation.
#[inline]
pub fn leading_whitespace_len(line: &str) -> usize {
    line.len() - line.trim_start_matches(is_indent_whitespace).len()
}

/// Indentation whitespace: `' '` or `'\t'` (see [`leading_whitespace_len`]).
#[inline]
pub fn is_indent_whitespace(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// True when `line` consists only of indentation whitespace (or is empty).
#[inline]
pub fn is_blank(line: &str) -> bool {
    line.bytes().all(|b| b == b' ' || b == b'\t')
}

/// A maximal run of same-class non-whitespace chars on a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    start: usize,
    end: usize,
    class: CharClass,
    single_char: bool,
}

/// Iterate word/separator runs of a line (whitespace splits runs).
fn runs(line: &str) -> impl Iterator<Item = Run> + '_ {
    let mut it = line.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (i, c) = it.next()?;
            let class = char_class(c);
            if class == CharClass::Whitespace {
                continue;
            }
            let mut end = i + c.len_utf8();
            let mut count = 1;
            while let Some(&(j, d)) = it.peek() {
                let dc = char_class(d);
                // Combining marks stay with their base regardless of class.
                if dc == class || (is_extend(d) || d == ZWJ) {
                    end = j + d.len_utf8();
                    count += 1;
                    it.next();
                } else {
                    break;
                }
            }
            return Some(Run { start: i, end, class, single_char: count == 1 });
        }
    })
}

/// Start column of the previous word (VS Code `cursorWordStartLeft` within one line).
/// Returns `None` if there is no word before `col` (caller goes to line start).
pub fn prev_word_start(line: &str, col: usize) -> Option<usize> {
    let mut prev: Option<Run> = None;
    let mut last: Option<Run> = None;
    for r in runs(line) {
        if r.start >= col {
            break;
        }
        prev = last;
        last = Some(r);
    }
    let r = last?;
    if r.class == CharClass::Separator
        && r.single_char
        && char_at(line, r.end).map(char_class) == Some(CharClass::Word)
    {
        // A lone separator glued to a following word (`foo.|bar`): skip over it.
        return Some(prev.map_or(0, |p| p.start));
    }
    Some(r.start)
}

/// End column of the next word (VS Code `cursorWordEndRight` within one line).
/// Returns `None` if there is no word after `col` (caller goes to line end).
pub fn next_word_end(line: &str, col: usize) -> Option<usize> {
    let mut it = runs(line).skip_while(|r| r.end <= col);
    let r = it.next()?;
    if r.class == CharClass::Separator
        && r.single_char
        && char_at(line, r.end).map(char_class) == Some(CharClass::Word)
    {
        return Some(it.next().map_or(line.len(), |n| n.end));
    }
    Some(r.end)
}

/// Byte range of the word (run of [`CharClass::Word`] chars) touching `col`.
/// Prefers the word to the right of `col`, then the one to the left.
pub fn word_range_at(line: &str, col: usize) -> Option<std::ops::Range<usize>> {
    let mut left: Option<std::ops::Range<usize>> = None;
    for r in runs(line) {
        if r.class != CharClass::Word {
            continue;
        }
        if r.start <= col && col < r.end {
            return Some(r.start..r.end);
        }
        if r.end == col {
            left = Some(r.start..r.end);
        }
        if r.start > col {
            break;
        }
    }
    left
}

/// Normalize `\r\n` (and lone `\r`) to `\n`. Borrowed when nothing changes.
pub fn normalize_newlines(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\r') {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Number of UTF-16 code units in `s`.
#[inline]
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(char_class('a'), CharClass::Word);
        assert_eq!(char_class('_'), CharClass::Word);
        assert_eq!(char_class('é'), CharClass::Word);
        assert_eq!(char_class('.'), CharClass::Separator);
        assert_eq!(char_class(' '), CharClass::Whitespace);
        assert_eq!(char_class('\u{3000}'), CharClass::Whitespace);
    }

    #[test]
    fn clusters() {
        let s = "a\u{301}b"; // a + combining acute
        assert_eq!(next_cluster_boundary(s, 0), 3);
        assert_eq!(prev_cluster_boundary(s, 3), 0);
        let fam = "x👨‍👩‍👧y";
        let start = 1;
        let end = fam.len() - 1;
        assert_eq!(next_cluster_boundary(fam, start), end);
        assert_eq!(prev_cluster_boundary(fam, end), start);
        let thumbs = "👍🏽!";
        assert_eq!(next_cluster_boundary(thumbs, 0), 8);
        assert_eq!(prev_cluster_boundary(thumbs, 8), 0);
        let flags = "🇩🇪🇫🇷";
        assert_eq!(next_cluster_boundary(flags, 0), 8);
        assert_eq!(next_cluster_boundary(flags, 8), 16);
        assert_eq!(prev_cluster_boundary(flags, 16), 8);
        assert_eq!(prev_cluster_boundary(flags, 8), 0);
        assert_eq!(next_cluster_boundary("a\nb", 1), 2);
        assert_eq!(prev_cluster_boundary("a\nb", 2), 1);
    }

    #[test]
    fn display_cols() {
        assert_eq!(display_col("\tab", 1, 4), 4);
        assert_eq!(display_col("a\tb", 2, 4), 4);
        assert_eq!(display_col("ab\tc", 3, 4), 4);
        assert_eq!(display_col("日本", 3, 4), 2);
        assert_eq!(byte_col_at_display_col("\tab", 4, 4), 1);
        assert_eq!(byte_col_at_display_col("\tab", 1, 4), 0);
        assert_eq!(byte_col_at_display_col("\tab", 3, 4), 1);
        assert_eq!(byte_col_at_display_col("abc", 10, 4), 3);
        assert_eq!(byte_col_at_display_col("日本", 1, 4), 0);
        assert_eq!(byte_col_at_display_col("日本", 2, 4), 3);
        assert_eq!(byte_col_at_display_col("a\u{301}b", 1, 4), 3);
    }

    #[test]
    fn words() {
        let l = "foo bar.baz  (x)";
        assert_eq!(next_word_end(l, 0), Some(3));
        assert_eq!(next_word_end(l, 3), Some(7));
        // ".baz": single separator followed by word is skipped
        assert_eq!(next_word_end(l, 7), Some(11));
        assert_eq!(prev_word_start(l, 11), Some(8));
        assert_eq!(prev_word_start(l, 8), Some(4));
        assert_eq!(prev_word_start(l, 4), Some(0));
        assert_eq!(prev_word_start(l, 0), None);
        assert_eq!(next_word_end(l, 16), None);
        assert_eq!(word_range_at(l, 5), Some(4..7));
        assert_eq!(word_range_at(l, 7), Some(4..7));
        assert_eq!(word_range_at(l, 3), Some(0..3));
        assert_eq!(word_range_at(l, 12), None);
    }
}
