//! Lazily built tree-sitter grammar + queries for a language.

use tree_sitter::{Language as TsLanguage, Query};

use crate::language::Language;
use crate::scope::{ScopeId, capture_is_highlight};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GrammarKind {
    None,
    Rust,
    JavaScript,
    TypeScript,
    Tsx,
    Python,
    Go,
    C,
    Cpp,
    Json,
    Toml,
    Yaml,
    Html,
    Css,
    Markdown,
    MarkdownInline,
    Bash,
}

/// A compiled grammar: parser language, highlight query and optional injection query.
pub struct Grammar {
    pub(crate) ts: TsLanguage,
    pub(crate) highlights: Option<Query>,
    /// Scope per highlight-query capture index (`None` = capture is not a highlight).
    pub(crate) capture_scopes: Vec<Option<ScopeId>>,
    /// `@none` capture indices (they erase lower-priority scopes).
    pub(crate) none_capture: Vec<bool>,
    pub(crate) injections: Option<InjectionQuery>,
}

pub(crate) struct InjectionQuery {
    pub query: Query,
    pub content: Option<u32>,
    pub language: Option<u32>,
}

impl Grammar {
    /// The raw tree-sitter language.
    pub fn ts_language(&self) -> &TsLanguage {
        &self.ts
    }

    pub(crate) fn build(lang: &Language) -> Option<Grammar> {
        let go_query: String;
        let (ts, hl, inj): (TsLanguage, Vec<&str>, Option<&str>) = match lang.kind {
            GrammarKind::None => return None,
            GrammarKind::Rust => (
                tree_sitter_rust::LANGUAGE.into(),
                vec![tree_sitter_rust::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::JavaScript => (
                tree_sitter_javascript::LANGUAGE.into(),
                vec![
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                ],
                None,
            ),
            GrammarKind::TypeScript => (
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                vec![
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                None,
            ),
            GrammarKind::Tsx => (
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                vec![
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                None,
            ),
            GrammarKind::Python => (
                tree_sitter_python::LANGUAGE.into(),
                vec![tree_sitter_python::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Go => {
                // The bundled query lists the generic identifier patterns last, which would
                // override the specific ones under "later pattern wins". Hoist them.
                const GENERIC: &str =
                    "(type_identifier) @type\n(field_identifier) @property\n(identifier) @variable";
                go_query = format!(
                    "{GENERIC}\n{}",
                    tree_sitter_go::HIGHLIGHTS_QUERY.replace(GENERIC, "")
                );
                (
                    tree_sitter_go::LANGUAGE.into(),
                    vec![go_query.as_str()],
                    None,
                )
            }
            GrammarKind::C => (
                tree_sitter_c::LANGUAGE.into(),
                vec![tree_sitter_c::HIGHLIGHT_QUERY],
                None,
            ),
            GrammarKind::Cpp => (
                tree_sitter_cpp::LANGUAGE.into(),
                vec![
                    tree_sitter_c::HIGHLIGHT_QUERY,
                    tree_sitter_cpp::HIGHLIGHT_QUERY,
                ],
                None,
            ),
            GrammarKind::Json => (
                tree_sitter_json::LANGUAGE.into(),
                vec![tree_sitter_json::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Toml => (
                tree_sitter_toml_ng::LANGUAGE.into(),
                vec![tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Yaml => (
                tree_sitter_yaml::LANGUAGE.into(),
                vec![tree_sitter_yaml::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Html => (
                tree_sitter_html::LANGUAGE.into(),
                vec![tree_sitter_html::HIGHLIGHTS_QUERY],
                Some(tree_sitter_html::INJECTIONS_QUERY),
            ),
            GrammarKind::Css => (
                tree_sitter_css::LANGUAGE.into(),
                vec![tree_sitter_css::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Markdown => (
                tree_sitter_md::LANGUAGE.into(),
                vec![tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
                Some(tree_sitter_md::INJECTION_QUERY_BLOCK),
            ),
            GrammarKind::MarkdownInline => (
                tree_sitter_md::INLINE_LANGUAGE.into(),
                vec![tree_sitter_md::HIGHLIGHT_QUERY_INLINE],
                None,
            ),
            GrammarKind::Bash => (
                tree_sitter_bash::LANGUAGE.into(),
                vec![tree_sitter_bash::HIGHLIGHT_QUERY],
                None,
            ),
        };

        // Try the full composed query; if a layered query does not compile against this
        // grammar version, retry with the most specific (last) part alone.
        let mut highlights = Query::new(&ts, &hl.join("\n")).ok();
        if highlights.is_none()
            && hl.len() > 1
            && let Some(last) = hl.last()
        {
            highlights = Query::new(&ts, last).ok();
        }
        if highlights.is_none() {
            log::warn!("highlight query for {} failed to compile", lang.id);
        }
        let (capture_scopes, none_capture) = match &highlights {
            Some(q) => {
                let names = q.capture_names();
                (
                    names
                        .iter()
                        .map(|n| {
                            if capture_is_highlight(n) && *n != "none" {
                                Some(ScopeId::intern(n))
                            } else {
                                None
                            }
                        })
                        .collect(),
                    names.iter().map(|n| *n == "none").collect(),
                )
            }
            None => (Vec::new(), Vec::new()),
        };

        let injections = inj.and_then(|src| match Query::new(&ts, src) {
            Ok(query) => {
                let content = query.capture_index_for_name("injection.content");
                let language = query.capture_index_for_name("injection.language");
                Some(InjectionQuery {
                    query,
                    content,
                    language,
                })
            }
            Err(e) => {
                log::warn!("injection query for {} failed: {e}", lang.id);
                None
            }
        });

        Some(Grammar {
            ts,
            highlights,
            capture_scopes,
            none_capture,
            injections,
        })
    }
}
