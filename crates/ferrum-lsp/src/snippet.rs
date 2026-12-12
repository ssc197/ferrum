//! Parser for LSP / VS Code snippet syntax.
//!
//! Supported: `$1`, `${1}`, `${1:placeholder}` (nesting allowed), `${1|a,b|}`,
//! `$0`, variables (`$NAME`, `${NAME}`, `${NAME:default}`), and the escapes
//! `\$`, `\}`, `\\` (plus `\,` and `\|` inside choices). Variable/tabstop
//! regex transforms (`${1/re/fmt/opts}`) are accepted but not applied.
//! Malformed constructs are treated as literal text, like VS Code does.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tabstop {
    /// Tabstop number; `0` is the final cursor position (always last in the list).
    pub index: u32,
    /// Byte ranges into `Snippet::text`. The first range is the primary
    /// occurrence; further ranges are mirrors. Empty ranges are plain positions.
    pub ranges: Vec<Range<usize>>,
    /// Choices (from `${1|a,b|}`); the first is already inserted as text.
    pub choices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snippet {
    pub text: String,
    /// Sorted: 1, 2, 3 ... then 0. An implicit `$0` at the end of the text is
    /// appended when the snippet has tabstops but no explicit `$0`.
    pub tabstops: Vec<Tabstop>,
}

/// Values for snippet variables.
#[derive(Debug, Clone, Default)]
pub struct SnippetVars {
    pub file_path: Option<PathBuf>,
    pub selected_text: Option<String>,
    pub current_line: Option<String>,
    pub current_word: Option<String>,
    /// Zero-based line of the cursor.
    pub line_index: Option<u32>,
    pub workspace_name: Option<String>,
    pub workspace_folder: Option<String>,
    pub clipboard: Option<String>,
    /// Any further variables (e.g. `LINE_COMMENT`).
    pub extra: HashMap<String, String>,
}

