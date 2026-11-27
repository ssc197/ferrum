//! Resolved workbench colors (from `ferrum_syntax::Theme` color keys) plus theme discovery.

use ferrum_gfx::{Color, TextStyle};
use ferrum_syntax::{ScopeId, Theme, ThemeKind};
use std::path::PathBuf;

fn col(t: &Theme, key: &str, default: u32) -> Color {
    match t.color(key) {
        Some(c) => Color::from_u8(c),
        None => Color::rgba(default),
    }
}

/// Every workbench color the UI paints with, resolved once per theme change.
#[derive(Clone, Debug)]
pub struct UiTheme {
    pub name: String,
    pub dark: bool,
    pub fg: Color,
    pub desc_fg: Color,
    pub error_fg: Color,
    pub focus_border: Color,
    pub shadow: Color,
    pub icon_fg: Color,
    // editor
    pub editor_bg: Color,
    pub editor_fg: Color,
    pub line_highlight: Color,
    pub line_highlight_border: Color,
    pub selection: Color,
    pub inactive_selection: Color,
    pub selection_highlight: Color,
    pub find_match: Color,
    pub find_match_border: Color,
    pub find_match_highlight: Color,
    pub line_number: Color,
    pub line_number_active: Color,
    pub cursor: Color,
    pub indent_guide: Color,
    pub indent_guide_active: Color,
    pub bracket_bg: Color,
    pub bracket_border: Color,
    pub whitespace: Color,
    pub ruler: Color,
    pub gutter_bg: Color,
    pub widget_bg: Color,
    pub widget_fg: Color,
    pub widget_border: Color,
    /// Workbench hover tooltips (`editorHoverWidget.*`).
    pub hover_bg: Color,
    pub hover_fg: Color,
    pub hover_border: Color,
    pub overview_border: Color,
    pub group_border: Color,
    // tabs
    pub tabs_bg: Color,
    pub tab_active_bg: Color,
    pub tab_active_fg: Color,
    pub tab_inactive_bg: Color,
    pub tab_inactive_fg: Color,
    pub tab_border: Color,
    pub tab_active_border_top: Color,
    pub tab_hover_bg: Color,
    pub tab_unfocused_active_fg: Color,
    // side bar / activity bar
    pub sidebar_bg: Color,
    pub sidebar_fg: Color,
    pub sidebar_border: Color,
    pub sidebar_title_fg: Color,
    pub section_header_bg: Color,
    pub section_header_fg: Color,
    pub activity_bg: Color,
    pub activity_fg: Color,
    pub activity_inactive_fg: Color,
    pub activity_active_border: Color,
    pub activity_border: Color,
    pub badge_bg: Color,
    pub badge_fg: Color,
    // lists
    pub list_active_bg: Color,
    pub list_active_fg: Color,
    pub list_inactive_bg: Color,
    pub list_hover_bg: Color,
    pub list_focus_outline: Color,
    pub list_highlight_fg: Color,
    pub tree_indent_guide: Color,
    // panel
    pub panel_bg: Color,
    pub panel_border: Color,
    pub panel_title_active_fg: Color,
    pub panel_title_inactive_fg: Color,
    pub panel_title_active_border: Color,
    // status / title bars
    pub status_bg: Color,
    pub status_fg: Color,
    pub status_border: Color,
    pub status_hover_bg: Color,
    pub status_nofolder_bg: Color,
    pub title_bg: Color,
    pub title_fg: Color,
    pub title_border: Color,
    // inputs / quick input / menus
    pub input_bg: Color,
    pub input_fg: Color,
    pub input_border: Color,
    pub input_placeholder: Color,
    pub input_option_active_bg: Color,
    pub input_option_active_border: Color,
    pub quick_bg: Color,
    pub quick_fg: Color,
    pub quick_focus_bg: Color,
    pub quick_focus_fg: Color,
    pub menu_bg: Color,
    pub menu_fg: Color,
    pub menu_sel_bg: Color,
    pub menu_sel_fg: Color,
    pub menu_border: Color,
    pub menu_separator: Color,
    pub button_bg: Color,
    pub button_fg: Color,
    pub button_hover_bg: Color,
    pub button_secondary_bg: Color,
    pub button_secondary_fg: Color,
    pub keybinding_bg: Color,
    pub keybinding_border: Color,
    pub keybinding_fg: Color,
    pub scrollbar_shadow: Color,
    pub slider: Color,
    pub slider_hover: Color,
    pub slider_active: Color,
    pub sash_hover: Color,
    pub notification_bg: Color,
    pub notification_fg: Color,
    pub notification_border: Color,
    pub error_icon: Color,
    pub warning_icon: Color,
    pub info_icon: Color,
    pub modified_fg: Color,
    pub git_added: Color,
    pub git_modified: Color,
    pub git_deleted: Color,
    pub git_untracked: Color,
    pub git_ignored: Color,
    pub progress: Color,
    pub fold_bg: Color,
    pub fold_placeholder: Color,
    pub fold_control: Color,
    pub minimap_bg: Color,
    pub minimap_slider: Color,
    pub minimap_slider_hover: Color,
    pub minimap_slider_active: Color,
    pub minimap_find: Color,
    pub minimap_selection: Color,
    pub minimap_error: Color,
    pub minimap_warning: Color,
    pub minimap_added: Color,
    pub minimap_modified: Color,
    pub minimap_deleted: Color,
    /// The source theme (token colors and any key not resolved above).
    pub source: Theme,
}

