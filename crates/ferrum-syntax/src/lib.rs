//! Ferrum syntax: language registry, incremental tree-sitter highlighting, VS Code themes.
//!
//! Headless; text is supplied through chunk callbacks
//! (`&mut dyn FnMut(usize /* byte offset */) -> &[u8]`) or plain `&str`.

mod grammar;
mod jsonc;
mod language;
mod scope;
mod state;
mod theme;

pub use grammar::{
    Grammar, GrammarGroup, GrammarKind, GrammarSource, grammar_symbol, set_grammar_source,
};
pub use language::{AutoClosePair, IndentConfig, Language, LanguageRegistry, LspCommand};
pub use scope::{ScopeId, textmate_scopes};
pub use state::{Edit, HighlightSpan, ParseStatus, SyntaxState};
pub use theme::{FERRUM_KEYS, Theme, ThemeError, ThemeKind, TokenRule, TokenStyle};

/// Wake callback used by background services.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;
