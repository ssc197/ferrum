//! Find / replace over a [`Buffer`] using the `regex` crate.
//!
//! Literal queries on large buffers are searched window by window directly from
//! the rope (bounded memory, correct across window seams because a literal match
//! has a bounded length). Regex queries (and small buffers) need a contiguous
//! haystack: it is materialized once per buffer version and cached inside the
//! [`Finder`] (borrowed without copying when the rope is a single chunk), so
//! repeated find-next / find-prev / replace calls do not copy the document.
//!
//! `find_next` / `find_prev` stop at the first hit: literal queries scan windows
//! outward from the start position, regex queries scan the cached haystack from
//! the start position (forward) or in growing chunks before it (backward).

use std::borrow::Cow;
use std::ops::{Deref, Range};
use std::sync::{Arc, Mutex};

use regex::{Regex, RegexBuilder};

use crate::buffer::{Buffer, TextEdit};
use crate::chars::{CharClass, char_class};

/// Search flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// Window size for literal searches.
const WINDOW: usize = 1 << 20;

/// First chunk size of backward scans (doubles each step).
const BACK_CHUNK: usize = 1 << 16;

/// A compiled query.
///
/// Holds a cache of the last materialized haystack (keyed by buffer identity and
/// [`Buffer::version`]); drop the finder or call [`Finder::clear_cache`] to free it.
pub struct Finder {
    re: Regex,
    opts: SearchOptions,
    /// For literal queries: an upper bound on a match's byte length.
    literal_max_len: Option<usize>,
    cache: Mutex<Option<HayCache>>,
}

#[derive(Clone)]
struct HayCache {
    /// (buffer id, buffer version)
    key: (u64, u64),
    hay: Arc<str>,
}

impl Clone for Finder {
    fn clone(&self) -> Self {
        Finder {
            re: self.re.clone(),
            opts: self.opts,
            literal_max_len: self.literal_max_len,
            cache: Mutex::new(self.cache_get()),
        }
    }
}

impl std::fmt::Debug for Finder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Finder")
            .field("re", &self.re)
            .field("opts", &self.opts)
            .field("literal_max_len", &self.literal_max_len)
            .finish_non_exhaustive()
    }
}

/// A contiguous view of the whole buffer.
enum Hay<'a> {
    Borrowed(&'a str),
    Shared(Arc<str>),
}

impl Deref for Hay<'_> {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            Hay::Borrowed(s) => s,
            Hay::Shared(s) => s,
        }
    }
}

impl Finder {
    /// Compile a query. An empty query compiles but never matches.
    pub fn new(query: &str, opts: SearchOptions) -> Result<Finder, regex::Error> {
        let pattern: Cow<'_, str> = if opts.regex { Cow::Borrowed(query) } else { Cow::Owned(regex::escape(query)) };
        let re = RegexBuilder::new(&pattern)
            .case_insensitive(!opts.case_sensitive)
            .multi_line(true)
            .build()?;
        let literal_max_len = if opts.regex {
            None
        } else if opts.case_sensitive {
            Some(query.len())
        } else {
            // Case folding can change a char's UTF-8 length (e.g. K / KELVIN SIGN).
            Some(query.chars().count() * 4)
        };
        Ok(Finder { re, opts, literal_max_len, cache: Mutex::new(None) })
    }

    fn cache_get(&self) -> Option<HayCache> {
        self.cache.lock().map_or_else(|p| p.into_inner().clone(), |g| g.clone())
    }

    fn cache_set(&self, c: Option<HayCache>) {
        match self.cache.lock() {
            Ok(mut g) => *g = c,
            Err(p) => *p.into_inner() = c,
        }
    }

    /// Free the cached haystack.
    pub fn clear_cache(&self) {
        self.cache_set(None);
    }

    /// Take over `other`'s cached haystack (e.g. when the query changes while the
    /// user types in the find widget), so the new finder does not copy the
    /// document again. Stale caches are ignored automatically.
    pub fn adopt_cache(&self, other: &Finder) {
        if let Some(c) = other.cache_get() {
            self.cache_set(Some(c));
        }
    }

