//! Folding: fold ranges (indentation + region markers, or the language server's), the
//! collapsed folds of a view, and the commands' range picking. Pure: the workbench owns
//! the per-document ranges (`workbench::folding`).
//!
//! `editor.foldingStrategy: auto` uses the language server's `textDocument/foldingRange`
//! when the server provides it; otherwise (and with `indentation`) VS Code's indentation
//! provider: a range starts at a line followed by more-indented lines and ends at the
//! last line before the next line indented at most as much (blank lines do not end a
//! range, except in off-side languages: Python, YAML, ...), plus `#region` / `#endregion`
//! marker regions in the languages whose VS Code language configuration has markers.

use ferrum_text::TextEdit;

/// Kind of a fold range (LSP `FoldingRangeKind`; markers are `Region`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FoldKind {
    Other,
    Region,
    Comment,
    Imports,
}

impl FoldKind {
    pub fn from_lsp(s: Option<&str>) -> FoldKind {
        match s {
            Some("comment") => FoldKind::Comment,
            Some("imports") => FoldKind::Imports,
            Some("region") => FoldKind::Region,
            _ => FoldKind::Other,
        }
    }
}

/// A foldable range: folding it keeps `start` visible and hides `start + 1 ..= end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FoldRange {
    pub start: u32,
    pub end: u32,
    pub kind: FoldKind,
}

/// VS Code's `editor.foldingMaximumRegions` default.
pub const MAX_REGIONS: usize = 5000;

/// Region marker matchers of a language (VS Code's language configurations).
#[derive(Clone, Copy)]
pub struct Markers {
    pub start: fn(&str) -> bool,
    pub end: fn(&str) -> bool,
}

/// `s` (trimmed) starts with `prefix`, optional spaces, then `word` at a word boundary.
fn after(s: &str, prefix: &str, word: &str, optional_hash: bool) -> bool {
    let Some(r) = s.trim_start().strip_prefix(prefix) else { return false };
    let r = r.trim_start();
    let r = if optional_hash { r.strip_prefix('#').unwrap_or(r) } else { r };
    r.strip_prefix(word).is_some_and(|t| t.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_'))
}

fn slash_start(s: &str) -> bool {
    after(s, "//", "region", true)
}
fn slash_end(s: &str) -> bool {
    after(s, "//", "endregion", true)
}
fn hash_start(s: &str) -> bool {
    after(s, "#", "region", true)
}
fn hash_end(s: &str) -> bool {
    after(s, "#", "endregion", true)
}
fn csharp_start(s: &str) -> bool {
    after(s, "#", "region", false) && s.trim_start().starts_with("#region")
}
fn csharp_end(s: &str) -> bool {
    s.trim_start().starts_with("#endregion")
}
fn pragma_start(s: &str) -> bool {
    s.trim_start().strip_prefix('#').is_some_and(|r| after(r, "pragma", "region", false))
}
fn pragma_end(s: &str) -> bool {
    s.trim_start().strip_prefix('#').is_some_and(|r| after(r, "pragma", "endregion", false))
}
fn html_start(s: &str) -> bool {
    after(s, "<!--", "region", true)
}
fn html_end(s: &str) -> bool {
    after(s, "<!--", "endregion", true)
}
fn css_start(s: &str) -> bool {
    after(s, "/*", "#region", false) || slash_start(s) && s.contains("#region")
}
fn css_end(s: &str) -> bool {
    after(s, "/*", "#endregion", false) || slash_end(s) && s.contains("#endregion")
}
fn lua_start(s: &str) -> bool {
    after(s, "--", "region", true)
}
fn lua_end(s: &str) -> bool {
    after(s, "--", "endregion", true)
}
fn ps_start(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("#region") || t.starts_with("#Region")
}
fn ps_end(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("#endregion") || t.starts_with("#EndRegion") || t.starts_with("#endRegion")
}
fn php_start(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("#region") || t.starts_with("//region")
}
fn php_end(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("#endregion") || t.starts_with("//endregion")
}
fn bat_start(s: &str) -> bool {
    let t = s.trim_start();
    ["::", "REM", "@REM"].iter().any(|p| t.strip_prefix(p).is_some_and(|r| r.trim_start().starts_with("#region")))
}
fn bat_end(s: &str) -> bool {
    let t = s.trim_start();
    ["::", "REM", "@REM"].iter().any(|p| t.strip_prefix(p).is_some_and(|r| r.trim_start().starts_with("#endregion")))
}

/// The region markers VS Code knows for `language` (a VS Code language id).
pub fn markers_for(language: &str) -> Option<Markers> {
    let m = |start: fn(&str) -> bool, end: fn(&str) -> bool| Some(Markers { start, end });
    match language {
        "javascript" | "javascriptreact" | "typescript" | "typescriptreact" | "rust" | "go" | "java" | "json" | "jsonc" | "dart" | "swift" | "kotlin" | "scala" | "groovy" | "fsharp" => {
            m(slash_start, slash_end)
        }
        "c" | "cpp" | "objective-c" | "objective-cpp" | "cuda-cpp" => m(pragma_start, pragma_end),
        "csharp" | "vb" => m(csharp_start, csharp_end),
        "python" | "shellscript" | "yaml" | "ruby" | "perl" | "r" | "julia" | "coffeescript" | "makefile" | "dockerfile" | "toml" | "ini" | "properties" => {
            m(hash_start, hash_end)
        }
        "css" | "scss" | "less" => m(css_start, css_end),
        "html" | "markdown" | "xml" | "xsl" | "vue" | "svelte" | "handlebars" | "razor" => m(html_start, html_end),
        "lua" | "sql" | "haskell" => m(lua_start, lua_end),
        "powershell" => m(ps_start, ps_end),
        "php" => m(php_start, php_end),
        "bat" => m(bat_start, bat_end),
        _ => None,
    }
}

/// Off-side languages: blank lines end a range (VS Code `folding.offSide`).
pub fn offside(language: &str) -> bool {
    matches!(language, "python" | "yaml" | "coffeescript" | "fsharp" | "haml" | "pug" | "jade" | "nim" | "sass" | "stylus" | "makefile")
}

/// Indentation level of a line (`-1`: whitespace only).
fn indent_level(line: &str, tab: u32) -> i32 {
    let tab = tab.max(1) as i32;
    let mut col = 0i32;
    for ch in line.chars() {
        match ch {
            ' ' => col += 1,
            '\t' => col += tab - col % tab,
            '\n' | '\r' => return -1,
            _ => return col,
        }
    }
    -1
}

/// VS Code's indentation range provider over `lines` (each without or with its `\n`).
/// Ranges are sorted by start; at most `max` (the least indented are kept, like VS
/// Code's `foldingMaximumRegions`). Returns the ranges and whether some were dropped.
pub fn indent_ranges<'a>(lines: impl Iterator<Item = &'a str>, tab: u32, offside: bool, markers: Option<Markers>, max: usize) -> (Vec<FoldRange>, bool) {
    // Forward pass: indent per line and marker kind (1 start, 2 end).
    let info: Vec<(i32, u8)> = lines.map(|l| line_info(l, tab, markers)).collect();
    ranges_from_info(&info, offside, max)
}

