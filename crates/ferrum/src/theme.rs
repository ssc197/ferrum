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
    /// Distinct for every theme resolved (`UiTheme::new`), shared by its clones: what a cache
    /// of laid-out text keeps to know its baked-in colours are still the theme's.
    pub id: u64,
    pub name: String,
    pub dark: bool,
    /// A high-contrast theme (its `"type"` is `hc`, `hcDark`, `hcLight`...): the agent marks
    /// use Ferrum's drawn marks there, never the vendor logos (`mark::paint`).
    pub high_contrast: bool,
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
    /// Selected plain text (the chat, text boxes): stronger than selected code, whose colours must
    /// stay readable.
    pub text_selection: Color,
    pub inactive_text_selection: Color,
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
    // ---- Ferrum's own keys; each falls back to a VS Code key ----------
    /// `ferrum.frame.background`: the area behind the floating panels.
    pub frame_bg: Color,
    /// `ferrum.panel.border`: 1 px panel outline.
    pub panel_outline: Color,
    /// `ferrum.panel.divider`: dividers inside panels.
    pub panel_divider: Color,
    /// `ferrum.surface.raised`: popups, composer, command centre.
    pub surface_raised: Color,
    /// `ferrum.surface.card`: cards inside a panel.
    pub surface_card: Color,
    /// `ferrum.surface.chip`: chips, the user's message bubble.
    pub surface_chip: Color,
    /// `ferrum.surface.active`: active nav rows, toggled title-bar buttons.
    pub surface_active: Color,
    /// `ferrum.popup.border`.
    pub popup_border: Color,
    /// `ferrum.attention.border`: a card that waits for the user.
    pub attention_border: Color,
    /// `ferrum.text.strong`: titles.
    pub text_strong: Color,
    /// `ferrum.text.subtle`: third-level text.
    pub text_subtle: Color,
    /// `ferrum.icon.subtle`: idle icons, close crosses, chevrons.
    pub icon_subtle: Color,
    /// `ferrum.accent.mark`: marks without text (Send, badge dot).
    pub accent_mark: Color,
    pub switch_on_bg: Color,
    pub switch_on_knob: Color,
    pub switch_off_bg: Color,
    pub switch_off_knob: Color,
    pub switch_off_border: Color,
    /// `ferrum.state.success` / `.warning` / `.danger` / `.info`: status text and dots.
    pub state_success: Color,
    pub state_warning: Color,
    pub state_danger: Color,
    pub state_info: Color,
    /// `terminal.ansiGreen`: the theme's own green (the Codex mark's colour, `mark::codex_fill`).
    pub term_green: Color,
    /// `ferrum.tag.*Background`: pill and tag backgrounds.
    pub tag_success_bg: Color,
    pub tag_info_bg: Color,
    pub tag_warning_bg: Color,
    pub tag_accent_bg: Color,
    /// `ferrum.agent.editingBackground` / `.editingBorder`: lines an agent is editing.
    pub agent_editing_bg: Color,
    pub agent_editing_border: Color,
    /// `ferrum.agent.readMark` / `.writeMark`: agent gutter and explorer marks.
    pub agent_read_mark: Color,
    pub agent_write_mark: Color,
    /// `ferrum.collab.participant1..8` (fallback order).
    pub participants: [Color; 8],
    pub follow_bg: Color,
    pub follow_fg: Color,
    /// `statusBarItem.warningBackground` / `.warningForeground` (Restricted Mode).
    pub status_warning_bg: Color,
    pub status_warning_fg: Color,
    /// `statusBarItem.remoteBackground` / `.remoteForeground` (the remote indicator).
    pub status_remote_bg: Color,
    pub status_remote_fg: Color,
    /// `textLink.foreground`.
    pub link_fg: Color,
    /// `button.secondaryHoverBackground`.
    pub button_secondary_hover_bg: Color,
    /// The dialog scrim: `widget.shadow` at 45 % (one `fill_rect`).
    pub scrim: Color,
    /// `ferrum.fileMark.<group>` in `FILE_MARK_GROUPS` order (resolved once).
    pub file_marks: [Color; 11],
    /// The source theme (token colors and any key not resolved above).
    pub source: Theme,
}

/// The `ferrum.fileMark.<group>` suffixes.
pub const FILE_MARK_GROUPS: [&str; 11] =
    ["rust", "config", "script", "typed", "dynamic", "systems", "web", "docs", "data", "media", "other"];