    /// The whole buffer as one `&str`: borrowed when the rope is a single chunk,
    /// otherwise materialized once per buffer version and cached.
    fn haystack<'b>(&self, buf: &'b Buffer) -> Hay<'b> {
        let all = buf.rope().slice(..);
        if let Some(s) = all.as_str() {
            return Hay::Borrowed(s);
        }
        let key = (buf.id(), buf.version());
        if let Some(c) = self.cache_get()
            && c.key == key
        {
            return Hay::Shared(c.hay);
        }
        let hay: Arc<str> = Arc::from(all.to_string());
        self.cache_set(Some(HayCache { key, hay: hay.clone() }));
        Hay::Shared(hay)
    }

    /// Literal query on a buffer big enough to be scanned in windows.
    fn windowed(&self, buf: &Buffer) -> Option<usize> {
        self.literal_max_len.filter(|_| buf.len_bytes() > WINDOW)
    }

    pub fn options(&self) -> SearchOptions {
        self.opts
    }

    pub fn regex(&self) -> &Regex {
        &self.re
    }

    fn never_matches(&self) -> bool {
        self.literal_max_len == Some(0) || self.re.as_str().is_empty()
    }

    /// All non-empty, non-overlapping matches in the buffer.
    pub fn find_all(&self, buf: &Buffer) -> Vec<Range<usize>> {
        self.find_in_range(buf, 0..buf.len_bytes())
    }

    /// Matches lying entirely inside `range`.
    pub fn find_in_range(&self, buf: &Buffer, range: Range<usize>) -> Vec<Range<usize>> {
        let mut out = Vec::new();
        self.scan(buf, range, &mut |m| {
            out.push(m);
            true
        });
        out
    }

    /// First match starting at or after `from`, wrapping around to the start.
    pub fn find_next(&self, buf: &Buffer, from: usize) -> Option<Range<usize>> {
        let len = buf.len_bytes();
        let from = buf.clip_offset(from.min(len));
        let mut found = None;
        self.scan(buf, from..len, &mut |m| {
            found = Some(m);
            false
        });
        if found.is_none() {
            // Wrap: only matches starting before `from` are left to find.
            let end = match self.literal_max_len {
                Some(max) => from.saturating_add(max).min(len),
                None => len,
            };
            self.scan(buf, 0..end, &mut |m| {
                found = Some(m);
                false
            });
        }
        found
    }

    /// Last match starting before `from`, wrapping around to the end.
    ///
    /// Scans backwards in growing chunks, so the cost depends on the distance to
    /// the previous match, not on the document size. (For self-overlapping
    /// literals like `aa` in `aaaa` the match found can be the overlapping one a
    /// backward search sees first.)
    pub fn find_prev(&self, buf: &Buffer, from: usize) -> Option<Range<usize>> {
        let len = buf.len_bytes();
        let from = buf.clip_offset(from.min(len));
        self.last_starting_in(buf, 0, from).or_else(|| self.last_starting_in(buf, from, len))
    }

    /// The last match whose start lies in `lo..hi`.
    fn last_starting_in(&self, buf: &Buffer, lo: usize, hi: usize) -> Option<Range<usize>> {
        if self.never_matches() || lo >= hi {
            return None;
        }
        let windowed = self.windowed(buf);
        let hay = if windowed.is_some() { None } else { Some(self.haystack(buf)) };
        let mut chunk = BACK_CHUNK;
        let mut end = hi;
        loop {
            let start = buf.clip_offset(end.saturating_sub(chunk).max(lo));
            let mut best = None;
            let mut keep = |m: Range<usize>| {
                if m.start >= end {
                    return false;
                }
                best = Some(m);
                true
            };
            if let Some(h) = &hay {
                scan_starts(&self.re, h, start, self.opts.whole_word, &mut keep);
            } else if let Some(max) = windowed {
                let scan_end = end.saturating_add(max).min(buf.len_bytes());
                self.scan_windows(buf, start..scan_end, max, &mut keep);
            }
            if best.is_some() || start <= lo {
                return best;
            }
            end = start;
            chunk = chunk.saturating_mul(2);
        }
    }

    /// Calls `f` for each match fully inside `range`; stops when `f` returns false.
    fn scan(&self, buf: &Buffer, range: Range<usize>, f: &mut dyn FnMut(Range<usize>) -> bool) {
        if self.never_matches() || range.start >= range.end {
            return;
        }
        let range = buf.clip_offset(range.start)..buf.clip_offset(range.end);
        match self.windowed(buf) {
            Some(max_len) => self.scan_windows(buf, range, max_len, f),
            None => {
                let hay = self.haystack(buf);
                scan_str(&self.re, &hay, 0, range, self.opts.whole_word, f);
            }
        }
    }

    fn scan_windows(
        &self,
        buf: &Buffer,
        range: Range<usize>,
        max_len: usize,
        f: &mut dyn FnMut(Range<usize>) -> bool,
    ) {
        let mut pos = range.start;
        while pos < range.end {
            let primary_end = buf.clip_offset((pos + WINDOW).min(range.end)).max(pos + 1).min(range.end);
            let primary_end = buf.clip_offset_forward(primary_end);
            let win_end = buf.clip_offset_forward((primary_end + max_len).min(range.end));
            let hay = buf.slice(pos..win_end);
            let mut next = primary_end;
            let mut at = 0usize;
            let mut stop = false;
            while let Some(m) = self.re.find_at(&hay, at) {
                let (s, e) = (pos + m.start(), pos + m.end());
                if s >= primary_end {
                    break;
                }
                if m.is_empty() {
                    at = m.end() + hay[m.end()..].chars().next().map_or(1, char::len_utf8);
                    continue;
                }
                let ok = !self.opts.whole_word || whole_word_ok_buf(buf, s, e);
                if ok {
                    next = next.max(e);
                    if !f(s..e) {
                        stop = true;
                        break;
                    }
                    at = m.end();
                } else {
                    at = m.start() + hay[m.start()..].chars().next().map_or(1, char::len_utf8);
                }
                if at > hay.len() {
                    break;
                }
            }
            if stop {
                return;
            }
            pos = next;
        }
    }

    /// The replacement text for match `m`, with `$1` / `${name}` capture expansion
    /// and `\n` `\t` `\\` escapes in regex mode. `None` if `m` is not a match.
    pub fn expand_replacement(&self, buf: &Buffer, m: Range<usize>, replacement: &str) -> Option<String> {
        if !self.opts.regex {
            let text = buf.slice(m.clone());
            return self.re.find(&text).filter(|x| x.start() == 0 && x.end() == text.len()).map(|_| replacement.to_string());
        }
        let hay = self.haystack(buf);
        let caps = self.re.captures_at(&hay, m.start)?;
        let whole = caps.get(0)?;
        if whole.start() != m.start || whole.end() != m.end {
            return None;
        }
        let template = regex_template(replacement);
        let mut out = String::new();
        caps.expand(&template, &mut out);
        Some(out)
    }
}