impl UiTheme {
    pub fn new(t: Theme) -> UiTheme {
        let dark = t.kind != ThemeKind::Light;
        let d = |dk: u32, lt: u32| if dark { dk } else { lt };
        let c = |k: &str, dk: u32, lt: u32| col(&t, k, d(dk, lt));
        let fg = c("foreground", 0xccccccff, 0x3b3b3bff);
        let accent = c("focusBorder", 0x0078d4ff, 0x005fb8ff);
        UiTheme {
            name: t.name.clone(),
            dark,
            fg,
            desc_fg: c("descriptionForeground", 0x9d9d9dff, 0x717171ff),
            error_fg: c("errorForeground", 0xf85149ff, 0xe51400ff),
            focus_border: accent,
            shadow: c("widget.shadow", 0x00000066, 0x00000029),
            icon_fg: c("icon.foreground", 0xccccccff, 0x3b3b3bff),
            editor_bg: c("editor.background", 0x1f1f1fff, 0xffffffff),
            editor_fg: c("editor.foreground", 0xccccccff, 0x3b3b3bff),
            line_highlight: c("editor.lineHighlightBackground", 0xffffff0a, 0x0000000a),
            line_highlight_border: c("editor.lineHighlightBorder", 0x282828ff, 0xeeeeeeff),
            selection: c("editor.selectionBackground", 0x264f78ff, 0xadd6ffff),
            inactive_selection: c("editor.inactiveSelectionBackground", 0x3a3d41ff, 0xe5ebf1ff),
            selection_highlight: c("editor.selectionHighlightBackground", 0xadd6ff26, 0xadd6ff80),
            find_match: c("editor.findMatchBackground", 0x9e6a03ff, 0xa8ac94ff),
            find_match_border: c("editor.findMatchBorder", 0x00000000, 0x00000000),
            find_match_highlight: c("editor.findMatchHighlightBackground", 0xea5c0055, 0xea5c0055),
            line_number: c("editorLineNumber.foreground", 0x6e7681ff, 0x6e7681ff),
            line_number_active: c("editorLineNumber.activeForeground", 0xccccccff, 0x171184ff),
            cursor: c("editorCursor.foreground", 0xaeafadff, 0x000000ff),
            indent_guide: c("editorIndentGuide.background1", 0x404040ff, 0xd3d3d3ff),
            indent_guide_active: c("editorIndentGuide.activeBackground1", 0x707070ff, 0x939393ff),
            bracket_bg: c("editorBracketMatch.background", 0x0064001a, 0x0064001a),
            bracket_border: c("editorBracketMatch.border", 0x888888ff, 0xb9b9b9ff),
            whitespace: c("editorWhitespace.foreground", 0xe3e4e229, 0x33333333),
            ruler: c("editorRuler.foreground", 0x5a5a5aff, 0xd3d3d3ff),
            gutter_bg: c("editorGutter.background", 0x1f1f1fff, 0xffffffff),
            widget_bg: c("editorWidget.background", 0x202020ff, 0xf8f8f8ff),
            widget_fg: c("editorWidget.foreground", 0xccccccff, 0x3b3b3bff),
            widget_border: c("editorWidget.border", 0x313131ff, 0xe5e5e5ff),
            hover_bg: c("editorHoverWidget.background", 0x202020ff, 0xf8f8f8ff),
            hover_fg: c("editorHoverWidget.foreground", 0xccccccff, 0x3b3b3bff),
            hover_border: c("editorHoverWidget.border", 0x454545ff, 0xc8c8c8ff),
            overview_border: c("editorOverviewRuler.border", 0x010409ff, 0xe5e5e5ff),
            group_border: c("editorGroup.border", 0xffffff17, 0xe5e5e5ff),
            tabs_bg: c("editorGroupHeader.tabsBackground", 0x181818ff, 0xf8f8f8ff),
            tab_active_bg: c("tab.activeBackground", 0x1f1f1fff, 0xffffffff),
            tab_active_fg: c("tab.activeForeground", 0xffffffff, 0x3b3b3bff),
            tab_inactive_bg: c("tab.inactiveBackground", 0x181818ff, 0xf8f8f8ff),
            tab_inactive_fg: c("tab.inactiveForeground", 0x9d9d9dff, 0x868686ff),
            tab_border: c("tab.border", 0x2b2b2bff, 0xe5e5e5ff),
            tab_active_border_top: col(&t, "tab.activeBorderTop", accent.to_u8_hex()),
            tab_hover_bg: c("tab.hoverBackground", 0x1f1f1fff, 0xffffffff),
            tab_unfocused_active_fg: c("tab.unfocusedActiveForeground", 0xccccccff, 0x6f6f6fff),
            sidebar_bg: c("sideBar.background", 0x181818ff, 0xf8f8f8ff),
            sidebar_fg: c("sideBar.foreground", 0xccccccff, 0x3b3b3bff),
            sidebar_border: c("sideBar.border", 0x2b2b2bff, 0xe5e5e5ff),
            sidebar_title_fg: c("sideBarTitle.foreground", 0xccccccff, 0x3b3b3bff),
            section_header_bg: c("sideBarSectionHeader.background", 0x181818ff, 0xf8f8f8ff),
            section_header_fg: c("sideBarSectionHeader.foreground", 0xccccccff, 0x3b3b3bff),
            activity_bg: c("activityBar.background", 0x181818ff, 0xf8f8f8ff),
            activity_fg: c("activityBar.foreground", 0xd7d7d7ff, 0x1f1f1fff),
            activity_inactive_fg: c("activityBar.inactiveForeground", 0x868686ff, 0x616161ff),
            activity_active_border: c("activityBar.activeBorder", 0x0078d4ff, 0x005fb8ff),
            activity_border: c("activityBar.border", 0x2b2b2bff, 0xe5e5e5ff),
            badge_bg: c("badge.background", 0x616161ff, 0xccccccff),
            badge_fg: c("badge.foreground", 0xf8f8f8ff, 0x3b3b3bff),
            list_active_bg: c("list.activeSelectionBackground", 0x04395eff, 0xe8e8e8ff),
            list_active_fg: c("list.activeSelectionForeground", 0xffffffff, 0x000000ff),
            list_inactive_bg: c("list.inactiveSelectionBackground", 0x37373dff, 0xe4e6f1ff),
            list_hover_bg: c("list.hoverBackground", 0x2a2d2eff, 0xf2f2f2ff),
            list_focus_outline: c("list.focusOutline", accent.to_u8_hex(), accent.to_u8_hex()),
            list_highlight_fg: c("list.highlightForeground", 0x2aaaffff, 0x0066bfff),
            tree_indent_guide: c("tree.indentGuidesStroke", 0x585858ff, 0xa9a9a9ff),
            panel_bg: c("panel.background", 0x181818ff, 0xf8f8f8ff),
            panel_border: c("panel.border", 0x2b2b2bff, 0xe5e5e5ff),
            panel_title_active_fg: c("panelTitle.activeForeground", 0xccccccff, 0x3b3b3bff),
            panel_title_inactive_fg: c("panelTitle.inactiveForeground", 0x9d9d9dff, 0x3b3b3bff),
            panel_title_active_border: c("panelTitle.activeBorder", 0x0078d4ff, 0x005fb8ff),
            status_bg: c("statusBar.background", 0x181818ff, 0xf8f8f8ff),
            status_fg: c("statusBar.foreground", 0xccccccff, 0x3b3b3bff),
            status_border: c("statusBar.border", 0x2b2b2bff, 0xe5e5e5ff),
            status_hover_bg: c("statusBarItem.hoverBackground", 0xffffff1f, 0x1f1f1f11),
            status_nofolder_bg: c("statusBar.noFolderBackground", 0x1f1f1fff, 0xf8f8f8ff),
            title_bg: c("titleBar.activeBackground", 0x181818ff, 0xf8f8f8ff),
            title_fg: c("titleBar.activeForeground", 0xccccccff, 0x1e1e1eff),
            title_border: c("titleBar.border", 0x2b2b2bff, 0xe5e5e5ff),
            input_bg: c("input.background", 0x313131ff, 0xffffffff),
            input_fg: c("input.foreground", 0xccccccff, 0x3b3b3bff),
            input_border: c("input.border", 0x3c3c3cff, 0xcececeff),
            input_placeholder: c("input.placeholderForeground", 0x989898ff, 0x767676ff),
            input_option_active_bg: c("inputOption.activeBackground", 0x2489db82, 0xbed6ed33),
            input_option_active_border: c("inputOption.activeBorder", 0x2488dbff, 0x005fb8ff),
            quick_bg: c("quickInput.background", 0x222222ff, 0xf8f8f8ff),
            quick_fg: c("quickInput.foreground", 0xccccccff, 0x3b3b3bff),
            quick_focus_bg: c("quickInputList.focusBackground", 0x04395eff, 0xe8e8e8ff),
            quick_focus_fg: c("quickInputList.focusForeground", 0xffffffff, 0x000000ff),
            menu_bg: c("menu.background", 0x1f1f1fff, 0xffffffff),
            menu_fg: c("menu.foreground", 0xccccccff, 0x3b3b3bff),
            menu_sel_bg: c("menu.selectionBackground", 0x0078d4ff, 0x005fb8ff),
            menu_sel_fg: c("menu.selectionForeground", 0xffffffff, 0xffffffff),
            menu_border: c("menu.border", 0x454545ff, 0xcececeff),
            menu_separator: c("menu.separatorBackground", 0x454545ff, 0xccccccff),
            button_bg: c("button.background", 0x0078d4ff, 0x005fb8ff),
            button_fg: c("button.foreground", 0xffffffff, 0xffffffff),
            button_hover_bg: c("button.hoverBackground", 0x026ec1ff, 0x0258a8ff),
            button_secondary_bg: c("button.secondaryBackground", 0x313131ff, 0xe5e5e5ff),
            button_secondary_fg: c("button.secondaryForeground", 0xccccccff, 0x3b3b3bff),
            keybinding_bg: c("keybindingLabel.background", 0x8080802b, 0xdddddd66),
            keybinding_border: c("keybindingLabel.border", 0x33333399, 0xcccccc66),
            keybinding_fg: c("keybindingLabel.foreground", 0xccccccff, 0x555555ff),
            scrollbar_shadow: c("scrollbar.shadow", 0x000000aa, 0xddddddff),
            slider: c("scrollbarSlider.background", 0x79797966, 0x64646466),
            slider_hover: c("scrollbarSlider.hoverBackground", 0x646464b3, 0x646464b3),
            slider_active: c("scrollbarSlider.activeBackground", 0xbfbfbf66, 0x00000099),
            sash_hover: c("sash.hoverBorder", 0x0078d4ff, 0x005fb8ff),
            notification_bg: c("notifications.background", 0x1f1f1fff, 0xffffffff),
            notification_fg: c("notifications.foreground", 0xccccccff, 0x3b3b3bff),
            notification_border: c("notifications.border", 0x2b2b2bff, 0xe5e5e5ff),
            error_icon: c("notificationsErrorIcon.foreground", 0xf14c4cff, 0xe51400ff),
            warning_icon: c("notificationsWarningIcon.foreground", 0xcca700ff, 0xbf8803ff),
            info_icon: c("notificationsInfoIcon.foreground", 0x3794ffff, 0x1a85ffff),
            modified_fg: c("gitDecoration.modifiedResourceForeground", 0xe2c08dff, 0x895503ff),
            git_added: c("gitDecoration.addedResourceForeground", 0x81b88bff, 0x587c0cff),
            git_modified: c("gitDecoration.modifiedResourceForeground", 0xe2c08dff, 0x895503ff),
            git_deleted: c("gitDecoration.deletedResourceForeground", 0xc74e39ff, 0xad0707ff),
            git_untracked: c("gitDecoration.untrackedResourceForeground", 0x73c991ff, 0x007100ff),
            git_ignored: c("gitDecoration.ignoredResourceForeground", 0x8c8c8cff, 0x8e8e90ff),
            progress: c("progressBar.background", 0x0078d4ff, 0x005fb8ff),
            // VS Code: transparent(editor.selectionBackground, 0.3).
            fold_bg: col(&t, "editor.foldBackground", d(0x264f784d, 0xadd6ff4d)),
            fold_placeholder: c("editor.foldPlaceholderForeground", 0x808080ff, 0x808080ff),
            fold_control: col(&t, "editorGutter.foldingControlForeground", col(&t, "icon.foreground", d(0xccccccff, 0x3b3b3bff)).to_u8_hex()),
            minimap_bg: col(&t, "minimap.background", col(&t, "editor.background", d(0x1f1f1fff, 0xffffffff)).to_u8_hex()),
            minimap_slider: c("minimapSlider.background", 0x79797933, 0x64646433),
            minimap_slider_hover: c("minimapSlider.hoverBackground", 0x64646459, 0x64646459),
            minimap_slider_active: c("minimapSlider.activeBackground", 0xbfbfbf33, 0x00000033),
            minimap_find: c("minimap.findMatchHighlight", 0xd18616ff, 0xd18616ff),
            minimap_selection: c("minimap.selectionHighlight", 0x264f78ff, 0xadd6ffff),
            minimap_error: c("minimap.errorHighlight", 0xff1212b3, 0xff1212b3),
            minimap_warning: c("minimap.warningHighlight", 0xcca700ff, 0xbf8803ff),
            minimap_added: c("minimapGutter.addedBackground", 0x2ea043ff, 0x2ea043ff),
            minimap_modified: c("minimapGutter.modifiedBackground", 0x0078d4ff, 0x005fb8ff),
            minimap_deleted: c("minimapGutter.deletedBackground", 0xf85149ff, 0xf85149ff),
            source: t,
        }
    }