impl SnippetVars {
    /// `None` means "unknown variable".
    pub fn resolve(&self, name: &str) -> Option<String> {
        let fname = || self.file_path.as_ref().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().into_owned());
        let some = |o: &Option<String>| Some(o.clone().unwrap_or_default());
        match name {
            "TM_FILENAME" => Some(fname().unwrap_or_default()),
            "TM_FILENAME_BASE" => Some(
                self.file_path
                    .as_ref()
                    .and_then(|p| p.file_stem())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            "TM_DIRECTORY" => Some(
                self.file_path
                    .as_ref()
                    .and_then(|p| p.parent())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            "TM_FILEPATH" => Some(
                self.file_path.as_ref().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            ),
            "TM_SELECTED_TEXT" => some(&self.selected_text),
            "TM_CURRENT_LINE" => some(&self.current_line),
            "TM_CURRENT_WORD" => some(&self.current_word),
            "TM_LINE_INDEX" => Some(self.line_index.unwrap_or(0).to_string()),
            "TM_LINE_NUMBER" => Some((self.line_index.unwrap_or(0) + 1).to_string()),
            "CLIPBOARD" => some(&self.clipboard),
            "WORKSPACE_NAME" => some(&self.workspace_name),
            "WORKSPACE_FOLDER" => some(&self.workspace_folder),
            "CURRENT_YEAR" | "CURRENT_YEAR_SHORT" | "CURRENT_MONTH" | "CURRENT_DATE"
            | "CURRENT_HOUR" | "CURRENT_MINUTE" | "CURRENT_SECOND" => {
                if let Some(v) = self.extra.get(name) {
                    return Some(v.clone());
                }
                let (y, mo, d, h, mi, s) = utc_now();
                Some(match name {
                    "CURRENT_YEAR" => format!("{y}"),
                    "CURRENT_YEAR_SHORT" => format!("{:02}", y % 100),
                    "CURRENT_MONTH" => format!("{mo:02}"),
                    "CURRENT_DATE" => format!("{d:02}"),
                    "CURRENT_HOUR" => format!("{h:02}"),
                    "CURRENT_MINUTE" => format!("{mi:02}"),
                    _ => format!("{s:02}"),
                })
            }
            other => self.extra.get(other).cloned(),
        }
    }
}

fn utc_now() -> (i64, u32, u32, u32, u32, u32) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

#[derive(Debug, Clone)]
enum Node {
    Text(String),
    Tabstop { index: u32, children: Vec<Node>, choices: Vec<String> },
    Var { name: String, default: Vec<Node> },
}

/// Deepest `${N:...}` nesting that is parsed; deeper opens are literal text.
const MAX_DEPTH: usize = 32;
/// Expanded text may exceed the source length by at most this many bytes.
const MAX_EXPANSION: usize = 1 << 20;

/// Why a `$...` construct did not parse.
enum Fail {
    /// Not a construct: the `$` is literal text and parsing resumes after it.
    Plain,
    /// A `${N:` / `${NAME:` body ran to end of input without its `}`. The
    /// opener is literal text, but the body is already parsed and is reused as
    /// is (re-scanning it would be exponential for repeated openers).
    Unclosed { content_start: usize, nodes: Vec<Node> },
}

struct Parser<'a> {
    s: &'a str,
    pos: usize,
    depth: usize,
    /// Characters consumed so far, against `budget`: a safety net that keeps
    /// the worst case linear whatever the input. Once exhausted the rest of
    /// the input is literal text.
    steps: usize,
    budget: usize,
    /// A choice list / transform already ran off the end of the input, so
    /// later ones would too: fail them at once instead of re-scanning.
    choices_dead: bool,
    transform_dead: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }
    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.steps += 1;
        self.pos += c.len_utf8();
        Some(c)
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn seq(&mut self, in_brace: bool) -> Vec<Node> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.peek() {
            if self.steps > self.budget {
                text.push_str(&self.s[self.pos..]);
                self.pos = self.s.len();
                break;
            }
            match c {
                '}' if in_brace => break,
                '\\' => {
                    self.bump();
                    match self.peek() {
                        Some(n @ ('$' | '}' | '\\')) => {
                            self.bump();
                            text.push(n);
                        }
                        _ => text.push('\\'),
                    }
                }
                '$' => {
                    let save = self.pos;
                    self.bump();
                    match self.dollar() {
                        Ok(n) => {
                            if !text.is_empty() {
                                nodes.push(Node::Text(std::mem::take(&mut text)));
                            }
                            nodes.push(n);
                        }
                        Err(Fail::Plain) => {
                            self.pos = save + 1;
                            text.push('$');
                        }
                        Err(Fail::Unclosed { content_start, nodes: inner }) => {
                            text.push_str(&self.s[save..content_start]);
                            if !text.is_empty() {
                                nodes.push(Node::Text(std::mem::take(&mut text)));
                            }
                            nodes.extend(inner);
                        }
                    }
                }
                _ => {
                    self.bump();
                    text.push(c);
                }
            }
        }
        if !text.is_empty() {
            nodes.push(Node::Text(text));
        }
        nodes
    }

    fn digits(&mut self) -> Option<u32> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.bump();
        }
        if self.pos == start {
            return None;
        }
        self.s[start..self.pos].parse().ok()
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.pos;
        match self.peek() {
            Some(c) if c == '_' || c.is_ascii_alphabetic() => {
                self.bump();
            }
            _ => return None,
        }
        while matches!(self.peek(), Some(c) if c == '_' || c.is_ascii_alphanumeric()) {
            self.bump();
        }
        Some(self.s[start..self.pos].to_string())
    }

    /// Skip a `/regex/format/options` transform up to (not including) the closing `}`.
    fn skip_transform(&mut self) -> bool {
        if self.transform_dead {
            return false;
        }
        let mut slashes = 1; // the opening one is already consumed by caller
        while let Some(c) = self.peek() {
            if self.steps > self.budget {
                break;
            }
            match c {
                '\\' => {
                    self.bump();
                    self.bump();
                }
                '/' => {
                    slashes += 1;
                    self.bump();
                }
                '}' => return slashes >= 3,
                _ => {
                    self.bump();
                }
            }
        }
        self.transform_dead = true;
        false
    }

    /// Body of `${N:` / `${NAME:` up to and including the closing `}`.
    fn body(&mut self) -> Result<Vec<Node>, Fail> {
        let content_start = self.pos;
        self.depth += 1;
        let nodes = self.seq(true);
        self.depth -= 1;
        if self.eat('}') { Ok(nodes) } else { Err(Fail::Unclosed { content_start, nodes }) }
    }

    fn dollar(&mut self) -> Result<Node, Fail> {
        if let Some(index) = self.digits() {
            return Ok(Node::Tabstop { index, children: vec![], choices: vec![] });
        }
        if self.depth >= MAX_DEPTH {
            return Err(Fail::Plain);
        }
        if self.eat('{') {
            if let Some(index) = self.digits() {
                if self.eat('}') {
                    return Ok(Node::Tabstop { index, children: vec![], choices: vec![] });
                }
                if self.eat(':') {
                    let children = self.body()?;
                    return Ok(Node::Tabstop { index, children, choices: vec![] });
                }
                if self.eat('|') {
                    let choices = self.choices().ok_or(Fail::Plain)?;
                    return Ok(Node::Tabstop { index, children: vec![], choices });
                }
                if self.eat('/') && self.skip_transform() && self.eat('}') {
                    return Ok(Node::Tabstop { index, children: vec![], choices: vec![] });
                }
                return Err(Fail::Plain);
            }
            let name = self.ident().ok_or(Fail::Plain)?;
            if self.eat('}') {
                return Ok(Node::Var { name, default: vec![] });
            }
            if self.eat(':') {
                let default = self.body()?;
                return Ok(Node::Var { name, default });
            }
            if self.eat('/') && self.skip_transform() && self.eat('}') {
                return Ok(Node::Var { name, default: vec![] });
            }
            return Err(Fail::Plain);
        }
        let name = self.ident().ok_or(Fail::Plain)?;
        Ok(Node::Var { name, default: vec![] })
    }

    /// After `${1|`; consumes through `|}`.
    fn choices(&mut self) -> Option<Vec<String>> {
        if self.choices_dead {
            return None;
        }
        let mut out = Vec::new();
        let mut cur = String::new();
        loop {
            if self.steps > self.budget {
                self.choices_dead = true;
                return None;
            }
            let Some(c) = self.bump() else {
                self.choices_dead = true;
                return None;
            };
            match c {
                '\\' => match self.peek() {
                    Some(c @ (',' | '|' | '\\' | '$' | '}')) => {
                        self.bump();
                        cur.push(c);
                    }
                    _ => cur.push('\\'),
                },
                ',' => out.push(std::mem::take(&mut cur)),
                '|' => {
                    if self.eat('}') {
                        out.push(cur);
                        return Some(out);
                    }
                    cur.push('|');
                }
                c => cur.push(c),
            }
        }
    }
}

