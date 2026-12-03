//! Loads the freshly built library of each enabled group the way the app will (libloading),
//! and compares its exports with `ferrum_syntax::grammar_symbol` / `GrammarKind::group()`.
#![allow(clippy::missing_safety_doc)]

use ferrum_syntax::{GrammarGroup, GrammarKind, grammar_symbol};
use libloading::{Library, Symbol};
use tree_sitter::{Language, Parser};
use tree_sitter_language::LanguageFn;

/// Every kind. The match has no wildcard, so a new kind does not compile until it is listed.
fn all_kinds() -> Vec<GrammarKind> {
    use GrammarKind as K;
    let all = vec![
        K::None, K::Rust, K::JavaScript, K::TypeScript, K::Tsx, K::Python, K::Go, K::C, K::Cpp,
        K::Json, K::Toml, K::Yaml, K::Html, K::Css, K::Markdown, K::MarkdownInline, K::Bash,
    ];
    for k in &all {
        match k {
            K::None | K::Rust | K::JavaScript | K::TypeScript | K::Tsx | K::Python | K::Go
            | K::C | K::Cpp | K::Json | K::Toml | K::Yaml | K::Html | K::Css | K::Markdown
            | K::MarkdownInline | K::Bash => {}
        }
    }
    all
}

fn enabled_groups() -> Vec<GrammarGroup> {
    let mut v = Vec::new();
    if cfg!(feature = "web") {
        v.push(GrammarGroup::Web);
    }
    if cfg!(feature = "systems") {
        v.push(GrammarGroup::Systems);
    }
    if cfg!(feature = "scripting") {
        v.push(GrammarGroup::Scripting);
    }
    if cfg!(feature = "data") {
        v.push(GrammarGroup::Data);
    }
    v
}

