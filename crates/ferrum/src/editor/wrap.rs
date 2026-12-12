//! Word wrap of one line (pure): where its visual rows start. Wrapping is visual only —
//! the rope is never touched.
//!
//! Rules (VS Code's monospace line-break computer, `editor.wordBreak: normal`):
//! a row may end after whitespace and after `})]?|/&.,;` (and the CJK closing marks), or
//! before `([{+` (and the CJK opening marks), and between two wide (CJK) characters;
//! a word longer than the row is broken at the last character that fits. Whitespace
//! that does not fit hangs at the end of its row (a row never starts with the space that
//! ended the previous one). Zero-width characters (combining marks) stay with the
//! character before them. Continuation rows are indented by `editor.wrappingIndent`.

use ferrum_text::chars::char_width;

/// `editor.wrappingIndent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrapIndent {
    None,
    Same,
    Indent,
    DeepIndent,
}

impl WrapIndent {
    pub fn parse(s: &str) -> WrapIndent {
        match s {
            "none" => WrapIndent::None,
            "indent" => WrapIndent::Indent,
            "deepIndent" => WrapIndent::DeepIndent,
            _ => WrapIndent::Same,
        }
    }
}

/// How lines are wrapped: at `width` display columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrapParams {
    pub width: u32,
    pub tab: u32,
    pub indent: WrapIndent,
}

/// The start of a visual row: byte column in its line and the line's display column there
/// (tab stops are counted from the line start, as VS Code does).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RowStart {
    pub byte: u32,
    pub col: u32,
}

impl WrapParams {
    /// Indent (display columns) of the continuation rows of a line whose leading
    /// whitespace is `lead` columns wide. Like VS Code, no indent when not even one wide
    /// character would fit after it.
    pub fn cont_indent(&self, lead: u32) -> u32 {
        let tab = self.tab.max(1);
        let ind = match self.indent {
            WrapIndent::None => 0,
            WrapIndent::Same => lead,
            WrapIndent::Indent => lead + tab,
            WrapIndent::DeepIndent => lead + 2 * tab,
        };
        if ind + 2 > self.width.max(1) { 0 } else { ind }
    }
}

/// Display width of the leading whitespace of `line` (for [`WrapParams::cont_indent`]).
pub fn lead_cols(line: &str, tab: u32) -> u32 {
    let tab = tab.max(1);
    let mut col = 0;
    for ch in line.chars() {
        match ch {
            ' ' => col += 1,
            '\t' => col += tab - col % tab,
            _ => break,
        }
    }
    col
}

fn break_after(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t' | '}' | ')' | ']' | '?' | '|' | '/' | '&' | '.' | ',' | ';' | '、' | '。' | '，' | '．' | '：' | '；' | '？' | '！' | '％'
            | '”' | '〉' | '》' | '」' | '』' | '】' | '〕' | '）' | '］' | '｝' | '｣'
    )
}

fn break_before(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '+' | '‘' | '“' | '〈' | '《' | '「' | '『' | '【' | '〔' | '（' | '［' | '｛' | '｢' | '£' | '¥' | '＄' | '￡' | '￥' | '＋')
}

/// Wrap `text`, the part of a line from the row start `from` on (`first_row`: `from` is the
/// line start, which gets the full width; continuation rows get `width - indent`).
/// Pushes the start of every further row to `out`. Returns `None` when the text is done,
/// or — once at least `budget` bytes were consumed — the start of the next row, to resume
/// from (progressive wrapping of huge lines).
pub fn wrap(text: &str, from: RowStart, first_row: bool, p: &WrapParams, indent: u32, budget: usize, out: &mut Vec<RowStart>) -> Option<RowStart> {
    let width = p.width.max(1);
    let tab = p.tab.max(1);
    let cont_avail = width.saturating_sub(indent).max(1);
    let mut avail = if first_row { width } else { cont_avail };
    // Fast path: no tab and no wider than the row in bytes (a char's width never exceeds
    // its UTF-8 length).
    if text.len() <= avail as usize && !text.as_bytes().contains(&b'\t') {
        return None;
    }
    let base = from.byte as usize;
    let mut col = from.col;
    let mut row_start = 0usize;
    let mut row_w = 0u32;
    // Last break opportunity in this row: (relative byte, column there), and the width
    // of the row's text after it.
    let mut opp: Option<(usize, u32)> = None;
    let mut after_opp = 0u32;
    let mut prev_after = false;
    let mut prev_wide = false;
    for (i, ch) in text.char_indices() {
        let cw = if ch == '\t' { tab - col % tab } else { char_width(ch) };
        if cw == 0 {
            continue;
        }
        let wide = ch != '\t' && cw >= 2;
        if row_w > 0 && (prev_after || prev_wide || wide || break_before(ch)) {
            opp = Some((i, col));
            after_opp = 0;
        }
        if row_w > 0 && row_w + cw > avail && ch != ' ' && ch != '\t' {
            let (b, bc, carry) = match opp {
                Some((b, bc)) if b > row_start => (b, bc, after_opp),
                _ => (i, col, 0),
            };
            out.push(RowStart { byte: (base + b) as u32, col: bc });
            row_start = b;
            avail = cont_avail;
            row_w = carry;
            opp = None;
            after_opp = 0;
            if row_w > 0 && row_w + cw > avail {
                out.push(RowStart { byte: (base + i) as u32, col });
                row_start = i;
                row_w = 0;
            }
            if row_start >= budget {
                let last = *out.last().unwrap_or(&from);
                return Some(last);
            }
        }
        row_w += cw;
        after_opp += cw;
        col += cw;
        prev_after = break_after(ch);
        prev_wide = wide;
    }
    None
}

