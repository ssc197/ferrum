//! What in a laid-out Markdown text can be clicked: web addresses and file paths. Detection is
//! pure text work (no file system access): a path is only checked when it is clicked.
//!
//! * Addresses: a Markdown link's own address when its scheme is `http`, `https` or `mailto`,
//!   and a bare `http(s)://` token (trailing punctuation and an unbalanced `)` left out).
//! * Paths: absolute Windows (`C:\x`, `C:/x`, `\\server\share\x`), POSIX (`/a/b`, `/a.txt`),
//!   `~/x`, or relative with a separator and a file extension (`src/a.rs`, `.\out\a.json`),
//!   with an optional `:line`, `:line:col` or `#L12` suffix. A code span is taken whole (an
//!   absolute Windows path may hold spaces there); in other text a path is one word.

use std::ops::Range;

use ferrum_agent::editor_tools::MAX_LINE;

/// A path as written, without its line suffix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRef {
    pub path: String,
    pub line: Option<u32>,
    pub col: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Url(String),
    File(PathRef),
}

/// The Markdown link address `url` may be opened (`http`, `https`, `mailto`).
pub fn url_allowed(url: &str) -> bool {
    let u = url.trim();
    let lower = |n: usize| u.get(..n).map(|s| s.to_ascii_lowercase());
    let web = lower(8).is_some_and(|s| s == "https://") || lower(7).is_some_and(|s| s == "http://");
    let rest = if web { u.split_once("://").map(|x| x.1).unwrap_or("") } else { "" };
    let mail = lower(7).is_some_and(|s| s == "mailto:") && u.len() > 7;
    (web && !rest.is_empty() && !rest.starts_with('/')) || mail
}

fn trim_lead(c: char) -> bool {
    matches!(c, '(' | '[' | '{' | '<' | '"' | '\'' | '\u{2018}' | '\u{201c}')
}

fn trim_trail(c: char) -> bool {
    matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | ')' | ']' | '}' | '>' | '\u{2019}' | '\u{201d}' | '\u{2026}')
}

/// The targets among the words of plain text `text`: (byte range, what).
pub fn scan(text: &str) -> Vec<(Range<usize>, Found)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let b = text.as_bytes();
    while i < b.len() {
        if text[i..].chars().next().is_some_and(char::is_whitespace) {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
            continue;
        }
        let start = i;
        while i < b.len() && !text[i..].chars().next().is_some_and(char::is_whitespace) {
            i += text[i..].chars().next().map_or(1, char::len_utf8);
        }
        if let Some((r, f)) = word_target(text, start..i) {
            out.push((r, f));
        }
    }
    out
}

fn word_target(text: &str, word: Range<usize>) -> Option<(Range<usize>, Found)> {
    let w = &text[word.clone()];
    let lead = w.len() - w.trim_start_matches(trim_lead).len();
    let mut end = w.len();
    loop {
        let t = &w[lead.min(end)..end];
        let c = t.chars().next_back()?;
        if !trim_trail(c) {
            break;
        }
        // a `)` that closes a `(` of the word stays (a link with parentheses)
        if c == ')' && t.matches('(').count() >= t.matches(')').count() {
            break;
        }
        end -= c.len_utf8();
    }
    if lead >= end {
        return None;
    }
    let t = &w[lead..end];
    let range = word.start + lead..word.start + end;
    let lower = t.get(..8).unwrap_or(t).to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return url_allowed(t).then(|| (range, Found::Url(t.to_string())));
    }
    path_ref(t, false).map(|p| (range, Found::File(p)))
}

/// A whole code span: an address or a path.
pub fn code_target(code: &str) -> Option<(Range<usize>, Found)> {
    let t = code.trim();
    if t.is_empty() {
        return None;
    }
    let a = code.len() - code.trim_start().len();
    let range = a..a + t.len();
    let lower = t.get(..8).unwrap_or(t).to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return (url_allowed(t) && !t.contains(char::is_whitespace)).then(|| (range, Found::Url(t.to_string())));
    }
    path_ref(t, true).map(|p| (range, Found::File(p)))
}

