//! Incremental, exact layout of streaming chat text ("Typing while an
//! agent streams").
//!
//! A message is laid out as a sequence of UNITS: source ranges cut by a prefix-stable
//! segmentation, each parsed (Markdown, or plain text) and laid out on its own. The layout
//! of a text is DEFINED as the concatenation of its units' layouts, one-shot or not:
//!
//! * cuts: after a blank line outside a fenced code block; and, once a unit has
//!   [`MD_PIECE`] bytes, before a line or after a space where the text goes on with a letter
//!   or a number that does not start a list (so the next unit starts as an ordinary
//!   paragraph; never inside a fenced block, never inside a line that starts a list,
//!   heading, quote, rule, fence or reference). A paragraph longer than [`MD_PIECE`] is
//!   therefore laid out in pieces; inline marks do not continue across a piece boundary.
//! * every cut decision depends only on the text before it plus at most [`LOOKAHEAD`]
//!   bytes: a cut is FINAL once that much text follows it. Final units never change when
//!   text is appended, so their layouts are kept; only the units after the last final cut
//!   (the tail) are laid out again.
//!
//! So the final rendering equals a from-scratch layout of the whole text for any chunking
//! of the deltas and any per-frame budget (property test below). Per frame the work is
//! bounded by a thread-CPU budget: units are laid out until it is used up (at least one),
//! the rest follows in the next chat frames (the chat says how much is behind).

use std::sync::Arc;

use ferrum_gfx::Cx;

use crate::lsp::markdown::{self, Laid};

/// Units grow to about this size before a cut inside a paragraph is taken.
pub const MD_PIECE: usize = 2048;
/// Bytes after a cut that its decision may look at (a list marker `123. ` is 5 bytes).
pub const LOOKAHEAD: usize = 5;

/// Laid-out blocks (and whether each is a code block).
pub type Blocks = Vec<(Laid, bool)>;

/// The segmenter's state at a cut (or at the start of the text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seg {
    unit_start: usize,
    /// Inside a fenced code block: its fence character (`` ` `` or `~`).
    fence: Option<u8>,
    at_line_start: bool,
    /// The current line is ordinary paragraph text (cuts inside it are allowed).
    line_plain: bool,
}

impl Default for Seg {
    fn default() -> Self {
        Seg {
            unit_start: 0,
            fence: None,
            at_line_start: true,
            line_plain: false,
        }
    }
}

/// Does the text at `c` start an ordinary paragraph (a letter, or a number that is not a
/// list marker)? `None`: not enough text yet to tell.
fn safe_start(b: &[u8], c: usize) -> Option<bool> {
    let x = *b.get(c)?;
    if x.is_ascii_alphabetic() {
        return Some(true);
    }
    if !x.is_ascii_digit() {
        return Some(false);
    }
    let k = b[c..]
        .iter()
        .take(4)
        .take_while(|d| d.is_ascii_digit())
        .count();
    if k >= 4 {
        return Some(true);
    }
    let after = *b.get(c + k)?;
    Some(after != b'.' && after != b')')
}

/// Does the line before the one starting at `i` hold a pipe? A table is never cut after a
/// line with one (the rows of a table stay in one unit).
fn prev_line_has_pipe(b: &[u8], i: usize) -> bool {
    if i == 0 {
        return false;
    }
    let before = &b[..i - 1];
    let start = before.iter().rposition(|&c| c == b'\n').map_or(0, |p| p + 1);
    before[start..].contains(&b'|')
}

