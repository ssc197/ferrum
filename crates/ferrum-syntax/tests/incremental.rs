//! Incremental injection layers, interrupted parses and stale-tree robustness.
#![cfg(feature = "bundled-grammars")] // these parse real code: they need the grammars in the binary

use std::ops::Range;
use std::sync::atomic::Ordering;
use std::time::Instant;

use ferrum_syntax::*;

fn reg() -> LanguageRegistry {
    LanguageRegistry::builtin()
}

fn point(s: &str, off: usize) -> (u32, u32) {
    let before = &s[..off];
    let row = before.matches('\n').count() as u32;
    let col = (off - before.rfind('\n').map(|i| i + 1).unwrap_or(0)) as u32;
    (row, col)
}

fn edit_at(text: &str, start: usize, old_len: usize, insert: &str) -> (String, Edit) {
    let mut new = String::with_capacity(text.len() + insert.len());
    new.push_str(&text[..start]);
    new.push_str(insert);
    new.push_str(&text[start + old_len..]);
    let e = Edit {
        start_byte: start,
        old_end_byte: start + old_len,
        new_end_byte: start + insert.len(),
        start_point: point(text, start),
        old_end_point: point(text, start + old_len),
        new_end_point: point(&new, start + insert.len()),
    };
    (new, e)
}

// ---------------------------------------------------------------- perf

fn big_markdown(blocks: usize) -> String {
    let mut s = String::new();
    for n in 0..blocks {
        s.push_str(&format!("Paragraph {n} with *emphasis* and `code`.\n\n"));
        s.push_str(&format!(
            "```rust\nfn func_{n}(a: u32) -> u32 {{\n    let v = a + {n}; // c\n    v\n}}\n```\n\n"
        ));
    }
    s
}

fn big_html(lines: usize) -> String {
    let mut s = String::from("<html><body><p>hi</p>\n<script>\n");
    for n in 0..lines {
        s.push_str(&format!("function f{n}(a) {{ return a + {n}; }}\n"));
    }
    s.push_str("</script>\n<style>.a { color: red; }</style></body></html>\n");
    s
}

fn time_doc(label: &str, lang: &str, src: &str, edit_needle: &str, view_at: usize) {
    let l = reg().by_id(lang).unwrap();
    let _ = l.grammar();
    let mut st = SyntaxState::new(l);
    st.set_timeout(None);
    let t = Instant::now();
    st.parse_str(src, &[]);
    let full = t.elapsed();
    let start = src[..view_at].rfind('\n').map_or(0, |i| i + 1);
    let end = start + src[start..].match_indices('\n').nth(60).unwrap().0;
    let t = Instant::now();
    let n = st.highlights_str(start..end, src).len();
    let first_hl = t.elapsed();

    let pos = view_at + src[view_at..].find(edit_needle).unwrap_or(0) + edit_needle.len();
    let (new, e) = edit_at(src, pos, 0, "1");
    let t = Instant::now();
    st.parse_str(&new, &[e]);
    let inc = t.elapsed();
    let t = Instant::now();
    let m = st.highlights_str(start..end + 1, &new).len();
    let inc_hl = t.elapsed();
    println!(
        "{label}: {} KB | full parse {full:?} | first visible hl ({n} spans) {first_hl:?} | \
         1-char edit: reparse {inc:?} + visible hl ({m} spans) {inc_hl:?} = {:?}",
        src.len() / 1000,
        inc + inc_hl
    );
}

#[test]
#[ignore]
fn perf_injections() {
    let md = big_markdown(2000);
    let mid = md.len() / 2;
    // Edit inside a code fence (a digit in `a + N`) and inside a paragraph.
    time_doc("markdown fence edit", "markdown", &md, "let v = a + ", mid);
    time_doc("markdown prose edit", "markdown", &md, "Paragraph ", mid);
    let html = big_html(20_000);
    let mid = html.len() / 2;
    time_doc("html script edit", "html", &html, "return a + ", mid);
    time_doc("html prose edit", "html", &html, "<p>hi", 0);
}

// ---------------------------------------------------------------- helpers

