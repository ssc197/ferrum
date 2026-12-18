//! Language registry: path / extension / filename / shebang detection plus per-language
//! editing metadata. Grammars are built lazily on first use.

use std::path::Path;
use std::sync::OnceLock;

use crate::grammar::{Grammar, GrammarGroup, GrammarKind};

/// An auto-closing pair, e.g. `(`/`)` or `"`/`"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoClosePair {
    pub open: char,
    pub close: char,
    /// Do not auto-close when the cursor is inside a string.
    pub not_in_string: bool,
    /// Do not auto-close when the cursor is inside a comment.
    pub not_in_comment: bool,
}

/// Default indentation for a language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndentConfig {
    pub tab_size: u8,
    pub insert_spaces: bool,
}

/// Conventional language server invocation (data only; nothing is spawned here).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LspCommand {
    pub command: &'static str,
    pub args: &'static [&'static str],
}

/// The other default server of TypeScript and JavaScript: TypeScript's own native server
/// (`tsgo --lsp --stdio`), which needs no Node.js and which Ferrum can install. It comes second:
/// it reports a file's problems only when asked for them (LSP pull diagnostics), which the
/// editor does not do yet, so `typescript-language-server` stays the first choice where it is
/// installed.
const TS_NATIVE: &[LspCommand] = &[LspCommand { command: "tsgo", args: &["--lsp", "--stdio"] }];

/// A language definition. Instances are `'static` and live in the registry.
pub struct Language {
    /// VS Code language id, e.g. `rust`, `typescriptreact`, `shellscript`.
    pub id: &'static str,
    /// Display name, e.g. `TypeScript React`.
    pub name: &'static str,
    /// File extensions without the dot, lowercase.
    pub extensions: &'static [&'static str],
    /// Exact file names (`Makefile`, `.bashrc`, ...).
    pub filenames: &'static [&'static str],
    /// Interpreter name prefixes recognised in a `#!` line.
    pub shebangs: &'static [&'static str],
    /// Alternative names (markdown fence info strings, etc.).
    pub aliases: &'static [&'static str],
    pub line_comment: Option<&'static str>,
    pub block_comment: Option<(&'static str, &'static str)>,
    pub brackets: &'static [(char, char)],
    pub auto_close: &'static [AutoClosePair],
    pub indent: IndentConfig,
    pub lsp: Option<LspCommand>,
    /// The other default servers, in order: one of them is run when its program is on `PATH`
    /// and no earlier default's is.
    pub lsp_alt: &'static [LspCommand],
    pub(crate) kind: GrammarKind,
    cell: OnceLock<Grammar>,
}

impl std::fmt::Debug for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Language({})", self.id)
    }
}

impl PartialEq for Language {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Language {
    /// The tree-sitter grammar, queries and capture table. Built on first call.
    /// `None` for plain text, or if the grammar is missing or failed to initialise (a miss is
    /// not cached).
    pub fn grammar(&self) -> Option<&Grammar> {
        if let Some(g) = self.cell.get() {
            return Some(g);
        }
        // Only a built grammar is cached: a miss (no source yet, or the group not installed
        // yet) is asked again on the next call. This crate never touches a file for it.
        let built = Grammar::build(self)?;
        Some(self.cell.get_or_init(|| built))
    }

    /// Whether the grammar has been initialised yet (for tests / diagnostics).
    pub fn grammar_loaded(&self) -> bool {
        self.cell.get().is_some()
    }

    /// The grammar kind (for `grammar_symbol`).
    pub fn grammar_kind(&self) -> GrammarKind {
        self.kind
    }

    /// The download group of this language's grammar (`None` for plain text).
    pub fn group(&self) -> Option<GrammarGroup> {
        self.kind.group()
    }

    /// Whether this language has a tree-sitter grammar at all.
    pub fn has_grammar(&self) -> bool {
        self.kind != GrammarKind::None
    }

