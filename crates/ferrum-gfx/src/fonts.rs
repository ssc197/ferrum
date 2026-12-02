//! Fonts bundled into the binary: Inter (variable, weights 100–900 on
//! the `wght` axis) for the UI and JetBrains Mono (regular, italic, bold, bold italic) for
//! code, both under the SIL Open Font License 1.1 (`crates/ferrum-gfx/fonts/OFL-*.txt`);
//! and Symbols Nerd Font Mono, the last step of the symbol fallback
//! MIT, with icon sets under MIT, Apache-2.0,
//! CC-BY-4.0, OFL-1.1 and the Unlicense (`fonts/SymbolsNerdFont-NOTICE.txt` credits each).
//!
//! The data stays in the binary's read-only section: each face is handed to `fontdb` as a
//! `Source::Binary` over the `&'static [u8]` (no copy), so a page is only touched when a
//! glyph of that face is actually shaped or rasterised.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// Family name the UI font is configured by (`TextConfig::ui_family`, settings).
pub const UI_FAMILY: &str = "Inter";
/// Family name the bundled variable Inter file declares. [`alias`] maps [`UI_FAMILY`] to it
/// when no static "Inter" is installed.
pub const UI_FAMILY_VARIABLE: &str = "Inter Variable";
/// Family name of the bundled code font.
pub const MONO_FAMILY: &str = "JetBrains Mono";
/// Family name of the bundled symbols font.
pub const SYMBOLS_FAMILY: &str = "Symbols Nerd Font Mono";
/// File name of the bundled symbols font.
pub const SYMBOLS_FILE: &str = "SymbolsNerdFontMono-Regular.ttf";

