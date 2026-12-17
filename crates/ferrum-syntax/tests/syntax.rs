#![cfg(feature = "bundled-grammars")] // these parse real code: they need the grammars in the binary
use std::collections::BTreeSet;
use std::path::Path;

use ferrum_syntax::*;

fn reg() -> LanguageRegistry {
    LanguageRegistry::builtin()
}

fn scopes_of(lang: &str, src: &str) -> BTreeSet<String> {
    let l = reg().by_id(lang).expect("language");
    let mut st = SyntaxState::new(l);
    assert_eq!(st.parse_str(src, &[]), ParseStatus::Complete);
    st.highlights_str(0..src.len(), src)
        .into_iter()
        .map(|s| s.scope.name().to_string())
        .collect()
}

fn dump(lang: &str, src: &str) -> Vec<(String, String)> {
    let l = reg().by_id(lang).expect("language");
    let mut st = SyntaxState::new(l);
    st.parse_str(src, &[]);
    st.highlights_str(0..src.len(), src)
        .into_iter()
        .map(|s| (s.scope.name().to_string(), src[s.range].to_string()))
        .collect()
}

fn has(set: &BTreeSet<String>, prefix: &str) -> bool {
    set.iter()
        .any(|s| s == prefix || s.starts_with(&format!("{prefix}.")))
}

fn check(lang: &str, src: &str, want: &[&str]) {
    let set = scopes_of(lang, src);
    for w in want {
        assert!(has(&set, w), "{lang}: missing scope {w}; got {set:?}");
    }
}

#[test]
fn smoke_rust() {
    check(
        "rust",
        "// hi\nfn main() { let s = \"x\"; println!(\"{}\", 1); }\nstruct Foo;\n",
        &["comment", "keyword", "string", "function", "type"],
    );
}

#[test]
fn smoke_javascript() {
    check(
        "javascript",
        "// c\nfunction foo(a) { return \"s\" + 1; }\nconst x = <div className=\"a\"/>;\n",
        &["comment", "keyword", "string", "function", "number"],
    );
}

#[test]
fn smoke_typescript() {
    check(
        "typescript",
        "// c\ninterface A { x: number }\nfunction foo(a: string): void { return; }\n",
        &["comment", "keyword", "function", "type"],
    );
    check("typescript", "const s = \"x\";", &["string"]);
}

#[test]
fn smoke_tsx() {
    check(
        "typescriptreact",
        "// c\nfunction app(): JSX.Element { return <div className=\"a\">hi</div>; }\n",
        &["comment", "keyword", "function", "tag"],
    );
}

#[test]
fn smoke_python() {
    check(
        "python",
        "# c\ndef foo(a):\n    return \"s\" + 1\nclass A: pass\n",
        &["comment", "keyword", "string", "function"],
    );
}

#[test]
fn smoke_go() {
    check(
        "go",
        "// c\npackage main\nfunc main() { x := \"s\"; fmt.Println(1) }\n",
        &["comment", "keyword", "string", "function"],
    );
}

#[test]
fn smoke_c() {
    check(
        "c",
        "/* c */\nint main(void) { char *s = \"x\"; return 0; }\n",
        &["comment", "keyword", "string", "function"],
    );
}

#[test]
fn smoke_cpp() {
    check(
        "cpp",
        "// c\nclass A { public: int f() { return 1; } };\nstd::string s = \"x\";\n",
        &["comment", "keyword", "string", "function"],
    );
}

#[test]
fn smoke_json() {
    check(
        "json",
        "{\"a\": [1, true, null, \"s\"]}",
        &["string", "number"],
    );
}

#[test]
fn smoke_toml() {
    check(
        "toml",
        "# c\n[package]\nname = \"x\"\nn = 1\n",
        &["comment", "string"],
    );
}

#[test]
fn smoke_yaml() {
    check(
        "yaml",
        "# c\nkey: \"v\"\nlist:\n  - 1\n",
        &["comment", "string"],
    );
}