    /// Any workbench color key (for extensions); `default` when missing.
    pub fn get(&self, key: &str, default: Color) -> Color {
        self.source.color(key).map(Color::from_u8).unwrap_or(default)
    }

    /// Text style for a highlight scope.
    pub fn token(&self, scope: ScopeId) -> TextStyle {
        let s = self.source.style(scope);
        TextStyle {
            color: Color::from_u8(s.fg),
            bold: s.bold,
            italic: s.italic,
            underline: s.underline,
            strikethrough: false,
        }
    }
}

trait HexU32 {
    fn to_u8_hex(self) -> u32;
}

impl HexU32 for Color {
    fn to_u8_hex(self) -> u32 {
        let [r, g, b, a] = self.to_u8();
        u32::from_be_bytes([r, g, b, a])
    }
}

/// A selectable theme (built-in or a JSON file).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeEntry {
    pub name: String,
    pub path: Option<PathBuf>,
    pub dark: bool,
}

/// User theme directory (`~/.config/ferrum/themes`).
pub fn user_theme_dir() -> PathBuf {
    ferrum_workspace::settings::config_dir().join("themes")
}

/// Built-in themes plus every `*.json` in the user theme directory.
pub fn list_themes() -> Vec<ThemeEntry> {
    let mut v = vec![
        ThemeEntry {
            name: "Ferrum".into(),
            path: None,
            dark: true,
        },
        ThemeEntry {
            name: "Ferrum Dark".into(),
            path: None,
            dark: true,
        },
        ThemeEntry {
            name: "Ferrum Light".into(),
            path: None,
            dark: false,
        },
    ];
    if let Ok(rd) = std::fs::read_dir(user_theme_dir()) {
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        for p in files {
            match theme_from_file(&p) {
                Ok(t) => v.push(ThemeEntry {
                    name: t.name.clone(),
                    path: Some(p),
                    dark: t.kind != ThemeKind::Light,
                }),
                Err(e) => log::warn!("theme {}: {e}", p.display()),
            }
        }
    }
    v
}

