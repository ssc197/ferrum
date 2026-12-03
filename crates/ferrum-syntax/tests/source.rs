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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use ferrum_syntax::{GrammarGroup, GrammarSource, LanguageRegistry, set_grammar_source};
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

    /// One source for the whole binary (tests share the global); it answers by language.
    struct Fake {
        asked: Arc<AtomicUsize>,
        rust_ready: Arc<AtomicUsize>,
    }
    impl GrammarSource for Fake {
        fn language(&self, group: GrammarGroup, symbol: &str) -> Option<Ts> {
            match symbol {
                "ferrum_grammar_rust" => {
                    assert_eq!(group, GrammarGroup::Systems);
                    self.asked.fetch_add(1, Ordering::SeqCst);
                    (self.rust_ready.load(Ordering::SeqCst) > 0)
                        .then(|| tree_sitter_rust::LANGUAGE.into())
                }
                "ferrum_grammar_go" => Some(fake_abi(99)),
                "ferrum_grammar_c" => Some(fake_abi(1)),
                _ => None,
            }
        }
    }

    /// A language table that only carries an ABI number (never parsed with).
    fn fake_abi(v: u32) -> Ts {
        use tree_sitter_language::LanguageFn;
        let table: &'static mut [u64; 64] = Box::leak(Box::new([0u64; 64]));
        table[0] = v as u64;
        let ptr = table.as_ptr() as usize;
        // The function pointer must be a plain fn: pass the address through a static.
        static ADDR: AtomicUsize = AtomicUsize::new(0);
        ADDR.store(ptr, Ordering::SeqCst);
        unsafe extern "C" fn get() -> *const () {
            ADDR.load(Ordering::SeqCst) as *const ()
        }
        Ts::from(unsafe { LanguageFn::from_raw(get) })
    }

    #[test]
    fn missing_group_is_plain_text_and_retried() {
        let asked = Arc::new(AtomicUsize::new(0));
        let ready = Arc::new(AtomicUsize::new(0));
        let rust = LanguageRegistry::builtin().by_id("rust").unwrap();
        // No source registered yet: plain text, not cached.
        assert!(rust.grammar().is_none());
        set_grammar_source(Box::new(Fake { asked: asked.clone(), rust_ready: ready.clone() }));
        assert!(rust.grammar().is_none());
        assert!(rust.grammar().is_none());
        assert_eq!(asked.load(Ordering::SeqCst), 2, "every call asks the source again");
        assert!(!rust.grammar_loaded());
        ready.store(1, Ordering::SeqCst);
        assert!(rust.grammar().is_some(), "installed later: the next call finds it");
        assert!(rust.grammar_loaded());
        let n = asked.load(Ordering::SeqCst);
        assert!(rust.grammar().is_some());
        assert_eq!(asked.load(Ordering::SeqCst), n, "a hit is cached");
    }

    #[test]
    fn abi_outside_the_supported_range_is_refused() {
        let _ = log::set_logger(&CAPTURE);
        log::set_max_level(log::LevelFilter::Trace);
        set_grammar_source(Box::new(Fake {
            asked: Arc::new(AtomicUsize::new(0)),
            rust_ready: Arc::new(AtomicUsize::new(0)),
        }));
        let reg = LanguageRegistry::builtin();
        let (min, max) = (
            tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION,
            tree_sitter::LANGUAGE_VERSION,
        );
        assert!(max < 99 && min > 1);
        for id in ["go", "c"] {
            assert!(reg.by_id(id).unwrap().grammar().is_none());
        }
        let log = CAPTURE.0.lock().unwrap().join("\n");
        assert!(log.contains("grammar for go has ABI 99"), "{log}");
        assert!(log.contains("grammar for c has ABI 1;"), "{log}");
    }
}
