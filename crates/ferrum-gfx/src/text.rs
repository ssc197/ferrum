//! Text system: font discovery, shaping (cosmic-text / harfrust), shaped-line cache,
//! monospace metrics and glyph rasterization (swash) for the renderer's atlas.
//!
//! Memory notes: fontdb only parses face *metadata* at startup (files are mmapped and
//! dropped); face data is mmapped lazily the first time a face is actually used.

use crate::geometry::Color;
use cosmic_text::{
    Attrs, AttrsList, CacheKey, CacheKeyFlags, Family, FeatureTag, FontFeatures, FontSystem,
    Hinting, ShapeLine, Shaping, Style, SwashCache, SwashImage, Weight, Wrap,
};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

/// Handle to a configured font (family + weight + style). Cheap to copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontId(pub(crate) u16);

impl FontId {
    /// The editor monospace font.
    pub const MONO: FontId = FontId(0);
    /// The UI sans-serif font.
    pub const UI: FontId = FontId(1);
    /// The UI font at weight 500 (registered by every text system).
    pub const UI_MEDIUM: FontId = FontId(2);
    /// The UI font at weight 600.
    pub const UI_SEMIBOLD: FontId = FontId(3);
}

/// Whether `ch` is in a Unicode Private Use Area (U+E000–F8FF, planes 15 and 16): the code
/// points icon fonts such as the Nerd Fonts use, which a text font rarely has.
pub fn is_pua(ch: char) -> bool {
    matches!(ch, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

/// The installed families to try for a symbol, in order: "Symbols Nerd Font Mono",
/// "Symbols Nerd Font", then any other family whose name contains "Nerd Font", by name.
fn nerd_font_order<'a>(installed: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut rest: Vec<&str> = installed.filter(|f| f.contains("Nerd Font")).collect();
    rest.sort_unstable();
    rest.dedup();
    let mut out = Vec::with_capacity(rest.len());
    for first in [crate::fonts::SYMBOLS_FAMILY, "Symbols Nerd Font"] {
        if let Some(i) = rest.iter().position(|f| *f == first) {
            out.push(rest.remove(i).to_string());
        }
    }
    out.extend(rest.into_iter().map(str::to_string));
    out
}

/// Description of a font to register.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    /// Family name (e.g. `"Hack"`). Comma-separated fallbacks are allowed
    /// (`"Cascadia Code, Hack, monospace"`); the first installed one wins.
    pub family: String,
    /// CSS weight, 400 = regular.
    pub weight: u16,
    pub italic: bool,
    /// Enable OpenType ligatures/contextual alternates (`liga`, `calt`).
    pub ligatures: bool,
}

impl FontSpec {
    pub fn new(family: impl Into<String>) -> Self {
        Self {
            family: family.into(),
            weight: 400,
            italic: false,
            ligatures: false,
        }
    }
}

/// Text system configuration.
#[derive(Clone, Debug)]
pub struct TextConfig {
    /// Editor font family list (comma-separated, first installed wins).
    pub mono_family: String,
    /// UI font family list.
    pub ui_family: String,
    /// Ligatures for the monospace font (off by default, like VS Code).
    pub mono_ligatures: bool,
    /// Use font hinting when rasterizing (crisper at low DPI).
    pub hinting: bool,
    /// Max cached shaped lines before unused entries are evicted.
    pub line_cache_capacity: usize,
}

impl Default for TextConfig {
    fn default() -> Self {
        Self {
            // The bundled fonts first (`crate::fonts`): the same look on every machine.
            mono_family: "JetBrains Mono, Cascadia Code, Cascadia Mono, Fira Code, Hack, DejaVu Sans Mono, Ubuntu Mono, Liberation Mono, Noto Sans Mono, monospace".into(),
            ui_family: "Inter, Segoe UI, Ubuntu, Cantarell, Noto Sans, sans-serif".into(),
            mono_ligatures: false,
            hinting: true,
            line_cache_capacity: 4096,
        }
    }
}

/// Per-run style for [`TextSystem::shape_line`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub color: Color,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            color: Color::WHITE,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
        }
    }
}

impl TextStyle {
    pub fn color(color: Color) -> Self {
        Self {
            color,
            ..Default::default()
        }
    }
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    pub fn italic(mut self) -> Self {
        self.italic = true;
        self
    }
    pub fn underline(mut self) -> Self {
        self.underline = true;
        self
    }
    fn hash_into<H: Hasher>(&self, h: &mut H) {
        for c in [self.color.r, self.color.g, self.color.b, self.color.a] {
            c.to_bits().hash(h);
        }
        (self.bold, self.italic, self.underline, self.strikethrough).hash(h);
    }
    /// Bitwise equality, consistent with `hash_into` (unlike `==` on floats).
    fn same_as(&self, o: &TextStyle) -> bool {
        let bits = |c: Color| [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()];
        bits(self.color) == bits(o.color)
            && (self.bold, self.italic, self.underline, self.strikethrough)
                == (o.bold, o.italic, o.underline, o.strikethrough)
    }
}

/// Font metrics for fast column math. All values are logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonoMetrics {
    /// Advance width of one cell (`'0'`).
    pub advance: f32,
    /// Natural line height (ascent + descent + line gap), rounded up.
    pub line_height: f32,
    /// Distance from the line top to the baseline is `ascent` (for a box of natural height).
    pub ascent: f32,
    pub descent: f32,
}

impl MonoMetrics {
    /// Baseline offset from the top of a line box of `line_height` (vertically centered).
    pub fn baseline_in(&self, line_height: f32) -> f32 {
        ((line_height - (self.ascent + self.descent)) * 0.5 + self.ascent).round()
    }
}

/// One positioned glyph (logical px, relative to the line origin on the baseline).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapedGlyph {
    pub font_id: fontdb::ID,
    pub glyph_id: u16,
    pub weight: Weight,
    pub flags: CacheKeyFlags,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub start: u32,
    pub end: u32,
    pub style: u16,
}

/// Underline / strikethrough segment.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Decoration {
    pub x: f32,
    pub w: f32,
    /// Offset from the baseline (positive = down).
    pub y: f32,
    pub thickness: f32,
    pub color: Color,
}

/// An immutable shaped single line. Cheap to draw repeatedly; share via `Arc`.
#[derive(Debug)]
pub struct ShapedLine {
    pub(crate) text: Box<str>,
    pub(crate) glyphs: Vec<ShapedGlyph>,
    pub(crate) styles: Vec<TextStyle>,
    pub(crate) decorations: Vec<Decoration>,
    pub(crate) font_size: f32,
    width: f32,
    ascent: f32,
    descent: f32,
}