    const fn new(id: &'static str, name: &'static str, kind: GrammarKind) -> Self {
        Language {
            id,
            name,
            extensions: &[],
            filenames: &[],
            shebangs: &[],
            aliases: &[],
            line_comment: None,
            block_comment: None,
            brackets: BR_STD,
            auto_close: AC_STD,
            indent: IndentConfig {
                tab_size: 4,
                insert_spaces: true,
            },
            lsp: None,
            lsp_alt: &[],
            kind,
            cell: OnceLock::new(),
        }
    }
    const fn ext(mut self, v: &'static [&'static str]) -> Self {
        self.extensions = v;
        self
    }
    const fn files(mut self, v: &'static [&'static str]) -> Self {
        self.filenames = v;
        self
    }
    const fn shebang(mut self, v: &'static [&'static str]) -> Self {
        self.shebangs = v;
        self
    }
    const fn alias(mut self, v: &'static [&'static str]) -> Self {
        self.aliases = v;
        self
    }
    const fn line(mut self, c: &'static str) -> Self {
        self.line_comment = Some(c);
        self
    }
    const fn block(mut self, o: &'static str, c: &'static str) -> Self {
        self.block_comment = Some((o, c));
        self
    }
    const fn brackets(mut self, b: &'static [(char, char)]) -> Self {
        self.brackets = b;
        self
    }
    const fn auto(mut self, a: &'static [AutoClosePair]) -> Self {
        self.auto_close = a;
        self
    }
    const fn tab(mut self, n: u8, spaces: bool) -> Self {
        self.indent = IndentConfig {
            tab_size: n,
            insert_spaces: spaces,
        };
        self
    }
    const fn server(mut self, command: &'static str, args: &'static [&'static str]) -> Self {
        self.lsp = Some(LspCommand { command, args });
        self
    }
    const fn server_alt(mut self, others: &'static [LspCommand]) -> Self {
        self.lsp_alt = others;
        self
    }
}

const fn ac(open: char, close: char, s: bool, c: bool) -> AutoClosePair {
    AutoClosePair {
        open,
        close,
        not_in_string: s,
        not_in_comment: c,
    }
}

const BR_STD: &[(char, char)] = &[('{', '}'), ('[', ']'), ('(', ')')];
const BR_ANGLE: &[(char, char)] = &[('{', '}'), ('[', ']'), ('(', ')'), ('<', '>')];
const BR_NONE: &[(char, char)] = &[];
const AC_STD: &[AutoClosePair] = &[
    ac('{', '}', false, false),
    ac('[', ']', false, false),
    ac('(', ')', false, false),
    ac('"', '"', true, false),
    ac('\'', '\'', true, true),
];
const AC_CLIKE: &[AutoClosePair] = &[
    ac('{', '}', false, false),
    ac('[', ']', false, false),
    ac('(', ')', false, false),
    ac('"', '"', true, false),
    ac('\'', '\'', true, true),
    ac('`', '`', true, true),
];
const AC_RUST: &[AutoClosePair] = &[
    ac('{', '}', false, false),
    ac('[', ']', false, false),
    ac('(', ')', false, false),
    ac('"', '"', true, false),
];
const AC_JS: &[AutoClosePair] = &[
    ac('{', '}', false, false),
    ac('[', ']', false, false),
    ac('(', ')', false, false),
    ac('"', '"', true, false),
    ac('\'', '\'', true, false),
    ac('`', '`', true, false),
];
const AC_MD: &[AutoClosePair] = &[
    ac('{', '}', false, false),
    ac('[', ']', false, false),
    ac('(', ')', false, false),
    ac('`', '`', true, false),
    ac('"', '"', true, false),
];
const AC_NONE: &[AutoClosePair] = &[];
const AC_JSON: &[AutoClosePair] = &[
    ac('{', '}', false, false),
    ac('[', ']', false, false),
    ac('"', '"', true, false),
];

use GrammarKind as G;