fn line_info(l: &str, tab: u32, markers: Option<Markers>) -> (i32, u8) {
    let ind = indent_level(l, tab);
    let mk = match markers {
        Some(m) if ind >= 0 => {
            if (m.start)(l) {
                1
            } else if (m.end)(l) {
                2
            } else {
                0
            }
        }
        _ => 0,
    };
    (ind, mk)
}

/// [`indent_ranges`] over a rope (the folding worker; reads each line's head only).
pub fn indent_ranges_rope(rope: &ferrum_text::Rope, tab: u32, offside: bool, markers: Option<Markers>, max: usize) -> (Vec<FoldRange>, bool) {
    let mut info: Vec<(i32, u8)> = Vec::with_capacity(rope.len_lines());
    let mut head = String::new();
    for line in rope.lines() {
        head.clear();
        // Indentation and markers only look at the start of a line.
        for ch in line.chars().take(256) {
            head.push(ch);
        }
        info.push(line_info(&head, tab, markers));
    }
    ranges_from_info(&info, offside, max)
}

fn ranges_from_info(info: &[(i32, u8)], offside: bool, max: usize) -> (Vec<FoldRange>, bool) {
    let n = info.len() as u32;
    // (start, end, indent, kind), collected bottom-up.
    let mut out: Vec<(u32, u32, i32, FoldKind)> = Vec::new();
    struct Prev {
        indent: i32,
        end_above: u32,
        line: u32,
    }
    let mut stack = vec![Prev { indent: -1, end_above: n, line: n }];
    for line in (0..n).rev() {
        let (indent, mk) = info[line as usize];
        if indent == -1 {
            if offside {
                if let Some(p) = stack.last_mut() {
                    p.end_above = line;
                }
            }
            continue;
        }
        if mk == 1 {
            // Start marker: the region to the nearest end marker below.
            let mut i = stack.len() - 1;
            while i > 0 && stack[i].indent != -2 {
                i -= 1;
            }
            if i > 0 {
                stack.truncate(i + 1);
                let p = &mut stack[i];
                out.push((line, p.line, indent, FoldKind::Region));
                p.line = line;
                p.indent = indent;
                p.end_above = line;
                continue;
            }
        } else if mk == 2 {
            stack.push(Prev { indent: -2, end_above: line, line });
            continue;
        }
        let mut top = stack.len() - 1;
        if stack[top].indent > indent {
            while stack[top].indent > indent {
                stack.pop();
                top = stack.len() - 1;
            }
            let end = stack[top].end_above.saturating_sub(1);
            if end > line {
                out.push((line, end, indent, FoldKind::Other));
            }
        }
        if stack[top].indent == indent {
            stack[top].end_above = line;
        } else {
            stack.push(Prev { indent, end_above: line, line });
        }
    }
    let mut limited = false;
    if out.len() > max {
        limited = true;
        // Keep the least indented (outermost) ranges.
        let mut by_indent: Vec<usize> = (0..out.len()).collect();
        by_indent.sort_by_key(|&i| (out[i].2, out[i].0));
        let keep: std::collections::HashSet<usize> = by_indent.into_iter().take(max).collect();
        out = out.into_iter().enumerate().filter(|(i, _)| keep.contains(i)).map(|(_, r)| r).collect();
    }
    let mut v: Vec<FoldRange> = out.into_iter().map(|(s, e, _, k)| FoldRange { start: s, end: e, kind: k }).collect();
    v.sort_by_key(|r| (r.start, std::cmp::Reverse(r.end)));
    v.dedup_by_key(|r| (r.start, r.end));
    (v, limited)
}