#[test]
fn smoke_html() {
    check(
        "html",
        "<!-- c -->\n<div class=\"a\">hi</div>\n",
        &["comment", "tag", "attribute", "string"],
    );
}

#[test]
fn smoke_css() {
    check(
        "css",
        "/* c */\n.a { color: red; margin: 1px; }\n",
        &["comment", "property"],
    );
}

#[test]
fn smoke_markdown() {
    check(
        "markdown",
        "# Title\n\n- item\n\n```\ncode\n```\n",
        &["text"],
    );
}

#[test]
fn smoke_bash() {
    check(
        "shellscript",
        "# c\nif [ -f x ]; then echo \"hi\"; fi\nfoo() { ls; }\n",
        &["comment", "keyword", "string"],
    );
}

#[test]
fn plaintext_has_no_grammar() {
    let l = reg().by_id("plaintext").unwrap();
    let mut st = SyntaxState::new(l);
    assert_eq!(st.parse_str("hello", &[]), ParseStatus::NoGrammar);
    assert!(st.highlights_str(0..5, "hello").is_empty());
}

#[test]
fn markdown_fenced_code_injection() {
    let src = "# T\n\n```rust\nfn main() { let s = \"x\"; }\n```\n\ntext `code` and *em*\n";
    let d = dump("markdown", src);
    assert!(d.iter().any(|(s, t)| s == "keyword" && t == "fn"), "{d:?}");
    assert!(
        d.iter()
            .any(|(s, t)| s.starts_with("string") && t.contains('x')),
        "{d:?}"
    );
    // Inline markdown (code span / emphasis) via markdown_inline injection.
    assert!(d.iter().any(|(s, _)| s == "text.emphasis"), "{d:?}");
}

#[test]
fn html_script_and_style_injection() {
    let src = "<html><script>const a = \"s\"; function f(){}</script><style>.a { color: red; }</style></html>";
    let d = dump("html", src);
    assert!(
        d.iter()
            .any(|(s, t)| s.starts_with("keyword") && t == "const"),
        "{d:?}"
    );
    assert!(
        d.iter().any(|(s, t)| s == "property" && t == "color"),
        "{d:?}"
    );
}

#[test]
fn registry_detection() {
    let r = reg();
    assert_eq!(r.by_path(Path::new("/a/b/main.rs")).unwrap().id, "rust");
    assert_eq!(r.by_path(Path::new("x.TSX")).unwrap().id, "typescriptreact");
    assert_eq!(r.by_path(Path::new("Cargo.lock")).unwrap().id, "toml");
    assert_eq!(r.by_path(Path::new("tsconfig.json")).unwrap().id, "jsonc");
    assert_eq!(r.by_path(Path::new("a.json")).unwrap().id, "json");
    assert_eq!(r.by_path(Path::new(".bashrc")).unwrap().id, "shellscript");
    assert_eq!(r.by_shebang("#!/usr/bin/env python3").unwrap().id, "python");
    assert_eq!(
        r.by_shebang("#!/usr/bin/env -S node --x").unwrap().id,
        "javascript"
    );
    assert_eq!(r.by_shebang("#!/bin/bash -e").unwrap().id, "shellscript");
    assert_eq!(
        r.detect(Some(Path::new("script")), Some("#!/bin/sh")).id,
        "shellscript"
    );
    assert_eq!(r.detect(None, None).id, "plaintext");
    assert_eq!(r.by_alias("JS").unwrap().id, "javascript");
    let rust = r.by_id("rust").unwrap();
    assert_eq!(rust.lsp.unwrap().command, "rust-analyzer");
    let python = r.by_id("python").unwrap();
    assert_eq!((python.lsp.unwrap().command, python.lsp.unwrap().args), ("ty", &["server"][..]));
    assert_eq!(python.lsp_alt.iter().map(|c| (c.command, c.args)).collect::<Vec<_>>(), vec![("pyright-langserver", &["--stdio"][..])]);
    assert!(rust.lsp_alt.is_empty());
    assert_eq!(rust.line_comment, Some("//"));
}

