//! A small Markdown renderer for hovers, completion docs and signature help:
//! paragraphs (wrapped), headings, inline code / bold / italic / strikethrough /
//! links, lists, block quotes, horizontal rules, pipe tables and fenced code blocks
//! highlighted with ferrum-syntax.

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
    /// The address of a `[text](address)` link or an autolink (`None`: a link without one).
    pub url: Option<String>,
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
    /// A GitHub-style pipe table: the alignment of each column, the header cells and the
    /// body rows (every row has one cell per column).
    Table { align: Vec<Align>, header: Vec<Vec<Span>>, rows: Vec<Vec<Vec<Span>>> },
    Rule,
}

/// The alignment of a table column (`:---`, `---:`, `:---:`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Right,
    Center,
}

/// The cells of one table row: outer pipes dropped, split at pipes that are neither
/// escaped (`\|` becomes a literal pipe) nor inside a code span. `None`: the line has no pipe.
fn split_row(line: &str) -> Option<Vec<String>> {
    let t = line.trim();
    if !t.contains('|') {
        return None;
    }
    let chars: Vec<char> = t.chars().collect();
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if chars.get(i + 1) == Some(&'|') => {
                cur.push_str("\\|");
                i += 2;
            }
            '`' => {
                let n = chars[i..].iter().take_while(|c| **c == '`').count();
                // the matching closing run of the same length
                let mut j = i + n;
                let mut close = None;
                while j < chars.len() {
                    if chars[j] == '`' {
                        let m = chars[j..].iter().take_while(|c| **c == '`').count();
                        if m == n {
                            close = Some(j);
                            break;
                        }
                        j += m;
                    } else {
                        j += 1;
                    }
                }
                match close {
                    Some(c) => {
                        // inside a code span an escaped pipe is just the pipe
                        let inner: String = chars[i..c + n].iter().collect();
                        cur.push_str(&inner.replace("\\|", "|"));
                        i = c + n;
                    }
                    None => {
                        cur.extend(std::iter::repeat_n('`', n));
                        i += n;
                    }
                }
            }
            '|' => {
                cells.push(std::mem::take(&mut cur));
                i += 1;
            }
            c => {
                cur.push(c);
                i += 1;
            }
        }
    }
    cells.push(cur);
    if t.starts_with('|') {
        cells.remove(0);
    }
    if t.ends_with('|') && !t.ends_with("\\|") && !cells.is_empty() {
        cells.pop();
    }
    Some(cells.into_iter().map(|c| c.trim().to_string()).collect())
}