/// Ranges from a language server's `textDocument/foldingRange` reply (lines clipped to the
/// document; empty ranges dropped; sorted; at most `max`).
pub fn lsp_ranges(v: &serde_json::Value, lines: u32, max: usize) -> (Vec<FoldRange>, bool) {
    let mut out = Vec::new();
    for r in v.as_array().into_iter().flatten() {
        let (Some(s), Some(e)) = (r["startLine"].as_u64(), r["endLine"].as_u64()) else { continue };
        let (s, e) = (s as u32, (e as u32).min(lines.saturating_sub(1)));
        if e > s {
            out.push(FoldRange { start: s, end: e, kind: FoldKind::from_lsp(r["kind"].as_str()) });
        }
    }
    out.sort_by_key(|r| (r.start, std::cmp::Reverse(r.end)));
    out.dedup_by_key(|r| r.start);
    let limited = out.len() > max;
    out.truncate(max);
    (out, limited)
}

/// Shift ranges through sequential edits until they are recomputed: ranges below move,
/// ranges containing the edit grow or shrink with it, ranges it straddles are dropped.
pub fn shift_ranges(ranges: &mut Vec<FoldRange>, edits: &[TextEdit]) {
    for e in edits {
        let (s, oe, ne) = (e.start_point.row, e.old_end_point.row, e.new_end_point.row);
        let d = ne as i64 - oe as i64;
        ranges.retain_mut(|r| {
            if oe < r.start {
                r.start = (r.start as i64 + d) as u32;
                r.end = (r.end as i64 + d) as u32;
                true
            } else if s > r.end {
                true
            } else if r.start < s && oe <= r.end {
                r.end = (r.end as i64 + d) as u32;
                r.end > r.start
            } else {
                s == r.start && oe == r.start && d == 0
            }
        });
    }
}

/// The collapsed folds of one view: `(header line, last hidden line)`, sorted by header.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folds {
    pub collapsed: Vec<(u32, u32)>,
}

impl Folds {
    pub fn is_empty(&self) -> bool {
        self.collapsed.is_empty()
    }

    /// Hidden line ranges (inclusive).
    pub fn hidden(&self) -> Vec<(u32, u32)> {
        self.collapsed.iter().filter(|f| f.1 > f.0).map(|&(s, e)| (s + 1, e)).collect()
    }

    pub fn is_collapsed(&self, start: u32) -> bool {
        self.collapsed.iter().any(|f| f.0 == start)
    }

    pub fn collapse(&mut self, r: &FoldRange) {
        if !self.is_collapsed(r.start) {
            self.collapsed.push((r.start, r.end));
            self.collapsed.sort_unstable();
        }
    }