/// Every row start of a whole `line` after the first (complete; for lines that are not
/// huge).
pub fn line_breaks(line: &str, p: &WrapParams) -> (Vec<RowStart>, u32) {
    let indent = p.cont_indent(lead_cols(line, p.tab));
    let mut out = Vec::new();
    wrap(line, RowStart::default(), true, p, indent, usize::MAX, &mut out);
    (out, indent)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(width: u32) -> WrapParams {
        WrapParams { width, tab: 4, indent: WrapIndent::None }
    }

    fn rows(line: &str, pp: &WrapParams) -> Vec<String> {
        let (b, _) = line_breaks(line, pp);
        let mut v = Vec::new();
        let mut s = 0usize;
        for r in b {
            v.push(line[s..r.byte as usize].to_string());
            s = r.byte as usize;
        }
        v.push(line[s..].to_string());
        v
    }

    #[test]
    fn short_lines_do_not_wrap() {
        assert_eq!(rows("hello", &p(10)), vec!["hello"]);
        assert_eq!(rows("", &p(10)), vec![""]);
        assert_eq!(rows("0123456789", &p(10)), vec!["0123456789"]);
    }

    #[test]
    fn breaks_after_spaces_and_hangs_whitespace() {
        assert_eq!(rows("aaa bbb ccc", &p(7)), vec!["aaa bbb ", "ccc"]);
        assert_eq!(rows("aaa bbb ccc", &p(5)), vec!["aaa ", "bbb ", "ccc"]);
        assert_eq!(rows("aaaaaaa bbb", &p(7)), vec!["aaaaaaa ", "bbb"]);
    }

    #[test]
    fn long_words_break_at_width() {
        assert_eq!(rows("abcdefghij", &p(4)), vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn punctuation_classes() {
        assert_eq!(rows("foo.bar.baz", &p(8)), vec!["foo.bar.", "baz"]);
        assert_eq!(rows("f(xxxxxx)", &p(6)), vec!["f", "(xxxxx", "x)"]);
    }

    #[test]
    fn wide_chars_break_between() {
        // Each CJK char is 2 columns.
        assert_eq!(rows("漢字漢字漢字", &p(5)), vec!["漢字", "漢字", "漢字"]);
    }

    #[test]
    fn tabs_count_to_their_stop() {
        // "\tx" = 5 columns; the second tab (to column 8) hangs.
        assert_eq!(rows("\tx\tyy", &p(6)), vec!["\tx\t", "yy"]);
    }

    #[test]
    fn indent_modes() {
        let line = "    word word word";
        let same = WrapParams { width: 10, tab: 4, indent: WrapIndent::Same };
        let (_, ind) = line_breaks(line, &same);
        assert_eq!(ind, 4);
        assert_eq!(rows(line, &same), vec!["    word ", "word ", "word"]);
        let deep = WrapParams { indent: WrapIndent::DeepIndent, ..same };
        assert_eq!(deep.cont_indent(4), 0, "4 + 8 leaves no room in 10 columns");
        let ind1 = WrapParams { indent: WrapIndent::Indent, width: 20, ..same };
        assert_eq!(ind1.cont_indent(4), 8);
    }

    #[test]
    fn progressive_resume_equals_whole() {
        let line: String = (0..2000).map(|i| if i % 7 == 6 { ' ' } else { (b'a' + (i % 26) as u8) as char }).collect();
        let pp = WrapParams { width: 33, tab: 4, indent: WrapIndent::Same };
        let (whole, ind) = line_breaks(&line, &pp);
        let mut out = Vec::new();
        let mut at = RowStart::default();
        let mut first = true;
        loop {
            let r = wrap(&line[at.byte as usize..], at, first, &pp, ind, 100, &mut out);
            first = false;
            match r {
                Some(next) => at = next,
                None => break,
            }
        }
        assert_eq!(out, whole);
    }

    #[test]
    fn rows_never_exceed_width_except_hanging_space() {
        let mut seed = 7u64;
        for _ in 0..300 {
            let n = (seed % 200) as usize;
            let line: String = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    match (seed >> 33) % 13 {
                        0 => ' ',
                        1 => '\t',
                        2 => '.',
                        3 => '(',
                        4 => '漢',
                        _ => (b'a' + ((seed >> 40) % 26) as u8) as char,
                    }
                })
                .collect();
            let w = 3 + (seed % 30) as u32;
            let pp = WrapParams { width: w, tab: 4, indent: WrapIndent::None };
            let (b, _) = line_breaks(&line, &pp);
            let mut starts: Vec<usize> = vec![0];
            starts.extend(b.iter().map(|r| r.byte as usize));
            starts.push(line.len());
            for k in 0..starts.len() - 1 {
                let seg = &line[starts[k]..starts[k + 1]];
                let mut col = if k == 0 { 0 } else { b[k - 1].col };
                let mut wsum = 0;
                for ch in seg.trim_end_matches([' ', '\t']).chars() {
                    let cw = if ch == '\t' { 4 - col % 4 } else { char_width(ch) };
                    col += cw;
                    wsum += cw;
                }
                assert!(wsum <= w.max(2), "row {k} {seg:?} of {line:?} at width {w}");
                assert!(!seg.is_empty() || line.is_empty());
            }
        }
    }
}