/// Per-byte scope table; asserts the span invariants.
fn paint(spans: &[HighlightSpan], range: Range<usize>) -> Vec<Option<ScopeId>> {
    let mut v = vec![None; range.len()];
    let mut last_end = 0;
    for s in spans {
        assert!(s.range.start >= last_end, "spans overlap or unsorted");
        assert!(s.range.start < s.range.end, "empty span");
        last_end = s.range.end;
        assert!(
            s.range.start >= range.start && s.range.end <= range.end,
            "span {:?} outside requested range {range:?}",
            s.range
        );
        for b in s.range.clone() {
            v[b - range.start] = Some(s.scope);
        }
    }
    v
}

fn fresh(lang: &str, text: &str) -> SyntaxState {
    let mut st = SyntaxState::new(reg().by_id(lang).unwrap());
    st.set_timeout(None);
    assert_eq!(st.parse_str(text, &[]), ParseStatus::Complete);
    st
}

/// Highlights of `inc` must equal those of a fresh full parse over the whole text and a
/// few windows; the root trees must be identical too.
fn assert_same_as_fresh(lang: &str, inc: &SyntaxState, text: &str, label: &str) {
    let f = fresh(lang, text);
    assert_eq!(inc.sexp(), f.sexp(), "{label}: host tree differs");
    let n = text.len();
    let a = paint(&inc.highlights_str(0..n, text), 0..n);
    let b = paint(&f.highlights_str(0..n, text), 0..n);
    if a != b {
        let at = a.iter().zip(&b).position(|(x, y)| x != y).unwrap();
        panic!("{label}: highlights differ from fresh parse at byte {at} of {n}");
    }
}

struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn random_edit(rng: &mut Lcg, text: &str, vocab: &[&str], delete: bool) -> (String, Edit) {
    let mut start = rng.below(text.len() + 1);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = if delete {
        (start + rng.below(6)).min(text.len())
    } else {
        start
    };
    while !text.is_char_boundary(end) {
        end += 1;
    }
    let ins = if delete && rng.below(4) == 0 {
        ""
    } else {
        vocab[rng.below(vocab.len())]
    };
    edit_at(text, start, end - start, ins)
}

const MD_SRC: &str = "# Title\n\nSome *emphasis* and `code`.\n\n```rust\nfn alpha() -> u32 {\n    let x = 1;\n    x\n}\n```\n\nMiddle paragraph with **strong**.\n\n```python\ndef beta(a):\n    return a + 1\n```\n\n- item one\n- item two\n\n```js\nconst g = \"s\";\n```\n\nTail text.\n";

const HTML_SRC: &str = "<html>\n<head><style>.a { color: red; }\n.b { margin: 0; }</style></head>\n<body class=\"x\">\n<p>hello</p>\n<script>\nconst a = \"s\";\nfunction f(x) { return x + 1; }\n</script>\n<div id=\"d\">t</div>\n<script>let z = 2;</script>\n</body>\n</html>\n";

type Step = (&'static str, usize, &'static str);

/// Apply `steps` (needle, bytes to delete, replacement), comparing with a fresh parse
/// after each. Highlights are requested between some edits so layer trees exist (and are
/// reused) at the next edit.
fn run_steps(lang: &str, src: &str, steps: &[Step]) {
    let mut text = src.to_string();
    let mut st = fresh(lang, &text);
    for (i, (needle, del, ins)) in steps.iter().enumerate() {
        if i % 3 != 2 {
            // Warm: parse some layer trees (whole document, then a window).
            let n = text.len();
            let _ = st.highlights_str(0..n, &text);
        }
        let Some(pos) = text.find(needle) else {
            panic!("step {i}: needle {needle:?} not found");
        };
        let (new, e) = edit_at(&text, pos, *del, ins);
        text = new;
        assert_eq!(st.parse_str(&text, &[e]), ParseStatus::Complete);
        assert_same_as_fresh(lang, &st, &text, &format!("{lang} step {i} {needle:?}"));
    }
}

// ---------------------------------------------------------------- correctness

#[test]
fn markdown_edits_match_fresh_parse() {
    run_steps(
        "markdown",
        MD_SRC,
        &[
            ("let x = 1", 1, "l"),                       // inside a fence
            ("Some", 4, "Many more"),                    // outside, before fences
            ("a + 1", 5, "a + 100"),                     // inside another fence
            ("Tail", 0, "Extra paragraph.\n\n"),         // after all fences
            ("```python", 9, "```ruby"),                 // language change -> no layer
            ("```ruby", 7, "```python"),                 // and back
            ("def beta", 0, "# c\n"),                    // inside fence, new line
            ("```js", 0, "```rust\nfn q() {}\n```\n\n"), // new fence before another
            ("const g", 7, "let"),                       // shrink a fence's content
            ("\n```\n\nExtra", 4, "\n"),                 // remove a closing fence
            ("Middle", 0, "```\n"),                      // open an unlabeled fence
            ("- item one", 10, "* item"),                // list edit
        ],
    );
}