/// The next final cuts in `text` after the state `st` (each with the state after it), at
/// most `max` (the scan stops there: a frame scans only as far as it lays out).
fn cuts(text: &str, mut st: Seg, plain: bool, max: usize) -> Vec<(usize, Seg)> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = st.unit_start;
    // resume where the state was taken: the unit start is a cut position
    loop {
        if i >= b.len() {
            break;
        }
        if st.at_line_start {
            let end = b[i..].iter().position(|&c| c == b'\n').map(|p| i + p);
            if plain {
                if i > st.unit_start && i - st.unit_start >= MD_PIECE {
                    st = Seg {
                        unit_start: i,
                        ..st
                    };
                    out.push((i, st));
                    if out.len() >= max {
                        return out;
                    }
                }
                st.at_line_start = false;
                st.line_plain = true;
                continue;
            }
            let Some(end) = end else {
                // an incomplete line: only whether it is ordinary text can be told
                if st.fence.is_some() {
                    break;
                }
                match safe_start(b, i) {
                    None => break,
                    Some(p) => {
                        if p && i > st.unit_start
                            && i - st.unit_start >= MD_PIECE
                            && i + LOOKAHEAD <= b.len()
                            && !prev_line_has_pipe(b, i)
                        {
                            st = Seg {
                                unit_start: i,
                                ..st
                            };
                            out.push((i, st));
                            if out.len() >= max {
                                return out;
                            }
                        }
                        st.at_line_start = false;
                        st.line_plain = p;
                        continue;
                    }
                }
            };
            // a complete line, judged as the parser sees it (hidden characters revealed)
            let line = ferrum_agent::policy::reveal_text(&text[i..end]);
            let t = line.trim_start();
            if let Some(f) = st.fence {
                let fence = if f == b'`' { "```" } else { "~~~" };
                if t.starts_with(fence) {
                    st.fence = None;
                }
                i = end + 1;
                continue;
            }
            if t.starts_with("```") || t.starts_with("~~~") {
                st.fence = Some(t.as_bytes()[0]);
                i = end + 1;
                continue;
            }
            if t.is_empty() {
                i = end + 1;
                st = Seg {
                    unit_start: i,
                    fence: None,
                    at_line_start: true,
                    line_plain: false,
                };
                out.push((i, st));
                if out.len() >= max {
                    return out;
                }
                continue;
            }
            let p = safe_start(b, i) == Some(true);
            if p && i > st.unit_start && i - st.unit_start >= MD_PIECE && i + LOOKAHEAD <= b.len() && !prev_line_has_pipe(b, i) {
                st = Seg {
                    unit_start: i,
                    ..st
                };
                out.push((i, st));
                if out.len() >= max {
                    return out;
                }
            }
            st.at_line_start = false;
            st.line_plain = p;
            continue;
        }
        // inside a line: up to its end, cutting after a space where allowed
        let end = b[i..].iter().position(|&c| c == b'\n').map(|p| i + p);
        let stop = end.unwrap_or(b.len());
        let mut undecided = false;
        if st.line_plain && st.fence.is_none() {
            let mut c = i.max(st.unit_start + MD_PIECE).max(1);
            while c < stop {
                if b[c - 1] == b' ' {
                    // a line with a pipe may be a table row: no cut inside it
                    let line_start = b[..c].iter().rposition(|&x| x == b'\n').map_or(0, |p| p + 1);
                    if b[line_start..(c + LOOKAHEAD).min(stop)].contains(&b'|') {
                        c = stop;
                        break;
                    }
                    match safe_start(b, c) {
                        None => {
                            undecided = true;
                            break;
                        }
                        Some(true) if c + LOOKAHEAD <= b.len() => break,
                        Some(true) => {
                            undecided = true;
                            break;
                        }
                        Some(false) => {}
                    }
                }
                c += 1;
            }
            if undecided {
                break;
            }
            if c < stop {
                st = Seg {
                    unit_start: c,
                    ..st
                };
                out.push((c, st));
                if out.len() >= max {
                    return out;
                }
                i = c;
                continue;
            }
        }
        match end {
            Some(e) => {
                i = e + 1;
                st.at_line_start = true;
                st.line_plain = false;
            }
            None => break,
        }
    }
    out
}

/// Split paragraphs longer than [`MD_PIECE`] at whitespace into pieces (a unit can still
/// hold a long list item or heading line).
fn split_long_paras(blocks: Vec<markdown::Block>) -> Vec<markdown::Block> {
    let mut out = Vec::with_capacity(blocks.len());
    for b in blocks {
        match b {
            markdown::Block::Para(spans)
                if spans.iter().map(|s| s.text.len()).sum::<usize>() > MD_PIECE =>
            {
                let mut cur: Vec<markdown::Span> = Vec::new();
                let mut n = 0;
                for sp in spans {
                    let mut rest = sp.text.as_str();
                    while n + rest.len() > MD_PIECE {
                        let room = MD_PIECE.saturating_sub(n).max(1);
                        let mut cut = rest
                            .char_indices()
                            .map(|(i, _)| i)
                            .take_while(|i| *i <= room)
                            .last()
                            .unwrap_or(0);
                        if let Some(ws) = rest[..cut].rfind(char::is_whitespace) {
                            cut = ws + 1;
                        }
                        if cut == 0 {
                            cut = rest.char_indices().nth(1).map_or(rest.len(), |(i, _)| i);
                        }
                        cur.push(markdown::Span {
                            text: rest[..cut].to_string(),
                            ..sp.clone()
                        });
                        out.push(markdown::Block::Para(std::mem::take(&mut cur)));
                        n = 0;
                        rest = &rest[cut..];
                    }
                    if !rest.is_empty() {
                        n += rest.len();
                        cur.push(markdown::Span {
                            text: rest.to_string(),
                            ..sp.clone()
                        });
                    }
                }
                if !cur.is_empty() {
                    out.push(markdown::Block::Para(cur));
                }
            }
            b => out.push(b),
        }
    }
    out
}