impl ShapedLine {
    /// Advance width of the whole line.
    pub fn width(&self) -> f32 {
        self.width
    }
    pub fn ascent(&self) -> f32 {
        self.ascent
    }
    pub fn descent(&self) -> f32 {
        self.descent
    }
    pub fn font_size(&self) -> f32 {
        self.font_size
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn len(&self) -> usize {
        self.text.len()
    }
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
    /// Natural height (ascent + descent).
    pub fn height(&self) -> f32 {
        self.ascent + self.descent
    }
    /// Baseline offset from the top of a box of `line_height`, vertically centered.
    pub fn baseline_in(&self, line_height: f32) -> f32 {
        ((line_height - (self.ascent + self.descent)) * 0.5 + self.ascent).round()
    }

    /// X position (logical px, from line start) of the caret before byte `idx`.
    /// Indices past the end map to `width()`; indices inside a multi-char cluster
    /// (ligature) are interpolated. An index that is not on a char boundary is moved back to
    /// the previous boundary (never panics).
    pub fn x_for_index(&self, idx: usize) -> f32 {
        if idx >= self.text.len() {
            return self.width;
        }
        let idx = self.floor_boundary(idx) as u32;
        for g in &self.glyphs {
            if idx >= g.start && idx < g.end {
                if idx == g.start {
                    return g.x;
                }
                // Interpolate by character count inside the cluster.
                let Some(cluster) = self.text.get(g.start as usize..g.end as usize) else { return g.x };
                let total = cluster.chars().count().max(1) as f32;
                let before = self.text[g.start as usize..idx as usize].chars().count() as f32;
                return g.x + g.w * (before / total);
            }
        }
        // Not covered by a glyph (e.g. trailing zero-width chars): next glyph start or end.
        self.glyphs
            .iter()
            .filter(|g| g.start > idx)
            .map(|g| g.x)
            .fold(self.width, f32::min)
    }

    /// `x_for_index` of every byte offset `0..=len()` in one pass (a long line costs one walk
    /// over its glyphs, not one per offset). Offsets inside a char hold the x of its start.
    pub fn byte_xs(&self) -> Vec<f32> {
        let len = self.text.len();
        let mut xs = vec![f32::NAN; len + 1];
        for g in &self.glyphs {
            let Some(cluster) = self.text.get(g.start as usize..g.end as usize) else { continue };
            let total = cluster.chars().count().max(1) as f32;
            for (k, (off, _)) in cluster.char_indices().enumerate() {
                let i = g.start as usize + off;
                if xs[i].is_nan() {
                    xs[i] = if off == 0 { g.x } else { g.x + g.w * (k as f32 / total) };
                }
            }
        }
        xs[len] = self.width;
        let mut last = 0.0;
        for (i, x) in xs.iter_mut().enumerate().take(len) {
            if x.is_nan() {
                *x = if self.text.is_char_boundary(i) { self.x_for_index(i) } else { last };
            }
            last = *x;
        }
        xs
    }

    /// Largest char boundary `<= idx`, with `idx` clamped to the text length.
    fn floor_boundary(&self, idx: usize) -> usize {
        let mut i = idx.min(self.text.len());
        while !self.text.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    /// Byte index of the caret position closest to `x` (logical px from line start).
    /// Always returns a char boundary in `0..=len()`.
    pub fn index_for_x(&self, x: f32) -> usize {
        if x <= 0.0 || self.glyphs.is_empty() {
            return if x <= 0.0 { 0 } else { self.text.len() };
        }
        for g in &self.glyphs {
            if x < g.x + g.w {
                let Some(cluster) = self.text.get(g.start as usize..g.end as usize) else { return g.start as usize };
                let n = cluster.chars().count().max(1);
                let rel = ((x - g.x) / g.w.max(1e-3)).clamp(0.0, 1.0);
                let slot = (rel * n as f32).round() as usize;
                let off = cluster
                    .char_indices()
                    .nth(slot)
                    .map(|(o, _)| o)
                    .unwrap_or(cluster.len());
                return g.start as usize + off;
            }
        }
        self.text.len()
    }

    /// Style of the run covering byte `idx` (a non-boundary index is moved back to the
    /// previous char boundary; past the end gives the default style).
    pub fn style_at(&self, idx: usize) -> TextStyle {
        let idx = self.floor_boundary(idx);
        if idx >= self.text.len() {
            return TextStyle::default();
        }
        self.glyphs
            .iter()
            .find(|g| (idx as u32) >= g.start && (idx as u32) < g.end)
            .map(|g| self.styles[g.style as usize])
            .unwrap_or_default()
    }
}

/// Resolved face for the monospace fast path.
#[derive(Clone, Debug)]
struct FastFace {
    id: fontdb::ID,
    weight: Weight,
    flags: CacheKeyFlags,
    /// Glyph id for ASCII 0x20..0x7f (index = byte - 0x20). 0 = missing.
    ascii: [u16; 96],
}

struct FontEntry {
    spec: FontSpec,
    /// Resolved installed family name, or None to use the generic family.
    family: Option<String>,
    generic: GenericFamily,
    monospace: bool,
    /// Lazily-resolved fast faces: [regular, bold, italic, bold-italic].
    fast: [Option<Option<FastFace>>; 4],
    /// Metrics in units-per-em fractions: (ascent, descent, leading, underline_offset, stroke, advance_em).
    em_metrics: Option<EmMetrics>,
}

#[derive(Clone, Copy, Debug)]
struct EmMetrics {
    ascent: f32,
    descent: f32,
    leading: f32,
    underline_offset: f32,
    stroke: f32,
    strikeout_offset: f32,
    advance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GenericFamily {
    Monospace,
    SansSerif,
    Serif,
}

struct CacheEntry {
    line: Arc<ShapedLine>,
    frame: u64,
    /// Full key, compared on every hit so a 64-bit hash collision can never return the
    /// wrong line (text is compared via `line.text`).
    font: FontId,
    size_bits: u32,
    runs: Box<[(Range<usize>, TextStyle)]>,
}

impl CacheEntry {
    fn matches(
        &self,
        text: &str,
        font: FontId,
        size: f32,
        runs: &[(Range<usize>, TextStyle)],
    ) -> bool {
        self.font == font
            && self.size_bits == size.to_bits()
            && *self.line.text == *text
            && self.runs.len() == runs.len()
            && self
                .runs
                .iter()
                .zip(runs)
                .all(|((ra, sa), (rb, sb))| ra == rb && sa.same_as(sb))
    }
}

/// Shaping + font state. Get it from [`crate::Cx::text`].
pub struct TextSystem {
    fs: FontSystem,
    swash: SwashCache,
    config: TextConfig,
    fonts: Vec<FontEntry>,
    cache: HashMap<u64, CacheEntry>,
    frame: u64,
    stats: TextStats,
    /// [`TextSystem::font_for_pua`] answers by (character, preferred font).
    pua: HashMap<(char, FontId), Option<FontId>>,
    /// Whether symbols may come from fonts other than the preferred one (off with
    /// `FERRUM_NO_SYMBOL_FALLBACK`, a test switch).
    symbol_fallback: bool,
}

/// Counters for diagnostics.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextStats {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub fast_path: u64,
    pub cached_lines: usize,
}

impl TextSystem {
    /// Create with the system fonts and the bundled ones (metadata scan only; face data is
    /// loaded on demand).
    pub fn new(config: TextConfig) -> Self {
        let mut t = Self::with_font_system(load_font_system(), config);
        t.symbol_fallback = std::env::var_os("FERRUM_NO_SYMBOL_FALLBACK").is_none();
        t
    }

    pub(crate) fn with_font_system(mut fs: FontSystem, config: TextConfig) -> Self {
        let mut ts_fonts = Vec::new();
        let mono = resolve_family(&fs, &config.mono_family, true);
        let ui = resolve_family(&fs, &config.ui_family, false);
        {
            let db = fs.db_mut();
            if let Some(m) = &mono {
                db.set_monospace_family(m.clone());
            }
            if let Some(u) = &ui {
                db.set_sans_serif_family(u.clone());
            }
        }
        log::info!(
            "fonts: mono={:?} ui={:?} ({} faces known)",
            mono,
            ui,
            fs.db().len()
        );
        let mut mono_spec = FontSpec::new(config.mono_family.clone());
        mono_spec.ligatures = config.mono_ligatures;
        ts_fonts.push(FontEntry::new(
            mono_spec,
            mono,
            GenericFamily::Monospace,
            true,
        ));
        ts_fonts.push(FontEntry::new(
            FontSpec::new(config.ui_family.clone()),
            ui.clone(),
            GenericFamily::SansSerif,
            false,
        ));
        // FontId::UI_MEDIUM and FontId::UI_SEMIBOLD.
        for weight in [500, 600] {
            ts_fonts.push(FontEntry::new(
                FontSpec { weight, ..FontSpec::new(config.ui_family.clone()) },
                ui.clone(),
                GenericFamily::SansSerif,
                false,
            ));
        }
        let mut ts = Self {
            fs,
            swash: SwashCache::new(),
            config,
            fonts: ts_fonts,
            cache: HashMap::new(),
            frame: 0,
            stats: TextStats::default(),
            pua: HashMap::new(),
            symbol_fallback: true,
        };
        for i in 0..ts.fonts.len() {
            ts.fonts[i].monospace = ts.detect_monospace(FontId(i as u16));
        }
        ts
    }

    pub fn config(&self) -> &TextConfig {
        &self.config
    }

    /// The editor monospace font.
    pub fn mono(&self) -> FontId {
        FontId::MONO
    }
    /// The UI font.
    pub fn ui(&self) -> FontId {
        FontId::UI
    }

    /// Register a font; returns an id usable with `shape_line`. Registering the same
    /// spec twice returns the same id.
    pub fn font(&mut self, spec: &FontSpec) -> FontId {
        if let Some(i) = self.fonts.iter().position(|f| &f.spec == spec) {
            return FontId(i as u16);
        }
        let is_mono_guess = spec.family.to_ascii_lowercase().contains("mono");
        let family = resolve_family(&self.fs, &spec.family, is_mono_guess);
        let generic = generic_from_list(&spec.family).unwrap_or(GenericFamily::SansSerif);
        self.fonts
            .push(FontEntry::new(spec.clone(), family, generic, false));
        let id = FontId((self.fonts.len() - 1) as u16);
        let m = self.detect_monospace(id);
        self.fonts[id.0 as usize].monospace = m;
        id
    }

    /// Replace the font behind an id (e.g. the user changed `editor.fontFamily`).
    /// Clears the shaped-line cache.
    pub fn set_font(&mut self, id: FontId, spec: FontSpec) {
        let Some(entry) = self.fonts.get_mut(id.0 as usize) else {
            return;
        };
        let family = resolve_family(
            &self.fs,
            &spec.family,
            entry.generic == GenericFamily::Monospace,
        );
        let generic = generic_from_list(&spec.family).unwrap_or(entry.generic);
        *entry = FontEntry::new(spec, family, generic, false);
        let m = self.detect_monospace(id);
        self.fonts[id.0 as usize].monospace = m;
        self.cache.clear();
        self.pua.clear();
    }

    /// Where the symbols font comes from: `"bundled"` (inside the binary), `"component"`
    /// (the loader of [`crate::fonts::set_symbols_loader`] or [`TextSystem::add_symbols_font`])
    /// or `"none"` (icons fall back like any missing glyph).
    pub fn symbols_source(&self) -> &'static str {
        if cfg!(feature = "bundled-symbols-font") {
            return "bundled";
        }
        let has = self.fs.db().faces().any(|f| {
            crate::fonts::is_bundled(&f.source) && f.families.iter().any(|(n, _)| n == crate::fonts::SYMBOLS_FAMILY)
        });
        if has { "component" } else { "none" }
    }

    /// Adds the symbols font at run time (a downloaded or installed component) and clears
    /// the symbol cache. False, and nothing changes, when `data` does not parse as
    /// "Symbols Nerd Font Mono" or when the font is already bundled. Call it on the UI
    /// thread only with bytes already read (it parses, it does no file or network I/O).
    pub fn add_symbols_font(&mut self, data: Vec<u8>) -> bool {
        #[cfg(feature = "bundled-symbols-font")]
        {
            let _ = data;
            false
        }
        #[cfg(not(feature = "bundled-symbols-font"))]
        {
            if !add_symbols_to_db(self.fs.db_mut(), data) {
                return false;
            }
            self.pua.clear();
            self.cache.clear();
            true
        }
    }

    /// Whether the installed (or bundled) family `family` has a glyph for `ch` (its
    /// regular face; case-insensitive name).
    pub fn has_glyph(&mut self, family: &str, ch: char) -> bool {
        let Some(name) = family_installed(&self.fs, family) else {
            return false;
        };
        let q = fontdb::Query { families: &[Family::Name(&name)], ..Default::default() };
        self.fs.db().query(&q).is_some_and(|id| self.face_has_glyph(id, ch))
    }

    /// The font to draw the Private Use Area character `ch` with when the text asks for
    /// `preferred`: `preferred` itself when it has the glyph; then the
    /// installed "Symbols Nerd Font Mono" and "Symbols Nerd Font"; then any installed family
    /// whose name contains "Nerd Font"; then the bundled Symbols Nerd Font Mono. None when
    /// no font has it. Cached per (character, preferred), so the font database is searched
    /// once per symbol.
    pub fn font_for_pua(&mut self, ch: char, preferred: FontId) -> Option<FontId> {
        let preferred = if (preferred.0 as usize) < self.fonts.len() { preferred } else { FontId::MONO };
        if let Some(r) = self.pua.get(&(ch, preferred)) {
            return *r;
        }
        let r = self.find_font_for_pua(ch, preferred);
        self.pua.insert((ch, preferred), r);
        r
    }

    /// Turn the symbol fallback of [`TextSystem::font_for_pua`] on or off (tests; the app
    /// reads `FERRUM_NO_SYMBOL_FALLBACK`). Off, only the preferred font is used.
    pub fn set_symbol_fallback(&mut self, on: bool) {
        if self.symbol_fallback != on {
            self.symbol_fallback = on;
            self.pua.clear();
            self.cache.clear();
        }
    }

    fn find_font_for_pua(&mut self, ch: char, preferred: FontId) -> Option<FontId> {
        if let Some((id, _, _)) = self.query_face(preferred, false, false)
            && self.face_has_glyph(id, ch)
        {
            return Some(preferred);
        }
        if !self.symbol_fallback {
            return None;
        }
        // Installed faces (not the bundled ones) by family, regular faces first.
        let mut installed: Vec<(String, fontdb::ID, bool)> = self
            .fs
            .db()
            .faces()
            .filter(|f| !crate::fonts::is_bundled(&f.source))
            .flat_map(|f| {
                let regular = f.weight == Weight::NORMAL && f.style == Style::Normal;
                f.families.iter().map(move |(n, _)| (n.clone(), f.id, regular))
            })
            .filter(|(n, _, _)| n.contains("Nerd Font"))
            .collect();
        installed.sort_by_key(|(_, _, regular)| !*regular);
        for fam in nerd_font_order(installed.iter().map(|(n, _, _)| n.as_str())) {
            let ids: Vec<fontdb::ID> = installed.iter().filter(|(n, _, _)| *n == fam).map(|(_, id, _)| *id).collect();
            if ids.into_iter().any(|id| self.face_has_glyph(id, ch)) {
                return Some(self.font(&FontSpec::new(fam)));
            }
        }
        let bundled = self
            .fs
            .db()
            .faces()
            .find(|f| crate::fonts::is_bundled(&f.source) && f.families.iter().any(|(n, _)| n == crate::fonts::SYMBOLS_FAMILY))
            .map(|f| f.id)?;
        if self.face_has_glyph(bundled, ch) {
            return Some(self.font(&FontSpec::new(crate::fonts::SYMBOLS_FAMILY)));
        }
        None
    }

    fn face_has_glyph(&mut self, id: fontdb::ID, ch: char) -> bool {
        self.fs
            .get_font(id, Weight::NORMAL)
            .is_some_and(|f| f.as_swash().charmap().map(ch) != 0)
    }

    /// Name of the installed family actually used for `id` (None = generic fallback).
    pub fn resolved_family(&self, id: FontId) -> Option<&str> {
        self.fonts
            .get(id.0 as usize)
            .and_then(|f| f.family.as_deref())
    }

    /// Whether `family` is installed.
    pub fn has_family(&self, family: &str) -> bool {
        family_installed(&self.fs, family).is_some()
    }

    pub fn stats(&self) -> TextStats {
        TextStats {
            cached_lines: self.cache.len(),
            ..self.stats
        }
    }

    /// Metrics for column math.
    pub fn monospace_metrics(&mut self, font: FontId, size: f32) -> MonoMetrics {
        let m = self.em_metrics(font);
        let ascent = m.ascent * size;
        let descent = m.descent * size;
        MonoMetrics {
            advance: m.advance * size,
            line_height: (ascent + descent + m.leading * size).ceil(),
            ascent,
            descent,
        }
    }

    /// Shape `text` with a single style.
    pub fn shape(&mut self, text: &str, font: FontId, size: f32, color: Color) -> Arc<ShapedLine> {
        let len = text.len();
        self.shape_line(text, font, size, &[(0..len, TextStyle::color(color))])
    }

    /// Shape a single line (newlines are not interpreted; expand tabs before calling).
    /// Bytes not covered by `runs` get `TextStyle::default()`. Ranges must lie on char
    /// boundaries; invalid ranges are clamped/ignored. Results are cached by content.
    pub fn shape_line(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        runs: &[(Range<usize>, TextStyle)],
    ) -> Arc<ShapedLine> {
        let font = if (font.0 as usize) < self.fonts.len() {
            font
        } else {
            FontId::MONO
        };
        let key = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            text.hash(&mut h);
            font.0.hash(&mut h);
            size.to_bits().hash(&mut h);
            for (r, s) in runs {
                r.start.hash(&mut h);
                r.end.hash(&mut h);
                s.hash_into(&mut h);
            }
            h.finish()
        };
        if let Some(e) = self.cache.get_mut(&key)
            && e.matches(text, font, size, runs)
        {
            e.frame = self.frame;
            self.stats.cache_hits += 1;
            return e.line.clone();
        }
        self.stats.cache_misses += 1;
        let line = Arc::new(self.shape_uncached(text, font, size, runs));
        self.cache.insert(
            key,
            CacheEntry {
                line: line.clone(),
                frame: self.frame,
                font,
                size_bits: size.to_bits(),
                runs: runs.into(),
            },
        );
        line
    }