#[test]
fn html_edits_match_fresh_parse() {
    run_steps(
        "html",
        HTML_SRC,
        &[
            ("return x", 0, "// c\n    "),            // inside first script
            ("color: red", 3, "background"),          // inside style
            ("hello", 5, "hello world"),              // outside any injection
            ("let z", 5, "var z"),                    // inside second script
            ("<div id", 0, "<script>1+1</script>\n"), // new script element
            ("</script>\n<div", 9, ""),               // unterminate script
            ("\n<div", 0, "</script>"),               // re-terminate
            ("margin: 0", 9, "margin: 1px"),          // style again
            ("<style>", 7, "<style media=\"x\">"),    // attribute on the host node
            ("const a", 0, "let q = 1;\n"),           // edit at start of script content
        ],
    );
}

type EditGen<'a> = &'a dyn Fn(&mut Lcg, &str) -> (String, Edit);

/// Edit generator for HTML that keeps the document well-formed: whole lines are inserted
/// or removed at line starts, with content suited to the surrounding element. Garbage
/// injected content is avoided on purpose: tree-sitter's error recovery on it depends on
/// the absolute offset of the text, so even two fresh parses of identical layer text at
/// different offsets can disagree, which makes "equals a fresh parse" meaningless there.
fn html_edit(rng: &mut Lcg, text: &str) -> (String, Edit) {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .filter(|&i| i < text.len())
        .collect();
    let pos = starts[rng.below(starts.len())];
    let before = &text[..pos];
    let inside =
        |open: &str, close: &str| before.rfind(open) > before.rfind(close) && before.contains(open);
    let frag: &[&str] = if inside("<script>", "</script>") {
        &[
            "let a = 1;\n",
            "function g(x) { return x * 2; }\n",
            "// é\n",
        ]
    } else if inside("<style>", "</style>") {
        &[".z { color: red; }\n", "p { margin: 0 }\n"]
    } else {
        &[
            "<p>x</p>\n",
            "<div>é</div>\n",
            "<script>let q = 2;</script>\n",
            "<style>.q { margin: 0 }</style>\n",
        ]
    };
    if rng.below(4) == 0 {
        let line_end = text[pos..].find('\n').map_or(text.len(), |i| pos + i + 1);
        // Only drop lines that carry no element boundary.
        let line = &text[pos..line_end];
        if !line.contains('<') {
            return edit_at(text, pos, line_end - pos, "");
        }
    }
    edit_at(text, pos, 0, frag[rng.below(frag.len())])
}

fn random_sequence(lang: &str, src: &str, seed: u64, steps: usize, gen_edit: EditGen) {
    let mut rng = Lcg(seed);
    let mut text = src.to_string();
    let mut st = fresh(lang, &text);
    let mut hist: Vec<String> = Vec::new();
    for i in 0..steps {
        match rng.below(3) {
            0 => {
                let n = text.len();
                let _ = st.highlights_str(0..n, &text);
            }
            1 => {
                let n = text.len();
                let a = rng.below(n.max(1));
                let b = (a + rng.below(400)).min(n);
                if a < b && text.is_char_boundary(a) && text.is_char_boundary(b) {
                    let _ = st.highlights_str(a..b, &text);
                }
            }
            _ => {}
        }
        let (new, e) = gen_edit(&mut rng, &text);
        hist.push(format!("{e:?} -> {new:?}"));
        text = new;
        assert_eq!(st.parse_str(&text, &[e]), ParseStatus::Complete);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_same_as_fresh(lang, &st, &text, &format!("{lang} seed {seed} step {i}"));
        }));
        if r.is_err() {
            for h in hist.iter().rev().take(4).rev() {
                eprintln!("{h}");
            }
            panic!("mismatch");
        }
    }
}

