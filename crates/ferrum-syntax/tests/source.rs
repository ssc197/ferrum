//! Grammars supplied at run time (the `bundled-grammars` feature off) and the group table.

use ferrum_syntax::{GrammarGroup, LanguageRegistry, grammar_symbol};

#[test]
fn groups_cover_every_grammar() {
    let reg = LanguageRegistry::builtin();
    let mut n = 0;
    for l in reg.languages() {
        if l.has_grammar() {
            n += 1;
            let g = l.group().unwrap_or_else(|| panic!("{} has no group", l.id));
            assert!(g.id().starts_with("grammars-"));
            assert!(grammar_symbol(l.grammar_kind()).starts_with("ferrum_grammar_"));
        } else {
            assert!(l.group().is_none());
        }
    }
    assert_eq!(n, 18);
    // the whole table, and one symbol per grammar kind
    use GrammarGroup::*;
    let table = [
        ("javascript", Web), ("javascriptreact", Web), ("typescript", Web), ("typescriptreact", Web),
        ("html", Web), ("css", Web), ("c", Systems), ("cpp", Systems), ("rust", Systems),
        ("go", Systems), ("python", Scripting), ("shellscript", Scripting), ("json", Data),
        ("jsonc", Data), ("yaml", Data), ("toml", Data), ("markdown", Data), ("markdown_inline", Data),
    ];
    assert_eq!(table.len(), n);
    for (id, g) in table {
        assert_eq!(reg.by_id(id).unwrap().group(), Some(g), "{id}");
    }
    let mut by_symbol = std::collections::HashMap::new();
    for l in reg.languages().filter(|l| l.has_grammar()) {
        let sym = grammar_symbol(l.grammar_kind());
        if let Some(prev) = by_symbol.insert(sym, l.grammar_kind()) {
            assert_eq!(prev, l.grammar_kind(), "{sym} is used by two grammar kinds");
        }
    }
    let kinds: std::collections::HashSet<_> = reg.languages().filter(|l| l.has_grammar()).map(|l| l.grammar_kind()).collect();
    assert_eq!(by_symbol.len(), kinds.len(), "one symbol per kind");
    let rust = reg.by_id("rust").unwrap();
    assert_eq!(rust.group(), Some(GrammarGroup::Systems));
    assert_eq!(reg.by_id("markdown_inline").unwrap().group(), Some(GrammarGroup::Data));
    assert_eq!(reg.by_id("typescriptreact").unwrap().group(), Some(GrammarGroup::Web));
    assert_eq!(reg.by_id("shellscript").unwrap().group(), Some(GrammarGroup::Scripting));
    assert_eq!(GrammarGroup::Data.title(), "Data and docs");
    assert_eq!(GrammarGroup::Web.id(), "grammars-web");
    assert_eq!(grammar_symbol(rust.grammar_kind()), "ferrum_grammar_rust");
    assert_eq!(
        grammar_symbol(reg.by_id("typescriptreact").unwrap().grammar_kind()),
        "ferrum_grammar_tsx"
    );
    assert_eq!(
        grammar_symbol(reg.by_id("markdown_inline").unwrap().grammar_kind()),
        "ferrum_grammar_markdown_inline"
    );
}