struct Renderer<'a> {
    out: String,
    /// Output length limit (see [`MAX_EXPANSION`]); once reached nothing more is emitted.
    limit: usize,
    ranges: BTreeMap<u32, Vec<Range<usize>>>,
    choices: BTreeMap<u32, Vec<String>>,
    placeholders: HashMap<u32, Vec<Node>>,
    /// Text of each tabstop's first rendering; mirrors copy it instead of
    /// re-rendering the (possibly nested) placeholder.
    rendered: HashMap<u32, String>,
    active: HashSet<u32>,
    vars: &'a dyn Fn(&str) -> Option<String>,
    /// Nodes visited plus bytes emitted: the renderer's share of [`parse_snippet_counted`].
    work: usize,
}

fn collect_placeholders(nodes: &[Node], map: &mut HashMap<u32, Vec<Node>>) {
    for n in nodes {
        match n {
            Node::Tabstop { index, children, .. } => {
                if !children.is_empty() {
                    map.entry(*index).or_insert_with(|| children.clone());
                    collect_placeholders(children, map);
                }
            }
            Node::Var { default, .. } => collect_placeholders(default, map),
            Node::Text(_) => {}
        }
    }
}

impl Renderer<'_> {
    fn full(&self) -> bool {
        self.out.len() >= self.limit
    }

    fn push(&mut self, s: &str) {
        self.work += s.len();
        let room = self.limit.saturating_sub(self.out.len());
        if s.len() <= room {
            self.out.push_str(s);
        } else {
            let mut end = room;
            while !s.is_char_boundary(end) {
                end -= 1;
            }
            self.out.push_str(&s[..end]);
            self.limit = self.out.len();
        }
    }

    fn render(&mut self, nodes: &[Node]) {
        for n in nodes {
            if self.full() {
                return;
            }
            self.work += 1;
            match n {
                Node::Text(t) => self.push(t),
                Node::Tabstop { index, children, choices } => {
                    let start = self.out.len();
                    let fresh = self.active.insert(*index);
                    if !choices.is_empty() {
                        self.push(&choices[0]);
                        self.choices.entry(*index).or_insert_with(|| choices.clone());
                    } else if !children.is_empty() {
                        self.render(children);
                    } else if fresh {
                        if let Some(text) = self.rendered.get(index).cloned() {
                            self.push(&text);
                        } else if let Some(ph) = self.placeholders.get(index).cloned() {
                            self.render(&ph);
                        }
                    }
                    if fresh {
                        self.active.remove(index);
                        if !children.is_empty() || !self.rendered.contains_key(index) {
                            let text = self.out[start..].to_string();
                            self.rendered.insert(*index, text);
                        }
                    }
                    let end = self.out.len();
                    self.ranges.entry(*index).or_default().push(start..end);
                }
                Node::Var { name, default } => match (self.vars)(name) {
                    Some(v) if !v.is_empty() => self.push(&v),
                    Some(_) => self.render(default),
                    None if default.is_empty() => self.push(name),
                    None => self.render(default),
                },
            }
        }
    }
}