/// Load a theme by its display name. VS Code's default theme names map to the
/// built-in Ferrum themes. Unknown names fall back to the default "Ferrum" theme.
/// Load a theme file from the user theme directory through `safe_read` (regular files
/// within the size cap; includes resolved relative to the theme's directory and read the
/// same way).
pub fn theme_from_file(path: &std::path::Path) -> Result<Theme, String> {
    use ferrum_workspace::safe_read::{ReadPolicy, read_to_string};
    let pol = ReadPolicy::config();
    let src = read_to_string(path, &pol).map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let mut loader = |rel: &str| read_to_string(&dir.join(rel), &pol).map_err(|e| format!("{rel}: {e}"));
    Theme::from_json_str_with_loader(&src, &mut loader).map_err(|e| e.to_string())
}

pub fn load_theme(name: &str) -> Theme {
    if let Some(t) = Theme::builtin(name) {
        return t;
    }
    for e in list_themes() {
        if e.name.eq_ignore_ascii_case(name)
            && let Some(p) = &e.path
        {
            match theme_from_file(p) {
                Ok(t) => return t,
                Err(err) => log::warn!("theme {name}: {err}"),
            }
        }
    }
    // VS Code's default dark theme names (and any unknown dark name) map to the default
    // "Ferrum" theme; light names to Ferrum Light. "Ferrum Dark" stays available by name.
    if name.to_ascii_lowercase().contains("light") {
        Theme::ferrum_light()
    } else {
        Theme::ferrum()
    }
}
