//! The tree-sitter grammars of one download group as a shared library.
//!
//! Each function returns the grammar's `TSLanguage` pointer (`LanguageFn::into_raw` gives the
//! grammar's function, which is called here). Nothing else is exported: no tree-sitter runtime
//! symbol, no version symbol (the library's bytes are pinned by a hash compiled into the app).
//! The symbol names are those of `ferrum_syntax::grammar_symbol`; `tests/load.rs` compares them.

macro_rules! export {
    ($feature:literal, $($name:ident => $lang:expr),+ $(,)?) => {
        $(
            #[cfg(feature = $feature)]
            #[unsafe(no_mangle)]
            pub extern "C" fn $name() -> *const () {
                // SAFETY: the grammar crates' language functions take no arguments and
                // return a static `TSLanguage`.
                unsafe { ($lang.into_raw())() }
            }
        )+
    };
}

export!("web",
    ferrum_grammar_javascript => tree_sitter_javascript::LANGUAGE,
    ferrum_grammar_typescript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
    ferrum_grammar_tsx => tree_sitter_typescript::LANGUAGE_TSX,
    ferrum_grammar_html => tree_sitter_html::LANGUAGE,
    ferrum_grammar_css => tree_sitter_css::LANGUAGE,
);
export!("systems",
    ferrum_grammar_rust => tree_sitter_rust::LANGUAGE,
    ferrum_grammar_go => tree_sitter_go::LANGUAGE,
    ferrum_grammar_c => tree_sitter_c::LANGUAGE,
    ferrum_grammar_cpp => tree_sitter_cpp::LANGUAGE,
);
export!("scripting",
    ferrum_grammar_python => tree_sitter_python::LANGUAGE,
    ferrum_grammar_bash => tree_sitter_bash::LANGUAGE,
);
export!("data",
    ferrum_grammar_json => tree_sitter_json::LANGUAGE,
    ferrum_grammar_toml => tree_sitter_toml_ng::LANGUAGE,
    ferrum_grammar_yaml => tree_sitter_yaml::LANGUAGE,
    ferrum_grammar_markdown => tree_sitter_md::LANGUAGE,
    ferrum_grammar_markdown_inline => tree_sitter_md::INLINE_LANGUAGE,
);
