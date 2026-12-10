//! Fonts bundled into the binary: Inter (variable, weights 100–900 on
//! the `wght` axis) for the UI and JetBrains Mono (regular, italic, bold, bold italic) for
//! code, both under the SIL Open Font License 1.1 (`crates/ferrum-gfx/fonts/OFL-*.txt`);
//! and Symbols Nerd Font Mono, the last step of the symbol fallback (

//! [`crate::TextSystem::font_for_pua`]): MIT, with icon sets under MIT, Apache-2.0,
//! CC-BY-4.0, OFL-1.1 and the Unlicense (`fonts/SymbolsNerdFont-NOTICE.txt` credits each).
//!
//! The data stays in the binary's read-only section: each face is handed to `fontdb` as a
//! `Source::Binary` over the `&'static [u8]` (no copy), so a page is only touched when a
//! glyph of that face is actually shaped or rasterised.

use std::sync::{Arc, Mutex, OnceLock};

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

/// The faces that are always bundled, then `$extra` (the symbols font, with its feature).
macro_rules! bundled_faces {
    ($($extra:tt)*) => {
        [
            ("InterVariable.ttf", include_bytes!("../fonts/InterVariable.ttf") as &[u8]),
            ("JetBrainsMono-Regular.ttf", include_bytes!("../fonts/JetBrainsMono-Regular.ttf")),
            ("JetBrainsMono-Italic.ttf", include_bytes!("../fonts/JetBrainsMono-Italic.ttf")),
            ("JetBrainsMono-Bold.ttf", include_bytes!("../fonts/JetBrainsMono-Bold.ttf")),
            ("JetBrainsMono-BoldItalic.ttf", include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf")),
            $($extra)*
        ]
    };
}

/// `(file name, bytes)` of every bundled face.
#[cfg(feature = "bundled-symbols-font")]
pub const BUNDLED: [(&str, &[u8]); 6] = bundled_faces!(
    // Nerd Fonts v3.5.1, unmodified, from the official release archive
    //   https://github.com/ryanoasis/nerd-fonts/releases/download/v3.5.1/NerdFontsSymbolsOnly.tar.xz
    //   archive sha256 01172f37db8543edb102e5cb5c64101c9f4686630804d49b419aa07b23a69996
    //   file    sha256 fe471e538392f51910faab985fa8e192a39dd3426125edd15b71b3680df0e749 (2,610,012 B)
    (SYMBOLS_FILE, include_bytes!("../fonts/SymbolsNerdFontMono-Regular.ttf"))
);

/// `(file name, bytes)` of every bundled face (without the symbols font: it comes from
/// [`set_symbols_loader`] or [`crate::TextSystem::add_symbols_font`]).
#[cfg(not(feature = "bundled-symbols-font"))]
pub const BUNDLED: [(&str, &[u8]); 5] = bundled_faces!();

type SymbolsLoader = Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>;
static SYMBOLS_LOADER: OnceLock<SymbolsLoader> = OnceLock::new();

/// Addresses of the symbols-font data loaded at run time (loader or `add_symbols_font`), so
/// [`is_bundled`] recognises the face in every text system. That data is leaked
/// (`Box::leak`, one font per load): a `&'static` buffer's address is never reused by
/// another allocation, so an address in this set can never name something else, even after
/// the database that held the face is dropped or the face is replaced.
static COMPONENT_DATA: Mutex<Vec<&'static [u8]>> = Mutex::new(Vec::new());

pub(crate) fn is_component_data(p: *const u8) -> bool {
    COMPONENT_DATA.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|d| std::ptr::eq(d.as_ptr(), p))
}

/// The face source over `data`, leaked and recorded. Bytes equal to a font already leaked
/// (length first, then content) reuse that slice, so loading the same font again costs no
/// memory: the leak is one entry per distinct accepted font.
#[cfg(not(feature = "bundled-symbols-font"))]
pub(crate) fn leak_component(data: Vec<u8>) -> fontdb::Source {
    let mut set = COMPONENT_DATA.lock().unwrap_or_else(|e| e.into_inner());
    let slice = match set.iter().find(|d| d.len() == data.len() && **d == data.as_slice()) {
        Some(d) => *d,
        None => {
            let leaked: &'static [u8] = Box::leak(data.into_boxed_slice());
            set.push(leaked);
            leaked
        }
    };
    fontdb::Source::Binary(Arc::new(slice))
}

#[cfg(all(test, not(feature = "bundled-symbols-font")))]
pub(crate) fn component_count() -> usize {
    COMPONENT_DATA.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Registers where the symbols font comes from when it is not bundled (feature
/// `bundled-symbols-font` off). The loader returns the font file or `None`. It is called
/// by each font-system load that allows it: the `ferrum-fonts` thread at startup, and
/// `TextSystem::new` (headless and offscreen use) on the caller's thread. The UI-thread
/// fallback of the window never calls it; the font can still arrive through
/// `TextSystem::add_symbols_font`. A panic in the loader is caught and counts as no font
/// only in unwind builds (dev, test and the server profile): the shipped editor builds with
/// `panic = "abort"`, where a loader panic ends the process. The first call
/// wins, later calls are ignored, and a loader set after the first font load has no effect
/// on systems already built. With the feature on it is stored and never called.
pub fn set_symbols_loader(f: Box<dyn Fn() -> Option<Vec<u8>> + Send + Sync>) {
    let _ = SYMBOLS_LOADER.set(f);
}

/// The font file the global loader gives (None: no loader, no font, or it panicked).
#[cfg(not(feature = "bundled-symbols-font"))]
pub(crate) fn load_symbols() -> Option<Vec<u8>> {
    call_loader(SYMBOLS_LOADER.get().map(|b| &**b))
}

/// Calls `loader`. In unwind builds a panic is one warning and no font; the shipped editor
/// builds with `panic = "abort"`, so there a panic ends the process and this catch does
/// nothing (as in `ferrum-components/src/fetch.rs`).
#[cfg(not(feature = "bundled-symbols-font"))]
pub(crate) fn call_loader(loader: Option<&(dyn Fn() -> Option<Vec<u8>> + Send + Sync)>) -> Option<Vec<u8>> {
    let f = loader?;
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(_) => {
            log::warn!("the symbols-font loader panicked; no symbols font");
            None
        }
    }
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
            BUNDLED.iter().any(|(_, b)| std::ptr::eq(p, b.as_ptr())) || is_component_data(p)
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