/// All bundled languages. Order matters only for duplicate extensions (first wins).
static LANGUAGES: [Language; 19] = [
    Language::new("rust", "Rust", G::Rust)
        .ext(&["rs"])
        .alias(&["rs"])
        .line("//")
        .block("/*", "*/")
        .brackets(BR_ANGLE)
        .auto(AC_RUST)
        .server("rust-analyzer", &[]),
    Language::new("javascript", "JavaScript", G::JavaScript)
        .ext(&["js", "mjs", "cjs", "es6"])
        .shebang(&["node", "nodejs", "deno", "bun"])
        .alias(&["js", "node", "mjs"])
        .line("//")
        .block("/*", "*/")
        .auto(AC_JS)
        .tab(2, true)
        .server("typescript-language-server", &["--stdio"])
        .server_alt(TS_NATIVE),
    Language::new("javascriptreact", "JavaScript React", G::JavaScript)
        .ext(&["jsx"])
        .alias(&["jsx"])
        .line("//")
        .block("/*", "*/")
        .brackets(BR_ANGLE)
        .auto(AC_JS)
        .tab(2, true)
        .server("typescript-language-server", &["--stdio"])
        .server_alt(TS_NATIVE),
    Language::new("typescript", "TypeScript", G::TypeScript)
        .ext(&["ts", "mts", "cts"])
        .alias(&["ts"])
        .line("//")
        .block("/*", "*/")
        .brackets(BR_ANGLE)
        .auto(AC_JS)
        .tab(2, true)
        .server("typescript-language-server", &["--stdio"])
        .server_alt(TS_NATIVE),
    Language::new("typescriptreact", "TypeScript React", G::Tsx)
        .ext(&["tsx"])
        .alias(&["tsx"])
        .line("//")
        .block("/*", "*/")
        .brackets(BR_ANGLE)
        .auto(AC_JS)
        .tab(2, true)
        .server("typescript-language-server", &["--stdio"])
        .server_alt(TS_NATIVE),
    Language::new("python", "Python", G::Python)
        .ext(&["py", "pyi", "pyw", "pyx"])
        .shebang(&["python", "pypy"])
        .alias(&["py", "python3"])
        .line("#")
        .block("\"\"\"", "\"\"\"")
        .auto(AC_CLIKE)
        .server("ty", &["server"])
        .server_alt(&[LspCommand { command: "pyright-langserver", args: &["--stdio"] }]),
    Language::new("go", "Go", G::Go)
        .ext(&["go"])
        .alias(&["golang"])
        .line("//")
        .block("/*", "*/")
        .auto(AC_CLIKE)
        .tab(4, false)
        .server("gopls", &[]),
    Language::new("c", "C", G::C)
        .ext(&["c", "h"])
        .line("//")
        .block("/*", "*/")
        .auto(AC_CLIKE)
        .server("clangd", &[]),
    Language::new("cpp", "C++", G::Cpp)
        .ext(&[
            "cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++", "ipp", "inl",
        ])
        .alias(&["c++", "cxx"])
        .line("//")
        .block("/*", "*/")
        .brackets(BR_ANGLE)
        .auto(AC_CLIKE)
        .server("clangd", &[]),
    Language::new("json", "JSON", G::Json)
        .ext(&["json", "jsonl", "geojson", "webmanifest", "map"])
        .files(&["package.json", "package-lock.json", ".babelrc", ".eslintrc"])
        .brackets(BR_STD)
        .auto(AC_JSON)
        .tab(2, true)
        .server("vscode-json-language-server", &["--stdio"]),
    Language::new("jsonc", "JSON with Comments", G::Json)
        .ext(&["jsonc", "code-workspace", "code-snippets"])
        .files(&[
            "tsconfig.json",
            "jsconfig.json",
            "settings.json",
            "keybindings.json",
        ])
        .line("//")
        .block("/*", "*/")
        .auto(AC_JSON)
        .tab(2, true)
        .server("vscode-json-language-server", &["--stdio"]),
    Language::new("toml", "TOML", G::Toml)
        .ext(&["toml"])
        .files(&["Cargo.lock", "Pipfile", "poetry.lock"])
        .line("#")
        .auto(AC_STD)
        .tab(2, true)
        .server("taplo", &["lsp", "stdio"]),
    Language::new("yaml", "YAML", G::Yaml)
        .ext(&["yaml", "yml"])
        .alias(&["yml"])
        .line("#")
        .auto(AC_STD)
        .tab(2, true)
        .server("yaml-language-server", &["--stdio"]),
    Language::new("html", "HTML", G::Html)
        .ext(&["html", "htm", "xhtml", "shtml"])
        .block("<!--", "-->")
        .brackets(BR_ANGLE)
        .auto(AC_STD)
        .tab(2, true)
        .server("vscode-html-language-server", &["--stdio"]),
    Language::new("css", "CSS", G::Css)
        .ext(&["css"])
        .block("/*", "*/")
        .auto(AC_STD)
        .tab(2, true)
        .server("vscode-css-language-server", &["--stdio"]),
    Language::new("markdown", "Markdown", G::Markdown)
        .ext(&["md", "markdown", "mdown", "mkd", "mdx"])
        .alias(&["md"])
        .block("<!--", "-->")
        .brackets(BR_STD)
        .auto(AC_MD)
        .tab(2, true)
        .server("marksman", &["server"]),
    Language::new("markdown_inline", "Markdown (inline)", G::MarkdownInline)
        .brackets(BR_NONE)
        .auto(AC_NONE),
    Language::new("shellscript", "Shell Script", G::Bash)
        .ext(&["sh", "bash", "zsh", "ksh"])
        .files(&[
            ".bashrc",
            ".bash_profile",
            ".bash_login",
            ".bash_logout",
            ".profile",
            ".zshrc",
            ".zshenv",
            ".zprofile",
            "PKGBUILD",
        ])
        .shebang(&["bash", "sh", "zsh", "ksh", "dash", "ash"])
        .alias(&["sh", "bash", "shell", "zsh", "console"])
        .line("#")
        .auto(AC_CLIKE)
        .server("bash-language-server", &["start"]),
    Language::new("plaintext", "Plain Text", G::None)
        .ext(&["txt", "text", "log"])
        .alias(&["text", "txt", "plain"])
        .brackets(BR_STD)
        .auto(AC_NONE),
];