/// The alignments of a delimiter row (`| :--- | ---: |`); `None` when a cell is not one.
fn delimiter_row(line: &str) -> Option<Vec<Align>> {
    let cells = split_row(line)?;
    let mut out = Vec::new();
    for c in &cells {
        let left = c.starts_with(':');
        let right = c.ends_with(':');
        let dashes = c.trim_start_matches(':').trim_end_matches(':');
        if dashes.is_empty() || !dashes.chars().all(|x| x == '-') {
            return None;
        }
        out.push(match (left, right) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        });
    }
    if out.is_empty() { None } else { Some(out) }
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
        // A pipe table: a header row, then a delimiter row with as many cells.
        if t.contains('|')
            && let Some(head) = split_row(t)
            && let Some(next) = lines.peek()
            && let Some(align) = delimiter_row(next)
            && align.len() == head.len()
        {
            flush(&mut para, &mut out);
            lines.next();
            let cols = head.len();
            let mut rows = Vec::new();
            while let Some(l) = lines.peek() {
                if l.trim().is_empty() {
                    break;
                }
                let Some(mut cells) = split_row(l) else { break };
                cells.resize(cols, String::new());
                rows.push(cells.iter().map(|c| inline(c)).collect());
                lines.next();
            }
            out.push(Block::Table { align, header: head.iter().map(|c| inline(c)).collect(), rows });
            continue;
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
                    && !rest[1..close].contains(['\n', ']'])
                {
                    push(&mut out, &mut cur);
                    let text = &rest[1..close];
                    // the address without a title (`(url "title")`)
                    let url = rest[close + 2..close + end].split_whitespace().next().unwrap_or("").to_string();
                    for mut s in inline(text) {
                        s.link = true;
                        s.url = Some(url.clone()).filter(|u| !u.is_empty());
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
                    out.push(Span { text: rest[1..end].to_string(), link: true, url: Some(rest[1..end].to_string()), ..Default::default() });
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
    /// The language a code block names (as written; the last one's, when there are several).
    pub lang: Option<String>,
    /// The tables among the blocks (where each is, relative to the content origin).
    pub tables: Vec<TableInfo>,
    /// The web addresses and file paths that can be clicked, in text order.
    pub targets: Vec<Target>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    Url,
    File,
}

/// A clickable part of the text: where it is shown (a part on each line it wraps over) and what
/// it opens. Found when the text is laid out; nothing is looked up on disk.
#[derive(Clone, Debug)]
pub struct Target {
    pub kind: TargetKind,
    /// The text as shown.
    pub text: String,
    /// The address, or the path as written (without a line suffix).
    pub dest: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
    /// The text's colour (what an underline is drawn in).
    pub color: Color,
    /// Per line: (index in [`Laid::lines`], x from the line's x, right x, underline y from the
    /// line's top).
    pub segs: Vec<(usize, f32, f32, f32)>,
}

impl Target {
    /// The parts' rectangles with their underline's y, relative to the content origin.
    pub fn rects<'a>(&'a self, laid: &'a Laid) -> impl Iterator<Item = (Rect, f32)> + 'a {
        self.segs.iter().filter_map(|&(i, x0, x1, ul)| {
            let l = laid.lines.get(i)?;
            Some((Rect::new(l.x + x0, l.y, (x1 - x0).max(1.0), l.h), l.y + ul))
        })
    }
}

/// A laid-out table: its body rows (the header not counted), columns and rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableInfo {
    pub rows: usize,
    pub cols: usize,
    pub rect: Rect,
}

pub struct Style<'a> {
    pub th: &'a UiTheme,
    pub m: &'a Metrics,
    pub fg: Color,
    /// Language for unlabeled code fences.
    pub default_lang: Option<&'static str>,
}

fn link_color(th: &UiTheme) -> Color {
    th.get("textLink.foreground", if th.dark { Color::rgb(0x3794ff) } else { Color::rgb(0x006ab1) })
}

/// Web addresses written as plain text (or as code) get the colour of a link.
fn color_addresses(runs: &mut Vec<(Range<usize>, TextStyle)>, found: &mut [Found4], color: Color) {
    for f in found.iter_mut().filter(|f| f.kind == TargetKind::Url) {
        f.color = color;
        let mut out = Vec::with_capacity(runs.len() + 2);
        for (r, s) in runs.drain(..) {
            let (a, b) = (r.start.max(f.range.start), r.end.min(f.range.end));
            if a >= b {
                out.push((r, s));
                continue;
            }
            let mut on = s;
            on.color = color;
            out.extend([(r.start..a, s), (a..b, on), (b..r.end, s)].into_iter().filter(|(r, _)| !r.is_empty()));
        }
        *runs = out;
    }
}

fn text_style(s: &Span, st: &Style<'_>) -> TextStyle {
    let th = st.th;
    let mut t = TextStyle::color(st.fg);
    if s.code {
        t.color = th.get("textPreformat.foreground", if th.dark { Color::rgb(0xd7ba7d) } else { Color::rgb(0xa31515) });
    }
    if s.link {
        t.color = link_color(th);
    }
    if let Some(c) = s.color {
        t.color = c;
    }
    t.bold = s.bold;
    t.italic = s.italic;
    t.strikethrough = s.strike;
    t
}