#[cfg(not(feature = "bundled-grammars"))]
mod runtime {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, Once};

    use ferrum_syntax::{
        GrammarGroup, GrammarSource, LanguageRegistry, ParseStatus, SyntaxState, set_grammar_source,
    };
    use tree_sitter::Language as Ts;

    /// Records every log line of this test binary.
    struct Capture(Mutex<Vec<String>>);
    static CAPTURE: Capture = Capture(Mutex::new(Vec::new()));
    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, r: &log::Record) {
            self.0.lock().unwrap().push(format!("{}", r.args()));
        }
        fn flush(&self) {}
    }

    // The one source of this binary, registered once; each test owns the state of its own
    // languages (rust: retry; go and c: wrong ABI; markdown always, python: injection).
    static RUST_ASKED: AtomicUsize = AtomicUsize::new(0);
    static RUST_READY: AtomicBool = AtomicBool::new(false);
    static PYTHON_READY: AtomicBool = AtomicBool::new(false);
    static REGISTER: Once = Once::new();

    struct Fake;
    impl GrammarSource for Fake {
        fn language(&self, group: GrammarGroup, symbol: &str) -> Option<Ts> {
            match symbol {
                "ferrum_grammar_rust" => {
                    assert_eq!(group, GrammarGroup::Systems);
                    RUST_ASKED.fetch_add(1, Ordering::SeqCst);
                    RUST_READY.load(Ordering::SeqCst).then(|| tree_sitter_rust::LANGUAGE.into())
                }
                "ferrum_grammar_python" => PYTHON_READY
                    .load(Ordering::SeqCst)
                    .then(|| tree_sitter_python::LANGUAGE.into()),
                "ferrum_grammar_markdown" => Some(tree_sitter_md::LANGUAGE.into()),
                "ferrum_grammar_markdown_inline" => Some(tree_sitter_md::INLINE_LANGUAGE.into()),
                "ferrum_grammar_go" => Some(fake_abi(99)),
                "ferrum_grammar_c" => Some(fake_abi(1)),
                _ => None,
            }
        }
    }

    fn register() {
        REGISTER.call_once(|| {
            let _ = log::set_logger(&CAPTURE);
            log::set_max_level(log::LevelFilter::Trace);
            set_grammar_source(Box::new(Fake));
        });
    }

    /// A language table that only carries an ABI number (never parsed with).
    fn fake_abi(v: u32) -> Ts {
        use tree_sitter_language::LanguageFn;
        let table: &'static mut [u64; 64] = Box::leak(Box::new([0u64; 64]));
        table[0] = v as u64;
        static ADDR: AtomicUsize = AtomicUsize::new(0);
        ADDR.store(table.as_ptr() as usize, Ordering::SeqCst);
        unsafe extern "C" fn get() -> *const () {
            ADDR.load(Ordering::SeqCst) as *const ()
        }
        Ts::from(unsafe { LanguageFn::from_raw(get) })
    }

    #[test]
    fn missing_group_is_plain_text_and_retried() {
        register();
        let rust = LanguageRegistry::builtin().by_id("rust").unwrap();
        let before = RUST_ASKED.load(Ordering::SeqCst);
        assert!(rust.grammar().is_none());
        assert!(rust.grammar().is_none());
        assert_eq!(RUST_ASKED.load(Ordering::SeqCst) - before, 2, "every call asks the source again");
        assert!(!rust.grammar_loaded());
        RUST_READY.store(true, Ordering::SeqCst);
        assert!(rust.grammar().is_some(), "installed later: the next call finds it");
        assert!(rust.grammar_loaded());
        let n = RUST_ASKED.load(Ordering::SeqCst);
        assert!(rust.grammar().is_some());
        assert_eq!(RUST_ASKED.load(Ordering::SeqCst), n, "a hit is cached");
    }

    #[test]
    fn abi_outside_the_supported_range_is_refused() {
        register();
        let reg = LanguageRegistry::builtin();
        let (min, max) = (tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION, tree_sitter::LANGUAGE_VERSION);
        assert!(max < 99 && min > 1);
        for id in ["go", "c"] {
            // called many times (a parse per keystroke): refused every time, logged once
            for _ in 0..3 {
                assert!(reg.by_id(id).unwrap().grammar().is_none());
            }
        }
        let log = CAPTURE.0.lock().unwrap().clone();
        let count = |needle: &str| log.iter().filter(|l| l.contains(needle)).count();
        assert_eq!(count("grammar for go has ABI 99"), 1, "{log:?}");
        assert_eq!(count("grammar for c has ABI 1;"), 1, "{log:?}");
    }

    #[test]
    fn a_missing_injected_group_leaves_the_fence_plain_until_it_arrives() {
        register();
        let md = LanguageRegistry::builtin().by_id("markdown").unwrap();
        let text = "# Title\n\n```python\ndef f():\n    return 1\n```\n";
        let fence = text.find("def f").unwrap()..text.find("\n```\n").unwrap();
        let keywords_in_fence = |st: &SyntaxState| {
            st.highlights_str(0..text.len(), text)
                .into_iter()
                .filter(|h| h.scope.name().starts_with("keyword") && h.range.start >= fence.start && h.range.end <= fence.end)
                .count()
        };
        let mut st = SyntaxState::new(md);
        assert_eq!(st.parse_str(text, &[]), ParseStatus::Complete);
        assert!(!st.highlights_str(0..text.len(), text).is_empty(), "the Markdown itself is highlighted");
        assert_eq!(keywords_in_fence(&st), 0, "no python group: the fence is plain text");
        PYTHON_READY.store(true, Ordering::SeqCst);
        // Layers are discovered on a fresh tree (a re-parse without edits keeps the old
        // layers): set_language drops the tree, as opening the document again does.
        st.set_language(md);
        assert_eq!(st.parse_str(text, &[]), ParseStatus::Complete);
        assert!(keywords_in_fence(&st) > 0, "the next full parse highlights the fence");
    }
}