/// `(file name, bytes)` of every bundled face.
#[cfg(feature = "bundled-symbols-font")]
pub const BUNDLED: [(&str, &[u8]); 6] = [
    ("InterVariable.ttf", include_bytes!("../fonts/InterVariable.ttf")),
    ("JetBrainsMono-Regular.ttf", include_bytes!("../fonts/JetBrainsMono-Regular.ttf")),
    ("JetBrainsMono-Italic.ttf", include_bytes!("../fonts/JetBrainsMono-Italic.ttf")),
    ("JetBrainsMono-Bold.ttf", include_bytes!("../fonts/JetBrainsMono-Bold.ttf")),
    ("JetBrainsMono-BoldItalic.ttf", include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf")),
    // Nerd Fonts v3.5.1, unmodified, from the official release archive
    //   https://github.com/ryanoasis/nerd-fonts/releases/download/v3.5.1/NerdFontsSymbolsOnly.tar.xz
    //   archive sha256 01172f37db8543edb102e5cb5c64101c9f4686630804d49b419aa07b23a69996
    //   file    sha256 fe471e538392f51910faab985fa8e192a39dd3426125edd15b71b3680df0e749 (2,610,012 B)
    (SYMBOLS_FILE, include_bytes!("../fonts/SymbolsNerdFontMono-Regular.ttf")),
];

/// `(file name, bytes)` of every bundled face (without the symbols font: it comes from
/// [`set_symbols_loader`] or [`crate::TextSystem::add_symbols_font`]).
#[cfg(not(feature = "bundled-symbols-font"))]
pub const BUNDLED: [(&str, &[u8]); 5] = [
    ("InterVariable.ttf", include_bytes!("../fonts/InterVariable.ttf")),
    ("JetBrainsMono-Regular.ttf", include_bytes!("../fonts/JetBrainsMono-Regular.ttf")),
    ("JetBrainsMono-Italic.ttf", include_bytes!("../fonts/JetBrainsMono-Italic.ttf")),
    ("JetBrainsMono-Bold.ttf", include_bytes!("../fonts/JetBrainsMono-Bold.ttf")),
    ("JetBrainsMono-BoldItalic.ttf", include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf")),
];

type SymbolsLoader = Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;
static SYMBOLS_LOADER: OnceLock<SymbolsLoader> = OnceLock::new();
/// Address of the data of the symbols face that came from the loader or `add_symbols_font`
/// (0 when there is none), so [`is_bundled`] can recognise it.
pub(crate) static COMPONENT_DATA: AtomicUsize = AtomicUsize::new(0);

/// Registers where the symbols font comes from when it is not bundled (feature
/// `bundled-symbols-font` off). The loader returns the font file or `None`; it runs once per
/// font-system load, on the `ferrum-fonts` thread (never the UI thread), only when the
/// feature is off. The first call wins; later calls are ignored.
pub fn set_symbols_loader(f: Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>) {
    let _ = SYMBOLS_LOADER.set(f);
}

/// The font file the loader gives, when the feature is off and a loader is set.
#[cfg(not(feature = "bundled-symbols-font"))]
pub(crate) fn load_symbols() -> Option<Vec<u8>> {
    SYMBOLS_LOADER.get().and_then(|f| f())
}

/// The family a bundled face answers to for `name` when `name` itself is not installed
/// ("Inter" → "Inter Variable").
pub fn alias(name: &str) -> Option<&'static str> {
    name.eq_ignore_ascii_case(UI_FAMILY).then_some(UI_FAMILY_VARIABLE)
}

/// Whether a face of the font database is one of the bundled ones (and not an installed
/// font, even one with the same bytes).
pub fn is_bundled(source: &fontdb::Source) -> bool {
    match source {
        fontdb::Source::Binary(data) => {
            let p = (**data).as_ref().as_ptr();
            BUNDLED.iter().any(|(_, b)| std::ptr::eq(p, b.as_ptr()))
                || (p as usize == COMPONENT_DATA.load(Ordering::Relaxed) && p as usize != 0)
        }
        _ => false,
    }
}

/// The bundled faces as `fontdb` sources (borrowing the static data, no copy).
pub fn sources() -> impl Iterator<Item = fontdb::Source> {
    BUNDLED
        .iter()
        .map(|(_, data)| fontdb::Source::Binary(Arc::new(*data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bundled_face_parses_with_its_family() {
        let mut db = fontdb::Database::new();
        for s in sources() {
            assert_eq!(db.load_font_source(s).len(), 1);
        }
        let fams: Vec<String> = db
            .faces()
            .flat_map(|f| f.families.iter().map(|(n, _)| n.clone()))
            .collect();
        assert!(fams.iter().any(|f| f == UI_FAMILY_VARIABLE), "{fams:?}");
        assert_eq!(alias("inter"), Some(UI_FAMILY_VARIABLE));
        assert_eq!(alias("JetBrains Mono"), None);
        assert_eq!(fams.iter().filter(|f| *f == MONO_FAMILY).count(), 4, "{fams:?}");
        assert_eq!(fams.iter().any(|f| f == SYMBOLS_FAMILY), cfg!(feature = "bundled-symbols-font"), "{fams:?}");
    }

    #[test]
    #[cfg(feature = "bundled-symbols-font")]
    fn the_symbols_font_is_the_pinned_release_file() {
        let (name, data) = BUNDLED.iter().find(|(n, _)| *n == SYMBOLS_FILE).expect("bundled");
        assert_eq!(*name, "SymbolsNerdFontMono-Regular.ttf");
        assert_eq!(data.len(), 2_610_012, "the size of the v3.5.1 release file");
    }

    #[test]
    fn bundled_sources_are_recognised() {
        let mut db = fontdb::Database::new();
        for s in sources() {
            db.load_font_source(s);
        }
        // The same bytes loaded from elsewhere (an installed copy) are not "bundled".
        db.load_font_data(BUNDLED[0].1.to_vec());
        let bundled: Vec<bool> = db.faces().map(|f| is_bundled(&f.source)).collect();
        let mut want = vec![true; BUNDLED.len()];
        want.push(false);
        assert_eq!(bundled, want);
    }
}