#[test]
fn random_edits_markdown_and_html_match_fresh_parse() {
    let md_vocab = [
        "`",
        "```",
        "```rust\n",
        "```python\n",
        "\n",
        "\n\n",
        "fn ",
        "x",
        " ",
        "*",
        "# ",
        "é",
        "{}",
        "\n```\n",
        "let a = 1;",
        "- ",
    ];
    for seed in 1..=10 {
        random_sequence("markdown", MD_SRC, seed, 60, &|r, t| {
            random_edit(r, t, &md_vocab, true)
        });
        random_sequence("html", HTML_SRC, 100 + seed, 50, &html_edit);
    }
}

#[test]
fn edits_after_untouched_layers_keep_highlights() {
    // Many fences, repeated edits outside them and inside one: layers far from the edit
    // must keep highlighting correctly after being shifted.
    let mut text = String::new();
    for n in 0..30 {
        text.push_str(&format!(
            "Para {n}\n\n```rust\nfn f{n}() {{ let v = {n}; }}\n```\n\n"
        ));
    }
    let mut st = fresh("markdown", &text);
    let n = text.len();
    let _ = st.highlights_str(0..n, &text);
    for round in 0..10 {
        let pos = text.find(&format!("Para {}", 3 + round)).unwrap();
        let (new, e) = edit_at(&text, pos, 0, "inserted words ");
        text = new;
        st.parse_str(&text, &[e]);
        let pos = text.find(&format!("f{}()", 10 + round)).unwrap() + 3;
        let (new, e) = edit_at(&text, pos, 0, "z");
        text = new;
        st.parse_str(&text, &[e]);
        assert_same_as_fresh("markdown", &st, &text, &format!("round {round}"));
    }
}

// ---------------------------------------------------------------- interrupted parses

/// Run `parse` forcing an interruption: the text callback raises the cancel flag.
fn parse_cancelled(st: &mut SyntaxState, text: &str, edits: &[Edit]) -> ParseStatus {
    let flag = st.cancel_flag();
    let bytes = text.as_bytes();
    let mut cb = |b: usize| -> &[u8] {
        flag.store(true, Ordering::Relaxed);
        if b >= bytes.len() { &[] } else { &bytes[b..] }
    };
    st.parse(&mut cb, edits)
}

fn covers(ranges: &[Range<usize>], r: Range<usize>) -> bool {
    ranges.iter().any(|c| c.start <= r.start && c.end >= r.end)
}

#[test]
fn interrupted_parse_keeps_edits_for_resume() {
    let src = "fn alpha() -> u32 {\n    let x = 1;\n    x + 2\n}\n".repeat(400);
    let mut st = fresh("rust", &src);
    // A text-only change (`1` -> `7`): the syntax tree keeps its shape, so only the
    // recorded edit range can tell `changed_ranges` about it.
    let pos = src.find("= 1;").unwrap() + 2;
    let (text, e) = edit_at(&src, pos, 1, "7");
    assert_eq!(
        parse_cancelled(&mut st, &text, &[e]),
        ParseStatus::Interrupted
    );
    // Resume without new edits.
    assert_eq!(st.parse_str(&text, &[]), ParseStatus::Complete);
    assert!(
        covers(st.changed_ranges(), pos..pos + 1),
        "edit lost across interrupt: {:?}",
        st.changed_ranges()
    );
    assert_same_as_fresh("rust", &st, &text, "resume");
}