/// Parse a snippet, resolving variables with `vars`.
pub fn parse_snippet_with(src: &str, vars: &dyn Fn(&str) -> Option<String>) -> Snippet {
    parse_snippet_counted(src, vars).0
}

/// [`parse_snippet_with`] plus the work it took: characters the parser consumed (re-scans
/// count again) plus nodes rendered and bytes emitted. A deterministic cost measure, so tests
/// can prove the parser is linear without timing it.
#[doc(hidden)]
pub fn parse_snippet_counted(src: &str, vars: &dyn Fn(&str) -> Option<String>) -> (Snippet, usize) {
    let mut p = Parser { s: src, pos: 0, depth: 0, steps: 0, budget: src.len().saturating_mul(16) + 1024,
        choices_dead: false,
        transform_dead: false,
    };
    let mut nodes = Vec::new();
    // top level: stray '}' is literal text, so loop until input is consumed.
    loop {
        nodes.extend(p.seq(false));
        if p.pos >= src.len() {
            break;
        }
    }
    let mut placeholders = HashMap::new();
    collect_placeholders(&nodes, &mut placeholders);
    let mut r = Renderer {
        out: String::new(),
        limit: src.len().saturating_add(MAX_EXPANSION),
        ranges: BTreeMap::new(),
        rendered: HashMap::new(),
        choices: BTreeMap::new(),
        placeholders,
        active: HashSet::new(),
        vars,
        work: 0,
    };
    r.render(&nodes);
    let work = p.steps + r.work;
    let Renderer { out, mut ranges, mut choices, .. } = r;
    if !ranges.is_empty() && !ranges.contains_key(&0) {
        let end = out.len();
        ranges.insert(0, std::iter::once(end..end).collect());
    }
    let mut tabstops: Vec<Tabstop> = ranges
        .into_iter()
        .map(|(index, mut ranges)| {
            // primary occurrence first: prefer the one with content
            if let Some(i) = ranges.iter().position(|r| !r.is_empty()) {
                ranges.swap(0, i);
            }
            Tabstop { index, ranges, choices: choices.remove(&index).unwrap_or_default() }
        })
        .collect();
    tabstops.sort_by_key(|t| if t.index == 0 { u32::MAX } else { t.index });
    (Snippet { text: out, tabstops }, work)
}

