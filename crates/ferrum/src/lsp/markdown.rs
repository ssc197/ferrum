//! A small Markdown renderer for hovers, completion docs and signature help:
//! paragraphs (wrapped), headings, inline code / bold / italic / strikethrough /
//! links, lists, block quotes, horizontal rules and fenced code blocks highlighted
//! with ferrum-syntax.

use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::{Color, Cx, FontId, Point, Rect, Scene, ShapedLine, TextStyle};
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    pub link: bool,
    pub strike: bool,
    /// Explicit color (e.g. active parameter in signature help).
    pub color: Option<Color>,
}

impl Span {
    pub fn plain(t: &str) -> Span {
        Span { text: t.to_string(), ..Default::default() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Para(Vec<Span>),
    Heading(u8, Vec<Span>),
    Code { lang: String, text: String },
    Item { indent: u8, marker: String, spans: Vec<Span> },
    Quote(Vec<Span>),
    Rule,
}

fn is_rule(t: &str) -> bool {
    let t = t.trim();
    t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_'))
}

fn list_marker(line: &str) -> Option<(u8, String, &str)> {
    let indent = line.len() - line.trim_start().len();
    let t = line.trim_start();
    for m in ["- ", "* ", "+ "] {
        if let Some(rest) = t.strip_prefix(m) {
            return Some(((indent / 2) as u8, "•".into(), rest));
        }
    }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !digits.is_empty() && digits.len() < 4 {
        let rest = &t[digits.len()..];
        if let Some(r) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            return Some(((indent / 2) as u8, format!("{digits}."), r));
        }
    }
    None
}

/// Parse Markdown into blocks.
pub fn parse(src: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            let text = para.join(" ");
            out.push(Block::Para(inline(&text)));
            para.clear();
        }
    };
    let mut lines = src.lines().peekable();
    while let Some(line) = lines.next() {
        let t = line.trim_start();
        if let Some(fence) = ["```", "~~~"].iter().find(|f| t.starts_with(**f)) {
            flush(&mut para, &mut out);
            let lang = t[fence.len()..].trim().split([' ', ',', '{']).next().unwrap_or("").to_string();
            let mut code = Vec::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with(fence) {
                    break;
                }
                code.push(l);
            }
            out.push(Block::Code { lang, text: code.join("\n") });
            continue;
        }
        if t.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        // Reference definitions (`[name]: url`) are not shown.
        if t.starts_with('[')
            && let Some(i) = t.find("]:")
            && !t[1..i].contains(']')
        {
            continue;
        }
        if is_rule(t) {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
            continue;
        }
        if t.starts_with('#') {
            let n = t.chars().take_while(|c| *c == '#').count();
            if n <= 6 && t[n..].starts_with(' ') {
                flush(&mut para, &mut out);
                out.push(Block::Heading(n as u8, inline(t[n..].trim())));
                continue;
            }
        }
        if let Some((indent, marker, rest)) = list_marker(line) {
            flush(&mut para, &mut out);
            let mut text = rest.to_string();
            // Continuation lines (indented, not a new marker / block).
            while let Some(n) = lines.peek() {
                let nt = n.trim_start();
                if nt.is_empty() || list_marker(n).is_some() || nt.starts_with("```") || n.len() == nt.len() {
                    break;
                }
                text.push(' ');
                text.push_str(nt);
                lines.next();
            }
            out.push(Block::Item { indent, marker, spans: inline(&text) });
            continue;
        }
        if let Some(q) = t.strip_prefix('>') {
            flush(&mut para, &mut out);
            out.push(Block::Quote(inline(q.trim_start())));
            continue;
        }
        para.push(t.trim_end().to_string());
    }
    flush(&mut para, &mut out);
    out
}

/// Plain text: paragraphs split at blank lines, lines kept.
pub fn plain(src: &str) -> Vec<Block> {
    let mut out = Vec::new();
    for p in src.split("\n\n") {
        for l in p.lines() {
            if !l.trim().is_empty() {
                out.push(Block::Para(vec![Span::plain(l)]));
            }
        }
    }
    out
}

fn decode_entity(s: &str) -> Option<(char, usize)> {
    for (e, c) in [("&lt;", '<'), ("&gt;", '>'), ("&amp;", '&'), ("&quot;", '"'), ("&nbsp;", ' '), ("&#39;", '\'')] {
        if s.starts_with(e) {
            return Some((c, e.len()));
        }
    }
    None
}

