//! VS Code color theme loading (JSONC, `include`), TextMate selector resolution, and the
//! two built-in themes.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;

use serde_json::Value;

use crate::jsonc;
use crate::scope::ScopeId;

/// Light or dark base of a theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeKind {
    Dark,
    Light,
}

/// Resolved style of a token scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenStyle {
    pub fg: [u8; 4],
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct FontFlags {
    bold: bool,
    italic: bool,
    underline: bool,
}

/// One `tokenColors` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenRule {
    /// Scope selectors (comma-separated lists are already split). Empty = global default.
    pub scopes: Vec<String>,
    pub foreground: Option<[u8; 4]>,
    font_style: Option<FontFlags>,
}

impl TokenRule {
    pub fn bold(&self) -> Option<bool> {
        self.font_style.map(|f| f.bold)
    }
    pub fn italic(&self) -> Option<bool> {
        self.font_style.map(|f| f.italic)
    }
    pub fn underline(&self) -> Option<bool> {
        self.font_style.map(|f| f.underline)
    }
}

/// Theme loading error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeError {
    Json(String),
    Io(String),
    Include(String),
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThemeError::Json(e) => write!(f, "invalid theme JSON: {e}"),
            ThemeError::Io(e) => write!(f, "theme IO error: {e}"),
            ThemeError::Include(e) => write!(f, "theme include error: {e}"),
        }
    }
}

impl std::error::Error for ThemeError {}

/// A loaded color theme.
#[derive(Clone, Debug)]
pub struct Theme {
    pub name: String,
    pub kind: ThemeKind,
    colors: HashMap<String, [u8; 4]>,
    rules: Vec<TokenRule>,
    default_style: TokenStyle,
    table: Vec<TokenStyle>,
}

/// Parse `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`.
pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let h = s.trim().strip_prefix('#')?;
    if !h.is_ascii() {
        return None;
    }
    let nib = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => Some([nib(0)?, nib(1)?, nib(2)?, 255]),
        4 => Some([nib(0)?, nib(1)?, nib(2)?, nib(3)?]),
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(0)?, byte(2)?, byte(4)?, byte(6)?]),
        _ => None,
    }
}

struct Raw {
    name: Option<String>,
    kind: Option<String>,
    colors: HashMap<String, [u8; 4]>,
    rules: Vec<TokenRule>,
}

type Loader<'a> = &'a mut dyn FnMut(&str) -> Result<String, String>;

fn parse_font_style(s: &str) -> FontFlags {
    let mut f = FontFlags::default();
    for w in s.split_whitespace() {
        match w {
            "bold" => f.bold = true,
            "italic" => f.italic = true,
            "underline" => f.underline = true,
            _ => {}
        }
    }
    f
}

fn parse_raw(src: &str, loader: &mut Option<Loader>, depth: u8) -> Result<Raw, ThemeError> {
    let v: Value =
        serde_json::from_str(&jsonc::strip(src)).map_err(|e| ThemeError::Json(e.to_string()))?;
    let obj = v
        .as_object()
        .ok_or_else(|| ThemeError::Json("theme root must be an object".into()))?;
    let mut raw = Raw {
        name: None,
        kind: None,
        colors: HashMap::new(),
        rules: Vec::new(),
    };
    if let Some(inc) = obj.get("include").and_then(Value::as_str) {
        match loader.as_mut() {
            Some(l) if depth < 8 => {
                let text = l(inc).map_err(ThemeError::Include)?;
                let base = parse_raw(&text, loader, depth + 1)?;
                raw.colors = base.colors;
                raw.rules = base.rules;
                raw.kind = base.kind;
                raw.name = base.name;
            }
            Some(_) => return Err(ThemeError::Include("include nesting too deep".into())),
            None => log::warn!("theme include {inc:?} ignored (no loader)"),
        }
    }
    if let Some(n) = obj.get("name").and_then(Value::as_str) {
        raw.name = Some(n.to_owned());
    }
    if let Some(t) = obj.get("type").and_then(Value::as_str) {
        raw.kind = Some(t.to_owned());
    }
    if let Some(cs) = obj.get("colors").and_then(Value::as_object) {
        for (k, v) in cs {
            match v.as_str().and_then(parse_color) {
                Some(c) => {
                    raw.colors.insert(k.clone(), c);
                }
                None => log::debug!("theme color {k} has unsupported value"),
            }
        }
    }
    match obj.get("tokenColors") {
        Some(Value::Array(arr)) => {
            for e in arr {
                let Some(settings) = e.get("settings").and_then(Value::as_object) else {
                    continue;
                };
                let mut scopes = Vec::new();
                match e.get("scope") {
                    Some(Value::String(s)) => {
                        scopes.extend(s.split(',').map(|x| x.trim().to_owned()));
                    }
                    Some(Value::Array(a)) => {
                        for s in a.iter().filter_map(Value::as_str) {
                            scopes.extend(s.split(',').map(|x| x.trim().to_owned()));
                        }
                    }
                    _ => {}
                }
                scopes.retain(|s| !s.is_empty());
                raw.rules.push(TokenRule {
                    scopes,
                    foreground: settings
                        .get("foreground")
                        .and_then(Value::as_str)
                        .and_then(parse_color),
                    font_style: settings
                        .get("fontStyle")
                        .and_then(Value::as_str)
                        .map(parse_font_style),
                });
            }
        }
        Some(Value::String(_)) => log::warn!("tokenColors as a tmTheme path is not supported"),
        _ => {}
    }
    Ok(raw)
}