#[test]
fn interrupt_resume_applies_each_edit_exactly_once() {
    let src = "fn alpha() -> u32 {\n    let x = 1;\n    x + 2\n}\n".repeat(400);
    let mut st = fresh("rust", &src);
    let mut text = src.clone();
    // Edit A (interrupted), edit B (interrupted), edit C (completes): all three must be
    // applied once and all must show up in the changed ranges.
    let pa = text.find("= 1;").unwrap() + 2;
    let (t, ea) = edit_at(&text, pa, 1, "7");
    text = t;
    assert_eq!(
        parse_cancelled(&mut st, &text, &[ea]),
        ParseStatus::Interrupted
    );
    // Insert a multi-line chunk before A, so double application would shift nodes.
    let (t, eb) = edit_at(&text, 3, 0, "pub\n\n");
    text = t;
    assert_eq!(
        parse_cancelled(&mut st, &text, &[eb]),
        ParseStatus::Interrupted
    );
    let pc = text.rfind("x + 2").unwrap();
    let (t, ec) = edit_at(&text, pc, 5, "x * 3");
    text = t;
    assert_eq!(st.parse_str(&text, &[ec]), ParseStatus::Complete);
    let ranges = st.changed_ranges().to_vec();
    let pa_now = pa + 5; // A moved by edit B
    assert!(covers(&ranges, 3..8), "edit B missing: {ranges:?}");
    assert!(
        covers(&ranges, pa_now..pa_now + 1),
        "edit A missing: {ranges:?}"
    );
    assert!(covers(&ranges, pc..pc + 5), "edit C missing: {ranges:?}");
    assert_same_as_fresh("rust", &st, &text, "A,B interrupted then C");
    // Highlights from the resumed state match a fresh parse (positions not corrupted).
    let n = text.len();
    let a = paint(&st.highlights_str(0..n, &text), 0..n);
    let b = paint(&fresh("rust", &text).highlights_str(0..n, &text), 0..n);
    assert_eq!(a, b);
}

#[test]
fn interrupt_with_timeout_then_resume_markdown() {
    // Injection layers survive an interrupted parse + resume too.
    let mut text = String::new();
    for n in 0..300 {
        text.push_str(&format!("P {n}\n\n```rust\nfn f{n}() {{}}\n```\n\n"));
    }
    let mut st = fresh("markdown", &text);
    let n = text.len();
    let _ = st.highlights_str(0..n, &text);
    let pos = text.find("f150").unwrap();
    let (t, e) = edit_at(&text, pos, 0, "g");
    text = t;
    assert_eq!(
        parse_cancelled(&mut st, &text, &[e]),
        ParseStatus::Interrupted
    );
    assert_eq!(st.parse_str(&text, &[]), ParseStatus::Complete);
    assert!(covers(st.changed_ranges(), pos..pos + 1));
    assert_same_as_fresh("markdown", &st, &text, "md resume");
}

// ---------------------------------------------------------------- stale-tree fuzz

#[test]
fn highlights_on_stale_tree_never_panic_and_stay_in_range() {
    let rust = RUST.repeat(5);
    let docs: [(&str, String, &[&str]); 3] = [
        (
            "rust",
            rust,
            &["é", "日本", "fn ", "\"", "/*", "\n", "x", "{", "}"],
        ),
        (
            "markdown",
            MD_SRC.to_string(),
            &["é", "```", "\n", "`", "*", "日本", "rust\n"],
        ),
        (
            "html",
            HTML_SRC.to_string(),
            &["é", "<script>", "</", ">", "\n", "日本", "\""],
        ),
    ];
    for (lang, src, vocab) in docs {
        for seed in 0..40u64 {
            let mut rng = Lcg(seed * 7919 + 13);
            let st = fresh(lang, &src);
            if seed % 2 == 0 {
                let n = src.len();
                let _ = st.highlights_str(0..n, &src); // parse some layers first
            }
            let mut text = src.clone();
            for _ in 0..1 + rng.below(8) {
                // Mutate the text without telling the syntax state.
                text = random_edit(&mut rng, &text, vocab, true).0;
                if rng.below(5) == 0 {
                    let k = rng.below(text.len() + 1);
                    let mut k = k;
                    while !text.is_char_boundary(k) {
                        k -= 1;
                    }
                    text.truncate(k);
                }
            }
            for _ in 0..12 {
                let a = rng.below(text.len() + 20);
                let b = a + rng.below(text.len() + 20);
                let spans = st.highlights_str(a..b, &text);
                let mut last = 0;
                for s in &spans {
                    assert!(s.range.start < s.range.end);
                    assert!(s.range.start >= last, "{lang}: unsorted/overlap");
                    last = s.range.end;
                    assert!(
                        s.range.start >= a && s.range.end <= b,
                        "{lang}: out of range"
                    );
                    assert!(s.range.end <= text.len(), "{lang}: beyond text");
                    assert!(
                        text.is_char_boundary(s.range.start) && text.is_char_boundary(s.range.end),
                        "{lang}: not on char boundary"
                    );
                }
            }
        }
    }
}

const RUST: &str = "fn alpha() -> u32 {\n    let x = \"é\"; // 日本\n    x + 2\n}\n\n// comment\nstruct Beta { f: String }\n";
