//! Without the bundled grammars and with no source registered, a Rust file is plain text:
//! no highlights, no tree, no panic. (This binary never registers a source.)
#![cfg(not(feature = "bundled-grammars"))]

use ferrum_syntax::{Edit, LanguageRegistry, ParseStatus, SyntaxState};

#[test]
fn rust_file_without_grammar_is_plain_text() {
    let reg = LanguageRegistry::builtin();
    let rust = reg.by_path(std::path::Path::new("main.rs")).unwrap();
    assert_eq!(rust.id, "rust");
    assert!(rust.has_grammar() && rust.grammar().is_none());
    let src = "fn main() { let x = 1; }\n";
    let mut st = SyntaxState::new(rust);
    assert_eq!(st.parse_str(src, &[]), ParseStatus::NoGrammar);
    assert!(!st.has_tree());
    assert!(st.highlights_str(0..src.len(), src).is_empty());
    assert!(st.nodes_at(3).is_empty());
    assert!(st.sexp().is_none());
    // a keystroke: the parse is asked again and stays plain text
    let edited = "fn main() { let xy = 1; }\n";
    let e = Edit { start_byte: 17, old_end_byte: 17, new_end_byte: 18, start_point: (0, 17), old_end_point: (0, 17), new_end_point: (0, 18) };
    assert_eq!(st.parse_str(edited, &[e]), ParseStatus::NoGrammar);
    assert!(st.highlights_str(0..edited.len(), edited).is_empty());
    // injections: markdown with a rust fence is plain text too
    let md = reg.by_id("markdown").unwrap();
    let mut ms = SyntaxState::new(md);
    assert_eq!(ms.parse_str("# t\n```rust\nfn a(){}\n```\n", &[]), ParseStatus::NoGrammar);
}