    /// Called by the runner after each frame; evicts lines unused for a while.
    pub fn end_frame(&mut self) {
        self.frame += 1;
        let cap = self.config.line_cache_capacity;
        if self.cache.len() > cap {
            // Keep lines used in the last 2 frames; drop the rest oldest-first until under cap/2.
            let frame = self.frame;
            let mut ages: Vec<u64> = self.cache.values().map(|e| e.frame).collect();
            ages.sort_unstable();
            let cutoff_idx = self.cache.len().saturating_sub(cap / 2);
            let cutoff = ages
                .get(cutoff_idx)
                .copied()
                .unwrap_or(0)
                .min(frame.saturating_sub(2));
            self.cache.retain(|_, e| e.frame >= cutoff);
        }
    }

    /// Drop all cached shaped lines.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    pub(crate) fn rasterize(&mut self, key: CacheKey) -> Option<SwashImage> {
        self.swash.get_image_uncached(&mut self.fs, key)
    }

    pub(crate) fn hinting_flags(&self) -> CacheKeyFlags {
        if self.config.hinting {
            CacheKeyFlags::empty()
        } else {
            CacheKeyFlags::DISABLE_HINTING
        }
    }

    // ----- internals -----

    fn family_for(&self, font: FontId) -> Family<'_> {
        let e = &self.fonts[font.0 as usize];
        match (&e.family, e.generic) {
            (Some(name), _) => Family::Name(name.as_str()),
            (None, GenericFamily::Monospace) => Family::Monospace,
            (None, GenericFamily::SansSerif) => Family::SansSerif,
            (None, GenericFamily::Serif) => Family::Serif,
        }
    }

    fn query_face(
        &self,
        font: FontId,
        bold: bool,
        italic: bool,
    ) -> Option<(fontdb::ID, Weight, CacheKeyFlags)> {
        let e = &self.fonts[font.0 as usize];
        let weight = if bold {
            Weight(e.spec.weight.max(700))
        } else {
            Weight(e.spec.weight)
        };
        let italic = italic || e.spec.italic;
        let fam = self.family_for(font);
        let q = fontdb::Query {
            families: &[fam],
            weight,
            stretch: fontdb::Stretch::Normal,
            style: if italic { Style::Italic } else { Style::Normal },
        };
        let id = self.fs.db().query(&q)?;
        let face = self.fs.db().face(id)?;
        let mut flags = self.hinting_flags();
        if italic && face.style == Style::Normal {
            flags |= CacheKeyFlags::FAKE_ITALIC;
        }
        Some((id, weight, flags))
    }

    fn em_metrics(&mut self, font: FontId) -> EmMetrics {
        let font = if (font.0 as usize) < self.fonts.len() {
            font
        } else {
            FontId::MONO
        };
        if let Some(m) = self.fonts[font.0 as usize].em_metrics {
            return m;
        }
        let fallback = EmMetrics {
            ascent: 0.93,
            descent: 0.24,
            leading: 0.0,
            underline_offset: -0.1,
            stroke: 0.06,
            strikeout_offset: 0.3,
            advance: 0.6,
        };
        let m = (|| {
            let (id, weight, _) = self.query_face(font, false, false)?;
            let f = self.fs.get_font(id, weight)?;
            let sw = f.as_swash();
            let m = sw.metrics(&[]);
            let upm = m.units_per_em.max(1) as f32;
            let gid = sw.charmap().map('0');
            let adv = sw.glyph_metrics(&[]).advance_width(gid);
            Some(EmMetrics {
                ascent: m.ascent / upm,
                descent: m.descent.abs() / upm,
                leading: m.leading / upm,
                underline_offset: m.underline_offset / upm,
                stroke: (m.stroke_size / upm).max(0.04),
                strikeout_offset: if m.strikeout_offset != 0.0 {
                    m.strikeout_offset / upm
                } else {
                    m.x_height / upm * 0.5
                },
                advance: if adv > 0.0 { adv / upm } else { 0.6 },
            })
        })()
        .unwrap_or(fallback);
        self.fonts[font.0 as usize].em_metrics = Some(m);
        m
    }

    fn detect_monospace(&mut self, font: FontId) -> bool {
        let Some((id, weight, _)) = self.query_face(font, false, false) else {
            return false;
        };
        let Some(f) = self.fs.get_font(id, weight) else {
            return false;
        };
        let sw = f.as_swash();
        let gm = sw.glyph_metrics(&[]);
        let cm = sw.charmap();
        let a = gm.advance_width(cm.map('i'));
        let b = gm.advance_width(cm.map('W'));
        let c = gm.advance_width(cm.map('0'));
        a > 0.0 && (a - b).abs() < 0.01 && (a - c).abs() < 0.01
    }

    fn fast_face(&mut self, font: FontId, bold: bool, italic: bool) -> Option<FastFace> {
        let slot = (bold as usize) | ((italic as usize) << 1);
        if let Some(f) = &self.fonts[font.0 as usize].fast[slot] {
            return f.clone();
        }
        let resolved = (|| {
            let (id, weight, flags) = self.query_face(font, bold, italic)?;
            let f = self.fs.get_font(id, weight)?;
            let sw = f.as_swash();
            let cm = sw.charmap();
            let mut ascii = [0u16; 96];
            for (i, g) in ascii.iter_mut().enumerate() {
                *g = cm.map((0x20 + i) as u32);
            }
            // Space may legitimately be glyph 0 in odd fonts; require printable glyphs.
            if ascii[1..95].contains(&0) {
                return None;
            }
            Some(FastFace {
                id,
                weight,
                flags,
                ascii,
            })
        })();
        self.fonts[font.0 as usize].fast[slot] = Some(resolved.clone());
        resolved
    }

    fn shape_uncached(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        runs: &[(Range<usize>, TextStyle)],
    ) -> ShapedLine {
        let em = self.em_metrics(font);
        // Styles table: index 0 = default.
        let mut styles = vec![TextStyle::default()];
        let mut valid_runs: Vec<(Range<usize>, u16)> = Vec::with_capacity(runs.len());
        for (r, s) in runs {
            let start = r.start.min(text.len());
            let end = r.end.min(text.len());
            if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                continue;
            }
            let idx = match styles.iter().position(|x| x == s) {
                Some(i) => i,
                None => {
                    styles.push(*s);
                    styles.len() - 1
                }
            };
            valid_runs.push((start..end, idx as u16));
        }
        let entry_mono = self.fonts[font.0 as usize].monospace;
        let ligatures = self.fonts[font.0 as usize].spec.ligatures;

        let mut glyphs = Vec::new();
        let mut width = 0.0;
        let mut fast_ok = false;
        if entry_mono && !ligatures && text.is_ascii() {
            fast_ok = self.shape_fast(
                text,
                font,
                size,
                em,
                &styles,
                &valid_runs,
                &mut glyphs,
                &mut width,
            );
            if fast_ok {
                self.stats.fast_path += 1;
            }
        }
        if !fast_ok {
            glyphs.clear();
            width = self.shape_full(text, font, size, &styles, &valid_runs, &mut glyphs);
        }

        // Decorations (merge contiguous glyphs with the same decorated style).
        let mut decorations = Vec::new();
        let ul_y = (-em.underline_offset * size).max(1.0);
        let st_y = -em.strikeout_offset * size;
        let thick = (em.stroke * size).max(1.0);
        for (deco_kind, y) in [(0u8, ul_y), (1u8, st_y)] {
            let mut cur: Option<(f32, f32, u16)> = None;
            for g in &glyphs {
                let s = &styles[g.style as usize];
                let on = if deco_kind == 0 {
                    s.underline
                } else {
                    s.strikethrough
                };
                match (&mut cur, on) {
                    (Some((_, x1, st)), true) if *st == g.style && (g.x - *x1).abs() < 0.5 => {
                        *x1 = g.x + g.w
                    }
                    (_, true) => {
                        if let Some((x0, x1, st)) = cur.take() {
                            decorations.push(Decoration {
                                x: x0,
                                w: x1 - x0,
                                y,
                                thickness: thick,
                                color: styles[st as usize].color,
                            });
                        }
                        cur = Some((g.x, g.x + g.w, g.style));
                    }
                    (_, false) => {
                        if let Some((x0, x1, st)) = cur.take() {
                            decorations.push(Decoration {
                                x: x0,
                                w: x1 - x0,
                                y,
                                thickness: thick,
                                color: styles[st as usize].color,
                            });
                        }
                    }
                }
            }
            if let Some((x0, x1, st)) = cur.take() {
                decorations.push(Decoration {
                    x: x0,
                    w: x1 - x0,
                    y,
                    thickness: thick,
                    color: styles[st as usize].color,
                });
            }
        }

        ShapedLine {
            text: text.into(),
            glyphs,
            styles,
            decorations,
            font_size: size,
            width,
            ascent: em.ascent * size,
            descent: em.descent * size,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_fast(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        em: EmMetrics,
        styles: &[TextStyle],
        runs: &[(Range<usize>, u16)],
        out: &mut Vec<ShapedGlyph>,
        width: &mut f32,
    ) -> bool {
        let adv = em.advance * size;
        let mut faces: [Option<FastFace>; 4] = [None, None, None, None];
        let mut run_i = 0;
        out.reserve(text.len());
        for (i, b) in text.bytes().enumerate() {
            while run_i < runs.len() && runs[run_i].0.end <= i {
                run_i += 1;
            }
            let style = if run_i < runs.len() && runs[run_i].0.start <= i {
                runs[run_i].1
            } else {
                0
            };
            let s = &styles[style as usize];
            let slot = (s.bold as usize) | ((s.italic as usize) << 1);
            if faces[slot].is_none() {
                match self.fast_face(font, s.bold, s.italic) {
                    Some(f) => faces[slot] = Some(f),
                    None => return false,
                }
            }
            let Some(face) = faces[slot].as_ref() else {
                return false;
            };
            let gid = if (0x20..0x7f).contains(&b) {
                face.ascii[(b - 0x20) as usize]
            } else {
                face.ascii[0]
            };
            out.push(ShapedGlyph {
                font_id: face.id,
                glyph_id: gid,
                weight: face.weight,
                flags: face.flags,
                x: i as f32 * adv,
                y: 0.0,
                w: adv,
                start: i as u32,
                end: i as u32 + 1,
                style,
            });
        }
        *width = text.len() as f32 * adv;
        true
    }

    fn shape_full(
        &mut self,
        text: &str,
        font: FontId,
        size: f32,
        styles: &[TextStyle],
        runs: &[(Range<usize>, u16)],
        out: &mut Vec<ShapedGlyph>,
    ) -> f32 {
        let e = &self.fonts[font.0 as usize];
        let base_weight = Weight(e.spec.weight);
        let base_italic = e.spec.italic;
        let ligatures = e.spec.ligatures;
        let flags = self.hinting_flags();
        // Private Use Area characters the font lacks come from the symbol fallback chain
        // (font_for_pua), not from whichever face the shaper's own fallback meets first.
        let mut symbols: Vec<(Range<usize>, u16, String)> = Vec::new();
        if text.chars().any(is_pua) {
            for (i, ch) in text.char_indices().filter(|(_, c)| is_pua(*c)) {
                let Some(f) = self.font_for_pua(ch, font).filter(|f| *f != font) else { continue };
                let Some(name) = self.fonts[f.0 as usize].family.clone() else { continue };
                let si = runs.iter().rev().find(|(r, _)| r.contains(&i)).map_or(0, |(_, s)| *s);
                symbols.push((i..i + ch.len_utf8(), si, name));
            }
        }
        let mut features = FontFeatures::new();
        if !ligatures {
            features
                .disable(FeatureTag::STANDARD_LIGATURES)
                .disable(FeatureTag::CONTEXTUAL_ALTERNATES)
                .disable(FeatureTag::DISCRETIONARY_LIGATURES);
        }
        let family = self.family_for(font);
        let base = Attrs::new()
            .family(family)
            .weight(base_weight)
            .style(if base_italic {
                Style::Italic
            } else {
                Style::Normal
            })
            .cache_key_flags(flags)
            .font_features(features.clone())
            .metadata(0);
        let mut attrs = AttrsList::new(&base);
        let styled = |si: u16| {
            let s = &styles[si as usize];
            base.clone()
                .weight(if s.bold {
                    Weight(base_weight.0.max(700))
                } else {
                    base_weight
                })
                .style(if s.italic || base_italic {
                    Style::Italic
                } else {
                    Style::Normal
                })
                .metadata(si as usize)
        };
        for (r, si) in runs {
            attrs.add_span(r.clone(), &styled(*si));
        }
        for (r, si, name) in &symbols {
            attrs.add_span(r.clone(), &styled(*si).family(Family::Name(name)));
        }
        let shape = ShapeLine::new(&mut self.fs, text, &attrs, Shaping::Advanced, 4);
        let lines = shape.layout(size, None, Wrap::None, None, None, Hinting::Disabled);
        let mut width = 0.0;
        if let Some(line) = lines.first() {
            width = line.w;
            out.reserve(line.glyphs.len());
            for g in &line.glyphs {
                out.push(ShapedGlyph {
                    font_id: g.font_id,
                    glyph_id: g.glyph_id,
                    weight: g.font_weight,
                    flags: g.cache_key_flags,
                    x: g.x + g.font_size * g.x_offset,
                    y: g.y - g.font_size * g.y_offset,
                    w: g.w,
                    start: g.start as u32,
                    end: g.end as u32,
                    style: (g.metadata as u16).min(styles.len() as u16 - 1),
                });
            }
        }
        width
    }
}