/// Registry of bundled languages.
#[derive(Clone, Copy, Debug, Default)]
pub struct LanguageRegistry;

impl LanguageRegistry {
    /// The registry of all bundled languages.
    pub fn builtin() -> Self {
        LanguageRegistry
    }

    /// All languages (including the hidden `markdown_inline`).
    pub fn languages(&self) -> impl Iterator<Item = &'static Language> {
        LANGUAGES.iter()
    }

    /// The plain-text fallback.
    pub fn plain_text(&self) -> &'static Language {
        &LANGUAGES[LANGUAGES.len() - 1]
    }

    /// Look up by VS Code language id.
    pub fn by_id(&self, id: &str) -> Option<&'static Language> {
        LANGUAGES.iter().find(|l| l.id == id)
    }

    /// Look up by id, alias, or display name (case-insensitive); used for fenced code info
    /// strings and `injection.language` captures.
    pub fn by_alias(&self, name: &str) -> Option<&'static Language> {
        let n = name.trim().to_ascii_lowercase();
        if n.is_empty() {
            return None;
        }
        LANGUAGES
            .iter()
            .find(|l| l.id == n)
            .or_else(|| LANGUAGES.iter().find(|l| l.aliases.contains(&n.as_str())))
            .or_else(|| LANGUAGES.iter().find(|l| l.name.eq_ignore_ascii_case(&n)))
    }

    /// Look up by extension (with or without leading dot, case-insensitive).
    pub fn by_extension(&self, ext: &str) -> Option<&'static Language> {
        let e = ext.trim_start_matches('.').to_ascii_lowercase();
        LANGUAGES
            .iter()
            .find(|l| l.extensions.contains(&e.as_str()))
    }

    /// Look up by exact file name.
    pub fn by_filename(&self, name: &str) -> Option<&'static Language> {
        LANGUAGES.iter().find(|l| l.filenames.contains(&name))
    }

    /// Look up by a `#!` first line (`#!/usr/bin/env python3`, `#!/bin/bash -e`).
    pub fn by_shebang(&self, first_line: &str) -> Option<&'static Language> {
        let rest = first_line.strip_prefix("#!")?.trim();
        let mut parts = rest.split_whitespace();
        let mut prog = parts.next()?;
        if prog.rsplit('/').next() == Some("env") {
            // Skip env flags and VAR=value assignments.
            prog = parts.find(|p| !p.starts_with('-') && !p.contains('='))?;
        }
        let base = prog.rsplit('/').next().unwrap_or(prog);
        LANGUAGES.iter().find(|l| {
            l.shebangs
                .iter()
                .any(|s| base == *s || is_versioned(base, s))
        })
    }

    /// Look up by path: exact filename, then extension, then (for `x.d.ts`-style or
    /// dotted names) the final extension. Does not read the file.
    pub fn by_path(&self, path: &Path) -> Option<&'static Language> {
        let name = path.file_name()?.to_str()?;
        if let Some(l) = self.by_filename(name) {
            return Some(l);
        }
        let ext = path.extension()?.to_str()?;
        self.by_extension(ext)
    }

    /// Full detection: path first, then shebang from `first_line`, falling back to plain text.
    pub fn detect(&self, path: Option<&Path>, first_line: Option<&str>) -> &'static Language {
        path.and_then(|p| self.by_path(p))
            .or_else(|| first_line.and_then(|l| self.by_shebang(l)))
            .unwrap_or_else(|| self.plain_text())
    }
}

/// `python3`, `python3.11`, `bash5` style versioned interpreter names.
fn is_versioned(base: &str, prefix: &str) -> bool {
    base.strip_prefix(prefix)
        .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit() || c == '.'))
}