fn luminance(c: [u8; 4]) -> f32 {
    0.2126 * c[0] as f32 + 0.7152 * c[1] as f32 + 0.0722 * c[2] as f32
}

/// Does selector atom `atom` match scope name `scope` (dotted prefix match)?
fn atom_matches(atom: &str, scope: &str) -> bool {
    scope == atom
        || (scope.len() > atom.len()
            && scope.starts_with(atom)
            && scope.as_bytes()[atom.len()] == b'.')
}

/// Score a selector against a scope stack (broad to specific). Returns
/// `(index of deepest matched scope, total matched segments)` or `None`.
fn selector_score(selector: &str, stack: &[String]) -> Option<(usize, usize)> {
    let atoms: Vec<&str> = selector.split_whitespace().collect();
    if atoms.is_empty() || atoms.iter().any(|a| *a == "-" || a.starts_with('-')) {
        return None;
    }
    // Last atom must match the deepest candidate; earlier atoms match ancestors in order.
    let mut best: Option<(usize, usize)> = None;
    for j in (0..stack.len()).rev() {
        let last = atoms[atoms.len() - 1];
        if !atom_matches(last, &stack[j]) {
            continue;
        }
        let mut segs = last.split('.').count();
        let mut pos = j;
        let mut ok = true;
        for a in atoms[..atoms.len() - 1].iter().rev() {
            let mut found = false;
            while pos > 0 {
                pos -= 1;
                if atom_matches(a, &stack[pos]) {
                    segs += a.split('.').count();
                    found = true;
                    break;
                }
            }
            if !found {
                ok = false;
                break;
            }
        }
        if ok {
            best = Some((j, segs));
            break;
        }
    }
    best
}

impl Theme {
    /// Parse a theme from JSONC text. `include` entries are ignored; use
    /// [`from_json_str_with_loader`](Self::from_json_str_with_loader) or
    /// [`from_file`](Self::from_file) to resolve them.
    pub fn from_json_str(src: &str) -> Result<Theme, ThemeError> {
        Self::build(parse_raw(src, &mut None, 0)?)
    }

    /// Parse a theme, resolving `include` through `loader(relative_path) -> file text`.
    pub fn from_json_str_with_loader(
        src: &str,
        loader: &mut dyn FnMut(&str) -> Result<String, String>,
    ) -> Result<Theme, ThemeError> {
        Self::build(parse_raw(src, &mut Some(loader), 0)?)
    }

    /// Load a theme file; `include` paths resolve relative to the including file.
    pub fn from_file(path: &Path) -> Result<Theme, ThemeError> {
        let src = std::fs::read_to_string(path).map_err(|e| ThemeError::Io(e.to_string()))?;
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        // Includes are resolved relative to the root theme's directory for nested includes
        // too, which matches how bundled VS Code themes lay out their files.
        let mut loader =
            |rel: &str| std::fs::read_to_string(dir.join(rel)).map_err(|e| format!("{rel}: {e}"));
        Self::from_json_str_with_loader(&src, &mut loader)
    }

    /// The built-in dark theme.
    pub fn ferrum_dark() -> Theme {
        Self::from_json_str(include_str!("themes/ferrum-dark.json"))
            .expect("built-in Ferrum Dark theme is valid")
    }

    /// The built-in light theme.
    pub fn ferrum_light() -> Theme {
        Self::from_json_str(include_str!("themes/ferrum-light.json"))
            .expect("built-in Ferrum Light theme is valid")
    }

    /// The built-in "Ferrum" theme: Ferrum Dark with its blue accents in Ferrum's rust
    /// (#B7410E; a lighter #D9602A where the accent is text on a dark background).
    pub fn ferrum() -> Theme {
        Self::from_json_str(include_str!("themes/ferrum.json")).expect("built-in Ferrum theme is valid")
    }