    pub fn expand(&mut self, start: u32) -> bool {
        let n = self.collapsed.len();
        self.collapsed.retain(|f| f.0 != start);
        n != self.collapsed.len()
    }

    /// Expand every fold hiding `line`. Returns true when one was.
    pub fn reveal(&mut self, line: u32) -> bool {
        let n = self.collapsed.len();
        self.collapsed.retain(|f| !(f.0 < line && line <= f.1));
        n != self.collapsed.len()
    }

    /// Through sequential edits: folds whose hidden lines an edit touches are expanded
    /// (VS Code: editing inside a folded region unfolds it); the others move with their
    /// lines. Returns true when a fold was expanded.
    pub fn apply_edits(&mut self, edits: &[TextEdit]) -> bool {
        let mut changed = false;
        for e in edits {
            let (s, oe, ne) = (e.start_point.row, e.old_end_point.row, e.new_end_point.row);
            let d = ne as i64 - oe as i64;
            let n = self.collapsed.len();
            // Touches the hidden lines, or splits / joins the header line.
            self.collapsed.retain(|&(h, end)| !(s <= end && oe > h) && !(s == h && d != 0) && !(s < h && oe >= h));
            changed |= n != self.collapsed.len();
            for f in &mut self.collapsed {
                if f.0 > oe {
                    f.0 = (f.0 as i64 + d) as u32;
                    f.1 = (f.1 as i64 + d) as u32;
                }
            }
        }
        changed
    }

    /// New ranges arrived (for the current text): a fold whose header starts a range takes
    /// that range's end (the region grew or shrank). A fold without a range stays folded
    /// (a provider that is not ready yet must not unfold restored folds). Returns true
    /// when something changed.
    pub fn match_ranges(&mut self, ranges: &[FoldRange]) -> bool {
        let before = self.collapsed.clone();
        for f in &mut self.collapsed {
            let i = ranges.partition_point(|r| r.start < f.0);
            let cands = ranges[i..].iter().take_while(|r| r.start == f.0);
            let mut best: Option<u32> = None;
            for r in cands {
                if r.end == f.1 {
                    best = Some(r.end);
                    break;
                }
                best.get_or_insert(r.end);
            }
            if let Some(e) = best {
                f.1 = e;
            }
        }
        self.collapsed.dedup();
        before != self.collapsed
    }
}

/// The innermost range containing `line` (`start <= line <= end`) that `pred` accepts.
pub fn innermost(ranges: &[FoldRange], line: u32, pred: impl Fn(&FoldRange) -> bool) -> Option<FoldRange> {
    ranges.iter().filter(|r| r.start <= line && line <= r.end && pred(r)).min_by_key(|r| r.end - r.start).copied()
}

