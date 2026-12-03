//! Lazily built tree-sitter grammar + queries for a language.

use std::sync::RwLock;

use tree_sitter::{Language as TsLanguage, Query};

use crate::language::Language;
use crate::scope::{ScopeId, capture_is_highlight};

/// Which tree-sitter grammar a language uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GrammarKind {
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
        let (hl, inj): (Vec<&str>, Option<&str>) = match lang.kind {
            GrammarKind::None => return None,
            GrammarKind::Rust => (
                vec![tree_sitter_rust::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::JavaScript => (
                vec![
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                ],
                None,
            ),
            GrammarKind::TypeScript => (
                vec![
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                None,
            ),
            GrammarKind::Tsx => (
                vec![
                    tree_sitter_javascript::HIGHLIGHT_QUERY,
                    tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                    tree_sitter_typescript::HIGHLIGHTS_QUERY,
                ],
                None,
            ),
            GrammarKind::Python => (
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
                (vec![go_query.as_str()], None)
            }
            GrammarKind::C => (
                vec![tree_sitter_c::HIGHLIGHT_QUERY],
                None,
            ),
            GrammarKind::Cpp => (
                vec![
                    tree_sitter_c::HIGHLIGHT_QUERY,
                    tree_sitter_cpp::HIGHLIGHT_QUERY,
                ],
                None,
            ),
            GrammarKind::Json => (
                vec![tree_sitter_json::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Toml => (
                vec![tree_sitter_toml_ng::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Yaml => (
                vec![tree_sitter_yaml::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Html => (
                vec![tree_sitter_html::HIGHLIGHTS_QUERY],
                Some(tree_sitter_html::INJECTIONS_QUERY),
            ),
            GrammarKind::Css => (
                vec![tree_sitter_css::HIGHLIGHTS_QUERY],
                None,
            ),
            GrammarKind::Markdown => (
                vec![tree_sitter_md::HIGHLIGHT_QUERY_BLOCK],
                Some(tree_sitter_md::INJECTION_QUERY_BLOCK),
            ),
            GrammarKind::MarkdownInline => (
                vec![tree_sitter_md::HIGHLIGHT_QUERY_INLINE],
                None,
            ),
            GrammarKind::Bash => (
                vec![tree_sitter_bash::HIGHLIGHT_QUERY],
                None,
            ),
        };

        let ts = language_for(lang)?;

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

/// A download group of grammars.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GrammarGroup {
    Web,
    Systems,
    Scripting,
    Data,
}

impl GrammarGroup {
    /// The component id.
    pub fn id(self) -> &'static str {
        match self {
            GrammarGroup::Web => "grammars-web",
            GrammarGroup::Systems => "grammars-systems",
            GrammarGroup::Scripting => "grammars-scripting",
            GrammarGroup::Data => "grammars-data",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            GrammarGroup::Web => "Web",
            GrammarGroup::Systems => "Systems",
            GrammarGroup::Scripting => "Scripting",
            GrammarGroup::Data => "Data and docs",
        }
    }
}

impl GrammarKind {
    /// The download group of this grammar (`None` for plain text).
    pub fn group(self) -> Option<GrammarGroup> {
        use GrammarKind as K;
        match self {
            K::None => None,
            K::JavaScript | K::TypeScript | K::Tsx | K::Html | K::Css => Some(GrammarGroup::Web),
            K::C | K::Cpp | K::Rust | K::Go => Some(GrammarGroup::Systems),
            K::Python | K::Bash => Some(GrammarGroup::Scripting),
            K::Json | K::Yaml | K::Toml | K::Markdown | K::MarkdownInline => {
                Some(GrammarGroup::Data)
            }
        }
    }
}

/// The exported symbol a grammar library provides for `kind` (empty for plain text).
pub fn grammar_symbol(kind: GrammarKind) -> &'static str {
    match kind {
        GrammarKind::None => "",
        GrammarKind::Rust => "ferrum_grammar_rust",
        GrammarKind::JavaScript => "ferrum_grammar_javascript",
        GrammarKind::TypeScript => "ferrum_grammar_typescript",
        GrammarKind::Tsx => "ferrum_grammar_tsx",
        GrammarKind::Python => "ferrum_grammar_python",
        GrammarKind::Go => "ferrum_grammar_go",
        GrammarKind::C => "ferrum_grammar_c",
        GrammarKind::Cpp => "ferrum_grammar_cpp",
        GrammarKind::Json => "ferrum_grammar_json",
        GrammarKind::Toml => "ferrum_grammar_toml",
        GrammarKind::Yaml => "ferrum_grammar_yaml",
        GrammarKind::Html => "ferrum_grammar_html",
        GrammarKind::Css => "ferrum_grammar_css",
        GrammarKind::Markdown => "ferrum_grammar_markdown",
        GrammarKind::MarkdownInline => "ferrum_grammar_markdown_inline",
        GrammarKind::Bash => "ferrum_grammar_bash",
    }
}

/// Supplies grammars loaded at run time (used when `bundled-grammars` is off).
///
/// `language` runs on every parse of a document whose grammar is still missing (the miss
/// is not cached here), on the syntax thread of each document, while this crate holds a
/// read lock on the registered source. So an implementation must:
/// - not block, and not do file IO for a repeated miss (answer it from memory);
/// - not panic (release builds abort on panic);
/// - not call [`set_grammar_source`] (that would deadlock).
pub trait GrammarSource: Send + Sync {
    fn language(&self, group: GrammarGroup, symbol: &str) -> Option<TsLanguage>;
}

static SOURCE: RwLock<Option<Box<dyn GrammarSource>>> = RwLock::new(None);

/// Registers (or replaces) the source of run-time grammars.
pub fn set_grammar_source(s: Box<dyn GrammarSource>) {
    *SOURCE.write().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

#[cfg(feature = "bundled-grammars")]
fn language_for(lang: &Language) -> Option<TsLanguage> {
    Some(bundled_language(lang.kind))
}

#[cfg(not(feature = "bundled-grammars"))]
fn language_for(lang: &Language) -> Option<TsLanguage> {
    let group = lang.kind.group()?;
    let ts = SOURCE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .language(group, grammar_symbol(lang.kind))?;
    let abi = ts.abi_version();
    if !(tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION..=tree_sitter::LANGUAGE_VERSION).contains(&abi)
    {
        // `grammar()` runs on every parse: say it once per language (again only if a
        // different wrong ABI shows up). The refusal itself is not remembered.
        static WARNED: std::sync::Mutex<Vec<(&'static str, usize)>> = std::sync::Mutex::new(Vec::new());
        let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
        match warned.iter_mut().find(|(id, _)| *id == lang.id) {
            Some((_, seen)) if *seen == abi => {}
            slot => {
                match slot {
                    Some((_, seen)) => *seen = abi,
                    None => warned.push((lang.id, abi)),
                }
                log::warn!(
                    "grammar for {} has ABI {abi}; supported {}..={}",
                    lang.id,
                    tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION,
                    tree_sitter::LANGUAGE_VERSION
                );
            }
        }
        return None;
    }
    Some(ts)
}

#[cfg(feature = "bundled-grammars")]
fn bundled_language(kind: GrammarKind) -> TsLanguage {
    match kind {
        GrammarKind::None => unreachable!("plain text has no grammar"),
        GrammarKind::Rust => tree_sitter_rust::LANGUAGE.into(),
        GrammarKind::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        GrammarKind::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        GrammarKind::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        GrammarKind::Python => tree_sitter_python::LANGUAGE.into(),
        GrammarKind::Go => tree_sitter_go::LANGUAGE.into(),
        GrammarKind::C => tree_sitter_c::LANGUAGE.into(),
        GrammarKind::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        GrammarKind::Json => tree_sitter_json::LANGUAGE.into(),
        GrammarKind::Toml => tree_sitter_toml_ng::LANGUAGE.into(),
        GrammarKind::Yaml => tree_sitter_yaml::LANGUAGE.into(),
        GrammarKind::Html => tree_sitter_html::LANGUAGE.into(),
        GrammarKind::Css => tree_sitter_css::LANGUAGE.into(),
        GrammarKind::Markdown => tree_sitter_md::LANGUAGE.into(),
        GrammarKind::MarkdownInline => tree_sitter_md::INLINE_LANGUAGE.into(),
        GrammarKind::Bash => tree_sitter_bash::LANGUAGE.into(),
    }
}