/// Search with a fresh [`Finder`].
pub fn search(buf: &Buffer, query: &str, opts: SearchOptions) -> Result<Vec<Range<usize>>, regex::Error> {
    Ok(Finder::new(query, opts)?.find_all(buf))
}

/// Replace every match as one undo step. Returns the applied edits (map selections
/// through them). The number of replacements is `edits.len()`.
pub fn replace_all(
    buf: &mut Buffer,
    query: &str,
    opts: SearchOptions,
    replacement: &str,
) -> Result<Vec<TextEdit>, regex::Error> {
    let finder = Finder::new(query, opts)?;
    let matches = finder.find_all(buf);
    if matches.is_empty() {
        return Ok(Vec::new());
    }
    let edits: Vec<(Range<usize>, String)> = if opts.regex {
        let hay = finder.haystack(buf);
        let template = regex_template(replacement);
        matches
            .into_iter()
            .map(|m| {
                let mut out = String::new();
                if let Some(caps) = finder.re.captures_at(&hay, m.start) {
                    caps.expand(&template, &mut out);
                }
                (m, out)
            })
            .collect()
    } else {
        matches.into_iter().map(|m| (m, replacement.to_string())).collect()
    };
    buf.break_undo_group();
    let out = buf.edit(&edits);
    buf.break_undo_group();
    Ok(out)
}