/// Parse a snippet with a [`SnippetVars`] context.
pub fn parse_snippet(src: &str, vars: &SnippetVars) -> Snippet {
    parse_snippet_with(src, &|n| vars.resolve(n))
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    fn p(s: &str) -> Snippet {
        parse_snippet(s, &SnippetVars::default())
    }

    fn ts(s: &Snippet) -> Vec<(u32, Vec<Range<usize>>)> {
        s.tabstops.iter().map(|t| (t.index, t.ranges.clone())).collect()
    }

    #[test]
    fn plain() {
        let s = p("hello world");
        assert_eq!(s.text, "hello world");
        assert!(s.tabstops.is_empty());
    }

    #[test]
    fn simple_tabstops_and_final() {
        let s = p("fn $1($2) {\n\t$0\n}");
        assert_eq!(s.text, "fn () {\n\t\n}");
        assert_eq!(ts(&s), vec![(1, vec![3..3]), (2, vec![4..4]), (0, vec![9..9])]);
    }

    #[test]
    fn implicit_final() {
        let s = p("a$1b");
        assert_eq!(ts(&s), vec![(1, vec![1..1]), (0, vec![2..2])]);
    }

    #[test]
    fn placeholders_nested() {
        let s = p("${1:foo ${2:bar}} $0");
        assert_eq!(s.text, "foo bar ");
        assert_eq!(ts(&s), vec![(1, vec![0..7]), (2, vec![4..7]), (0, vec![8..8])]);
    }

    #[test]
    fn mirrors_get_placeholder_text() {
        let s = p("${1:x} = $1; $1");
        assert_eq!(s.text, "x = x; x");
        assert_eq!(s.tabstops[0].ranges, vec![0..1, 4..5, 7..8]);
        // mirror before the placeholder definition
        let s = p("$1 ${1:y}");
        assert_eq!(s.text, "y y");
        assert_eq!(s.tabstops[0].ranges, vec![0..1, 2..3]);
    }

    #[test]
    fn choices() {
        let s = p("${1|one,two,three|} end");
        assert_eq!(s.text, "one end");
        assert_eq!(s.tabstops[0].choices, vec!["one", "two", "three"]);
        let s = p(r"${1|a\,b,c\|d|}");
        assert_eq!(s.tabstops[0].choices, vec!["a,b", "c|d"]);
    }

    #[test]
    fn escapes() {
        let s = p(r"\$1 \} \\ \n ${1:a\}b}");
        assert_eq!(s.text, r"$1 } \ \n a}b");
    }

    #[test]
    fn variables() {
        let vars = SnippetVars {
            file_path: Some(PathBuf::from("/a/b/main.rs")),
            selected_text: Some("sel".into()),
            ..Default::default()
        };
        let s = parse_snippet("$TM_FILENAME ${TM_FILENAME_BASE} ${TM_DIRECTORY}|$TM_SELECTED_TEXT", &vars);
        assert_eq!(s.text, "main.rs main /a/b|sel");
        // unknown variable inserts its name; default used when empty/unknown
        let s = p("$FOO ${BAR:dflt} ${TM_SELECTED_TEXT:none} ${BAZ:a${1:b}}");
        assert_eq!(s.text, "FOO dflt none ab");
        assert_eq!(s.tabstops[0].index, 1);
    }

    #[test]
    fn date_variables_resolve() {
        let s = p("$CURRENT_YEAR");
        assert!(s.text.len() == 4 && s.text.parse::<u32>().unwrap() >= 2024);
    }

    #[test]
    fn transforms_ignored() {
        let s = p("${TM_FILENAME/(.*)\\..+$/$1/} ${1/x/y/g}!");
        assert_eq!(s.text, " !");
    }

    #[test]
    fn malformed_is_literal() {
        assert_eq!(p("$").text, "$");
        assert_eq!(p("cost: $ 5").text, "cost: $ 5");
        assert_eq!(p("${1:unclosed").text, "${1:unclosed");
        assert_eq!(p("a } b").text, "a } b");
        assert_eq!(p("${}").text, "${}");
    }

    #[test]
    fn unicode_ranges_are_bytes() {
        let s = p("é${1:ñ}");
        assert_eq!(s.text, "éñ");
        assert_eq!(s.tabstops[0].ranges, vec![2..4]);
    }

    #[test]
    fn zero_with_placeholder() {
        let s = p("a${0:b}");
        assert_eq!(ts(&s), vec![(0, vec![1..2])]);
    }

    // ---- adversarial inputs: must finish quickly, never hang or blow up ----

    /// Deterministic cost of parsing `src` (see [`parse_snippet_counted`]); no clock involved,
    /// so machine load cannot change it.
    fn work(src: &str) -> usize {
        parse_snippet_counted(src, &|_| None).1
    }

    /// Linearity check on the step counter: doubling the input must at most double the work
    /// (2.2x allows for fixed per-parse overhead). A quadratic parser needs ~4x, an
    /// exponential one far more.
    fn assert_linear(what: &str, small: &str, large: &str) {
        let (a, b) = (work(small), work(large));
        assert!(
            (b as f64) <= (a as f64) * 2.2 + 64.0,
            "{what}: work grows faster than linearly ({} bytes -> {a} steps, {} bytes -> {b} steps)",
            small.len(),
            large.len()
        );
    }

    /// Parse an adversarial input (must terminate; its cost is checked by `assert_linear`).
    fn assert_fast(src: &str) -> Snippet {
        p(src)
    }

    #[test]
    fn unclosed_openers_are_linear_and_literal() {
        for n in [22usize, 30, 1000, 50_000] {
            let src = "${1:".repeat(n);
            let s = assert_fast(&src);
            assert_eq!(s.text, src, "unclosed openers stay literal (n={n})");
            assert!(s.tabstops.is_empty());
        }
        // repeated other opener kinds that fail by running off the end
        for opener in ["${1|", "${1/", "${a:", "${a/", "${", "$", "${1:${2|", "\\${1:"] {
            assert_fast(&opener.repeat(50_000));
            assert_linear(&format!("opener {opener:?}"), &opener.repeat(20_000), &opener.repeat(40_000));
        }
        assert_linear("unclosed ${1:", &"${1:".repeat(20_000), &"${1:".repeat(40_000));
    }

    #[test]
    fn unclosed_body_keeps_inner_constructs() {
        let s = p("${1:a $2 ${3:b}");
        assert_eq!(s.text, "${1:a  b");
        assert_eq!(s.tabstops.iter().map(|t| t.index).collect::<Vec<_>>(), vec![2, 3, 0]);
    }

    #[test]
    fn deep_nesting_is_capped() {
        let n = 5000;
        let src = format!("{}x{}", "${1:".repeat(n), "}".repeat(n));
        let s = assert_fast(&src);
        assert!(s.text.contains('x'));
        // nesting within the cap still works
        let src = format!("{}x{}", "${1:".repeat(10), "}".repeat(10));
        assert_eq!(p(&src).text, "x");
        // alternating shapes
        assert_fast(&"${1:${a:".repeat(3000));
    }

    #[test]
    fn mirror_chain_does_not_blow_up() {
        let mut src = String::from("${1:xx}");
        for i in 2..=22 {
            src.push_str(&format!("${{{i}:${}${}}}", i - 1, i - 1));
        }
        let s = p(&src);
        // Two more levels would be ~4x the work if the chain expanded exponentially.
        let chain = |levels: usize| {
            let mut src = String::from("${1:xx}");
            for i in 2..=levels {
                src.push_str(&format!("${{{i}:${}${}}}", i - 1, i - 1));
            }
            src
        };
        // Un-memoised mirrors would re-render the chain 2^levels times; the work stays within a
        // small multiple of (input + output cap) however deep the chain is.
        for levels in [18, 22, 40] {
            let src = chain(levels);
            let w = work(&src);
            assert!(w <= 3 * (src.len() + MAX_EXPANSION), "mirror chain x{levels}: {w} steps");
        }
        assert!(s.text.len() <= src.len() + MAX_EXPANSION, "output {} bytes", s.text.len());
        // ranges stay inside the text and on char boundaries
        for t in &s.tabstops {
            for r in &t.ranges {
                assert!(r.end <= s.text.len() && s.text.is_char_boundary(r.start) && s.text.is_char_boundary(r.end));
            }
        }
        // a small chain still expands exactly: 3 -> "xx" * 4
        let s = p("${1:xx}${2:$1$1}${3:$2$2}");
        assert_eq!(s.text, "xx".repeat(1 + 2 + 4));
        // mirrors of empty placeholders must not be re-rendered exponentially
        let mut src = String::from("${1:${9}}");
        for i in 2..=40 {
            src.push_str(&format!("${{{i}:${}${}}}", i - 1, i - 1));
        }
        assert_fast(&src);
    }

    #[test]
    fn huge_mirror_fanout_is_capped() {
        let src = format!("${{1:{}}}{}", "y".repeat(100_000), "$1".repeat(100_000));
        let s = assert_fast(&src);
        assert!(s.text.len() <= src.len() + MAX_EXPANSION);
        assert!(s.text.is_char_boundary(s.text.len()));
    }

    #[test]
    fn expansion_cap_respects_char_boundaries() {
        let src = format!("${{1:{}}}{}", "é".repeat(1000), "$1".repeat(5000));
        let s = assert_fast(&src);
        assert!(s.text.len() <= src.len() + MAX_EXPANSION);
    }

    #[test]
    fn mirror_of_choice_copies_first_choice() {
        let s = p("${1|a,b|}-$1");
        assert_eq!(s.text, "a-a");
    }
}