/// Lay out one unit (agent text never shows hidden characters).
fn lay_unit(
    cx: &mut Cx,
    st: &markdown::Style<'_>,
    w: f32,
    plain: bool,
    src: &str,
    out: &mut Blocks,
) {
    let t = ferrum_agent::policy::reveal_text(src);
    for b in split_long_paras(if plain {
        markdown::plain(&t)
    } else {
        markdown::parse(&t)
    }) {
        let code = matches!(b, markdown::Block::Code { .. });
        let inner = if code { w - st.m.px(16.0) } else { w };
        out.push((markdown::layout(cx, &[b], st, inner.max(40.0)), code));
    }
}

/// The layout of one text, kept between frames.
#[derive(Clone)]
pub struct MdLayout {
    width: u32,
    plain: bool,
    /// The text of the final units (to tell that the text still starts with it).
    frozen: Arc<str>,
    seg: Seg,
    /// Layouts of the final units.
    pub frozen_blocks: Arc<Blocks>,
    /// Layout of the text after them (empty when the budget ran out before it).
    pub tail: Arc<Blocks>,
    /// Source bytes shown (final units + the laid-out tail).
    pub covered: usize,
    /// Hash of the text after the final units when the tail was laid out.
    tail_hash: u64,
}

impl MdLayout {
    pub fn blocks(&self) -> impl Iterator<Item = &(Laid, bool)> {
        self.frozen_blocks.iter().chain(self.tail.iter())
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    /// Lay out `text` at width `w`, reusing `prev` where it still applies. `deadline`: a
    /// thread-CPU time (ns) after which no further unit is started (at least one is laid
    /// out per call); `None`: everything. Returns the layout and the bytes laid out now.
    pub fn update(
        prev: Option<MdLayout>,
        cx: &mut Cx,
        st: &markdown::Style<'_>,
        w: f32,
        plain: bool,
        text: &str,
        deadline: Option<u64>,
    ) -> (MdLayout, usize) {
        let w32 = w as u32;
        let mut m = match prev {
            Some(p) if p.width == w32 && p.plain == plain && text.starts_with(&*p.frozen) => p,
            _ => MdLayout {
                width: w32,
                plain,
                frozen: Arc::from(""),
                seg: Seg::default(),
                frozen_blocks: Arc::new(Vec::new()),
                tail: Arc::new(Vec::new()),
                covered: 0,
                tail_hash: 0,
            },
        };
        let tail_hash = ferrum_agent::util::fnv64(&[&text.as_bytes()[m.frozen.len()..]]);
        if m.covered == text.len() && m.tail_hash == tail_hash && (m.covered > 0 || text.is_empty())
        {
            return (m, 0);
        }
        let mut laid = 0usize;
        let mut first = true;
        let over = |first: bool| {
            !first
                && deadline.is_some_and(|d| {
                    ferrum_platform::process::thread_cpu_ns().is_some_and(|now| now >= d)
                })
        };
        let from = m.seg.unit_start;
        let mut start = from;
        let mut done_all = true;
        'scan: loop {
            let batch = cuts(text, m.seg, plain, 16);
            if batch.is_empty() {
                break;
            }
            for (cut, seg) in batch {
                if over(first) {
                    done_all = false;
                    break 'scan;
                }
                first = false;
                let blocks = Arc::make_mut(&mut m.frozen_blocks);
                lay_unit(cx, st, w, plain, &text[start..cut], blocks);
                laid += cut - start;
                start = cut;
                m.seg = seg;
            }
        }
        if start != from {
            m.frozen = Arc::from(&text[..start]);
        }
        m.tail = Arc::new(Vec::new());
        m.covered = start;
        if done_all && start < text.len() && !over(first) {
            let mut tail = Vec::new();
            lay_unit(cx, st, w, plain, &text[start..], &mut tail);
            laid += text.len() - start;
            m.tail = Arc::new(tail);
            m.covered = text.len();
            m.tail_hash = ferrum_agent::util::fnv64(&[&text.as_bytes()[start..]]);
        } else if done_all && start == text.len() {
            m.covered = text.len();
            m.tail_hash = ferrum_agent::util::fnv64(&[b""]);
        }
        (m, laid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_gfx::{Size, TextConfig};

    fn sig(blocks: &[(Laid, bool)]) -> Vec<String> {
        blocks
            .iter()
            .flat_map(|(l, code)| {
                let mut v = vec![format!(
                    "block code={code} h={} w={} rects={}",
                    l.height,
                    l.width,
                    l.rects.len()
                )];
                v.extend(l.lines.iter().map(|ln| {
                    format!(
                        "{:?}@{},{} h={} w={}",
                        ln.shaped.text(),
                        ln.x,
                        ln.y,
                        ln.h,
                        ln.shaped.width()
                    )
                }));
                v
            })
            .collect()
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    const LONG_WORD: &str = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    const PIECES: &[&str] = &[
        "word ",
        "Hello, world. ",
        "**bold** ",
        "*it* ",
        "`code` ",
        "[link](http://x) ",
        "_snake_case_ ",
        "~~gone~~ ",
        "\n",
        "\n\n",
        "\n- item one\n",
        "\n* star item\n",
        "\n1. first\n",
        "12) twelve ",
        "\n# Heading\n",
        "\n## Sub\n",
        "\n> quoted\n",
        "\n---\n",
        "\n```rust\nfn x() {}\n\nlet y = 1;\n```\n",
        "\n~~~\nraw\n~~~\n",
        "  indented\n",
        "\u{200b}hidden ",
        "\u{202e}bidi ",
        "émoji 🦀 ",
        "\t",
        "1234. ",
        "9. ",
        "[ref]: http://y\n",
        LONG_WORD,
        "0 1 2 3 4 5 6 7 8 9 ",
        "\n| a | b |\n|---|:-:|\n| 1 | two words |\n",
        "x | y\n--- | ---\n",
        " | ",
    ];

    fn random_md(r: &mut Rng, n: usize) -> String {
        let mut s = String::new();
        while s.len() < n {
            let i = r.below(PIECES.len());
            s.push_str(PIECES[i]);
        }
        s
    }

    fn style_env() -> (Cx, crate::workbench::Metrics, crate::theme::UiTheme) {
        let mut cx = Cx::offscreen(TextConfig::default(), Size::new(800.0, 600.0), 1.0);
        let m = crate::workbench::Metrics::new(0.0, 14.0, &mut cx);
        let th = crate::theme::UiTheme::new(crate::theme::load_theme("Dark+"));
        (cx, m, th)
    }

    /// The equivalence property: random Markdown (and plain text), streamed in random delta
    /// chunkings with random per-call budgets, ends with exactly the lines a one-shot layout
    /// of the whole text gives.
    #[test]
    fn random_chunkings_lay_out_exactly_like_one_shot() {
        let (mut cx, m, th) = style_env();
        let st = markdown::Style {
            th: &th,
            m: &m,
            fg: th.fg,
            default_lang: None,
        };
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        for case in 0..60 {
            let plain = case % 5 == 4;
            let len = [200, 3000, 9000, 20000][case % 4];
            let text = random_md(&mut r, len);
            let w = [180.0, 420.0][case % 2];
            let (one, _) = MdLayout::update(None, &mut cx, &st, w, plain, &text, None);
            assert_eq!(one.covered, text.len());
            let want = sig(&one.blocks().cloned().collect::<Vec<_>>());
            let mut prev: Option<MdLayout> = None;
            let mut at = 0;
            while at < text.len() {
                let big = r.below(4) == 0;
                let mut step = 1 + r.below(if big { 4000 } else { 40 });
                while !text.is_char_boundary((at + step).min(text.len())) {
                    step += 1;
                }
                at = (at + step).min(text.len());
                // sometimes a frame with no layout at all, sometimes a tiny budget
                if r.below(3) == 0 {
                    continue;
                }
                let deadline = if r.below(2) == 0 { Some(0) } else { None };
                let (l, _) =
                    MdLayout::update(prev.take(), &mut cx, &st, w, plain, &text[..at], deadline);
                prev = Some(l);
            }
            // the frames after the stream ends: until everything is laid out
            for _ in 0..10_000 {
                let (l, _) = MdLayout::update(prev.take(), &mut cx, &st, w, plain, &text, Some(0));
                let done = l.covered == text.len();
                prev = Some(l);
                if done {
                    break;
                }
            }
            let got = prev.unwrap();
            assert_eq!(got.covered, text.len(), "case {case}: caught up");
            assert_eq!(
                sig(&got.blocks().cloned().collect::<Vec<_>>()),
                want,
                "case {case} (plain {plain}, {} bytes)",
                text.len()
            );
        }
    }

    /// Appending to a long message lays out a bounded amount: the final units are kept.
    #[test]
    fn appending_lays_out_only_the_tail() {
        let (mut cx, m, th) = style_env();
        let st = markdown::Style {
            th: &th,
            m: &m,
            fg: th.fg,
            default_lang: None,
        };
        let mut text: String = (0..60_000).map(|i| format!("{} ", i % 10)).collect();
        let (l, n) = MdLayout::update(None, &mut cx, &st, 400.0, false, &text, None);
        assert_eq!(n, text.len());
        text.push_str("more words here ");
        let (_, n) = MdLayout::update(Some(l), &mut cx, &st, 400.0, false, &text, None);
        assert!(
            n < 2 * MD_PIECE + 64,
            "laid out {n} bytes again of {}",
            text.len()
        );
    }
}