/// The text of `spans` on one line (tabs and newlines as spaces, at most 6000 bytes) and
/// the style of each span's range.
fn span_text(spans: &[Span], st: &Style<'_>) -> (String, Vec<(Range<usize>, TextStyle)>) {
    let mut text = String::new();
    let mut runs: Vec<(Range<usize>, TextStyle)> = Vec::new();
    for s in spans {
        let a = text.len();
        // Tabs / newlines inside spans become spaces (single-line shaping).
        text.push_str(&s.text.replace(['\t', '\n'], " "));
        if text.len() > 6000 {
            let mut e = 6000;
            while !text.is_char_boundary(e) {
                e -= 1;
            }
            text.truncate(e);
        }
        runs.push((a..text.len(), text_style(s, st)));
        if text.len() >= 6000 {
            break;
        }
    }
    (text, runs)
}

/// A clickable part found in a paragraph's text.
struct Found4 {
    range: Range<usize>,
    kind: TargetKind,
    dest: String,
    line: Option<u32>,
    col: Option<u32>,
    color: Color,
}

/// The clickable parts of `spans` (their text is `text`, `runs` the style of each): links with
/// an allowed address, code spans and words that are an address or a path.
fn find_targets(spans: &[Span], runs: &[(Range<usize>, TextStyle)], text: &str) -> Vec<Found4> {
    use super::md_targets::{self as mt, Found};
    let mut out: Vec<Found4> = Vec::new();
    let mut group: Option<(String, Range<usize>, Color)> = None;
    let flush = |g: &mut Option<(String, Range<usize>, Color)>, out: &mut Vec<Found4>| {
        let Some((u, r, color)) = g.take() else { return };
        if r.is_empty() {
            return;
        }
        let u = u.trim();
        if mt::url_allowed(u) {
            out.push(Found4 { range: r, kind: TargetKind::Url, dest: u.to_string(), line: None, col: None, color });
        } else if let Some(p) = mt::path_ref(u, true) {
            out.push(Found4 { range: r, kind: TargetKind::File, dest: p.path, line: p.line, col: p.col, color });
        }
    };
    let add = |out: &mut Vec<Found4>, at: usize, range: Range<usize>, f: Found, color: Color| {
        let range = at + range.start..at + range.end;
        out.push(match f {
            Found::Url(u) => Found4 { range, kind: TargetKind::Url, dest: u, line: None, col: None, color },
            Found::File(p) => Found4 { range, kind: TargetKind::File, dest: p.path, line: p.line, col: p.col, color },
        });
    };
    for (s, (r, style)) in spans.iter().zip(runs) {
        let r = r.start.min(text.len())..r.end.min(text.len());
        if s.link && let Some(u) = &s.url {
            match &mut group {
                Some((gu, gr, _)) if gu == u && gr.end == r.start => gr.end = r.end,
                _ => {
                    flush(&mut group, &mut out);
                    group = Some((u.clone(), r, style.color));
                }
            }
            continue;
        }
        flush(&mut group, &mut out);
        if s.link || r.is_empty() || !text.is_char_boundary(r.start) || !text.is_char_boundary(r.end) {
            continue;
        }
        if s.code {
            if let Some((rr, f)) = mt::code_target(&text[r.clone()]) {
                add(&mut out, r.start, rr, f, style.color);
            }
        } else {
            for (rr, f) in mt::scan(&text[r.clone()]) {
                add(&mut out, r.start, rr, f, style.color);
            }
        }
    }
    flush(&mut group, &mut out);
    out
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
    wrap_spans_min(cx, spans, st, font, size, max_w, size * 4.0, x0, hang, line_h, y, out);
}