#[test]
fn grammars_are_lazy() {
    let r = reg();
    let l = r.by_id("yaml").unwrap();
    assert!(!l.grammar_loaded());
    let _ = SyntaxState::new(l);
    assert!(!l.grammar_loaded());
    assert!(l.grammar().is_some());
    assert!(l.grammar_loaded());
}

/// Per-byte scope table for comparing highlight outputs.
fn paint(spans: &[HighlightSpan], range: std::ops::Range<usize>) -> Vec<Option<ScopeId>> {
    let mut v = vec![None; range.len()];
    let mut last_end = 0;
    for s in spans {
        assert!(s.range.start >= last_end, "spans overlap or unsorted");
        assert!(s.range.start < s.range.end);
        last_end = s.range.end;
        for b in s.range.clone() {
            assert!(range.contains(&b), "span outside requested range");
            v[b - range.start] = Some(s.scope);
        }
    }
    v
}

fn edit_at(text: &str, start: usize, old_len: usize, insert: &str) -> (String, Edit) {
    let pt = |s: &str, off: usize| -> (u32, u32) {
        let before = &s[..off];
        let row = before.matches('\n').count() as u32;
        let col = (off - before.rfind('\n').map(|i| i + 1).unwrap_or(0)) as u32;
        (row, col)
    };
    let mut new = String::new();
    new.push_str(&text[..start]);
    new.push_str(insert);
    new.push_str(&text[start + old_len..]);
    let e = Edit {
        start_byte: start,
        old_end_byte: start + old_len,
        new_end_byte: start + insert.len(),
        start_point: pt(text, start),
        old_end_point: pt(text, start + old_len),
        new_end_point: pt(&new, start + insert.len()),
    };
    (new, e)
}

const RUST_SRC: &str = "fn alpha() -> u32 {\n    let x = 1;\n    x + 2\n}\n\n// comment\nstruct Beta { f: String }\nfn gamma(s: &str) { println!(\"{}\", s); }\n";

#[test]
fn incremental_equals_full() {
    let l = reg().by_id("rust").unwrap();
    let mut inc = SyntaxState::new(l);
    inc.parse_str(RUST_SRC, &[]);
    let mut text = RUST_SRC.to_string();
    let steps: &[(&str, usize, &str)] = &[
        ("let x", 0, "let mut x"),
        ("// comment", 0, "/* comment */ //"),
        ("struct", 0, "pub struct"),
        ("{}", 0, "{} {}"),
        ("alpha", 0, ""),
        ("fn gamma", 0, "fn delta"),
    ];
    for (needle, old, ins) in steps {
        let pos = text.find(needle).unwrap();
        let old_len = if *old == 0 { needle.len() } else { *old };
        let (new, e) = edit_at(&text, pos, old_len, ins);
        text = new;
        assert_eq!(inc.parse_str(&text, &[e]), ParseStatus::Complete);
        let mut fresh = SyntaxState::new(l);
        fresh.parse_str(&text, &[]);
        let a = inc.highlights_str(0..text.len(), &text);
        let b = fresh.highlights_str(0..text.len(), &text);
        assert_eq!(a, b, "after editing {needle:?}");
        assert_eq!(inc.sexp(), fresh.sexp());
        assert!(!inc.changed_ranges().is_empty());
    }
}

#[test]
fn changed_ranges_cover_edit() {
    let l = reg().by_id("rust").unwrap();
    let mut st = SyntaxState::new(l);
    st.parse_str(RUST_SRC, &[]);
    let pos = RUST_SRC.find("1;").unwrap();
    let (new, e) = edit_at(RUST_SRC, pos, 1, "42");
    st.parse_str(&new, &[e]);
    assert!(
        st.changed_ranges()
            .iter()
            .any(|r| r.start <= pos && r.end >= pos + 2)
    );
}