/// Inline Markdown: `code`, **bold**, *italic*, ~~strike~~, [links](url), <autolinks>.
pub fn inline(src: &str) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    let mut cur = Span::default();
    let (mut bold, mut italic, mut strike) = (false, false, false);
    let b = src.as_bytes();
    let mut i = 0;
    let push = |out: &mut Vec<Span>, cur: &mut Span| {
        if !cur.text.is_empty() {
            out.push(std::mem::take(cur));
        }
    };
    let style = |bold, italic, strike| Span { bold, italic, strike, ..Default::default() };
    while i < b.len() {
        let c = b[i];
        let rest = &src[i..];
        match c {
            b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => {
                cur.text.push(b[i + 1] as char);
                i += 2;
            }
            b'`' => {
                let n = rest.bytes().take_while(|x| *x == b'`').count();
                let fence = &rest[..n];
                if let Some(end) = rest[n..].find(fence) {
                    push(&mut out, &mut cur);
                    let code = rest[n..n + end].trim();
                    out.push(Span { text: code.to_string(), code: true, bold, italic, ..Default::default() });
                    cur = style(bold, italic, strike);
                    i += n + end + n;
                } else {
                    cur.text.push_str(fence);
                    i += n;
                }
            }
            b'*' | b'_' => {
                let n = rest.bytes().take_while(|x| *x == c).count();
                let prev = src[..i].chars().next_back();
                let next = rest[n..].chars().next();
                // `_` only acts at word boundaries (snake_case stays literal).
                let boundary = c == b'*'
                    || !(prev.is_some_and(|p| p.is_alphanumeric()) && next.is_some_and(|x| x.is_alphanumeric()));
                let can_open = next.is_some_and(|x| !x.is_whitespace());
                let can_close = prev.is_some_and(|p| !p.is_whitespace());
                if !boundary || (!can_open && !can_close) {
                    cur.text.push_str(&rest[..n]);
                    i += n;
                    continue;
                }
                push(&mut out, &mut cur);
                let mut k = n;
                if k >= 2 && (bold || can_open) {
                    bold = !bold;
                    k -= 2;
                }
                if k >= 1 {
                    italic = !italic;
                }
                cur = style(bold, italic, strike);
                i += n;
            }
            b'~' if rest.starts_with("~~") => {
                push(&mut out, &mut cur);
                strike = !strike;
                cur = style(bold, italic, strike);
                i += 2;
            }
            b'[' => {
                if let Some(close) = rest.find("](")
                    && let Some(end) = rest[close..].find(')')
                    && !rest[1..close].contains('\n')
                {
                    push(&mut out, &mut cur);
                    let text = &rest[1..close];
                    for mut s in inline(text) {
                        s.link = true;
                        s.bold |= bold;
                        s.italic |= italic;
                        out.push(s);
                    }
                    cur = style(bold, italic, strike);
                    i += close + end + 1;
                } else if let Some(close) = rest.find(']').filter(|&c| c > 1 && !rest[1..c].contains(['\n', '['])) {
                    // Reference link `[text]` / `[text][ref]` (rustdoc intra-doc links).
                    let prev = src[..i].chars().next_back();
                    if prev.is_some_and(|p| p.is_alphanumeric()) {
                        cur.text.push('[');
                        i += 1;
                        continue;
                    }
                    push(&mut out, &mut cur);
                    for mut s in inline(&rest[1..close]) {
                        s.link = true;
                        s.bold |= bold;
                        s.italic |= italic;
                        out.push(s);
                    }
                    cur = style(bold, italic, strike);
                    i += close + 1;
                    if src[i..].starts_with('[')
                        && let Some(e2) = src[i..].find(']')
                    {
                        i += e2 + 1;
                    }
                } else {
                    cur.text.push('[');
                    i += 1;
                }
            }
            b'<' if rest.starts_with("<http") => {
                if let Some(end) = rest.find('>') {
                    push(&mut out, &mut cur);
                    out.push(Span { text: rest[1..end].to_string(), link: true, ..Default::default() });
                    cur = style(bold, italic, strike);
                    i += end + 1;
                } else {
                    cur.text.push('<');
                    i += 1;
                }
            }
            b'&' => match decode_entity(rest) {
                Some((ch, n)) => {
                    cur.text.push(ch);
                    i += n;
                }
                None => {
                    cur.text.push('&');
                    i += 1;
                }
            },
            _ => {
                let ch = rest.chars().next().unwrap_or(' ');
                cur.text.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    push(&mut out, &mut cur);
    out
}

// ---------------------------------------------------------------------------- layout

#[derive(Clone)]
pub struct LLine {
    pub shaped: Arc<ShapedLine>,
    pub x: f32,
    pub y: f32,
    pub h: f32,
    /// The line's first byte in [`Laid::text`] (what the chat selects and copies).
    pub off: usize,
}

#[derive(Clone, Default)]
pub struct Laid {
    pub lines: Vec<LLine>,
    /// Backgrounds / rules: (rect relative to the content origin, color).
    pub rects: Vec<(Rect, Color)>,
    pub width: f32,
    pub height: f32,
    /// The text as laid out (spans joined, a code block's lines with their line breaks, a list
    /// item's marker and a space before its text), a blank line between blocks and a line
    /// break between two list items: what a selection of the laid-out text copies.
    pub text: String,
    /// The laid-out blocks are all list items.
    pub item: bool,
}

pub struct Style<'a> {
    pub th: &'a UiTheme,
    pub m: &'a Metrics,
    pub fg: Color,
    /// Language for unlabeled code fences.
    pub default_lang: Option<&'static str>,
}

fn text_style(s: &Span, st: &Style<'_>) -> TextStyle {
    let th = st.th;
    let mut t = TextStyle::color(st.fg);
    if s.code {
        t.color = th.get("textPreformat.foreground", if th.dark { Color::rgb(0xd7ba7d) } else { Color::rgb(0xa31515) });
    }
    if s.link {
        t.color = th.get("textLink.foreground", if th.dark { Color::rgb(0x3794ff) } else { Color::rgb(0x006ab1) });
    }
    if let Some(c) = s.color {
        t.color = c;
    }
    t.bold = s.bold;
    t.italic = s.italic;
    t.strikethrough = s.strike;
    t
}

/// Shape `spans` and wrap them to `max_w`; returns lines (x relative to `x0`).
#[allow(clippy::too_many_arguments)]
pub fn wrap_spans(
    cx: &mut Cx,
    spans: &[Span],
    st: &Style<'_>,
    font: FontId,
    size: f32,
    max_w: f32,
    x0: f32,
    hang: f32,
    line_h: f32,
    y: &mut f32,
    out: &mut Laid,
) {
    let mut text = String::new();
    let mut runs: Vec<(Range<usize>, TextStyle)> = Vec::new();
    for s in spans {
        let a = text.len();
        // Tabs / newlines inside spans become spaces (single-line shaping).
        text.push_str(&s.text.replace(['\t', '\n'], " "));
        if text.len() > 6000 {
            text.truncate(6000);
        }
        runs.push((a..text.len(), text_style(s, st)));
        if text.len() >= 6000 {
            break;
        }
    }
    if text.trim().is_empty() {
        return;
    }
    let full = cx.text().shape_line(&text, font, size, &runs);
    let tbase = out.text.len();
    out.text.push_str(text.trim_end());
    let mut start = 0usize;
    let mut first = true;
    while start < text.len() {
        let avail = (max_w - if first { 0.0 } else { hang }).max(size * 4.0);
        let base = full.x_for_index(start);
        let mut end = text.len();
        if full.width() - base > avail {
            // Greedy: last space-separated boundary that fits.
            let mut best = None;
            for (i, _) in text[start..].match_indices(' ') {
                let b = start + i;
                if full.x_for_index(b) - base > avail {
                    break;
                }
                best = Some(b + 1);
            }
            end = match best {
                Some(b) if b > start => b,
                _ => {
                    // Hard break inside a long word.
                    let mut e = start + full.index_for_x(base + avail).saturating_sub(start).max(1);
                    while e < text.len() && !text.is_char_boundary(e) {
                        e += 1;
                    }
                    e.min(text.len())
                }
            };
        }
        let seg_runs: Vec<(Range<usize>, TextStyle)> = runs
            .iter()
            .filter(|(r, _)| r.end > start && r.start < end)
            .map(|(r, s)| (r.start.max(start) - start..r.end.min(end) - start, *s))
            .collect();
        let seg = text[start..end].trim_end();
        let seg_len = seg.len();
        let seg_runs: Vec<(Range<usize>, TextStyle)> =
            seg_runs.into_iter().filter(|(r, _)| r.start < seg_len).map(|(r, s)| (r.start..r.end.min(seg_len), s)).collect();
        let shaped = cx.text().shape_line(seg, font, size, &seg_runs);
        let x = x0 + if first { 0.0 } else { hang };
        out.width = out.width.max(x + shaped.width());
        out.lines.push(LLine { shaped, x, y: *y, h: line_h, off: tbase + start });
        *y += line_h;
        first = false;
        start = end;
        while start < text.len() && text.as_bytes()[start] == b' ' {
            start += 1;
        }
    }
}

/// Highlight `code` (fence language `lang`) into per-line style runs.
pub fn highlight(code: &str, lang: Option<&'static ferrum_syntax::Language>, th: &UiTheme, fg: Color) -> Vec<Vec<(Range<usize>, TextStyle)>> {
    let mut spans: Vec<ferrum_syntax::HighlightSpan> = Vec::new();
    if let Some(l) = lang
        && l.has_grammar()
        && code.len() < 64 * 1024
    {
        let mut st = ferrum_syntax::SyntaxState::new(l);
        st.parse_str(code, &[]);
        spans = st.highlights_str(0..code.len(), code);
    }
    let mut out = Vec::new();
    let mut line_start = 0usize;
    for line in code.split('\n') {
        let ls = line_start;
        let le = ls + line.len();
        let mut runs = Vec::new();
        let mut pos = ls;
        for s in spans.iter().filter(|s| s.range.end > ls && s.range.start < le) {
            let a = s.range.start.max(ls);
            let b = s.range.end.min(le);
            if a > pos {
                runs.push((pos - ls..a - ls, TextStyle::color(fg)));
            }
            if b > a {
                runs.push((a - ls..b - ls, th.token(s.scope)));
            }
            pos = pos.max(b);
        }
        if pos < le {
            runs.push((pos - ls..le - ls, TextStyle::color(fg)));
        }
        out.push(runs);
        line_start = le + 1;
    }
    out
}

/// Lay out blocks into at most `max_w` wide content.
pub fn layout(cx: &mut Cx, blocks: &[Block], st: &Style<'_>, max_w: f32) -> Laid {
    let m = st.m;
    let th = st.th;
    let mut out = Laid { item: !blocks.is_empty() && blocks.iter().all(|b| matches!(b, Block::Item { .. })), ..Laid::default() };
    let mut y = 0.0f32;
    let ui_h = (m.ui * 1.5).round();
    let code_size = (m.editor_font - 1.0).max(8.0);
    let code_h = (code_size * 1.45).round();
    let gap = m.px(6.0);
    let registry = ferrum_syntax::LanguageRegistry::builtin();
    for (bi, b) in blocks.iter().enumerate() {
        let both_items = bi > 0 && matches!(b, Block::Item { .. }) && matches!(blocks[bi - 1], Block::Item { .. });
        if bi > 0 {
            y += if both_items { m.px(2.0) } else { gap };
        }
        // the text of the blocks: a separator first (dropped again when the block has no text)
        let (before, sep) = (out.text.len(), if both_items { "\n" } else { "\n\n" });
        if !out.text.is_empty() {
            out.text.push_str(sep);
        }
        let body = out.text.len();
        match b {
            Block::Para(spans) => wrap_spans(cx, spans, st, FontId::UI, m.ui, max_w, 0.0, 0.0, ui_h, &mut y, &mut out),
            Block::Heading(level, spans) => {
                let size = if *level <= 2 { m.ui + 2.0 } else { m.ui + 1.0 };
                let bold: Vec<Span> = spans.iter().cloned().map(|mut s| {
                    s.bold = true;
                    s
                }).collect();
                wrap_spans(cx, &bold, st, FontId::UI, size, max_w, 0.0, 0.0, (size * 1.5).round(), &mut y, &mut out);
            }
            Block::Quote(spans) => {
                let y0 = y;
                wrap_spans(cx, spans, st, FontId::UI, m.ui, max_w - m.px(12.0), m.px(12.0), 0.0, ui_h, &mut y, &mut out);
                out.rects.push((Rect::new(0.0, y0, m.px(3.0), y - y0), th.get("textBlockQuote.border", th.widget_border)));
            }
            Block::Item { indent, marker, spans } => {
                let x = *indent as f32 * m.px(14.0);
                let ml = cx.text().shape(marker, FontId::UI, m.ui, st.fg);
                out.lines.push(LLine { shaped: ml, x, y, h: ui_h, off: out.text.len() });
                out.text.push_str(marker);
                out.text.push(' ');
                let tx = x + m.px(16.0);
                wrap_spans(cx, spans, st, FontId::UI, m.ui, max_w - tx, tx, 0.0, ui_h, &mut y, &mut out);
            }
            Block::Rule => {
                out.rects.push((Rect::new(0.0, y + m.px(2.0), -1.0, 1.0), th.widget_border));
                y += m.px(4.0);
            }
            Block::Code { lang, text } => {
                let l = if lang.is_empty() {
                    st.default_lang.and_then(|id| registry.by_id(id))
                } else {
                    registry.by_alias(lang)
                };
                let text = text.trim_end_matches('\n');
                let runs = highlight(text, l, th, st.fg);
                let y0 = y;
                for (n, (line, r)) in text.split('\n').zip(runs).enumerate() {
                    let line = line.replace('\t', "    ");
                    if n > 0 {
                        out.text.push('\n');
                    }
                    let off = out.text.len();
                    out.text.push_str(&line);
                    let r: Vec<(Range<usize>, TextStyle)> = if line.len() == r.last().map(|x| x.0.end).unwrap_or(0) { r } else { vec![(0..line.len(), TextStyle::color(st.fg))] };
                    let shaped = cx.text().shape_line(&line, FontId::MONO, code_size, &r);
                    out.width = out.width.max(shaped.width().min(max_w));
                    out.lines.push(LLine { shaped, x: 0.0, y, h: code_h, off });
                    y += code_h;
                }
                let _ = y0;
            }
        }
        if out.text.len() == body {
            out.text.truncate(before);
        }
    }
    out.height = y;
    out.width = out.width.min(max_w);
    // Rules span the final width.
    let w = out.width;
    for (r, _) in out.rects.iter_mut() {
        if r.w < 0.0 {
            r.w = w;
        }
    }
    out
}

/// Draw laid-out content at `origin`, scrolled by `scroll`, clipped to `clip`.
pub fn paint(scene: &mut Scene, laid: &Laid, origin: Point, scroll: f32, clip: Rect) {
    scene.push_clip(clip);
    for (r, c) in &laid.rects {
        let rr = Rect::new(origin.x + r.x, origin.y + r.y - scroll, r.w, r.h);
        if rr.bottom() >= clip.y && rr.y <= clip.bottom() {
            scene.fill_rect(rr, *c);
        }
    }
    for l in &laid.lines {
        let y = origin.y + l.y - scroll;
        if y + l.h < clip.y || y > clip.bottom() {
            continue;
        }
        scene.draw_text_line(&l.shaped, Point::new(origin.x + l.x, y), l.h);
    }
    scene.pop_clip();
}

/// Popup frame of the editor widgets (hover, signature help, rename, suggest details):
/// the Forge popup box: radius 8, a 1 px border, elevation 1.
pub fn frame(scene: &mut Scene, r: Rect, th: &UiTheme) {
    let bg = th.get("editorHoverWidget.background", th.widget_bg);
    let border = th.get("editorHoverWidget.border", th.popup_border);
    crate::view_kit::popup_box_at(scene, th, 1.0, r, WIDGET_RADIUS, bg, border, 1);
}

/// The corner radius of the editor's popup widgets.
pub const WIDGET_RADIUS: f32 = 8.0;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_and_inline() {
        let b = parse("```rust\nfn a() {}\n```\n\n---\n\nSome **bold** and `code` and _it_ snake_case [link](http://x).\n\n- one\n- two\n\n# Head");
        assert!(matches!(&b[0], Block::Code { lang, text } if lang == "rust" && text == "fn a() {}"));
        assert_eq!(b[1], Block::Rule);
        let Block::Para(sp) = &b[2] else { panic!("{b:?}") };
        assert!(sp.iter().any(|s| s.bold && s.text == "bold"));
        assert!(sp.iter().any(|s| s.code && s.text == "code"));
        assert!(sp.iter().any(|s| s.italic && s.text == "it"));
        assert!(sp.iter().any(|s| s.text.contains("snake_case")));
        assert!(sp.iter().any(|s| s.link && s.text == "link"));
        assert!(matches!(&b[3], Block::Item { marker, .. } if marker == "•"));
        assert!(matches!(&b[5], Block::Heading(1, _)));
        let b = parse("A [hash map] and [`Vec`][vec] but a[0].\n\n[hash map]: https://x\n[vec]: https://y");
        assert_eq!(b.len(), 1);
        let Block::Para(sp) = &b[0] else { panic!() };
        assert!(sp.iter().any(|s| s.link && s.text == "hash map"));
        assert!(sp.iter().any(|s| s.link && s.code && s.text == "Vec"));
        assert!(sp.iter().any(|s| s.text.contains("a[0]")));
    }
}