impl FontEntry {
    fn new(
        spec: FontSpec,
        family: Option<String>,
        generic: GenericFamily,
        monospace: bool,
    ) -> Self {
        Self {
            spec,
            family,
            generic,
            monospace,
            fast: [None, None, None, None],
            em_metrics: None,
        }
    }
}

fn generic_from_list(list: &str) -> Option<GenericFamily> {
    list.split(',')
        .map(|s| s.trim().trim_matches(['"', '\'']).to_ascii_lowercase())
        .find_map(|s| match s.as_str() {
            "monospace" => Some(GenericFamily::Monospace),
            "sans-serif" | "sans" => Some(GenericFamily::SansSerif),
            "serif" => Some(GenericFamily::Serif),
            _ => None,
        })
}

fn family_installed(fs: &FontSystem, name: &str) -> Option<String> {
    let find = |name: &str| {
        fs.db()
            .faces()
            .flat_map(|f| f.families.iter())
            .find(|(fam, _)| fam.eq_ignore_ascii_case(name))
            .map(|(fam, _)| fam.clone())
    };
    find(name).or_else(|| crate::fonts::alias(name).and_then(find))
}

/// First installed family from a comma-separated list; else any monospaced face (for mono).
fn resolve_family(fs: &FontSystem, list: &str, want_mono: bool) -> Option<String> {
    for name in list.split(',').map(|s| s.trim().trim_matches(['"', '\''])) {
        if name.is_empty()
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "monospace" | "sans-serif" | "serif" | "sans"
            )
        {
            continue;
        }
        if let Some(f) = family_installed(fs, name) {
            return Some(f);
        }
    }
    if want_mono {
        let mut faces: Vec<_> = fs
            .db()
            .faces()
            .filter(|f| f.monospaced && !f.post_script_name.contains("Emoji") && !f.families.iter().any(|(n, _)| n.starts_with("Symbols Nerd Font")))
            .collect();
        faces.sort_by_key(|f| f.id);
        return faces
            .first()
            .and_then(|f| f.families.first())
            .map(|(n, _)| n.clone());
    }
    None
}