#[test]
fn range_highlights_equal_slice_of_full() {
    for (lang, src) in [
        ("rust", RUST_SRC.repeat(3)),
        (
            "markdown",
            "# T\n\n```rust\nfn a() {}\n```\n\n*em* and `x`\n\n".repeat(4),
        ),
        (
            "html",
            "<p class=\"a\">x</p>\n<script>let a = 1;</script>\n".repeat(4),
        ),
    ] {
        let l = reg().by_id(lang).unwrap();
        let mut st = SyntaxState::new(l);
        st.parse_str(&src, &[]);
        let full = paint(&st.highlights_str(0..src.len(), &src), 0..src.len());
        let n = src.len();
        for (a, b) in [(0, n / 3), (n / 3, 2 * n / 3), (n / 2 + 1, n - 1), (5, 6)] {
            let (a, b) = (a.min(n), b.min(n));
            if a >= b {
                continue;
            }
            let part = paint(&st.highlights_str(a..b, &src), a..b);
            assert_eq!(part, full[a..b].to_vec(), "{lang} range {a}..{b}");
        }
    }
}

#[test]
fn parse_cancellation() {
    let l = reg().by_id("rust").unwrap();
    let src = RUST_SRC.repeat(20000);
    let mut st = SyntaxState::new(l);
    st.set_timeout(Some(std::time::Duration::from_micros(1)));
    let status = st.parse_str(&src, &[]);
    assert_eq!(status, ParseStatus::Interrupted);
    assert!(!st.has_tree());
    // Resuming with a real budget completes.
    st.set_timeout(None);
    assert_eq!(st.parse_str(&src, &[]), ParseStatus::Complete);
    assert!(st.has_tree());
}

#[test]
fn syntax_state_is_send() {
    fn is_send<T: Send>() {}
    is_send::<SyntaxState>();
    fn is_sync<T: Sync>() {}
    is_sync::<Theme>();
}

#[test]
fn scope_mapping() {
    let t = |n: &str| textmate_scopes(n);
    assert_eq!(t("function").last().unwrap(), "entity.name.function");
    assert!(t("type").contains(&"entity.name.type".to_string()));
    assert_eq!(
        t("variable.parameter").last().unwrap(),
        "variable.parameter"
    );
    assert_eq!(t("string").last().unwrap(), "string");
    assert_eq!(t("comment").last().unwrap(), "comment");
    assert_eq!(t("number").last().unwrap(), "constant.numeric");
    assert_eq!(t("property").last().unwrap(), "variable.other.property");
    assert_eq!(t("keyword.control.rare").last().unwrap(), "keyword.control");
    assert_eq!(t("weird.thing"), vec!["weird.thing".to_string()]);
    let a = ScopeId::intern("keyword.control");
    assert_eq!(a, ScopeId::intern("keyword.control"));
    assert_eq!(a.name(), "keyword.control");
}

// ---------------------------------------------------------------- themes

#[test]
fn theme_jsonc_and_selector_specificity() {
    let src = r##"{
        // a comment
        "name": "T", "type": "dark",
        "colors": { "editor.background": "#101010", "editor.foreground": "#ccc", /* c */ },
        "tokenColors": [
            { "scope": "string", "settings": { "foreground": "#00ff00" } },
            { "scope": ["string.quoted.double", "comment"], "settings": { "foreground": "#0000ff", "fontStyle": "italic bold" } },
            { "scope": "keyword.control, keyword", "settings": { "foreground": "#ff0000" } },
            { "scope": "keyword", "settings": { "foreground": "#aa0000" } },
        ],
    }"##;
    let th = Theme::from_json_str(src).unwrap();
    assert_eq!(th.name, "T");
    assert_eq!(th.kind, ThemeKind::Dark);
    assert_eq!(th.color("editor.background"), Some([0x10, 0x10, 0x10, 255]));
    assert_eq!(th.color("editor.foreground"), Some([0xcc, 0xcc, 0xcc, 255]));
    // deeper selector beats shallower
    let s = th.style_for_scopes(&["string.quoted.double.rust".to_string()]);
    assert_eq!(s.fg, [0, 0, 255, 255]);
    assert!(s.bold && s.italic && !s.underline);
    // plain string uses the "string" rule
    let s = th.style_for_scopes(&["string".to_string()]);
    assert_eq!(s.fg, [0, 255, 0, 255]);
    assert!(!s.bold);
    // keyword.control (more specific) beats keyword; for equal specificity later wins
    let s = th.style_for_scopes(&["keyword.control.flow".to_string()]);
    assert_eq!(s.fg, [255, 0, 0, 255]);
    let s = th.style_for_scopes(&["keyword.operator".to_string()]);
    assert_eq!(s.fg, [0xaa, 0, 0, 255]);
    // unmatched -> default foreground
    let s = th.style_for_scopes(&["variable".to_string()]);
    assert_eq!(s.fg, [0xcc, 0xcc, 0xcc, 255]);
    // prefix match is on dotted components, not raw prefixes
    let s = th.style_for_scopes(&["stringy".to_string()]);
    assert_eq!(s.fg, [0xcc, 0xcc, 0xcc, 255]);
    // ScopeId table
    let id = ScopeId::intern("comment");
    assert_eq!(th.style(id).fg, [0, 0, 255, 255]);
}