/// [`wrap_spans`] with the narrowest width a line is wrapped to (`floor`).
#[allow(clippy::too_many_arguments)]
fn wrap_spans_min(
    cx: &mut Cx,
    spans: &[Span],
    st: &Style<'_>,
    font: FontId,
    size: f32,
    max_w: f32,
    floor: f32,
    x0: f32,
    hang: f32,
    line_h: f32,
    y: &mut f32,
    out: &mut Laid,
) {
    let (text, mut runs) = span_text(spans, st);
    if text.trim().is_empty() {
        return;
    }
    let mut found = find_targets(spans, &runs, &text);
    color_addresses(&mut runs, &mut found, link_color(st.th));
    let full = cx.text().shape_line(&text, font, size, &runs);
    let first_target = out.targets.len();
    out.targets.extend(found.iter().map(|f| Target {
        kind: f.kind,
        text: text[f.range.clone()].to_string(),
        dest: f.dest.clone(),
        line: f.line,
        col: f.col,
        color: f.color,
        segs: Vec::new(),
    }));
    let tbase = out.text.len();
    out.text.push_str(text.trim_end());
    let mut start = 0usize;
    let mut first = true;
    while start < text.len() {
        let avail = (max_w - if first { 0.0 } else { hang }).max(floor);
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
        for (k, f) in found.iter().enumerate() {
            let (a, b) = (f.range.start.max(start), f.range.end.min(start + seg_len));
            if a < b {
                let ul = shaped.baseline_in(line_h) + 1.5;
                out.targets[first_target + k].segs.push((out.lines.len(), shaped.x_for_index(a - start), shaped.x_for_index(b - start), ul));
            }
        }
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

/// The narrowest (longest word) and widest (whole text on one line) a cell can be.
fn measure(cx: &mut Cx, spans: &[Span], st: &Style<'_>, size: f32) -> (f32, f32) {
    let (text, runs) = span_text(spans, st);
    let t = text.trim_end();
    if t.trim().is_empty() {
        return (0.0, 0.0);
    }
    let shaped = cx.text().shape_line(&text, FontId::UI, size, &runs);
    let mut narrow = 0.0f32;
    let mut at = 0usize;
    for word in t.split(' ') {
        if !word.is_empty() {
            narrow = narrow.max(shaped.x_for_index(at + word.len()) - shaped.x_for_index(at));
        }
        at += word.len() + 1;
    }
    (narrow, shaped.x_for_index(t.len()))
}

/// Column widths (cell padding included) for `natural` (min, max) pairs in `avail`: the
/// natural widths when they fit; else every column keeps its longest word and shares what is
/// left in proportion to how much it can still wrap; else the widest columns shrink (their long
/// words break) down to `floor`.
fn column_widths(natural: &[(f32, f32)], pad: f32, floor: f32, avail: f32) -> Vec<f32> {
    let min: Vec<f32> = natural.iter().map(|(a, b)| a.min(*b) + pad).collect();
    let max: Vec<f32> = natural.iter().map(|(_, b)| b + pad).collect();
    let floor_w = floor + pad;
    let (smax, smin): (f32, f32) = (max.iter().sum(), min.iter().sum());
    if smax <= avail {
        return max;
    }
    if smin <= avail {
        let t = (avail - smin) / (smax - smin).max(1.0);
        return min.iter().zip(&max).map(|(a, b)| (a + (b - a) * t).floor()).collect();
    }
    // too narrow even for the longest words: the widest columns give up width first (a
    // common cap on every column), never below `floor`
    let floors: Vec<f32> = min.iter().map(|a| a.min(floor_w)).collect();
    if floors.iter().sum::<f32>() >= avail {
        return floors;
    }
    let (mut lo, mut hi) = (floor_w, min.iter().copied().fold(floor_w, f32::max));
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if min.iter().map(|a| a.min(mid)).sum::<f32>() <= avail {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    min.iter().map(|a| a.min(lo).floor()).collect()
}

/// A table: the grid, a shaded header row (bold) and the cells wrapped inside their columns.
/// A table wider than `max_w` wraps its text (down to a few characters per column, long
/// words broken); there is no horizontal scroll inside a message.
#[allow(clippy::too_many_arguments)]
fn lay_table(
    cx: &mut Cx,
    st: &Style<'_>,
    align: &[Align],
    header: &[Vec<Span>],
    body: &[Vec<Vec<Span>>],
    max_w: f32,
    y: &mut f32,
    out: &mut Laid,
) {
    let (m, th) = (st.m, st.th);
    let cols = header.len();
    if cols == 0 {
        return;
    }
    let size = m.ui;
    let line_h = (size * 1.5).round();
    let (padx, pady) = (m.px(8.0), m.px(4.0));
    let bold_header: Vec<Vec<Span>> = header
        .iter()
        .map(|c| c.iter().cloned().map(|mut s| {
            s.bold = true;
            s
        }).collect())
        .collect();
    let all: Vec<&Vec<Vec<Span>>> = std::iter::once(&bold_header).chain(body.iter()).collect();
    let mut natural = vec![(0.0f32, 0.0f32); cols];
    for row in &all {
        for (c, cell) in row.iter().enumerate().take(cols) {
            let (a, b) = measure(cx, cell, st, size);
            natural[c].0 = natural[c].0.max(a);
            natural[c].1 = natural[c].1.max(b);
        }
    }
    let widths = column_widths(&natural, padx * 2.0, size * 1.5, (max_w - 1.0).max(1.0));
    let mut xs = vec![0.0f32];
    for w in &widths {
        xs.push(xs.last().unwrap() + w);
    }
    let total = xs[cols];
    let top = *y;
    let border = th.widget_border;
    let mut row_y = top;
    out.rects.push((Rect::new(0.0, row_y, total, 1.0), border));
    for (ri, row) in all.iter().enumerate() {
        let mut cells: Vec<Laid> = Vec::with_capacity(cols);
        let mut rows_h = line_h;
        for (c, cell) in row.iter().enumerate().take(cols) {
            let mut l = Laid::default();
            let mut cy = 0.0;
            wrap_spans_min(cx, cell, st, FontId::UI, size, widths[c] - padx * 2.0, size * 1.5, 0.0, 0.0, line_h, &mut cy, &mut l);
            rows_h = rows_h.max(cy);
            cells.push(l);
        }
        let rh = rows_h + pady * 2.0;
        if ri == 0 {
            out.rects.push((Rect::new(0.0, row_y, total, rh), th.editor_bg.lerp(th.fg, 0.07)));
        }
        for (c, l) in cells.into_iter().enumerate() {
            let base = out.text.len();
            let inner = widths[c] - padx * 2.0;
            // the cell's targets point at the cell's lines: they move with them
            let line_base = out.lines.len();
            out.targets.extend(l.targets.into_iter().map(|mut t| {
                for g in &mut t.segs {
                    g.0 += line_base;
                }
                t
            }));
            for ln in l.lines {
                let dx = match align.get(c).copied().unwrap_or_default() {
                    Align::Left => 0.0,
                    Align::Right => (inner - ln.shaped.width()).max(0.0),
                    Align::Center => ((inner - ln.shaped.width()) / 2.0).max(0.0),
                };
                out.lines.push(LLine { shaped: ln.shaped, x: xs[c] + padx + dx, y: row_y + pady + ln.y, h: ln.h, off: base + ln.off });
            }
            out.text.push_str(&l.text);
            out.text.push(if c + 1 < cols { '\t' } else { '\n' });
        }
        row_y += rh;
        out.rects.push((Rect::new(0.0, row_y, total, 1.0), border));
    }
    // the last row has no line break
    if out.text.ends_with('\n') {
        out.text.pop();
    }
    for x in &xs {
        out.rects.push((Rect::new(*x, top, 1.0, row_y + 1.0 - top), border));
    }
    out.width = out.width.max(total + 1.0);
    *y = row_y + 1.0;
    out.tables.push(TableInfo { rows: body.len(), cols, rect: Rect::new(0.0, top, total + 1.0, *y - top) });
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
            Block::Table { align, header, rows } => lay_table(cx, st, align, header, rows, max_w, &mut y, &mut out),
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
                out.lang = Some(lang.clone());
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

    #[test]
    fn links_keep_their_address() {
        let b = parse("[docs](https://x.y/a \"title\") and <https://z.w/b> and [ref] and [`code`](src/a.rs#L3)\n\n[ref]: https://q");
        let Block::Para(sp) = &b[0] else { panic!("{b:?}") };
        assert!(sp.iter().any(|s| s.link && s.text == "docs" && s.url.as_deref() == Some("https://x.y/a")));
        assert!(sp.iter().any(|s| s.link && s.url.as_deref() == Some("https://z.w/b")));
        assert!(sp.iter().any(|s| s.link && s.text == "ref" && s.url.is_none()), "a reference link has no address here");
        assert!(sp.iter().any(|s| s.link && s.code && s.url.as_deref() == Some("src/a.rs#L3")));
    }

    #[test]
    fn targets_come_from_links_code_spans_and_words() {
        let spans = parse("See [docs](https://x.y/a) and `src/a.rs:4`, then https://z.w/b. [bad](javascript:x) [f](src/m.rs#L9) [ref]");
        let Block::Para(sp) = &spans[0] else { panic!() };
        let mut text = String::new();
        let mut runs = Vec::new();
        for s in sp {
            let a = text.len();
            text.push_str(&s.text);
            runs.push((a..text.len(), TextStyle::color(Color::rgb(0xffffff))));
        }
        let found = find_targets(sp, &runs, &text);
        let got: Vec<(TargetKind, &str, &str)> = found.iter().map(|f| (f.kind, &text[f.range.clone()], f.dest.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (TargetKind::Url, "docs", "https://x.y/a"),
                (TargetKind::File, "src/a.rs:4", "src/a.rs"),
                (TargetKind::Url, "https://z.w/b", "https://z.w/b"),
                (TargetKind::File, "f", "src/m.rs"),
            ]
        );
        assert_eq!(found[1].line, Some(4));
        assert_eq!(found[3].line, Some(9));
    }

    type Parts<'a> = (&'a [Align], &'a [Vec<Span>], &'a [Vec<Vec<Span>>]);

    fn table(b: &Block) -> Parts<'_> {
        match b {
            Block::Table { align, header, rows } => (align, header, rows),
            other => panic!("not a table: {other:?}"),
        }
    }

    fn cell_text(c: &[Span]) -> String {
        c.iter().map(|s| s.text.as_str()).collect()
    }

    #[test]
    fn a_pipe_table_parses_into_header_and_rows() {
        let b = parse("| Name | Count |\n|---|---|\n| a | 1 |\n| **b** | `2` |");
        assert_eq!(b.len(), 1, "{b:?}");
        let (align, header, rows) = table(&b[0]);
        assert_eq!(align, [Align::Left, Align::Left]);
        assert_eq!(header.iter().map(|c| cell_text(c)).collect::<Vec<_>>(), ["Name", "Count"]);
        assert_eq!(rows.len(), 2);
        assert_eq!(cell_text(&rows[0][0]), "a");
        assert!(rows[1][0].iter().any(|s| s.bold && s.text == "b"));
        assert!(rows[1][1].iter().any(|s| s.code && s.text == "2"));
        // outer pipes are optional
        let b = parse("a | b\n--- | ---\n1 | 2");
        let (_, header, rows) = table(&b[0]);
        assert_eq!((header.len(), rows.len()), (2, 1));
    }

    #[test]
    fn delimiter_colons_set_the_alignment_of_each_column() {
        let b = parse("| a | b | c | d |\n| :--- | ---: | :---: | --- |\n| 1 | 2 | 3 | 4 |");
        let (align, ..) = table(&b[0]);
        assert_eq!(align, [Align::Left, Align::Right, Align::Center, Align::Left]);
    }

    #[test]
    fn an_escaped_pipe_stays_text_and_a_code_span_keeps_its_pipes() {
        let b = parse("| a | b |\n|---|---|\n| x \\| y | `p|q` |");
        let (_, _, rows) = table(&b[0]);
        assert_eq!(rows[0].len(), 2);
        assert_eq!(cell_text(&rows[0][0]), "x | y");
        assert!(rows[0][1].iter().any(|s| s.code && s.text == "p|q"), "{:?}", rows[0][1]);
    }

    #[test]
    fn short_rows_are_padded_and_extra_cells_dropped() {
        let b = parse("| a | b | c |\n|---|---|---|\n| 1 |\n| 1 | 2 | 3 | 4 | 5 |");
        let (_, header, rows) = table(&b[0]);
        assert_eq!(header.len(), 3);
        assert_eq!(rows[0].len(), 3);
        assert!(rows[0][1].is_empty() && rows[0][2].is_empty());
        assert_eq!(rows[1].len(), 3);
        assert_eq!(cell_text(&rows[1][2]), "3");
    }

    #[test]
    fn a_delimiter_with_another_cell_count_is_a_paragraph() {
        let b = parse("| a | b |\n|---|---|---|\n| 1 | 2 |");
        assert!(matches!(b.as_slice(), [Block::Para(_)]), "{b:?}");
        let b = parse("| a | b |\n| x | y |");
        assert!(matches!(b.as_slice(), [Block::Para(_)]), "{b:?}");
    }

    #[test]
    fn a_table_ends_at_a_blank_line_or_a_line_without_a_pipe() {
        let b = parse("Intro text\n| a | b |\n|---|---|\n| 1 | 2 |\nafter the table\n\n| c |\n|---|\n| 3 |\n\nlast");
        assert!(matches!(&b[0], Block::Para(_)), "{b:?}");
        let (_, _, rows) = table(&b[1]);
        assert_eq!(rows.len(), 1);
        assert!(matches!(&b[2], Block::Para(sp) if cell_text(sp) == "after the table"), "{b:?}");
        let (_, header, rows) = table(&b[3]);
        assert_eq!((header.len(), rows.len()), (1, 1));
        assert!(matches!(&b[4], Block::Para(sp) if cell_text(sp) == "last"), "{b:?}");
    }

    #[test]
    fn a_table_inside_a_list_item_is_not_supported_and_stays_text() {
        let b = parse("- item\n  | a | b |\n  |---|---|\n  | 1 | 2 |");
        assert!(b.iter().all(|x| !matches!(x, Block::Table { .. })), "{b:?}");
    }

    fn style_env() -> (Cx, Metrics, UiTheme) {
        let mut cx = Cx::offscreen(ferrum_gfx::TextConfig::default(), ferrum_gfx::Size::new(800.0, 600.0), 1.0);
        let m = Metrics::new(0.0, 14.0, &mut cx);
        let th = UiTheme::new(crate::theme::load_theme("Dark+"));
        (cx, m, th)
    }

    const WIDE: &str = "| Start (UTC) | Source location | Duration | Notes |\n|---|---|---|---|\n| 2026-12-01 08:00 | S11E25 near the northern ridge | 3 h | calibration run before the main survey |\n| 2026-12-01 12:00 | S11E26 | 40 min | ok |";

    #[test]
    fn a_table_that_fits_keeps_its_natural_width_and_rows_in_order() {
        let (mut cx, m, th) = style_env();
        let st = Style { th: &th, m: &m, fg: th.fg, default_lang: None };
        let b = parse("| a | b |\n|---|---|\n| 1 | 2 |");
        let laid = layout(&mut cx, &b, &st, 600.0);
        assert_eq!(laid.tables.len(), 1);
        let t = &laid.tables[0];
        assert_eq!((t.rows, t.cols), (1, 2));
        assert!(laid.width > 0.0 && laid.width < 200.0, "{}", laid.width);
        assert!((t.rect.w - laid.width).abs() < 0.5);
        assert!((t.rect.h - laid.height).abs() < 0.5);
        // text: rows by line breaks, cells by tabs
        assert_eq!(laid.text, "a\tb\n1\t2");
    }

    #[test]
    fn a_wide_table_wraps_its_cells_to_fit_the_width() {
        let (mut cx, m, th) = style_env();
        let st = Style { th: &th, m: &m, fg: th.fg, default_lang: None };
        let b = parse(WIDE);
        let natural = layout(&mut cx, &b, &st, 4000.0);
        let w = 420.0;
        let fit = layout(&mut cx, &b, &st, w);
        assert!(natural.width > w, "{}", natural.width);
        assert!(fit.width <= w + 0.5, "{} > {w}", fit.width);
        assert!(fit.height > natural.height, "cells wrapped onto more lines");
        for l in &fit.lines {
            assert!(l.x + l.shaped.width() <= w + 0.5, "{:?} runs past the width", l.shaped.text());
        }
        assert_eq!(fit.text, natural.text, "wrapping changes no text");
        let very_narrow = layout(&mut cx, &b, &st, 160.0);
        assert!(very_narrow.width <= 160.5, "{}", very_narrow.width);
    }

    #[test]
    fn a_long_unbreakable_word_in_a_cell_is_broken() {
        let (mut cx, m, th) = style_env();
        let st = Style { th: &th, m: &m, fg: th.fg, default_lang: None };
        let long = "x".repeat(120);
        let b = parse(&format!("| a | b |\n|---|---|\n| {long} | y |"));
        let laid = layout(&mut cx, &b, &st, 300.0);
        assert!(laid.width <= 300.5, "{}", laid.width);
        assert!(laid.lines.iter().filter(|l| l.shaped.text().starts_with('x')).count() > 1);
    }

    #[test]
    fn the_header_row_is_bold_and_has_a_background() {
        let (mut cx, m, th) = style_env();
        let st = Style { th: &th, m: &m, fg: th.fg, default_lang: None };
        let b = parse("| Head | Other |\n|---|---|\n| body | text |");
        let laid = layout(&mut cx, &b, &st, 600.0);
        let bold_of = |text: &str| laid.lines.iter().find(|l| l.shaped.text() == text).map(|l| l.shaped.style_at(0).bold);
        assert_eq!(bold_of("Head"), Some(true));
        assert_eq!(bold_of("body"), Some(false));
        let t = &laid.tables[0];
        assert!(laid.rects.iter().any(|(r, _)| r.y == 0.0 && r.x == 0.0 && (r.w - t.rect.w).abs() < 1.5 && r.h > 10.0), "a header background");
    }

    #[test]
    fn right_aligned_cells_end_at_the_column_edge() {
        let (mut cx, m, th) = style_env();
        let st = Style { th: &th, m: &m, fg: th.fg, default_lang: None };
        let b = parse("| name | n |\n|:---|---:|\n| a-long-name-here | 1 |\n| b | 22222 |");
        let laid = layout(&mut cx, &b, &st, 600.0);
        let right = |text: &str| laid.lines.iter().find(|l| l.shaped.text() == text).map(|l| l.x + l.shaped.width()).unwrap();
        let left = |text: &str| laid.lines.iter().find(|l| l.shaped.text() == text).map(|l| l.x).unwrap();
        assert!((right("1") - right("22222")).abs() < 0.5);
        assert!((left("a-long-name-here") - left("b")).abs() < 0.5);
    }

    #[test]
    fn a_hover_with_a_table_lays_out_with_the_other_blocks() {
        let (mut cx, m, th) = style_env();
        let st = Style { th: &th, m: &m, fg: th.fg, default_lang: None };
        let b = parse("Before\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\nAfter");
        let laid = layout(&mut cx, &b, &st, 300.0);
        assert_eq!(laid.tables.len(), 1);
        assert!(laid.tables[0].rect.y > 0.0);
        assert_eq!(laid.text, "Before\n\na\tb\n1\t2\n\nAfter");
    }
}