/// Replace a single match at `range` (e.g. the current find result). Returns
/// `Ok(None)` when `range` is not a match of the query.
pub fn replace_one(
    buf: &mut Buffer,
    query: &str,
    opts: SearchOptions,
    range: Range<usize>,
    replacement: &str,
) -> Result<Option<Vec<TextEdit>>, regex::Error> {
    let finder = Finder::new(query, opts)?;
    if opts.whole_word && !whole_word_ok_buf(buf, range.start, range.end) {
        return Ok(None);
    }
    let Some(text) = finder.expand_replacement(buf, range.clone(), replacement) else {
        return Ok(None);
    };
    buf.break_undo_group();
    let out = buf.edit(&[(range, text)]);
    buf.break_undo_group();
    Ok(Some(out))
}

/// Translate VS Code style replacement strings into `regex` templates:
/// `$1` -> `${1}` (so `$1a` is group 1 followed by `a`), `\n`, `\t`, `\\`.
fn regex_template(rep: &str) -> String {
    let mut out = String::with_capacity(rep.len() + 8);
    let mut it = rep.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\\' => match it.peek() {
                Some('n') => {
                    it.next();
                    out.push('\n');
                }
                Some('t') => {
                    it.next();
                    out.push('\t');
                }
                Some('\\') => {
                    it.next();
                    out.push('\\');
                }
                _ => out.push('\\'),
            },
            '$' => {
                if it.peek().is_some_and(char::is_ascii_digit) {
                    out.push_str("${");
                    while let Some(d) = it.peek().copied().filter(char::is_ascii_digit) {
                        out.push(d);
                        it.next();
                    }
                    out.push('}');
                } else if it.peek() == Some(&'&') {
                    it.next();
                    out.push_str("${0}");
                } else {
                    out.push('$');
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn scan_str(
    re: &Regex,
    hay: &str,
    base: usize,
    range: Range<usize>,
    whole_word: bool,
    f: &mut dyn FnMut(Range<usize>) -> bool,
) {
    let mut at = range.start - base;
    let end = range.end - base;
    while at <= hay.len() {
        let Some(m) = re.find_at(hay, at) else { break };
        if m.start() >= end || m.end() > end {
            break;
        }
        if m.is_empty() {
            at = m.end() + hay[m.end()..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if !whole_word || whole_word_ok_str(hay, m.start(), m.end()) {
            if !f(base + m.start()..base + m.end()) {
                return;
            }
            at = m.end();
        } else {
            at = m.start() + hay[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
}

/// Calls `f` for each match starting at or after `at` (any end) until it returns
/// false or the matches run out. Same empty-match / whole-word rules as `scan_str`.
fn scan_starts(re: &Regex, hay: &str, mut at: usize, whole_word: bool, f: &mut dyn FnMut(Range<usize>) -> bool) {
    while at <= hay.len() {
        let Some(m) = re.find_at(hay, at) else { break };
        if m.is_empty() {
            at = m.end() + hay[m.end()..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        if !whole_word || whole_word_ok_str(hay, m.start(), m.end()) {
            if !f(m.start()..m.end()) {
                return;
            }
            at = m.end();
        } else {
            at = m.start() + hay[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
}

fn is_word(c: Option<char>) -> bool {
    c.is_some_and(|c| char_class(c) == CharClass::Word)
}

/// VS Code's whole-word rule: a match edge is valid if it touches a non-word char
/// on the outside, or the match's own edge char is not a word char.
fn whole_word_ok_str(hay: &str, s: usize, e: usize) -> bool {
    let before = hay[..s].chars().next_back();
    let first = hay[s..].chars().next();
    let last = hay[..e].chars().next_back();
    let after = hay[e..].chars().next();
    (!is_word(before) || !is_word(first)) && (!is_word(after) || !is_word(last))
}

fn whole_word_ok_buf(buf: &Buffer, s: usize, e: usize) -> bool {
    let before = buf.char_before(s);
    let first = buf.char_at(s);
    let last = buf.char_before(e);
    let after = buf.char_at(e);
    (!is_word(before) || !is_word(first)) && (!is_word(after) || !is_word(last))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(case_sensitive: bool, whole_word: bool, regex: bool) -> SearchOptions {
        SearchOptions { case_sensitive, whole_word, regex }
    }

    #[test]
    fn literal_and_case() {
        let b = Buffer::from_str("Foo foo FOO food");
        assert_eq!(search(&b, "foo", opts(true, false, false)).unwrap(), vec![4..7, 12..15]);
        assert_eq!(search(&b, "foo", opts(false, false, false)).unwrap().len(), 4);
        assert_eq!(search(&b, "foo", opts(false, true, false)).unwrap(), vec![0..3, 4..7, 8..11]);
        assert_eq!(search(&b, "", opts(false, false, false)).unwrap(), Vec::<Range<usize>>::new());
        assert_eq!(search(&b, "a.b", opts(false, false, false)).unwrap(), Vec::<Range<usize>>::new());
    }

    #[test]
    fn whole_word_retry_overlapping() {
        let b = Buffer::from_str("aaa aa");
        assert_eq!(search(&b, "aa", opts(true, true, false)).unwrap(), vec![4..6]);
        let b = Buffer::from_str("x.foo(.)");
        assert_eq!(search(&b, ".", opts(true, true, false)).unwrap(), vec![1..2, 6..7]);
    }

    #[test]
    fn regex_mode() {
        let b = Buffer::from_str("let a = 1;\nlet bb = 22;\n");
        assert_eq!(search(&b, r"^let (\w+)", opts(true, false, true)).unwrap(), vec![0..5, 11..17]);
        assert_eq!(search(&b, r"\d+;$", opts(true, false, true)).unwrap(), vec![8..10, 20..23]);
        // empty matches are skipped
        assert_eq!(search(&b, r"x*", opts(true, false, true)).unwrap(), Vec::<Range<usize>>::new());
        assert!(search(&b, r"(", opts(true, false, true)).is_err());
        // multi-line
        assert_eq!(search(&b, r";\nlet", opts(true, false, true)).unwrap(), vec![9..14]);
    }

    #[test]
    fn replace_with_captures() {
        let mut b = Buffer::from_str("let a = 1;\nlet bb = 22;\n");
        let edits = replace_all(&mut b, r"let (\w+) = (\d+)", opts(true, false, true), "const $1a: i32 = $2").unwrap();
        assert_eq!(edits.len(), 2);
        assert_eq!(b.text(), "const aa: i32 = 1;\nconst bba: i32 = 22;\n");
        b.undo();
        assert_eq!(b.text(), "let a = 1;\nlet bb = 22;\n");
        let r = replace_one(&mut b, r"(\w+) = ", opts(true, false, true), 4..8, "$1:\\t").unwrap();
        assert!(r.is_some());
        assert_eq!(b.text(), "let a:\t1;\nlet bb = 22;\n");
        let r = replace_one(&mut b, "bb", opts(true, false, false), 0..2, "x").unwrap();
        assert!(r.is_none());
        let n = replace_all(&mut b, "LET", opts(false, true, false), "var").unwrap().len();
        assert_eq!(n, 2);
        assert_eq!(b.text(), "var a:\t1;\nvar bb = 22;\n");
    }

    #[test]
    fn next_prev_wrap() {
        let b = Buffer::from_str("ab ab ab");
        let f = Finder::new("ab", opts(true, false, false)).unwrap();
        assert_eq!(f.find_next(&b, 1), Some(3..5));
        assert_eq!(f.find_next(&b, 7), Some(0..2));
        assert_eq!(f.find_prev(&b, 3), Some(0..2));
        assert_eq!(f.find_prev(&b, 0), Some(6..8));
    }

    #[test]
    fn haystack_is_cached_per_buffer_version() {
        let text = "x = 1;\n".repeat(10_000); // multi-chunk rope
        let mut b = Buffer::from_str(&text);
        let f = Finder::new(r"\d", opts(true, false, true)).unwrap();
        let (Hay::Shared(h1), Hay::Shared(h2)) = (f.haystack(&b), f.haystack(&b)) else {
            panic!("expected a materialized haystack");
        };
        assert!(Arc::ptr_eq(&h1, &h2), "second call copied the document again");
        // find_next / find_prev / expand_replacement reuse it
        assert!(f.find_next(&b, 5).is_some());
        assert!(f.find_prev(&b, 5).is_some());
        assert!(f.expand_replacement(&b, 4..5, "$0").is_some());
        let Hay::Shared(h3) = f.haystack(&b) else { panic!() };
        assert!(Arc::ptr_eq(&h1, &h3));
        // another buffer with the same version must not hit the cache
        let other = Buffer::from_str(&"y = 2;\n".repeat(10_000));
        assert_eq!(other.version(), b.version());
        assert_eq!(f.find_next(&other, 0), Some(4..5));
        assert_eq!(&f.haystack(&other)[..1], "y");
        // an edit invalidates
        b.edit(&[(0..1, "z")]);
        assert_eq!(&f.haystack(&b)[..1], "z");
        // adopt_cache shares the copy with a new finder
        let g = Finder::new("z", opts(true, false, true)).unwrap();
        g.adopt_cache(&f);
        let (Hay::Shared(a), Hay::Shared(c)) = (f.haystack(&b), g.haystack(&b)) else { panic!() };
        assert!(Arc::ptr_eq(&a, &c));
        f.clear_cache();
        assert!(f.cache_get().is_none());
    }

    /// find_next / find_prev agree with a brute-force model built from find_all,
    /// for windowed literals (> WINDOW) and regexes.
    #[test]
    fn next_prev_match_model() {
        let unit = "é漢 needle-ish NeEdLe\nx ab ";
        let mut text = String::new();
        while text.len() < WINDOW * 2 + 1000 {
            text.push_str(unit);
        }
        let b = Buffer::from_str(&text);
        let cases = [
            ("needle", opts(false, false, false)),
            ("needle", opts(true, true, false)),
            (r"N\w+e\b", opts(true, false, true)),
            (r"ab|漢", opts(true, false, true)),
            ("nothing-here", opts(true, false, false)),
        ];
        for (q, o) in cases {
            let f = Finder::new(q, o).unwrap();
            let all = f.find_all(&b);
            let mut pos = 0usize;
            while pos <= text.len() {
                let p = if text.is_char_boundary(pos) { pos } else { pos - 1 };
                let next = all.iter().find(|m| m.start >= p).or(all.first()).cloned();
                let prev = all.iter().rev().find(|m| m.start < p).or(all.last()).cloned();
                assert_eq!(f.find_next(&b, p), next, "{q} next {p}");
                assert_eq!(f.find_prev(&b, p), prev, "{q} prev {p}");
                pos += 99_991;
            }
            for p in [0, text.len(), text.len() - 1, 1] {
                let p = if text.is_char_boundary(p) { p } else { p - 1 };
                let next = all.iter().find(|m| m.start >= p).or(all.first()).cloned();
                let prev = all.iter().rev().find(|m| m.start < p).or(all.last()).cloned();
                assert_eq!(f.find_next(&b, p), next, "{q} next {p}");
                assert_eq!(f.find_prev(&b, p), prev, "{q} prev {p}");
            }
        }
    }

    #[test]
    fn windowed_literal_matches_whole_string() {
        // > WINDOW bytes, with matches straddling window seams and multibyte text.
        let unit = "é漢 needle-ish NeEdLe\nx";
        let mut text = String::new();
        while text.len() < WINDOW * 3 + 100 {
            text.push_str(unit);
        }
        let b = Buffer::from_str(&text);
        for o in [opts(false, false, false), opts(true, false, false), opts(false, true, false)] {
            let got = search(&b, "needle", o).unwrap();
            let pat = regex::escape("needle");
            let re = RegexBuilder::new(&pat).case_insensitive(!o.case_sensitive).build().unwrap();
            let mut exp = Vec::new();
            scan_str(&re, &text, 0, 0..text.len(), o.whole_word, &mut |m| {
                exp.push(m);
                true
            });
            assert_eq!(got, exp);
        }
        let got = search(&b, "\nx", opts(true, false, false)).unwrap();
        assert_eq!(got.len(), text.matches("\nx").count());
    }
}
