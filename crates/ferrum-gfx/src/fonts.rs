//! Fonts bundled into the binary: Inter (variable, weights 100–900 on
//! the `wght` axis) for the UI and JetBrains Mono (regular, italic, bold, bold italic) for
//! code, both under the SIL Open Font License 1.1 (`crates/ferrum-gfx/fonts/OFL-*.txt`).
//!
//! The data stays in the binary's read-only section: each face is handed to `fontdb` as a
//! `Source::Binary` over the `&'static [u8]` (no copy), so a page is only touched when a
//! glyph of that face is actually shaped or rasterised.

use std::sync::Arc;

/// Family name the UI font is configured by (`TextConfig::ui_family`, settings).
pub const UI_FAMILY: &str = "Inter";
/// Family name the bundled variable Inter file declares. [`alias`] maps [`UI_FAMILY`] to it
/// when no static "Inter" is installed.
pub const UI_FAMILY_VARIABLE: &str = "Inter Variable";
/// Family name of the bundled code font.
pub const MONO_FAMILY: &str = "JetBrains Mono";

/// `(file name, bytes)` of every bundled face.
pub const BUNDLED: [(&str, &[u8]); 5] = [
    ("InterVariable.ttf", include_bytes!("../fonts/InterVariable.ttf")),
    ("JetBrainsMono-Regular.ttf", include_bytes!("../fonts/JetBrainsMono-Regular.ttf")),
    ("JetBrainsMono-Italic.ttf", include_bytes!("../fonts/JetBrainsMono-Italic.ttf")),
    ("JetBrainsMono-Bold.ttf", include_bytes!("../fonts/JetBrainsMono-Bold.ttf")),
    ("JetBrainsMono-BoldItalic.ttf", include_bytes!("../fonts/JetBrainsMono-BoldItalic.ttf")),
];

/// The family a bundled face answers to for `name` when `name` itself is not installed
/// ("Inter" → "Inter Variable").
pub fn alias(name: &str) -> Option<&'static str> {
    name.eq_ignore_ascii_case(UI_FAMILY).then_some(UI_FAMILY_VARIABLE)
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
    }
}