/// Participant colour `i` when the theme has no `ferrum.collab.participant*`.
const PARTICIPANT_ANSI: [usize; 8] = [4, 5, 2, 3, 6, 1, 12, 13];

/// `fg` alpha-composited over the opaque `bg`.
pub fn over(fg: Color, bg: Color) -> Color {
    let a = fg.a;
    Color { r: fg.r * a + bg.r * (1.0 - a), g: fg.g * a + bg.g * (1.0 - a), b: fg.b * a + bg.b * (1.0 - a), a: 1.0 }
}

/// WCAG 2.1 contrast ratio of two opaque colours (1.0 – 21.0).
pub fn contrast(a: Color, b: Color) -> f32 {
    fn lum(c: Color) -> f32 {
        let [r, g, b, _] = c.to_u8();
        let ch = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(r) + 0.7152 * ch(g) + 0.0722 * ch(b)
    }
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

impl UiTheme {
    pub fn new(t: Theme) -> UiTheme {
        let dark = t.kind != ThemeKind::Light;
        let d = |dk: u32, lt: u32| if dark { dk } else { lt };
        let c = |k: &str, dk: u32, lt: u32| col(&t, k, d(dk, lt));
        let fg = c("foreground", 0xccccccff, 0x3b3b3bff);
        let accent = c("focusBorder", 0x0078d4ff, 0x005fb8ff);
        // A `ferrum.*` key, else the resolved VS Code colour it falls back to.
        let fk = |k: &str, fallback: Color| col(&t, k, fallback.to_u8_hex());
        let editor_bg = c("editor.background", 0x1f1f1fff, 0xffffffff);
        let desc_fg = c("descriptionForeground", 0x9d9d9dff, 0x717171ff);
        let error_fg = c("errorForeground", 0xf85149ff, 0xe51400ff);
        let warning_fg = c("editorWarning.foreground", 0xcca700ff, 0xbf8803ff);
        let info_fg = c("editorInfo.foreground", 0x3794ffff, 0x1a85ffff);
        let widget_bg = c("editorWidget.background", 0x202020ff, 0xf8f8f8ff);
        let widget_border = c("editorWidget.border", 0x313131ff, 0xe5e5e5ff);
        let secondary_bg = c("button.secondaryBackground", 0x313131ff, 0xe5e5e5ff);
        let list_inactive_bg = c("list.inactiveSelectionBackground", 0x37373dff, 0xe4e6f1ff);
        let state_success = fk("ferrum.state.success", c("testing.iconPassed", 0x73c991ff, 0x388a34ff));
        let state_warning = fk("ferrum.state.warning", warning_fg);
        let state_danger = fk("ferrum.state.danger", error_fg);
        let state_info = fk("ferrum.state.info", info_fg);
        let tint = |k: &str, s: Color| fk(k, over(s.with_alpha(0.15), editor_bg));
        let surface_active = fk("ferrum.surface.active", list_inactive_bg);
        let participants = std::array::from_fn(|i| {
            fk(&format!("ferrum.collab.participant{}", i + 1), Color::from_u8(t.ansi(PARTICIPANT_ANSI[i])))
        });
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let mut th = UiTheme {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            frame_bg: fk("ferrum.frame.background", c("titleBar.activeBackground", 0x181818ff, 0xf8f8f8ff)),
            panel_outline: fk("ferrum.panel.border", c("sideBar.border", 0x2b2b2bff, 0xe5e5e5ff)),
            panel_divider: fk("ferrum.panel.divider", c("tab.border", 0x2b2b2bff, 0xe5e5e5ff)),
            surface_raised: fk("ferrum.surface.raised", c("quickInput.background", 0x222222ff, 0xf8f8f8ff)),
            surface_card: fk("ferrum.surface.card", widget_bg),
            surface_chip: fk("ferrum.surface.chip", secondary_bg),
            surface_active,
            popup_border: fk("ferrum.popup.border", widget_border),
            attention_border: fk("ferrum.attention.border", widget_border),
            text_strong: fk("ferrum.text.strong", c("tab.activeForeground", 0xffffffff, 0x3b3b3bff)),
            text_subtle: fk("ferrum.text.subtle", desc_fg),
            icon_subtle: fk("ferrum.icon.subtle", c("activityBar.inactiveForeground", 0x868686ff, 0x616161ff)),
            accent_mark: fk("ferrum.accent.mark", c("editorCursor.foreground", 0xaeafadff, 0x000000ff)),
            switch_on_bg: fk("ferrum.switch.onBackground", fg),
            switch_on_knob: fk("ferrum.switch.onKnob", editor_bg),
            switch_off_bg: fk("ferrum.switch.offBackground", secondary_bg),
            switch_off_knob: fk("ferrum.switch.offKnob", desc_fg),
            switch_off_border: fk("ferrum.switch.offBorder", c("input.border", 0x3c3c3cff, 0xcececeff)),
            state_success,
            state_warning,
            state_danger,
            state_info,
            term_green: Color::from_u8(t.ansi(2)),
            tag_success_bg: tint("ferrum.tag.successBackground", state_success),
            tag_info_bg: tint("ferrum.tag.infoBackground", state_info),
            tag_warning_bg: tint("ferrum.tag.warningBackground", state_warning),
            tag_accent_bg: tint("ferrum.tag.accentBackground", accent),
            agent_editing_bg: fk("ferrum.agent.editingBackground", c("editor.rangeHighlightBackground", 0xffffff0b, 0xfdff0033)),
            agent_editing_border: fk("ferrum.agent.editingBorder", accent),
            agent_read_mark: fk("ferrum.agent.readMark", info_fg),
            agent_write_mark: fk("ferrum.agent.writeMark", warning_fg),
            participants,
            follow_bg: fk("ferrum.collab.followBackground", surface_active),
            follow_fg: fk("ferrum.collab.followForeground", fg),
            status_warning_bg: c("statusBarItem.warningBackground", 0x7a6400ff, 0x725102ff),
            status_warning_fg: c("statusBarItem.warningForeground", 0xffffffff, 0xffffffff),
            status_remote_bg: c("statusBarItem.remoteBackground", 0x16825dff, 0x16825dff),
            status_remote_fg: c("statusBarItem.remoteForeground", 0xffffffff, 0xffffffff),
            link_fg: c("textLink.foreground", 0x3794ffff, 0x006ab1ff),
            button_secondary_hover_bg: col(&t, "button.secondaryHoverBackground", secondary_bg.to_u8_hex()),
            scrim: c("widget.shadow", 0x00000066, 0x00000029).with_alpha(0.45),
            name: t.name.clone(),
            dark,
            high_contrast: t.high_contrast,
            fg,
            desc_fg,
            error_fg,
            focus_border: accent,
            shadow: c("widget.shadow", 0x00000066, 0x00000029),
            icon_fg: c("icon.foreground", 0xccccccff, 0x3b3b3bff),
            editor_bg,
            editor_fg: c("editor.foreground", 0xccccccff, 0x3b3b3bff),
            line_highlight: c("editor.lineHighlightBackground", 0xffffff0a, 0x0000000a),
            line_highlight_border: c("editor.lineHighlightBorder", 0x282828ff, 0xeeeeeeff),
            selection: c("editor.selectionBackground", 0x264f78ff, 0xadd6ffff),
            inactive_selection: c("editor.inactiveSelectionBackground", 0x3a3d41ff, 0xe5ebf1ff),
            text_selection: fk("ferrum.text.selectionBackground", c("editor.selectionBackground", 0x264f78ff, 0xadd6ffff)),
            inactive_text_selection: fk("ferrum.text.inactiveSelectionBackground", c("editor.inactiveSelectionBackground", 0x3a3d41ff, 0xe5ebf1ff)),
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
            widget_bg,
            widget_fg: c("editorWidget.foreground", 0xccccccff, 0x3b3b3bff),
            widget_border,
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
            list_inactive_bg,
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
            button_secondary_bg: secondary_bg,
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
            file_marks: [Color::TRANSPARENT; 11],
            source: t,
        };
        for (i, g) in FILE_MARK_GROUPS.iter().enumerate() {
            th.file_marks[i] = th.file_mark(g);
        }
        th
    }

    /// Any workbench color key (for extensions); `default` when missing.
    pub fn get(&self, key: &str, default: Color) -> Color {
        self.source.color(key).map(Color::from_u8).unwrap_or(default)
    }

    /// `ferrum.fileMark.<group>`, else `icon.foreground`.
    pub fn file_mark(&self, group: &str) -> Color {
        self.get(&format!("ferrum.fileMark.{group}"), self.icon_fg)
    }

    /// Whether `name` (as written in settings) is the theme already shown: built-in names
    /// compare by what they stand for (`"Ferrum"` is "Ferrum Forge").
    pub fn is_named(&self, name: &str) -> bool {
        let canon = Theme::canonical_builtin_name(name).unwrap_or(name);
        self.name.eq_ignore_ascii_case(canon)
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
    let mut v: Vec<ThemeEntry> = Theme::BUILTIN_NAMES
        .iter()
        .map(|n| ThemeEntry {
            name: (*n).into(),
            path: None,
            dark: *n != "Ferrum Light",
        })
        .collect();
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

/// Load a theme by its display name. Built-in names first (`"Ferrum"` is Ferrum Forge, the
/// old look is "Ferrum Oxide"), then the user theme directory. VS Code's default theme
/// names and any unknown name fall back to the default, Ferrum Forge (Ferrum Light for a
/// name containing "light").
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
    // theme, Ferrum Forge; light names to Ferrum Light. "Ferrum Dark" and "Ferrum Oxide"
    // stay available by name.
    if name.to_ascii_lowercase().contains("light") {
        Theme::ferrum_light()
    } else {
        Theme::ferrum()
    }
}

/// `(foreground key, background key, minimum ratio)`: the pairs as theme
/// keys. Text needs 4.5, icons / marks / focus rings 3.0. A translucent background is
/// composited over `editor.background`, a translucent foreground over its background.
pub const CONTRAST_PAIRS: &[(&str, &str, f32)] = &[
    // text
    ("foreground", "editor.background", 4.5),
    ("foreground", "sideBar.background", 4.5),
    ("foreground", "ferrum.surface.raised", 4.5),
    ("foreground", "ferrum.frame.background", 4.5),
    ("editor.foreground", "editor.background", 4.5),
    ("ferrum.text.strong", "list.activeSelectionBackground", 4.5),
    ("ferrum.text.strong", "button.secondaryBackground", 4.5),
    ("descriptionForeground", "editor.background", 4.5),
    ("descriptionForeground", "sideBar.background", 4.5),
    ("descriptionForeground", "ferrum.surface.raised", 4.5),
    ("ferrum.text.subtle", "editor.background", 4.5),
    ("ferrum.text.subtle", "sideBar.background", 4.5),
    ("ferrum.text.subtle", "ferrum.surface.raised", 4.5),
    ("ferrum.text.subtle", "ferrum.frame.background", 4.5),
    ("ferrum.text.subtle", "list.activeSelectionBackground", 4.5),
    ("editorLineNumber.foreground", "editor.background", 4.5),
    ("editorLineNumber.foreground", "editor.lineHighlightBackground", 4.5),
    ("editorLineNumber.activeForeground", "editor.background", 4.5),
    ("tab.activeForeground", "tab.activeBackground", 4.5),
    ("tab.inactiveForeground", "editorGroupHeader.tabsBackground", 4.5),
    ("sideBar.foreground", "sideBar.background", 4.5),
    ("sideBarTitle.foreground", "sideBar.background", 4.5),
    ("statusBar.foreground", "statusBar.background", 4.5),
    ("titleBar.activeForeground", "titleBar.activeBackground", 4.5),
    ("input.foreground", "input.background", 4.5),
    ("input.placeholderForeground", "input.background", 4.5),
    ("quickInput.foreground", "quickInput.background", 4.5),
    ("quickInputList.focusForeground", "quickInputList.focusBackground", 4.5),
    ("menu.foreground", "menu.background", 4.5),
    ("menu.selectionForeground", "menu.selectionBackground", 4.5),
    ("button.foreground", "button.background", 4.5),
    ("button.foreground", "button.hoverBackground", 4.5),
    ("button.secondaryForeground", "button.secondaryBackground", 4.5),
    ("list.activeSelectionForeground", "list.activeSelectionBackground", 4.5),
    ("notifications.foreground", "notifications.background", 4.5),
    ("editorWidget.foreground", "editorWidget.background", 4.5),
    ("panelTitle.activeForeground", "panel.background", 4.5),
    ("terminal.foreground", "terminal.background", 4.5),
    ("textLink.foreground", "editor.background", 4.5),
    ("errorForeground", "editor.background", 4.5),
    ("ferrum.state.success", "editor.background", 4.5),
    ("ferrum.state.warning", "editor.background", 4.5),
    ("ferrum.state.danger", "editor.background", 4.5),
    ("ferrum.state.info", "editor.background", 4.5),
    // the list of running subagents
    ("foreground", "ferrum.surface.raised", 4.5),
    ("ferrum.state.warning", "ferrum.surface.raised", 4.5),
    ("ferrum.state.info", "ferrum.surface.raised", 4.5),
    ("ferrum.state.danger", "ferrum.surface.raised", 3.0),
    ("ferrum.state.success", "ferrum.tag.successBackground", 4.5),
    ("ferrum.state.info", "ferrum.tag.infoBackground", 4.5),
    ("ferrum.state.warning", "ferrum.tag.warningBackground", 4.5),
    ("ferrum.collab.followForeground", "ferrum.collab.followBackground", 4.5),
    ("statusBarItem.warningForeground", "statusBarItem.warningBackground", 4.5),
    ("statusBarItem.remoteForeground", "statusBarItem.remoteBackground", 4.5),
    // Agent Mode: a nav row's text on the selected row, the project
    // chip's label
    ("sideBar.foreground", "list.activeSelectionBackground", 4.5),
    ("sideBar.foreground", "ferrum.surface.chip", 4.5),
    // a hovered list row (the fill is faint but the text on it must still read)
    ("foreground", "list.hoverBackground", 4.5),
    ("sideBar.foreground", "list.hoverBackground", 4.5),
    // the Vault section's error lines: text contrast
    ("errorForeground", "sideBar.background", 4.5),
    // icons, marks, focus rings
    ("editorCursor.foreground", "editor.background", 3.0),
    ("ferrum.accent.mark", "editor.background", 3.0),
    ("ferrum.icon.subtle", "editor.background", 3.0),
    ("ferrum.icon.subtle", "sideBar.background", 3.0),
    ("activityBar.inactiveForeground", "activityBar.background", 3.0),
    ("focusBorder", "editor.background", 3.0),
    ("focusBorder", "sideBar.background", 3.0),
    ("ferrum.switch.onKnob", "ferrum.switch.onBackground", 3.0),
    ("ferrum.switch.offKnob", "ferrum.switch.offBackground", 3.0),
    ("ferrum.agent.readMark", "editor.background", 3.0),
    ("ferrum.agent.writeMark", "editor.background", 3.0),
    // the Vault section's state marks: mark contrast
    ("ferrum.state.success", "sideBar.background", 3.0),
    ("ferrum.state.warning", "sideBar.background", 3.0),
    // the agent marks (`mark::paint`): Claude Code's tile
    // (participant 4, its `C` cut out in the side bar's colour) and Codex's hexagon
    // (`terminal.ansiGreen`) on the side bar and every row state, and the row showing
    // through the hexagon's cut-out `>_`; a custom or terminal
    // agent's outline, chevron and glyph, on the side bar and on a selected, inactive or
    // hovered row
    ("ferrum.collab.participant4", "sideBar.background", 3.0),
    ("ferrum.collab.participant3", "sideBar.background", 3.0),
    ("sideBar.background", "ferrum.collab.participant4", 3.0),
    ("sideBar.background", "ferrum.collab.participant3", 3.0),
    ("ferrum.collab.participant8", "sideBar.background", 3.0),
    ("ferrum.collab.participant8", "list.activeSelectionBackground", 3.0),
    ("ferrum.collab.participant8", "list.inactiveSelectionBackground", 3.0),
    ("ferrum.collab.participant8", "list.hoverBackground", 3.0),
    ("ferrum.collab.participant4", "list.activeSelectionBackground", 3.0),
    ("ferrum.collab.participant3", "list.activeSelectionBackground", 3.0),
    ("ferrum.collab.participant4", "list.inactiveSelectionBackground", 3.0),
    ("ferrum.collab.participant3", "list.inactiveSelectionBackground", 3.0),
    ("ferrum.collab.participant4", "list.hoverBackground", 3.0),
    ("ferrum.collab.participant3", "list.hoverBackground", 3.0),
    ("terminal.ansiGreen", "sideBar.background", 3.0),
    ("terminal.ansiGreen", "list.activeSelectionBackground", 3.0),
    ("terminal.ansiGreen", "list.inactiveSelectionBackground", 3.0),
    ("terminal.ansiGreen", "list.hoverBackground", 3.0),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// A colour key of a built-in theme, alpha-composited over `under` when translucent.
    fn key(t: &Theme, k: &str, under: Color) -> Color {
        let c = t.color(k).map(Color::from_u8).unwrap_or_else(|| panic!("{}: no colour for {k}", t.name));
        if c.a < 1.0 { over(c, under) } else { c }
    }

    #[test]
    fn contrast_helper_matches_the_design_table() {
        let r = contrast(Color::rgb(0xF3EDE4), Color::rgb(0x0F0D0B));
        assert!((r - 16.67).abs() < 0.01, "{r}");
        let r = contrast(Color::rgb(0x938A7F), Color::rgb(0x141210));
        assert!((r - 5.50).abs() < 0.01, "{r}");
        let r = contrast(Color::rgb(0xFFF6F0), Color::rgb(0xB7410E));
        assert!((r - 5.22).abs() < 0.01, "{r}");
        assert!((contrast(Color::rgb(0), Color::rgb(0xffffff)) - 21.0).abs() < 0.01);
    }

    /// Every pair of 6.1, every syntax colour on the editor and inside a
    /// selection, and every person colour on the editor, for each built-in theme.
    #[test]
    fn theme_contrast() {
        let mut failures = Vec::new();
        for name in Theme::BUILTIN_NAMES {
            let t = Theme::builtin(name).expect("built in");
            let ed = key(&t, "editor.background", Color::rgb(0));
            for (fg, bg, min) in CONTRAST_PAIRS {
                let b = key(&t, bg, ed);
                let f = key(&t, fg, b);
                let r = contrast(f, b);
                if r < *min {
                    failures.push(format!("{name}: {fg} on {bg} = {r:.2} < {min}"));
                }
            }
            let sel = key(&t, "editor.selectionBackground", ed);
            for rule in t.token_rules() {
                let Some(fg) = rule.foreground else { continue };
                let f = Color::from_u8(fg);
                for (what, b) in [("editor", ed), ("selection", sel)] {
                    let r = contrast(over(f, b), b);
                    if r < 4.5 {
                        failures.push(format!("{name}: token {:?} on {what} = {r:.2} < 4.5", rule.scopes));
                    }
                }
            }
            // selected plain text: seen on the background, and readable
            for k in ["ferrum.text.selectionBackground", "terminal.selectionBackground"] {
                let b = key(&t, k, ed);
                let (seen, read) = (contrast(b, ed), contrast(key(&t, "editor.foreground", b), b));
                if seen < 1.5 || read < 4.5 {
                    failures.push(format!("{name}: {k}: {seen:.2} on the editor (at least 1.5), its text {read:.2} (at least 4.5)"));
                }
            }
            for i in 1..=8 {
                let k = format!("ferrum.collab.participant{i}");
                let r = contrast(key(&t, &k, ed), ed);
                if r < 3.0 {
                    failures.push(format!("{name}: {k} on editor = {r:.2} < 3.0"));
                }
            }
            for g in FILE_MARK_GROUPS {
                let k = format!("ferrum.fileMark.{g}");
                let side = key(&t, "sideBar.background", ed);
                let r = contrast(key(&t, &k, side), side);
                if r < 3.0 {
                    failures.push(format!("{name}: {k} on side bar = {r:.2} < 3.0"));
                }
            }
        }
        assert!(failures.is_empty(), "{} contrast failures:\n{}", failures.len(), failures.join("\n"));
    }

    /// A hovered list row can be seen: its fill stands at least 1.12 : 1 off the editor and the side bar
    /// (Agent Mode's nav is the side bar) and is not the colour of a selected or of a tab row. Where the
    /// fill is translucent it is composited over each background in turn.
    #[test]
    fn the_list_hover_can_be_seen_in_every_builtin_theme() {
        let mut failures = Vec::new();
        for name in Theme::BUILTIN_NAMES {
            let t = Theme::builtin(name).expect("built in");
            let ed = key(&t, "editor.background", Color::rgb(0));
            for bg_key in ["editor.background", "sideBar.background"] {
                let bg = key(&t, bg_key, ed);
                let hover = key(&t, "list.hoverBackground", bg);
                let r = contrast(hover, bg);
                if r < 1.12 {
                    failures.push(format!("{name}: list.hoverBackground on {bg_key} = {r:.3} < 1.12"));
                }
                for other in ["list.activeSelectionBackground", "list.inactiveSelectionBackground", "tab.activeBackground"] {
                    if hover.to_u8() == key(&t, other, bg).to_u8() {
                        failures.push(format!("{name}: list.hoverBackground is {other} on {bg_key}"));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The list states step away from the background in order: background, hover, inactive selection,
    /// active selection; each step at least this far (Forge and Light 1.07; Dark and Oxide are held at what
    /// they measure today, Oxide's selection step being the weakest at 1.039) on the editor and the side bar.
    #[test]
    fn list_hover_and_selections_step_in_order_in_every_builtin_theme() {
        const FLOORS: &[(&str, [f32; 3])] = &[("Ferrum Forge", [1.07; 3]), ("Ferrum Light", [1.07; 3]), ("Ferrum Dark", [1.12, 1.08, 1.03]), ("Ferrum Oxide", [1.12, 1.08, 1.03])];
        let mut failures = Vec::new();
        for name in Theme::BUILTIN_NAMES {
            let t = Theme::builtin(name).expect("built in");
            let floor = FLOORS.iter().find(|(n, _)| *n == t.name).unwrap_or_else(|| panic!("no floor for {}", t.name)).1;
            let ed = key(&t, "editor.background", Color::rgb(0));
            for bg_key in ["editor.background", "sideBar.background"] {
                let bg = key(&t, bg_key, ed);
                let steps: Vec<Color> = ["list.hoverBackground", "list.inactiveSelectionBackground", "list.activeSelectionBackground"].iter().map(|k| key(&t, k, bg)).collect();
                let (hover, inactive, active) = (steps[0], steps[1], steps[2]);
                // the same side of the background, farther at each step
                if !(contrast(hover, bg) < contrast(inactive, bg) && contrast(inactive, bg) < contrast(active, bg)) {
                    failures.push(format!("{}: on {bg_key} the order background < hover < inactive < active is broken", t.name));
                }
                for (what, a, b, min) in [("background to hover", bg, hover, floor[0]), ("hover to inactive selection", hover, inactive, floor[1]), ("inactive to active selection", inactive, active, floor[2])] {
                    let r = contrast(a, b);
                    if r < min {
                        failures.push(format!("{}: {what} on {bg_key} = {r:.3} < {min}", t.name));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A chip and a badge stay visible on a hovered list row and on the editor and the side bar. Forge and
    /// Light: at least 1.07 from the hover and 1.12 from either background. Dark and Oxide are held at what
    /// they measure today (their chip is the same translucent white as the hover: 1.0; Oxide's badge is the
    /// weakest, 2.79 from the hover).
    #[test]
    fn chips_and_badges_stay_visible_on_a_hovered_row_in_every_builtin_theme() {
        // (chip from hover, chip from background, badge from hover, badge from background)
        const FLOORS: &[(&str, [f32; 4])] = &[("Ferrum Forge", [1.07, 1.12, 1.07, 1.12]), ("Ferrum Light", [1.07, 1.12, 1.07, 1.12]), ("Ferrum Dark", [1.0, 1.15, 5.9, 6.9]), ("Ferrum Oxide", [1.0, 1.15, 2.7, 3.2])];
        let mut failures = Vec::new();
        for name in Theme::BUILTIN_NAMES {
            let t = Theme::builtin(name).expect("built in");
            let floor = FLOORS.iter().find(|(n, _)| *n == t.name).unwrap_or_else(|| panic!("no floor for {}", t.name)).1;
            let ed = key(&t, "editor.background", Color::rgb(0));
            for bg_key in ["editor.background", "sideBar.background"] {
                let bg = key(&t, bg_key, ed);
                let hover = key(&t, "list.hoverBackground", bg);
                for (what, k, from_hover, from_bg) in [("chip", "ferrum.surface.chip", floor[0], floor[1]), ("badge", "badge.background", floor[2], floor[3])] {
                    let c = key(&t, k, bg);
                    let (rh, rb) = (contrast(c, hover), contrast(c, bg));
                    if rh < from_hover {
                        failures.push(format!("{}: {what} on the hovered row ({bg_key}) = {rh:.3} < {from_hover}", t.name));
                    }
                    if rb < from_bg {
                        failures.push(format!("{}: {what} on {bg_key} = {rb:.3} < {from_bg}", t.name));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// `ferrum.surface.active` (the active nav row, toggled title buttons) steps off the hover and off both
    /// backgrounds like the inactive selection it matches: Forge and Light at least 1.07 from the hover and
    /// 1.12 from the editor and side bar; Dark and Oxide held at what they measure today (1.083 / 1.26).
    #[test]
    fn the_active_surface_stays_apart_from_the_hover_in_every_builtin_theme() {
        const FLOORS: &[(&str, [f32; 2])] = &[("Ferrum Forge", [1.07, 1.12]), ("Ferrum Light", [1.07, 1.12]), ("Ferrum Dark", [1.08, 1.2]), ("Ferrum Oxide", [1.08, 1.2])];
        let mut failures = Vec::new();
        for name in Theme::BUILTIN_NAMES {
            let t = Theme::builtin(name).expect("built in");
            let floor = FLOORS.iter().find(|(n, _)| *n == t.name).unwrap_or_else(|| panic!("no floor for {}", t.name)).1;
            let ed = key(&t, "editor.background", Color::rgb(0));
            for bg_key in ["editor.background", "sideBar.background"] {
                let bg = key(&t, bg_key, ed);
                let hover = key(&t, "list.hoverBackground", bg);
                let active = key(&t, "ferrum.surface.active", bg);
                let (rh, rb) = (contrast(active, hover), contrast(active, bg));
                if rh < floor[0] {
                    failures.push(format!("{}: ferrum.surface.active from the hover on {bg_key} = {rh:.3} < {}", t.name, floor[0]));
                }
                if rb < floor[1] {
                    failures.push(format!("{}: ferrum.surface.active on {bg_key} = {rb:.3} < {}", t.name, floor[1]));
                }
                // darker than the hover in Light, lighter in the dark themes: the same side as the selections
                if contrast(active, bg) <= contrast(hover, bg) {
                    failures.push(format!("{}: ferrum.surface.active is not past the hover on {bg_key}", t.name));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Dim text that list rows paint (ignored files, key labels) holds 4.5 : 1 on the active selection in
    /// Forge and Light. (Dark and Oxide paint ignored files in a deliberately dim blue-grey and are not in
    /// the shared pair table for this reason.)
    #[test]
    fn dim_list_text_holds_on_the_active_selection_in_forge_and_light() {
        let mut failures = Vec::new();
        for name in ["Ferrum Forge", "Ferrum Light"] {
            let t = Theme::builtin(name).expect("built in");
            let sel = key(&t, "list.activeSelectionBackground", Color::rgb(0));
            for k in ["gitDecoration.ignoredResourceForeground", "keybindingLabel.foreground"] {
                let r = contrast(key(&t, k, sel), sel);
                if r < 4.5 {
                    failures.push(format!("{name}: {k} on list.activeSelectionBackground = {r:.2} < 4.5"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn ferrum_keys_fall_back_for_themes_without_them() {
        let src = r##"{ "name": "Plain", "type": "dark", "colors": {
            "editor.background": "#101010", "titleBar.activeBackground": "#202020",
            "descriptionForeground": "#909090", "editorCursor.foreground": "#ff0000",
            "editorWarning.foreground": "#ddbb00", "terminal.ansiBlue": "#0000ff" } }"##;
        let th = UiTheme::new(Theme::from_json_str(src).expect("theme"));
        assert_eq!(th.frame_bg, Color::rgb(0x202020));
        assert_eq!(th.text_subtle, Color::rgb(0x909090));
        assert_eq!(th.accent_mark, Color::rgb(0xff0000));
        assert_eq!(th.state_warning, Color::rgb(0xddbb00));
        assert_eq!(th.agent_write_mark, Color::rgb(0xddbb00));
        assert_eq!(th.participants[0], Color::rgb(0x0000ff), "the participant order starts with ANSI blue");
        assert_eq!(th.file_mark("rust"), th.icon_fg);
        // 15 % of the state colour over the editor.
        let expect = over(Color::rgb(0xddbb00).with_alpha(0.15), Color::rgb(0x101010));
        assert_eq!(th.tag_warning_bg.to_u8(), expect.to_u8());
        // And a built-in theme's own values win.
        let f = UiTheme::new(Theme::ferrum_forge());
        assert_eq!(f.frame_bg, Color::rgb(0x0F0D0B));
        assert_eq!(f.file_mark("rust"), Color::rgb(0xD08A5A));
        assert_eq!(f.participants[2], Color::rgb(0x7DB3D9));
    }

    #[test]
    fn theme_names() {
        let names: Vec<String> = list_themes().into_iter().filter(|e| e.path.is_none()).map(|e| e.name).collect();
        assert_eq!(names, ["Ferrum Forge", "Ferrum Light", "Ferrum Oxide", "Ferrum Dark"]);
        assert_eq!(load_theme("Ferrum").name, "Ferrum Forge");
        assert_eq!(load_theme("Default Dark Modern").name, "Ferrum Forge");
        assert_eq!(load_theme("Default Light Modern").name, "Ferrum Light");
        assert_eq!(load_theme("Ferrum Oxide").name, "Ferrum Oxide");
        let f = UiTheme::new(load_theme("Ferrum"));
        assert!(f.is_named("Ferrum") && f.is_named("ferrum forge") && !f.is_named("Ferrum Oxide"));
    }
}