/// Nesting level (1 = outermost) of every range (sorted by start, nested or disjoint).
pub fn levels(ranges: &[FoldRange]) -> Vec<u32> {
    let mut stack: Vec<u32> = Vec::new();
    let mut out = Vec::with_capacity(ranges.len());
    for r in ranges {
        while stack.last().is_some_and(|&e| r.start > e) {
            stack.pop();
        }
        stack.push(r.end);
        out.push(stack.len() as u32);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges(text: &str, lang: &str) -> Vec<(u32, u32)> {
        indent_ranges(text.split('\n'), 4, offside(lang), markers_for(lang), MAX_REGIONS).0.iter().map(|r| (r.start, r.end)).collect()
    }

    #[test]
    fn indentation_ranges_like_vscode() {
        let t = "fn a() {\n    x;\n\n    if y {\n        z;\n    }\n}\nfn b() {}\n";
        assert_eq!(ranges(t, "rust"), vec![(0, 5), (3, 4)]);
    }

    #[test]
    fn offside_blank_lines_end_ranges() {
        let t = "def a():\n    x = 1\n\n    y = 2\n\n\nz = 3\n";
        assert_eq!(ranges(t, "python"), vec![(0, 3)]);
        // Not off-side: the trailing blank lines belong to the range.
        assert_eq!(ranges(t, "plaintext"), vec![(0, 5)]);
    }

    #[test]
    fn region_markers() {
        let t = "// #region Setup\nlet a = 1;\nlet b = 2;\n// #endregion\nlet c;\n";
        assert_eq!(ranges(t, "typescript"), vec![(0, 3)]);
        let py = "# region x\na = 1\n# endregion\n";
        assert_eq!(ranges(py, "python"), vec![(0, 2)]);
        let cs = "#region R\nint a;\n#endregion\n";
        assert_eq!(ranges(cs, "csharp"), vec![(0, 2)]);
        let c = "#pragma region R\nint a;\n#pragma endregion\n";
        assert_eq!(ranges(c, "c"), vec![(0, 2)]);
        let md = "<!-- #region -->\ntext\n<!-- #endregion -->\n";
        assert_eq!(ranges(md, "markdown"), vec![(0, 2)]);
        // No markers in plain text.
        assert!(ranges("// #region\nx\n// #endregion\n", "plaintext").is_empty());
        assert!(slash_start("  //#region"));
        assert!(!slash_start("// #regionx"));
        assert!(slash_end("// endregion"));
    }

    #[test]
    fn nested_and_levels() {
        let t = "a\n  b\n    c\n    d\n  e\n    f\ng\n";
        let r = indent_ranges(t.split('\n'), 4, false, None, MAX_REGIONS).0;
        assert_eq!(r.iter().map(|r| (r.start, r.end)).collect::<Vec<_>>(), vec![(0, 5), (1, 3), (4, 5)]);
        assert_eq!(levels(&r), vec![1, 2, 2]);
        assert_eq!(innermost(&r, 2, |_| true).map(|r| r.start), Some(1));
        assert_eq!(innermost(&r, 0, |_| true).map(|r| r.start), Some(0));
    }

    #[test]
    fn maximum_regions_keeps_outermost() {
        let mut t = String::new();
        for _ in 0..10 {
            t.push_str("a\n  b\n    c\n");
        }
        let (r, limited) = indent_ranges(t.split('\n'), 4, false, None, 10);
        assert!(limited);
        assert_eq!(r.len(), 10);
        assert!(r.iter().all(|r| r.start % 3 == 0), "the outer ranges are kept: {r:?}");
    }

    #[test]
    fn lsp_reply() {
        let v = serde_json::json!([{"startLine": 2, "endLine": 9, "kind": "comment"}, {"startLine": 0, "endLine": 20}, {"startLine": 5, "endLine": 5}]);
        let (r, _) = lsp_ranges(&v, 12, MAX_REGIONS);
        assert_eq!(r, vec![FoldRange { start: 0, end: 11, kind: FoldKind::Other }, FoldRange { start: 2, end: 9, kind: FoldKind::Comment }]);
    }

    #[test]
    fn folds_follow_edits() {
        let mut b = ferrum_text::Buffer::from_str("h\n a\n b\nx\ny\n");
        let mut f = Folds::default();
        f.collapse(&FoldRange { start: 0, end: 2, kind: FoldKind::Other });
        // Typing on line 3 (below): unchanged.
        let e = b.edit(&[(b.line_start(3)..b.line_start(3), "q")]);
        assert!(!f.apply_edits(&e));
        assert_eq!(f.collapsed, vec![(0, 2)]);
        // A line inserted above moves the fold.
        let mut b2 = ferrum_text::Buffer::from_str("top\nh\n a\n b\n");
        let mut f2 = Folds { collapsed: vec![(1, 3)] };
        let e = b2.edit(&[(0..0, "new\n")]);
        assert!(!f2.apply_edits(&e));
        assert_eq!(f2.collapsed, vec![(2, 4)]);
        // An edit inside the hidden lines unfolds.
        let e = b.edit(&[(b.line_start(1) + 1..b.line_start(1) + 1, "z")]);
        assert!(f.apply_edits(&e));
        assert!(f.is_empty());
        // Typing on the header line keeps the fold.
        let mut f3 = Folds { collapsed: vec![(0, 2)] };
        let mut b3 = ferrum_text::Buffer::from_str("h\n a\n b\n");
        let e = b3.edit(&[(1..1, "ead")]);
        assert!(!f3.apply_edits(&e));
        assert_eq!(f3.collapsed, vec![(0, 2)]);
        assert_eq!(f3.hidden(), vec![(1, 2)]);
        assert!(f3.reveal(2));
        assert!(f3.is_empty());
    }

    #[test]
    fn matching_new_ranges() {
        let mut f = Folds { collapsed: vec![(0, 5), (8, 9)] };
        let r = vec![FoldRange { start: 0, end: 6, kind: FoldKind::Other }];
        assert!(f.match_ranges(&r));
        assert_eq!(f.collapsed, vec![(0, 6), (8, 9)], "the fold without a range stays");
    }
}