/// Whether `data` is a single-font sfnt file whose table directory lies inside it and whose
/// every table ends inside it (a truncated download is refused here: the parser alone
/// accepts a file cut after the tables it reads).
#[cfg(not(feature = "bundled-symbols-font"))]
fn sfnt_tables_fit(data: &[u8]) -> bool {
    let be32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    if !matches!(be32(0), Some(0x0001_0000 | 0x4F54_544F | 0x7472_7565)) {
        return false;
    }
    let Some(n) = data.get(4..6).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else {
        return false;
    };
    n > 0
        && 12 + 16 * n <= data.len()
        && (0..n).all(|i| {
            let r = 12 + 16 * i;
            matches!((be32(r + 8), be32(r + 12)), (Some(o), Some(l)) if o.checked_add(l).is_some_and(|e| e <= data.len()))
        })
}

/// Loads `data` as the symbols face. Kept only when it parses as faces of
/// "Symbols Nerd Font Mono" only; a refused font changes nothing. An earlier run-time
/// symbols face of this database is replaced. The bytes are leaked (see
/// `fonts::COMPONENT_DATA`), once per accepted font.
#[cfg(not(feature = "bundled-symbols-font"))]
fn add_symbols_to_db(db: &mut fontdb::Database, data: Vec<u8>) -> bool {
    if !sfnt_tables_fit(&data) {
        return false;
    }
    let data = Arc::new(data);
    let mut scratch = fontdb::Database::new();
    let ids = scratch.load_font_source(fontdb::Source::Binary(data.clone()));
    let ok = !ids.is_empty()
        && scratch.faces().all(|f| f.families.iter().any(|(n, _)| n == crate::fonts::SYMBOLS_FAMILY));
    drop(scratch);
    let Some(data) = ok.then(|| Arc::try_unwrap(data).ok()).flatten() else {
        return false;
    };
    let old: Vec<fontdb::ID> = db
        .faces()
        .filter(|f| matches!(&f.source, fontdb::Source::Binary(d) if crate::fonts::is_component_data((**d).as_ref().as_ptr())))
        .map(|f| f.id)
        .collect();
    for id in old {
        db.remove_face(id);
    }
    !db.load_font_source(crate::fonts::leak_component(data)).is_empty()
}