#[test]
fn theme_descendant_selector_and_stack_depth() {
    let src = r##"{ "tokenColors": [
        { "scope": "entity.name.type", "settings": { "foreground": "#111111" } },
        { "scope": "support.type.primitive", "settings": { "foreground": "#222222" } },
        { "scope": "meta.embedded entity.name.type", "settings": { "foreground": "#333333" } }
    ]}"##;
    let th = Theme::from_json_str(src).unwrap();
    let st = |v: &[&str]| th.style_for_scopes(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(st(&["entity.name.type"]).fg[0], 0x11);
    assert_eq!(
        st(&["entity.name.type", "support.type.primitive"]).fg[0],
        0x22
    );
    assert_eq!(st(&["meta.embedded", "entity.name.type"]).fg[0], 0x33);
}

#[test]
fn theme_include() {
    let base = r##"{ "name": "base", "type": "light", "colors": {"editor.background": "#ffffff", "editor.foreground": "#111111"},
        "tokenColors": [ { "scope": "comment", "settings": { "foreground": "#808080" } } ] }"##;
    let child = r##"{ "include": "./base.json", "name": "child",
        "colors": {"editor.background": "#fafafa"},
        "tokenColors": [ { "scope": "comment", "settings": { "fontStyle": "italic" } } ] }"##;
    let mut loader = |p: &str| {
        assert_eq!(p, "./base.json");
        Ok(base.to_string())
    };
    let th = Theme::from_json_str_with_loader(child, &mut loader).unwrap();
    assert_eq!(th.name, "child");
    assert_eq!(th.kind, ThemeKind::Light);
    assert_eq!(th.color("editor.background"), Some([0xfa, 0xfa, 0xfa, 255]));
    assert_eq!(th.color("editor.foreground"), Some([0x11, 0x11, 0x11, 255]));
    let s = th.style(ScopeId::intern("comment"));
    assert_eq!(s.fg, [0x80, 0x80, 0x80, 255]);
    assert!(s.italic);
}

#[test]
fn theme_color_fallbacks() {
    let th = Theme::from_json_str(
        r##"{ "colors": { "foreground": "#abcdef", "editor.background": "#ffffff" } }"##,
    )
    .unwrap();
    assert_eq!(th.kind, ThemeKind::Light); // inferred from background
    assert_eq!(th.color("editor.foreground"), Some([0xab, 0xcd, 0xef, 255]));
    assert_eq!(
        th.color("editorCursor.foreground"),
        Some([0xab, 0xcd, 0xef, 255])
    );
    assert_eq!(th.color("sideBar.background"), Some([255, 255, 255, 255]));
    assert_eq!(
        th.color("tab.inactiveBackground"),
        Some([255, 255, 255, 255])
    );
    assert!(th.color("nonexistent.key").is_none());
    assert_eq!(parse_color_pub("#1234"), Some([0x11, 0x22, 0x33, 0x44]));
}