    /// Built-in theme by name (`Ferrum`, `Ferrum Dark`, `Ferrum Light`, case-insensitive).
    pub fn builtin(name: &str) -> Option<Theme> {
        match name.to_ascii_lowercase().as_str() {
            "ferrum" => Some(Self::ferrum()),
            "ferrum dark" => Some(Self::ferrum_dark()),
            "ferrum light" => Some(Self::ferrum_light()),
            _ => None,
        }
    }

    fn build(raw: Raw) -> Result<Theme, ThemeError> {
        let kind = match raw.kind.as_deref() {
            Some("light") | Some("hc-light") | Some("hcLight") => ThemeKind::Light,
            Some("dark") | Some("hc") | Some("hc-black") | Some("hcDark") => ThemeKind::Dark,
            _ => match raw.colors.get("editor.background") {
                Some(c) if luminance(*c) > 140.0 => ThemeKind::Light,
                _ => ThemeKind::Dark,
            },
        };
        let mut theme = Theme {
            name: raw.name.unwrap_or_else(|| "Untitled".into()),
            kind,
            colors: raw.colors,
            rules: raw.rules,
            default_style: TokenStyle {
                fg: [0, 0, 0, 255],
                bold: false,
                italic: false,
                underline: false,
            },
            table: Vec::new(),
        };
        let mut fg = theme
            .color("editor.foreground")
            .unwrap_or([212, 212, 212, 255]);
        // A rule without scope sets the global default foreground (tmTheme convention).
        if let Some(r) = theme
            .rules
            .iter()
            .find(|r| r.scopes.is_empty() && r.foreground.is_some())
            && !theme.colors.contains_key("editor.foreground")
        {
            fg = r.foreground.unwrap_or(fg);
        }
        theme.default_style.fg = fg;
        theme.refresh_scope_table();
        Ok(theme)
    }

    /// Recompute the precomputed per-scope style table for every scope interned so far.
    /// Scopes interned later are resolved on demand by [`style`](Self::style); call this
    /// after loading new grammars to make them table lookups too.
    pub fn refresh_scope_table(&mut self) {
        let n = ScopeId::count();
        self.table = (0..n as u16).map(|i| self.resolve(ScopeId(i))).collect();
    }

    /// Style for a scope (table lookup).
    pub fn style(&self, scope: ScopeId) -> TokenStyle {
        match self.table.get(scope.0 as usize) {
            Some(s) => *s,
            None => self.resolve(scope),
        }
    }

    /// Style used for text with no scope.
    pub fn default_style(&self) -> TokenStyle {
        self.default_style
    }

    /// Resolve a style for an explicit TextMate scope stack (broad to specific).
    pub fn style_for_scopes(&self, stack: &[String]) -> TokenStyle {
        let mut fg: Option<((usize, usize), usize, [u8; 4])> = None;
        let mut fs: Option<((usize, usize), usize, FontFlags)> = None;
        for (ri, rule) in self.rules.iter().enumerate() {
            if rule.scopes.is_empty() {
                continue;
            }
            let Some(score) = rule
                .scopes
                .iter()
                .filter_map(|s| selector_score(s, stack))
                .max()
            else {
                continue;
            };
            if let Some(c) = rule.foreground
                && fg.is_none_or(|(s, i, _)| (score, ri) >= (s, i))
            {
                fg = Some((score, ri, c));
            }
            if let Some(f) = rule.font_style
                && fs.is_none_or(|(s, i, _)| (score, ri) >= (s, i))
            {
                fs = Some((score, ri, f));
            }
        }
        let flags = fs.map(|(_, _, f)| f).unwrap_or_default();
        TokenStyle {
            fg: fg.map(|(_, _, c)| c).unwrap_or(self.default_style.fg),
            bold: flags.bold,
            italic: flags.italic,
            underline: flags.underline,
        }
    }

    fn resolve(&self, scope: ScopeId) -> TokenStyle {
        self.style_for_scopes(&scope.textmate_scopes())
    }

    /// Workbench color by key (`editor.background`, ...), following VS Code-like fallbacks
    /// and a few built-in defaults for essential keys.
    pub fn color(&self, key: &str) -> Option<[u8; 4]> {
        let mut k = key;
        for _ in 0..8 {
            if let Some(c) = self.colors.get(k) {
                return Some(*c);
            }
            match fallback(k) {
                Some(n) => k = n,
                None => break,
            }
        }
        self.default_color(k).or_else(|| self.default_color(key))
    }

