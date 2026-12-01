//! TEMPORARY memory probe: heap bytes held by SyntaxState per document.
use ferrum_syntax::{LanguageRegistry, SyntaxState};

#[repr(C)]
#[derive(Default)]
struct MallInfo2 {
    arena: usize,
    ordblks: usize,
    smblks: usize,
    hblks: usize,
    hblkhd: usize,
    usmblks: usize,
    fsmblks: usize,
    uordblks: usize,
    fordblks: usize,
    keepcost: usize,
}
unsafe extern "C" {
    fn mallinfo2() -> MallInfo2;
}
fn used() -> usize {
    let m = unsafe { mallinfo2() };
    m.uordblks + m.hblkhd
}

#[test]
#[ignore]
fn probe() {
    let dir = std::path::PathBuf::from(std::env::var("PROBE_DIR").unwrap());
    let reg = LanguageRegistry::builtin();
    let lang = reg.by_extension("rs").unwrap();
    let texts: Vec<String> = (0..40).map(|i| std::fs::read_to_string(dir.join(format!("f{i:02}.rs"))).unwrap()).collect();
    let src: usize = texts.iter().map(|t| t.len()).sum();
    // raw tree-sitter: trees only, one parser shared
    let b0 = used();
    let mut p = tree_sitter::Parser::new();
    p.set_language(&tree_sitter_rust::LANGUAGE.into()).unwrap();
    let trees: Vec<_> = texts.iter().map(|t| p.parse(t, None).unwrap()).collect();
    let b1 = used();
    let nodes: usize = trees.iter().map(|t| { let mut c = t.walk(); let mut n = 0usize; 'o: loop { n += 1; if c.goto_first_child() || c.goto_next_sibling() { continue; } loop { if !c.goto_parent() { break 'o; } if c.goto_next_sibling() { continue 'o; } } } n }).sum();
    drop(p);
    let b2 = used();
    eprintln!("PROBE raw trees {:.2} MB ({nodes} nodes, {:.0} B/node), parser after use {:.2} MB", (b1 - b0) as f64 / 1e6, (b2 - b0) as f64 / nodes as f64, (b1 - b2) as f64 / 1e6);
    drop(trees);
    let base = used();
    let mut states = Vec::new();
    for t in &texts {
        let mut s = SyntaxState::new(lang);
        let b = t.as_bytes();
        let mut cb = |off: usize| -> &[u8] { if off >= b.len() { &[] } else { &b[off..] } };
        s.parse(&mut cb, &[]);
        let _ = s.highlights(0..b.len().min(8000), &mut cb);
        states.push(s);
    }
    let after = used();
    eprintln!("PROBE source {:.2} MB, SyntaxState heap {:.2} MB ({:.1}x)", src as f64 / 1e6, (after - base) as f64 / 1e6, (after - base) as f64 / src as f64);
}