fn has_ext(seg: &str) -> bool {
    match seg.rfind('.') {
        Some(i) if i + 1 < seg.len() => {
            let ext = &seg[i + 1..];
            ext.len() <= 12 && ext.chars().all(|c| c.is_ascii_alphanumeric()) && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        _ => false,
    }
}

fn num(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok().filter(|n| (1..=MAX_LINE).contains(n))
}

/// The `#L12`, `#L12-L20`, `#L12C3` or `:12` / `:12:3` suffix of `s`: (the path part, line, col).
fn split_suffix(s: &str) -> (&str, Option<u32>, Option<u32>) {
    if let Some(i) = s.rfind("#L") {
        let rest = &s[i + 2..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let tail = &rest[digits..];
        let tail_ok = tail.is_empty() || {
            let t = tail.strip_prefix('-').map(|t| t.strip_prefix('L').unwrap_or(t));
            let c = tail.strip_prefix('C');
            t.is_some_and(|t| num(t).is_some()) || c.is_some_and(|c| num(c).is_some())
        };
        if let (Some(line), true) = (num(&rest[..digits]), tail_ok) {
            let col = tail.strip_prefix('C').and_then(num);
            return (&s[..i], Some(line), col);
        }
        return (s, None, None);
    }
    let digits = |t: &str| t.bytes().rev().take_while(u8::is_ascii_digit).count();
    let n1 = digits(s);
    if n1 > 0 && s[..s.len() - n1].ends_with(':') {
        let head = &s[..s.len() - n1 - 1];
        let a = num(&s[s.len() - n1..]);
        let n2 = digits(head);
        if n2 > 0
            && head[..head.len() - n2].ends_with(':')
            && let Some(line) = num(&head[head.len() - n2..])
        {
            return (&head[..head.len() - n2 - 1], Some(line), a);
        }
        return (head, a, None);
    }
    (s, None, None)
}

/// `s` as a path with an optional line suffix; `in_code`: `s` is a whole code span.
pub fn path_ref(s: &str, in_code: bool) -> Option<PathRef> {
    let s = s.trim();
    if s.is_empty() || s.len() > 1024 || s.contains("://") {
        return None;
    }
    if s.chars().any(|c| c.is_control() || matches!(c, '<' | '>' | '|' | '"' | '*' | '?' | '{' | '}' | '=' | '`')) {
        return None;
    }
    let (p, line, col) = split_suffix(s);
    let by = p.as_bytes();
    let drive = by.len() >= 3 && by[0].is_ascii_alphabetic() && by[1] == b':' && matches!(by[2], b'\\' | b'/');
    let unc = p.starts_with("\\\\") && p[2..].chars().next().is_some_and(|c| c.is_alphanumeric()) && p[2..].contains('\\');
    let posix = p.starts_with('/') && !p.starts_with("//");
    let home = p.starts_with("~/") || p.starts_with("~\\");
    let rel = !(drive || unc || posix || home) && p.contains(['/', '\\']) && !p.starts_with('-');
    if !(drive || unc || posix || home || rel) {
        return None;
    }
    if p.contains(char::is_whitespace) && !(in_code && (drive || unc)) {
        return None;
    }
    let segs: Vec<&str> = p.split(['/', '\\']).filter(|x| !x.is_empty()).collect();
    let last = *segs.last()?;
    if p.ends_with(['/', '\\']) {
        return None;
    }
    let ok = if rel {
        has_ext(last)
    } else if posix {
        segs.len() >= 2 || has_ext(last)
    } else {
        true
    };
    ok.then(|| PathRef { path: p.to_string(), line, col })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(s: &str, code: bool) -> Option<(String, Option<u32>, Option<u32>)> {
        path_ref(s, code).map(|p| (p.path, p.line, p.col))
    }

    fn found(text: &str) -> Vec<String> {
        scan(text).into_iter().map(|(r, _)| text[r].to_string()).collect()
    }

    #[test]
    fn windows_paths_are_paths() {
        assert_eq!(file(r"C:\Users\me\out\nasa-donki-cme.json", true).unwrap().0, r"C:\Users\me\out\nasa-donki-cme.json");
        assert!(file("C:/work/a.txt", false).is_some());
        assert!(file(r"\\server\share\dir\a.txt", false).is_some());
        assert!(file(r"C:\Program Files\Ferrum\ferrum.exe", true).is_some(), "spaces in a code span");
        assert!(file(r"C:\Program Files\Ferrum\ferrum.exe", false).is_none(), "not as a word");
        assert_eq!(file(r"C:\w\a.rs:12:5", false), Some((r"C:\w\a.rs".into(), Some(12), Some(5))));
        assert!(file(r"C:", false).is_none() && file("C:12", false).is_none());
    }

    #[test]
    fn posix_and_home_paths_are_paths() {
        assert!(file("/home/u/a.txt", false).is_some());
        assert!(file("/etc/hosts", false).is_some());
        assert!(file("/a.txt", false).is_some());
        assert!(file("~/notes/todo.md", false).is_some());
        assert!(file("/", false).is_none() && file("/s", false).is_none() && file("//x/y", false).is_none());
        assert!(file("/usr/lib/", false).is_none(), "a folder with a trailing separator");
        assert!(file("/my dir/a.txt", true).is_none(), "spaces only in absolute Windows paths");
    }

    #[test]
    fn relative_paths_need_a_separator_and_an_extension() {
        assert!(file("src/main.rs", false).is_some());
        assert!(file(r".\out\a.json", false).is_some());
        assert!(file("./a/.gitignore", false).is_some());
        assert!(file("src/main", false).is_none());
        assert!(file("main.rs", false).is_none(), "no separator");
        assert!(file("cargo test src/a.rs", true).is_none(), "a command is not a path");
    }

    #[test]
    fn line_suffixes_are_parsed() {
        assert_eq!(file("src/a.rs:12", false), Some(("src/a.rs".into(), Some(12), None)));
        assert_eq!(file("src/a.rs:12:3", false), Some(("src/a.rs".into(), Some(12), Some(3))));
        assert_eq!(file("src/a.rs#L40", false), Some(("src/a.rs".into(), Some(40), None)));
        assert_eq!(file("src/a.rs#L40-L50", false), Some(("src/a.rs".into(), Some(40), None)));
        assert_eq!(file("src/a.rs:0", false), Some(("src/a.rs".into(), None, None)));
    }

    #[test]
    fn not_paths() {
        for s in ["e.g.", "i.e.", "1/2", "v1.2", "v1.2.3", "10:30", "and/or", "TCP/IP", "I/O", "1.5/2.0", "2026/12/11", "a.b", "foo()", "x=y/z.rs", "<b>/a.rs"] {
            assert!(path_ref(s, false).is_none(), "{s}");
            assert!(scan(s).is_empty(), "{s}");
        }
    }

    #[test]
    fn trailing_punctuation_is_not_part_of_a_word() {
        assert_eq!(found("saved to src/a.rs."), vec!["src/a.rs"]);
        assert_eq!(found("(see src/a.rs)"), vec!["src/a.rs"]);
        assert_eq!(found("see src/a.rs:12, then src/b.rs:3:4; or \"/tmp/x.log\"!"), vec!["src/a.rs:12", "src/b.rs:3:4", "/tmp/x.log"]);
        assert_eq!(found("in /home/u/a.txt: done"), vec!["/home/u/a.txt"]);
        assert_eq!(found("Use e.g. a/b or 1/2 here."), Vec::<String>::new());
    }

    #[test]
    fn bare_urls_keep_their_query_and_lose_trailing_punctuation() {
        assert_eq!(found("go to https://example.com/a?x=1&y=2."), vec!["https://example.com/a?x=1&y=2"]);
        assert_eq!(found("(https://example.com/a)"), vec!["https://example.com/a"]);
        assert_eq!(found("https://en.wikipedia.org/wiki/Rust_(language)."), vec!["https://en.wikipedia.org/wiki/Rust_(language)"]);
        assert_eq!(found("see https://example.com, ok"), vec!["https://example.com"]);
        assert!(found("https://").is_empty() && found("ftp://example.com/a.txt").is_empty());
        let (_, f) = scan("x HTTP://Example.com/").remove(0);
        assert_eq!(f, Found::Url("HTTP://Example.com/".into()));
    }

    #[test]
    fn only_web_and_mail_addresses_are_allowed() {
        for u in ["http://a.b", "https://a.b/c?d=e", "HTTPS://A.B", "mailto:me@a.b"] {
            assert!(url_allowed(u), "{u}");
        }
        for u in ["javascript:alert(1)", "file:///etc/passwd", "ftp://a.b", "data:text/html,x", "https://", "http:///x", "mailto:", "vscode://x", "//a.b", "/etc/passwd", ""] {
            assert!(!url_allowed(u), "{u}");
        }
    }

    #[test]
    fn code_spans_are_taken_whole() {
        assert!(matches!(code_target("  src/a.rs:3 "), Some((r, Found::File(p))) if r == (2..12) && p.line == Some(3)));
        assert!(matches!(code_target("https://example.com/a"), Some((_, Found::Url(_)))));
        assert!(code_target("let x = 1;").is_none() && code_target("Vec<u8>").is_none() && code_target("a/b").is_none());
    }
}