    /// [`color`](Self::color) with an explicit default.
    pub fn color_or(&self, key: &str, default: [u8; 4]) -> [u8; 4] {
        self.color(key).unwrap_or(default)
    }

    /// All explicitly defined workbench colors.
    pub fn colors(&self) -> &HashMap<String, [u8; 4]> {
        &self.colors
    }

    /// The token rules in declaration order (includes first).
    pub fn token_rules(&self) -> &[TokenRule] {
        &self.rules
    }

    /// ANSI terminal color 0..16 (`terminal.ansiBlack` ... `terminal.ansiBrightWhite`).
    pub fn ansi(&self, index: usize) -> [u8; 4] {
        const NAMES: [&str; 16] = [
            "Black",
            "Red",
            "Green",
            "Yellow",
            "Blue",
            "Magenta",
            "Cyan",
            "White",
            "BrightBlack",
            "BrightRed",
            "BrightGreen",
            "BrightYellow",
            "BrightBlue",
            "BrightMagenta",
            "BrightCyan",
            "BrightWhite",
        ];
        const DARK: [[u8; 3]; 16] = [
            [0, 0, 0],
            [205, 49, 49],
            [13, 188, 121],
            [229, 229, 16],
            [36, 114, 200],
            [188, 63, 188],
            [17, 168, 205],
            [229, 229, 229],
            [102, 102, 102],
            [241, 76, 76],
            [35, 209, 139],
            [245, 245, 67],
            [59, 142, 234],
            [214, 112, 214],
            [41, 184, 219],
            [255, 255, 255],
        ];
        let i = index.min(15);
        self.colors
            .get(&format!("terminal.ansi{}", NAMES[i]))
            .copied()
            .unwrap_or([DARK[i][0], DARK[i][1], DARK[i][2], 255])
    }

    fn default_color(&self, key: &str) -> Option<[u8; 4]> {
        let dark = self.kind == ThemeKind::Dark;
        let c = |d: [u8; 3], l: [u8; 3]| {
            let v = if dark { d } else { l };
            Some([v[0], v[1], v[2], 255])
        };
        match key {
            "editor.background" => c([0x1e, 0x1e, 0x1e], [0xff, 0xff, 0xff]),
            "editor.foreground" | "foreground" => c([0xd4, 0xd4, 0xd4], [0x33, 0x33, 0x33]),
            "editor.selectionBackground" => c([0x26, 0x4f, 0x78], [0xad, 0xd6, 0xff]),
            "editorCursor.foreground" => c([0xae, 0xaf, 0xad], [0x00, 0x00, 0x00]),
            "editorError.foreground" => c([0xf4, 0x87, 0x71], [0xe5, 0x14, 0x00]),
            "editorWarning.foreground" => c([0xcc, 0xa7, 0x00], [0xbf, 0x88, 0x03]),
            "editorInfo.foreground" => c([0x37, 0x94, 0xff], [0x13, 0x80, 0xd2]),
            "focusBorder" => c([0x00, 0x7f, 0xd4], [0x00, 0x90, 0xf1]),
            _ => None,
        }
    }
}