fn parse_color_pub(s: &str) -> Option<[u8; 4]> {
    Theme::from_json_str(&format!(r#"{{"colors":{{"x":"{s}"}}}}"#))
        .ok()?
        .color("x")
}

#[test]
fn real_world_vscode_theme_snippet() {
    // Shape of a typical marketplace theme (Dark+/One Dark style), with comments,
    // trailing commas, scope arrays, comma lists, empty fontStyle and alpha colours.
    let src = r##"// Theme: Example Dark
{
  "$schema": "vscode://schemas/color-theme",
  "name": "Example Dark",
  "type": "dark",
  "semanticHighlighting": true,
  "semanticTokenColors": { "variable": "#9cdcfe" },
  "colors": {
    "editor.background": "#1e1e1e",
    "editor.foreground": "#d4d4d4",
    "editor.selectionBackground": "#264f78",
    "editor.lineHighlightBackground": "#ffffff0a",
    "editorCursor.foreground": "#aeafad",
    "activityBar.background": "#333333",
    "statusBar.background": "#007acc",
    "terminal.ansiRed": "#cd3131",
    "list.activeSelectionBackground": "#094771",
  },
  "tokenColors": [
    { "name": "Comment", "scope": ["comment", "punctuation.definition.comment"], "settings": { "foreground": "#6A9955" } },
    { "name": "Variables", "scope": ["variable", "string constant.other.placeholder"], "settings": { "foreground": "#9CDCFE" } },
    { "name": "Keyword", "scope": ["keyword", "storage.type", "storage.modifier"], "settings": { "foreground": "#569CD6" } },
    { "name": "Control", "scope": ["keyword.control", "constant.other.color"], "settings": { "foreground": "#C586C0" } },
    { "name": "Function", "scope": "entity.name.function, support.function, support.constant.handlebars", "settings": { "foreground": "#DCDCAA" } },
    { "name": "Type", "scope": "entity.name.type, entity.name.class, support.class, support.type", "settings": { "foreground": "#4EC9B0" } },
    { "name": "Reset", "scope": "markup.plain", "settings": { "fontStyle": "" } },
    { "name": "Link", "scope": "markup.underline.link", "settings": { "foreground": "#4e94ce", "fontStyle": "underline" } },
  ]
}"##;
    let th = Theme::from_json_str(src).unwrap();
    assert_eq!(th.name, "Example Dark");
    assert_eq!(
        th.color("editor.lineHighlightBackground"),
        Some([255, 255, 255, 10])
    );
    assert_eq!(th.ansi(1), [0xcd, 0x31, 0x31, 255]);
    let f = th.style(ScopeId::intern("function.method"));
    assert_eq!(f.fg, [0xdc, 0xdc, 0xaa, 255]);
    let k = th.style(ScopeId::intern("keyword.control"));
    assert_eq!(k.fg, [0xc5, 0x86, 0xc0, 255]);
    let kw = th.style(ScopeId::intern("keyword"));
    assert_eq!(kw.fg, [0x56, 0x9c, 0xd6, 255]);
    assert!(th.style(ScopeId::intern("text.uri")).underline);
    let ty = th.style(ScopeId::intern("type.builtin"));
    assert_eq!(ty.fg, [0x4e, 0xc9, 0xb0, 255]);
}

#[test]
fn builtin_themes() {
    for (th, kind) in [
        (Theme::ferrum_forge(), ThemeKind::Dark),
        (Theme::ferrum_oxide(), ThemeKind::Dark),
        (Theme::ferrum_dark(), ThemeKind::Dark),
        (Theme::ferrum_light(), ThemeKind::Light),
    ] {
        assert_eq!(th.kind, kind);
        // Forge and its light recolour draw parameters and properties in the default code
        // colour on purpose; the other themes colour them.
        let forge_family = th.name == "Ferrum Forge" || th.name == "Ferrum Light";
        for key in [
            "editor.background",
            "editor.foreground",
            "editor.lineHighlightBackground",
            "editor.selectionBackground",
            "editorLineNumber.foreground",
            "editorLineNumber.activeForeground",
            "editorCursor.foreground",
            "editorIndentGuide.background1",
            "editorBracketMatch.border",
            "editorGutter.addedBackground",
            "editorGutter.modifiedBackground",
            "editorGutter.deletedBackground",
            "editorError.foreground",
            "editorWarning.foreground",
            "editorInfo.foreground",
            "sideBar.background",
            "sideBarSectionHeader.background",
            "activityBar.background",
            "activityBarBadge.background",
            "statusBar.background",
            "titleBar.activeBackground",
            "tab.activeBackground",
            "tab.inactiveBackground",
            "editorGroupHeader.tabsBackground",
            "panel.background",
            "terminal.background",
            "terminal.ansiBrightWhite",
            "terminal.ansiBlack",
            "list.activeSelectionBackground",
            "input.background",
            "button.background",
            "quickInput.background",
            "scrollbarSlider.background",
            "focusBorder",
            "foreground",
            "widget.shadow",
            "editorWidget.background",
            "editorSuggestWidget.background",
            "editorHoverWidget.background",
            "menu.background",
            "badge.background",
            "gitDecoration.modifiedResourceForeground",
        ] {
            assert!(th.colors().contains_key(key), "{} missing {key}", th.name);
        }
        for n in [
            "keyword",
            "keyword.control",
            "string",
            "comment",
            "function",
            "type",
            "variable.parameter",
            "number",
            "property",
            "constant.builtin",
            "tag",
        ] {
            let s = th.style(ScopeId::intern(n));
            if forge_family && (n == "variable.parameter" || n == "property") {
                assert_eq!(s.fg, th.default_style().fg, "{} {n}", th.name);
                continue;
            }
            assert_ne!(s.fg, th.default_style().fg, "{} {n} unstyled", th.name);
        }
        assert!(th.style(ScopeId::intern("comment")).italic);
    }
    assert!(Theme::builtin("ferrum dark").is_some());
}

// ---------------------------------------------------------------- perf

fn big_rust(lines: usize) -> String {
    let mut s = String::with_capacity(lines * 40);
    let mut n = 0;
    while n < lines {
        s.push_str(&format!("fn func_{n}(a: u32, b: &str) -> u32 {{\n"));
        s.push_str(&format!("    let v = a + {n}; // comment {n}\n"));
        s.push_str("    println!(\"{}\", b);\n");
        s.push_str("    if v > 3 { return v; }\n");
        s.push_str("    v\n}\n\n");
        n += 7;
    }
    s
}

#[test]
#[ignore]
fn perf_100k_lines() {
    use std::time::Instant;
    let src = big_rust(100_000);
    let lines = src.matches('\n').count();
    let l = reg().by_id("rust").unwrap();
    let _ = l.grammar();
    let mut st = SyntaxState::new(l);
    st.set_timeout(None);
    let t = Instant::now();
    st.parse_str(&src, &[]);
    println!(
        "full parse of {lines} lines ({} MB): {:?}",
        src.len() / 1_000_000,
        t.elapsed()
    );

    let pos = src.len() / 2;
    let pos = pos + src[pos..].find("a + ").unwrap() + 4;
    let (new, e) = edit_at(&src, pos, 0, "1");
    let t = Instant::now();
    st.parse_str(&new, &[e]);
    println!("incremental reparse after 1-char edit: {:?}", t.elapsed());

    let mid = new.len() / 2;
    let start = new[..mid].rfind('\n').unwrap() + 1;
    let end = start + new[start..].match_indices('\n').nth(60).unwrap().0;
    let t = Instant::now();
    let spans = st.highlights_str(start..end, &new);
    println!(
        "60-line visible highlights ({} spans): {:?}",
        spans.len(),
        t.elapsed()
    );
    let t = Instant::now();
    let spans = st.highlights_str(start..end, &new);
    println!(
        "60-line visible highlights again ({} spans): {:?}",
        spans.len(),
        t.elapsed()
    );
    let t = Instant::now();
    let spans = st.highlights_str(0..60, &new);
    println!("first 60 bytes: {} spans {:?}", spans.len(), t.elapsed());
}
