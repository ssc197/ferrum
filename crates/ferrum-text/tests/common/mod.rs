#![allow(dead_code)]
//! Test notation: `|` is a caret, `‹` an anchor and `›` a head (in either order)
//! for non-empty selections. The primary selection is the first unless marked
//! with `¤` immediately before its marker.

use ferrum_text::{Buffer, Selection, SelectionSet};

pub fn parse(s: &str) -> (Buffer, SelectionSet) {
    let mut text = String::new();
    let mut carets: Vec<(usize, bool)> = Vec::new();
    let mut anchors: Vec<usize> = Vec::new();
    let mut heads: Vec<(usize, bool)> = Vec::new();
    let mut star = false;
    for c in s.chars() {
        match c {
            '|' => {
                carets.push((text.len(), star));
                star = false;
            }
            '‹' => anchors.push(text.len()),
            '›' => {
                heads.push((text.len(), star));
                star = false;
            }
            '¤' => star = true,
            _ => text.push(c),
        }
    }
    assert_eq!(anchors.len(), heads.len(), "unbalanced ‹›");
    let mut sels: Vec<(Selection, bool)> = carets.into_iter().map(|(o, p)| (Selection::cursor(o), p)).collect();
    // pair anchors and heads in order of appearance of their smaller offset
    for (a, (h, p)) in anchors.into_iter().zip(heads) {
        sels.push((Selection::new(a, h), p));
    }
    sels.sort_by_key(|(s, _)| s.start());
    let primary = sels.iter().position(|(_, p)| *p).unwrap_or(0);
    let mut buf = Buffer::from_str(&text);
    buf.indent = ferrum_text::IndentStyle::Spaces(4);
    let set = SelectionSet::from_vec(sels.into_iter().map(|(s, _)| s).collect(), primary);
    (buf, set)
}

pub fn render(buf: &Buffer, sels: &SelectionSet) -> String {
    let text = buf.text();
    let mut marks: Vec<(usize, u8, &str)> = Vec::new();
    for s in sels.iter() {
        if s.is_empty() {
            marks.push((s.head, 1, "|"));
        } else {
            marks.push((s.anchor, 0, "‹"));
            marks.push((s.head, 2, "›"));
        }
    }
    marks.sort_by_key(|m| (m.0, if m.2 == "›" { 0 } else { m.1 + 1 }));
    let mut out = String::new();
    let mut last = 0;
    for (o, _, m) in marks {
        out.push_str(&text[last..o]);
        out.push_str(m);
        last = o;
    }
    out.push_str(&text[last..]);
    out
}