fn fallback(key: &str) -> Option<&'static str> {
    Some(match key {
        "editor.foreground" => "foreground",
        "editorCursor.foreground" => "editor.foreground",
        "editorLineNumber.activeForeground" => "editor.foreground",
        "editorLineNumber.foreground" => "editor.foreground",
        "editor.inactiveSelectionBackground" => "editor.selectionBackground",
        "editor.selectionHighlightBackground" => "editor.inactiveSelectionBackground",
        "editor.wordHighlightBackground" => "editor.selectionHighlightBackground",
        "editor.wordHighlightStrongBackground" => "editor.wordHighlightBackground",
        "editorIndentGuide.background1" => "editorIndentGuide.background",
        "editorIndentGuide.activeBackground1" => "editorIndentGuide.activeBackground",
        "editorIndentGuide.activeBackground" => "editorIndentGuide.background",
        "editorBracketMatch.border" => "editorCursor.foreground",
        "editorWhitespace.foreground" => "editorLineNumber.foreground",
        "editorRuler.foreground" => "editorIndentGuide.background",
        "sideBar.background" => "editor.background",
        "sideBar.foreground" => "foreground",
        "sideBarTitle.foreground" => "sideBar.foreground",
        "sideBarSectionHeader.background" => "sideBar.background",
        "sideBarSectionHeader.foreground" => "sideBar.foreground",
        "activityBar.background" => "sideBar.background",
        "activityBar.foreground" => "foreground",
        "activityBar.inactiveForeground" => "activityBar.foreground",
        "activityBarBadge.foreground" => "badge.foreground",
        "activityBarBadge.background" => "badge.background",
        "statusBar.background" => "editor.background",
        "statusBar.foreground" => "foreground",
        "statusBar.noFolderBackground" => "statusBar.background",
        "statusBar.noFolderForeground" => "statusBar.foreground",
        "statusBar.debuggingBackground" => "statusBar.background",
        "statusBar.debuggingForeground" => "statusBar.foreground",
        "titleBar.activeBackground" => "sideBar.background",
        "titleBar.activeForeground" => "foreground",
        "titleBar.inactiveBackground" => "titleBar.activeBackground",
        "titleBar.inactiveForeground" => "titleBar.activeForeground",
        "editorGroupHeader.tabsBackground" => "sideBar.background",
        "tab.activeBackground" => "editor.background",
        "tab.activeForeground" => "foreground",
        "tab.inactiveBackground" => "editorGroupHeader.tabsBackground",
        "tab.inactiveForeground" => "tab.activeForeground",
        "tab.hoverBackground" => "tab.inactiveBackground",
        "tab.border" => "editorGroupHeader.tabsBackground",
        "panel.background" => "editor.background",
        "panel.border" => "sideBar.border",
        "panelTitle.activeForeground" => "foreground",
        "panelTitle.inactiveForeground" => "panelTitle.activeForeground",
        "terminal.background" => "panel.background",
        "terminal.foreground" => "editor.foreground",
        "terminalCursor.foreground" => "editorCursor.foreground",
        "terminal.selectionBackground" => "editor.selectionBackground",
        "list.activeSelectionForeground" => "foreground",
        "list.inactiveSelectionBackground" => "list.activeSelectionBackground",
        "list.inactiveSelectionForeground" => "list.activeSelectionForeground",
        "list.hoverForeground" => "foreground",
        "list.focusBackground" => "list.activeSelectionBackground",
        "input.background" => "editor.background",
        "input.foreground" => "foreground",
        "button.foreground" => "foreground",
        "button.hoverBackground" => "button.background",
        "quickInput.background" => "editorWidget.background",
        "quickInput.foreground" => "foreground",
        "quickInputList.focusBackground" => "list.activeSelectionBackground",
        "editorWidget.background" => "editor.background",
        "editorWidget.foreground" => "foreground",
        "editorWidget.border" => "focusBorder",
        "editorSuggestWidget.background" => "editorWidget.background",
        "editorSuggestWidget.foreground" => "editorWidget.foreground",
        "editorSuggestWidget.border" => "editorWidget.border",
        "editorSuggestWidget.selectedBackground" => "list.activeSelectionBackground",
        "editorHoverWidget.background" => "editorWidget.background",
        "editorHoverWidget.foreground" => "editorWidget.foreground",
        "editorHoverWidget.border" => "editorWidget.border",
        "menu.background" => "editorWidget.background",
        "menu.foreground" => "foreground",
        "menu.selectionBackground" => "list.activeSelectionBackground",
        "menu.selectionForeground" => "list.activeSelectionForeground",
        "badge.foreground" => "foreground",
        "scrollbarSlider.hoverBackground" => "scrollbarSlider.background",
        "scrollbarSlider.activeBackground" => "scrollbarSlider.hoverBackground",
        _ => return None,
    })
}

#[cfg(test)]
mod ferrum_theme_tests {
    use super::Theme;

    /// "Ferrum" is Ferrum Dark with the blue accents in rust: same keys, same token colours.
    #[test]
    fn ferrum_theme_is_ferrum_dark_with_rust_accents() {
        let f = Theme::builtin("Ferrum").expect("built in");
        let d = Theme::ferrum_dark();
        assert_eq!(f.name, "Ferrum");
        assert_eq!(f.colors.len(), d.colors.len(), "same colour keys as Ferrum Dark");
        assert_eq!(f.color("button.background"), Some([0xb7, 0x41, 0x0e, 0xff]));
        assert_eq!(f.color("activityBar.activeBorder"), Some([0xb7, 0x41, 0x0e, 0xff]));
        assert_eq!(f.color("button.foreground"), Some([0xff, 0xff, 0xff, 0xff]));
        assert_eq!(f.color("editor.background"), d.color("editor.background"), "backgrounds unchanged");
        assert_eq!(f.color("terminal.ansiBlue"), d.color("terminal.ansiBlue"), "ANSI blue stays blue");
        assert_eq!(f.rules.len(), d.rules.len(), "syntax colours unchanged");
    }
}