/// Builds the library with the features this test was built with (cargo does not build a
/// cdylib-only crate for its own integration tests) and returns its path, as cargo reports it.
fn library_path() -> std::path::PathBuf {
    let mut features: Vec<&str> = Vec::new();
    for (on, name) in [
        (cfg!(feature = "web"), "web"),
        (cfg!(feature = "systems"), "systems"),
        (cfg!(feature = "scripting"), "scripting"),
        (cfg!(feature = "data"), "data"),
    ] {
        if on {
            features.push(name);
        }
    }
    let out = std::process::Command::new(env!("CARGO"))
        .args(["build", "-p", "ferrum-grammar-pack", "--no-default-features", "--features"])
        .arg(features.join(","))
        // Its own target directory: no lock shared with the cargo that runs this test, and no other
        // run can replace the library between this build and the load.
        .arg("--target-dir")
        .arg(concat!(env!("CARGO_TARGET_TMPDIR"), "/grammar-pack"))
        .args(["--message-format=json-render-diagnostics"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(out.status.success(), "cargo build failed: {}", String::from_utf8_lossy(&out.stderr));
    let name = format!(
        "{}ferrum_grammar_pack{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    let json = String::from_utf8_lossy(&out.stdout);
    for line in json.lines().filter(|l| l.contains("\"compiler-artifact\"")) {
        let Some(i) = line.find("\"filenames\":[") else { continue };
        for part in line[i + 13..].split('"') {
            if part.ends_with(&name) {
                return std::path::PathBuf::from(part.replace("\\\\", "\\"));
            }
        }
    }
    panic!("cargo reported no {name}");
}

fn language(lib: &Library, symbol: &str) -> Option<Language> {
    unsafe {
        let f: Symbol<unsafe extern "C" fn() -> *const ()> =
            lib.get(format!("{symbol}\0").as_bytes()).ok()?;
        // The app wraps the same raw function pointer.
        Some(Language::from(LanguageFn::from_raw(*f)))
    }
}

fn sample(kind: GrammarKind) -> (&'static str, &'static str) {
    use GrammarKind as K;
    match kind {
        K::Rust => ("fn main() {}", "source_file"),
        K::JavaScript => ("let a = 1;", "program"),
        K::TypeScript | K::Tsx => ("let a: number = 1;", "program"),
        K::Python => ("x = 1\n", "module"),
        K::Go => ("package main\n", "source_file"),
        K::C | K::Cpp => ("int x;\n", "translation_unit"),
        K::Json => ("{}", "document"),
        K::Toml => ("a = 1\n", "document"),
        K::Yaml => ("a: 1\n", "stream"),
        K::Html => ("<p>x</p>", "document"),
        K::Css => ("a { b: c }", "stylesheet"),
        K::Markdown => ("# t\n", "document"),
        K::MarkdownInline => ("*a*", "inline"),
        K::Bash => ("echo hi\n", "program"),
        K::None => ("", ""),
    }
}

#[test]
fn rust_parses_from_the_library() {
    if !cfg!(feature = "systems") {
        return;
    }
    let lib = unsafe { Library::new(library_path()) }.unwrap();
    let lang = language(&lib, "ferrum_grammar_rust").expect("ferrum_grammar_rust");
    let mut p = Parser::new();
    p.set_language(&lang).unwrap();
    let tree = p.parse("fn main() {}", None).unwrap();
    assert_eq!(tree.root_node().kind(), "source_file");
    assert!(!tree.root_node().has_error());
}

#[test]
fn a_library_exports_exactly_the_symbols_of_its_groups_kinds() {
    let groups = enabled_groups();
    if groups.is_empty() {
        return; // `cargo test --workspace`: no feature, an empty library, nothing to compare
    }
    let lib = unsafe { Library::new(library_path()) }.unwrap();
    for kind in all_kinds() {
        let sym = grammar_symbol(kind);
        if kind == GrammarKind::None {
            assert_eq!(sym, "");
            continue;
        }
        let here = kind.group().is_some_and(|g| groups.contains(&g));
        let lang = language(&lib, sym);
        if !here {
            assert!(lang.is_none(), "{sym} ({kind:?}) must not be in this library");
            continue;
        }
        let lang = lang.unwrap_or_else(|| panic!("{sym} ({kind:?}) is missing"));
        let abi = lang.abi_version();
        assert!(
            (tree_sitter::MIN_COMPATIBLE_LANGUAGE_VERSION..=tree_sitter::LANGUAGE_VERSION)
                .contains(&abi),
            "{sym}: ABI {abi}"
        );
        let (src, root) = sample(kind);
        let mut p = Parser::new();
        p.set_language(&lang).unwrap();
        let tree = p.parse(src, None).unwrap();
        assert_eq!(tree.root_node().kind(), root, "{sym} on {src:?}");
    }
}

/// The exact set of dynamic symbols the built library defines (Linux: `nm -D`): no
/// `ferrum_grammar_*` beyond the group's kinds, and nothing else at all.
#[cfg(target_os = "linux")]
#[test]
fn the_built_file_defines_exactly_the_groups_symbols() {
    let groups = enabled_groups();
    if groups.is_empty() {
        return;
    }
    let out = match std::process::Command::new("nm").args(["-D", "--defined-only"]).arg(library_path()).output() {
        Ok(o) if o.status.success() => o,
        _ => panic!("nm -D failed: install binutils to run this test"),
    };
    let mut got: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().last().map(str::to_string))
        .collect();
    got.sort();
    let mut want: Vec<String> = all_kinds()
        .into_iter()
        .filter(|k| k.group().is_some_and(|g| groups.contains(&g)))
        .map(|k| grammar_symbol(k).to_string())
        .collect();
    want.sort();
    assert_eq!(got, want);
}

/// The pack and ferrum-syntax name the same grammar crates at the same version requirement
/// (one Cargo.lock then holds one version of each, which scripts/check-feature-builds.sh checks):
/// a grammar newer in one than in the other would ship node names the compiled-in highlight
/// queries do not know, with an ABI that still passes.
#[test]
fn the_pack_and_ferrum_syntax_list_the_same_grammar_crates() {
    fn grammars(manifest: &str) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(manifest).unwrap();
        let mut in_deps = false;
        let mut v = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_deps = line == "[dependencies]";
            } else if in_deps && line.starts_with("tree-sitter-") && !line.starts_with("tree-sitter-language") {
                let (name, rest) = line.split_once('=').unwrap();
                let rest = rest.trim();
                let version = rest.split('"').nth(1).unwrap_or_else(|| panic!("no version in {line}"));
                v.push((name.trim().to_string(), version.to_string()));
            }
        }
        v.sort();
        v
    }
    let dir = env!("CARGO_MANIFEST_DIR");
    let pack = grammars(&format!("{dir}/Cargo.toml"));
    let syntax = grammars(&format!("{dir}/../ferrum-syntax/Cargo.toml"));
    assert!(pack.len() >= 14, "read {} grammar crates from the pack's manifest", pack.len());
    assert_eq!(pack, syntax, "the grammar crates of ferrum-grammar-pack and ferrum-syntax differ");
}