/// Build the font database: the system fonts plus the bundled ones (`crate::fonts`). Only
/// metadata is parsed; system font data is mmapped on first use, bundled data is already
/// in the binary.
pub(crate) fn load_font_system() -> FontSystem {
    load_font_system_with(true)
}

/// [`load_font_system`], with or without the symbols-font loader (the window's UI-thread
/// fallback passes false: the loader must never run there).
#[cfg_attr(feature = "bundled-symbols-font", allow(unused_variables))]
pub(crate) fn load_font_system_with(loader: bool) -> FontSystem {
    let t = std::time::Instant::now();
    #[allow(unused_mut)]
    let mut fs = FontSystem::new_with_fonts(crate::fonts::sources());
    // Without the bundled symbols font the loader (set by the app; it reads the installed
    // component) supplies it. This runs on the `ferrum-fonts` thread, never the UI thread.
    #[cfg(not(feature = "bundled-symbols-font"))]
    if loader
        && let Some(data) = crate::fonts::load_symbols()
        && !add_symbols_to_db(fs.db_mut(), data)
    {
        log::warn!("the symbols font from the loader is not Symbols Nerd Font Mono; ignored");
    }
    log::debug!("font db: {} faces in {:?}", fs.db().len(), t.elapsed());
    fs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::OnceLock;

    fn ts() -> std::sync::MutexGuard<'static, TextSystem> {
        static TS: OnceLock<Mutex<TextSystem>> = OnceLock::new();
        TS.get_or_init(|| Mutex::new(TextSystem::new(TextConfig::default())))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn non_boundary_indices_clamp_instead_of_panicking() {
        let mut t = ts();
        for text in ["h\u{e9}llo", "a\u{4e16}\u{754c}b", "x\u{1F600}y", "e\u{301}x"] {
            let line = t.shape_line(text, FontId::MONO, 14.0, &[]);
            for i in 0..text.len() + 4 {
                let x = line.x_for_index(i);
                assert!(x >= 0.0 && x <= line.width() + 0.01, "{text:?} {i}: {x}");
                let floor = (0..=i.min(text.len())).rev().find(|&j| text.is_char_boundary(j)).unwrap();
                if i < text.len() && !text.is_char_boundary(i) {
                    assert_eq!(x, line.x_for_index(floor), "{text:?} {i} maps to the previous boundary");
                }
                let _ = line.style_at(i);
            }
            for k in 0..40 {
                let idx = line.index_for_x(k as f32 * 3.0 - 5.0);
                assert!(idx <= text.len() && text.is_char_boundary(idx));
            }
            assert_eq!(line.x_for_index(usize::MAX), line.width());
        }
    }

    #[test]
    fn byte_xs_agrees_with_x_for_index() {
        let mut t = ts();
        for (text, font) in [("hello brave world", FontId::UI), ("h\u{e9}llo a\u{4e16}\u{754c}b", FontId::UI), ("x\u{1F600}y e\u{301}x", FontId::MONO), ("", FontId::UI)] {
            let line = t.shape_line(text, font, 13.0, &[]);
            let xs = line.byte_xs();
            assert_eq!(xs.len(), text.len() + 1);
            for i in (0..=text.len()).filter(|&i| text.is_char_boundary(i)) {
                assert!((xs[i] - line.x_for_index(i)).abs() < 0.01, "{text:?} {i}: {} vs {}", xs[i], line.x_for_index(i));
            }
        }
    }

    #[test]
    fn mono_metrics_and_fast_path() {
        let mut t = ts();
        let m = t.monospace_metrics(FontId::MONO, 14.0);
        assert!(m.advance > 5.0 && m.advance < 12.0, "advance {}", m.advance);
        assert!(m.line_height >= 14.0);
        let line = t.shape_line("fn main() {}", FontId::MONO, 14.0, &[]);
        assert_eq!(line.len(), 12);
        assert!((line.width() - 12.0 * m.advance).abs() < 0.01);
        assert!((line.x_for_index(3) - 3.0 * m.advance).abs() < 0.01);
        assert_eq!(line.x_for_index(100), line.width());
        assert_eq!(line.index_for_x(-5.0), 0);
        assert_eq!(line.index_for_x(3.4 * m.advance), 3);
        assert_eq!(line.index_for_x(3.6 * m.advance), 4);
        assert_eq!(line.index_for_x(1000.0), 12);
    }

    #[test]
    fn cache_hits() {
        let mut t = ts();
        let a = t.shape_line("cached line", FontId::MONO, 13.0, &[]);
        let b = t.shape_line("cached line", FontId::MONO, 13.0, &[]);
        assert!(Arc::ptr_eq(&a, &b));
        let c = t.shape_line("cached line", FontId::MONO, 14.0, &[]);
        assert!(!Arc::ptr_eq(&a, &c));
    }

    #[test]
    fn cache_distinguishes_runs() {
        let mut t = ts();
        let red = [(0..4, TextStyle::color(Color::rgb(0xff0000)))];
        let blue = [(0..4, TextStyle::color(Color::rgb(0x0000ff)))];
        let a = t.shape_line("runs", FontId::MONO, 13.0, &red);
        let b = t.shape_line("runs", FontId::MONO, 13.0, &blue);
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(b.style_at(0).color, Color::rgb(0x0000ff));
        // Same key again: a hit.
        let c = t.shape_line("runs", FontId::MONO, 13.0, &blue);
        assert!(Arc::ptr_eq(&b, &c));
        // Simulated hash collision: an entry whose runs differ must not be returned.
        let key = t.cache.keys().next().copied().expect("cached");
        let e = t.cache.get(&key).expect("entry");
        let other = [(0..1, TextStyle::default())];
        assert!(!e.matches(e.line.text(), e.font, f32::from_bits(e.size_bits), &other));
    }

    #[test]
    fn unicode_and_runs() {
        let mut t = ts();
        let text = "héllo 世界 🙂 x";
        let runs = [
            (0..6, TextStyle::color(Color::rgb(0xff0000)).bold()),
            (6..text.len(), TextStyle::default().underline()),
        ];
        let line = t.shape_line(text, FontId::MONO, 14.0, &runs);
        assert!(line.width() > 0.0);
        // Monotonic caret positions on char boundaries.
        let mut last = -1.0;
        for (i, _) in text.char_indices() {
            let x = line.x_for_index(i);
            assert!(x >= last, "x not monotonic at {i}: {x} < {last}");
            last = x;
            let back = line.index_for_x(x + 0.01);
            assert!(text.is_char_boundary(back));
        }
        assert_eq!(line.style_at(0).color, Color::rgb(0xff0000));
        assert!(line.style_at(7).underline);
        assert!(!line.decorations.is_empty());
        // Invalid ranges must not panic.
        let _ = t.shape_line(
            text,
            FontId::MONO,
            14.0,
            &[(2..3, TextStyle::default()), (50..60, TextStyle::default())],
        );
        let _ = t.shape_line("", FontId::UI, 14.0, &[]);
    }

    /// A text system that knows only the bundled faces (a machine with no fonts installed).
    fn bundled_only() -> TextSystem {
        let mut db = fontdb::Database::new();
        for s in crate::fonts::sources() {
            db.load_font_source(s);
        }
        TextSystem::with_font_system(FontSystem::new_with_locale_and_db("en-US".into(), db), TextConfig::default())
    }

    #[test]
    fn bundled_fonts_resolve_with_no_system_fonts() {
        let t = bundled_only();
        assert_eq!(t.resolved_family(FontId::MONO), Some("JetBrains Mono"));
        assert_eq!(t.resolved_family(FontId::UI), Some(crate::fonts::UI_FAMILY_VARIABLE));
        assert!(t.has_family("JetBrains Mono") && t.has_family("Inter"));
    }

    #[test]
    fn default_families_prefer_the_bundled_fonts() {
        let c = TextConfig::default();
        assert!(c.ui_family.starts_with("Inter,"), "{}", c.ui_family);
        assert!(c.mono_family.starts_with("JetBrains Mono,"), "{}", c.mono_family);
        // The system default text system resolves them too (bundled fonts are always loaded).
        let t = ts();
        assert_eq!(t.resolved_family(FontId::MONO), Some("JetBrains Mono"));
        assert!(t.resolved_family(FontId::UI).is_some_and(|f| f.starts_with("Inter")), "{:?}", t.resolved_family(FontId::UI));
    }

    #[test]
    fn inter_semibold_shapes_wider_than_regular() {
        let mut t = bundled_only();
        let regular = t.font(&FontSpec { weight: 400, ..FontSpec::new("Inter") });
        let semibold = t.font(&FontSpec { weight: 600, ..FontSpec::new("Inter") });
        assert_ne!(regular, semibold);
        let text = "Explorer Settings Welcome";
        // The fixed ids of the configured UI family at 500 and 600.
        let ui = t.shape_line(text, FontId::UI, 13.0, &[]).width();
        let medium = t.shape_line(text, FontId::UI_MEDIUM, 13.0, &[]).width();
        let ui_semibold = t.shape_line(text, FontId::UI_SEMIBOLD, 13.0, &[]).width();
        assert!(ui < medium && medium < ui_semibold, "{ui} {medium} {ui_semibold}");
        assert_eq!(t.resolved_family(semibold), Some(crate::fonts::UI_FAMILY_VARIABLE));
        let a = t.shape_line(text, regular, 13.0, &[]).width();
        let b = t.shape_line(text, semibold, 13.0, &[]).width();
        assert!(b > a + 1.0, "600 ({b}) must be wider than 400 ({a})");
    }

    #[test]
    fn jetbrains_mono_has_real_bold_and_italic_faces() {
        let t = bundled_only();
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let (id, _, flags) = t.query_face(FontId::MONO, bold, italic).expect("face");
            let face = t.fs.db().face(id).expect("face info");
            assert_eq!(face.families[0].0, "JetBrains Mono");
            assert_eq!(face.weight.0 >= 700, bold, "{bold} {italic}: weight {}", face.weight.0);
            assert!(!flags.contains(CacheKeyFlags::FAKE_ITALIC), "{bold} {italic}: real italic face");
        }
    }

    #[test]
    fn private_use_areas() {
        for c in ['\u{E000}', '\u{E0B0}', '\u{F8FF}', '\u{F0000}', '\u{FFFFD}', '\u{100000}', '\u{10FFFD}'] {
            assert!(is_pua(c), "{c:?}");
        }
        for c in ['a', '\u{D7FF}', '\u{F900}', '\u{EFFFF}', '\u{FFFFE}', '\u{10FFFE}', '\u{2500}'] {
            assert!(!is_pua(c), "{c:?}");
        }
    }

    #[test]
    fn has_glyph_reads_the_character_map() {
        let mut t = bundled_only();
        assert!(t.has_glyph("JetBrains Mono", 'a'));
        assert!(t.has_glyph("jetbrains mono", '\u{E0A0}'), "JetBrains Mono has the Powerline branch");
        assert!(!t.has_glyph("JetBrains Mono", '\u{F07B}'));
        assert_eq!(t.has_glyph(crate::fonts::SYMBOLS_FAMILY, '\u{F07B}'), cfg!(feature = "bundled-symbols-font"));
        assert!(t.has_glyph("Inter", '\u{E0B4}'), "the alias of the variable Inter is used");
        assert!(!t.has_glyph("No Such Family", 'a'));
    }

    #[test]
    #[cfg(feature = "bundled-symbols-font")]
    fn font_for_pua_prefers_the_configured_font_then_the_bundled_symbols() {
        let mut t = bundled_only();
        // The configured font has the glyph: it is used.
        assert_eq!(t.font_for_pua('\u{E0A0}', FontId::MONO), Some(FontId::MONO));
        // Nothing installed has it: the bundled symbols font.
        let f = t.font_for_pua('\u{F07B}', FontId::MONO).expect("the bundled symbols font");
        assert_ne!(f, FontId::MONO);
        assert_eq!(t.resolved_family(f), Some(crate::fonts::SYMBOLS_FAMILY));
        assert_eq!(t.font_for_pua('\u{F07B}', FontId::MONO), Some(f), "cached");
        // A code point no font has.
        assert_eq!(t.font_for_pua('\u{10FFFD}', FontId::MONO), None);
        // The fallback switched off (the test switch): only the configured font counts.
        t.set_symbol_fallback(false);
        assert_eq!(t.font_for_pua('\u{F07B}', FontId::MONO), None);
        assert_eq!(t.font_for_pua('\u{E0A0}', FontId::MONO), Some(FontId::MONO));
        t.set_symbol_fallback(true);
        assert_eq!(t.font_for_pua('\u{F07B}', FontId::MONO), Some(f));
    }

    #[cfg(not(feature = "bundled-symbols-font"))]
    fn symbols_bytes() -> Vec<u8> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/fonts/SymbolsNerdFontMono-Regular.ttf")).unwrap()
    }

    #[cfg(not(feature = "bundled-symbols-font"))]
    fn symbols_faces(t: &TextSystem) -> usize {
        // Only the run-time component face: a system-installed copy does not count.
        t.fs
            .db()
            .faces()
            .filter(|f| crate::fonts::is_bundled(&f.source) && f.families.iter().any(|(n, _)| n == crate::fonts::SYMBOLS_FAMILY))
            .count()
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn add_symbols_font_adds_the_font_at_run_time() {
        let mut t = TextSystem::with_font_system(load_font_system_with(false), TextConfig::default());
        assert_eq!(t.symbols_source(), "none");
        assert!(t.add_symbols_font(symbols_bytes()));
        assert_eq!(t.symbols_source(), "component");
        assert!(t.has_glyph(crate::fonts::SYMBOLS_FAMILY, '\u{F07B}'));
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn add_symbols_font_refuses_other_fonts() {
        let mut t = TextSystem::new(TextConfig::default());
        assert!(!t.add_symbols_font(crate::fonts::BUNDLED[0].1.to_vec()));
        assert_eq!(t.symbols_source(), "none");
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn add_symbols_font_survives_untrusted_bytes() {
        let good = symbols_bytes();
        let mut junk = vec![0u8; 5000];
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for b in &mut junk {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        let mut cases: Vec<Vec<u8>> = vec![Vec::new(), junk];
        for n in [1, 12, 1024, good.len() / 2, good.len() - 1] {
            cases.push(good[..n].to_vec());
        }
        let mut t = TextSystem::with_font_system(load_font_system_with(false), TextConfig::default());
        for c in &cases {
            assert!(!t.add_symbols_font(c.clone()), "{} bytes", c.len());
            assert_eq!(t.symbols_source(), "none");
        }
        // A refused font leaves an existing symbols face in place.
        assert!(t.add_symbols_font(good));
        for c in &cases {
            assert!(!t.add_symbols_font(c.clone()));
            assert_eq!(t.symbols_source(), "component");
            assert_eq!(symbols_faces(&t), 1);
        }
        assert!(t.has_glyph(crate::fonts::SYMBOLS_FAMILY, '\u{F07B}'));
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn every_text_system_recognises_its_own_component_face() {
        let mut a = TextSystem::with_font_system(load_font_system_with(false), TextConfig::default());
        let mut b = TextSystem::with_font_system(load_font_system_with(false), TextConfig::default());
        assert!(a.add_symbols_font(symbols_bytes()));
        assert!(b.add_symbols_font(symbols_bytes()));
        assert_eq!(a.symbols_source(), "component");
        assert_eq!(b.symbols_source(), "component");
        drop(a);
        assert_eq!(b.symbols_source(), "component");
        // Twice leaves one symbols face.
        assert!(b.add_symbols_font(symbols_bytes()));
        assert_eq!(symbols_faces(&b), 1);
        assert_eq!(b.symbols_source(), "component");
        let f = b.font_for_pua('\u{F07B}', FontId::MONO).expect("symbols");
        assert_eq!(b.resolved_family(f), Some(crate::fonts::SYMBOLS_FAMILY));
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn the_same_font_added_five_times_is_leaked_once() {
        let mut t = TextSystem::with_font_system(load_font_system_with(false), TextConfig::default());
        assert!(t.add_symbols_font(symbols_bytes()));
        let after_first = crate::fonts::component_count();
        assert_eq!(after_first, 1, "only the real symbols font is ever accepted");
        for _ in 0..4 {
            assert!(t.add_symbols_font(symbols_bytes()));
        }
        assert_eq!(crate::fonts::component_count(), 1);
        assert_eq!(symbols_faces(&t), 1);
        assert_eq!(t.symbols_source(), "component");
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn sfnt_tables_fit_refuses_collections_and_tables_outside_the_file() {
        let good = symbols_bytes();
        assert!(sfnt_tables_fit(&good));
        let mut ttc = good.clone();
        ttc[..4].copy_from_slice(b"ttcf");
        assert!(!sfnt_tables_fit(&ttc));
        // Table 0: offset + length wraps (offset = u32::MAX).
        let mut wrap = good.clone();
        wrap[12 + 8..12 + 12].copy_from_slice(&u32::MAX.to_be_bytes());
        wrap[12 + 12..12 + 16].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(!sfnt_tables_fit(&wrap));
        // Table 0 runs one byte past the end.
        let mut past = good.clone();
        past[12 + 8..12 + 12].copy_from_slice(&((good.len() - 4) as u32).to_be_bytes());
        past[12 + 12..12 + 16].copy_from_slice(&5u32.to_be_bytes());
        assert!(!sfnt_tables_fit(&past));
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn a_panicking_loader_counts_as_no_font() {
        assert_eq!(crate::fonts::call_loader(Some(&|| panic!("loader bug"))), None);
        assert_eq!(crate::fonts::call_loader(None), None);
        assert_eq!(crate::fonts::call_loader(Some(&|| Some(vec![1]))), Some(vec![1]));
        let t = TextSystem::with_font_system(load_font_system_with(false), TextConfig::default());
        assert_eq!(t.symbols_source(), "none");
    }

    #[test]
    #[cfg(not(feature = "bundled-symbols-font"))]
    fn without_the_font_a_symbol_falls_back_like_a_missing_glyph() {
        let mut t = bundled_only();
        assert_eq!(t.font_for_pua('\u{F07B}', FontId::MONO), None);
        let line = t.shape_line("a\u{F07B}b", FontId::MONO, 14.0, &[]);
        assert_eq!(line.glyphs.len(), 3, "a missing glyph is still one (notdef) glyph");
        assert!(t.add_symbols_font(symbols_bytes()));
        let f = t.font_for_pua('\u{F07B}', FontId::MONO).expect("the added font, cache cleared");
        assert_eq!(t.resolved_family(f), Some(crate::fonts::SYMBOLS_FAMILY));
    }

    #[test]
    fn installed_nerd_fonts_are_tried_symbols_first_then_by_name() {
        let installed = ["Hack Nerd Font Mono", "DejaVu Sans", "Symbols Nerd Font", "FiraCode Nerd Font", "Symbols Nerd Font Mono", "Hack Nerd Font Mono"];
        assert_eq!(
            nerd_font_order(installed.iter().copied()),
            ["Symbols Nerd Font Mono", "Symbols Nerd Font", "FiraCode Nerd Font", "Hack Nerd Font Mono"]
        );
        assert!(nerd_font_order(["DejaVu Sans"].into_iter()).is_empty());
    }

    #[test]
    fn shaping_takes_private_use_characters_from_the_symbol_chain() {
        let mut t = bundled_only();
        let symbols = t.fs.db().faces().find(|f| f.families[0].0 == crate::fonts::SYMBOLS_FAMILY).map(|f| f.id);
        assert_eq!(symbols.is_some(), cfg!(feature = "bundled-symbols-font"));
        // U+E0B4 is in Inter and in the symbols font but not in JetBrains Mono: the chain
        // picks the symbols font, not whatever face the shaper's own fallback meets first.
        let line = t.shape_line("a\u{E0B4}\u{F07B}\u{E0A0}b", FontId::MONO, 14.0, &[(0..11, TextStyle::default().bold())]);
        let ids: Vec<_> = line.glyphs.iter().map(|g| g.font_id).collect();
        assert_eq!(ids.len(), 5, "{ids:?}");
        if symbols.is_some() {
            assert_eq!(Some(ids[1]), symbols);
            assert_eq!(Some(ids[2]), symbols);
            assert!(line.glyphs.iter().all(|g| g.glyph_id != 0), "no missing glyphs");
        }
        assert_ne!(Some(ids[3]), symbols, "JetBrains Mono has U+E0A0");
        assert_ne!(Some(ids[0]), symbols);
        assert!(line.style_at(4).bold, "the style survives the family switch");
    }

    #[test]
    fn ui_font_proportional() {
        let mut t = ts();
        let a = t.shape_line("iiii", FontId::UI, 14.0, &[]);
        let b = t.shape_line("WWWW", FontId::UI, 14.0, &[]);
        assert!(b.width() > a.width());
        let mid = b.x_for_index(2);
        assert_eq!(b.index_for_x(mid), 2);
    }
}
