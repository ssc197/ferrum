//! The settings schema: names, descriptions, types and categories for the Settings editor.
//! `settings::default_settings` stays the source of the default
//! values; a test checks that every default has a definition here and the reverse. A *front*
//! entry ([`SettingDef::front`]) is the exception: it has no default and no value in any
//! settings file; the Settings editor shows the state it fronts and a change runs that state's
//! own steps.

use serde_json::Value;

/// The Settings editor's navigation, in order ("Commonly used" is the `common` flag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Appearance,
    Editor,
    Agents,
    Collaboration,
    Files,
    Terminal,
    SourceControl,
    Remote,
}

impl Category {
    pub const ALL: [Category; 8] = [
        Category::Appearance,
        Category::Editor,
        Category::Agents,
        Category::Collaboration,
        Category::Files,
        Category::Terminal,
        Category::SourceControl,
        Category::Remote,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Appearance => "Appearance",
            Category::Editor => "Editor",
            Category::Agents => "Agents",
            Category::Collaboration => "Collaboration",
            Category::Files => "Files & recovery",
            Category::Terminal => "Terminal",
            Category::SourceControl => "Source control",
            Category::Remote => "Remote",
        }
    }

    /// The id used in dump-state and `@category:` (`"files"`).
    pub fn id(self) -> &'static str {
        match self {
            Category::Appearance => "appearance",
            Category::Editor => "editor",
            Category::Agents => "agents",
            Category::Collaboration => "collaboration",
            Category::Files => "files",
            Category::Terminal => "terminal",
            Category::SourceControl => "scm",
            Category::Remote => "remote",
        }
    }
}

/// How a setting is edited.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Bool,
    Number { min: f64, max: f64, step: f64 },
    Text,
    /// (value, description) pairs, shown in a menu.
    Enum(&'static [(&'static str, &'static str)]),
    /// A short enum shown as a segmented control.
    Segmented(&'static [(&'static str, &'static str)]),
    /// `workbench.colorTheme`: theme cards.
    Theme,
    /// Objects and arrays: edited in settings.json.
    Json,
}

/// Which files may set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Both,
    /// Read from the user layer only, in every folder (Ferrum's `trust::USER_ONLY_KEYS` and
    /// the agent settings): not listed in the Workspace scope.
    UserOnly,
}

#[derive(Clone, Copy, Debug)]
pub struct SettingDef {
    pub key: &'static str,
    pub category: Category,
    /// A plain name that replaces the derived "Editor: Font Size" (empty: derived).
    pub title: &'static str,
    pub description: &'static str,
    pub kind: Kind,
    pub scope: Scope,
    /// Listed under "Commonly used".
    pub common: bool,
    /// What an enum value is called in the Settings editor, where it differs from the value
    /// (the value is what is stored: old settings keep working).
    pub labels: &'static [(&'static str, &'static str)],
    /// A front for something that is not a setting (the vault's protection): never read from
    /// or written to a settings file, no default; the Settings editor asks the app for its value,
    /// its choices and what a change does.
    pub front: bool,
}

/// "Protect the Vault with": a front for the vault's actual protection (its file's form).
pub const VAULT_PROTECTION: &str = "ferrum.vault.protection";

const fn d(key: &'static str, category: Category, description: &'static str, kind: Kind) -> SettingDef {
    SettingDef { key, category, title: "", description, kind, scope: Scope::Both, common: false, labels: &[], front: false }
}

impl SettingDef {
    const fn titled(mut self, t: &'static str) -> SettingDef {
        self.title = t;
        self
    }
    const fn common(mut self) -> SettingDef {
        self.common = true;
        self
    }
    const fn user_only(mut self) -> SettingDef {
        self.scope = Scope::UserOnly;
        self
    }
    const fn front(mut self) -> SettingDef {
        self.front = true;
        self
    }
    const fn labeled(mut self, labels: &'static [(&'static str, &'static str)]) -> SettingDef {
        self.labels = labels;
        self
    }

    /// The name the Settings editor shows for the enum value `v` (the value itself unless
    /// it has a label).
    pub fn display_value<'a>(&self, v: &'a str) -> &'a str {
        self.labels.iter().find(|(k, _)| *k == v).map(|(_, l)| *l).unwrap_or(v)
    }

    /// The title shown: the override, else derived from the key as VS Code does
    /// ("editor.minimap.enabled" -> "Editor › Minimap: Enabled").
    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.to_string();
        }
        derived_title(self.key)
    }

    /// The enum's choices, if it is one.
    pub fn choices(&self) -> &'static [(&'static str, &'static str)] {
        match self.kind {
            Kind::Enum(c) | Kind::Segmented(c) => c,
            _ => &[],
        }
    }
}

/// "fontSize" -> "Font Size", "autoSaveDelay" -> "Auto Save Delay".
fn words(seg: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for (i, ch) in seg.chars().enumerate() {
        if ch.is_uppercase() && prev_lower {
            out.push(' ');
        }
        if i == 0 || out.ends_with(' ') { out.extend(ch.to_uppercase()) } else { out.push(ch) }
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out
}

/// VS Code's derived title of `key`.
pub fn derived_title(key: &str) -> String {
    let parts: Vec<&str> = key.split('.').collect();
    match parts.as_slice() {
        [] => String::new(),
        [one] => words(one),
        [prefix @ .., last] => format!("{}: {}", prefix.iter().map(|p| words(p)).collect::<Vec<_>>().join(" \u{203A} "), words(last)),
    }
}

use Category::*;
use Kind::*;

const ON_OFF_WRAP: &[(&str, &str)] = &[
    ("off", "Lines never wrap."),
    ("on", "Lines wrap at the viewport width."),
    ("wordWrapColumn", "Lines wrap at Word Wrap Column."),
    ("bounded", "Lines wrap at the smaller of the viewport and Word Wrap Column."),
];
const AUTO_SAVE: &[(&str, &str)] = &[
    ("off", "An editor with changes is never saved automatically."),
    ("afterDelay", "Saved after Auto Save Delay."),
    ("onFocusChange", "Saved when the editor loses focus."),
    ("onWindowChange", "Saved when the window loses focus."),
];
const DENSITY: &[(&str, &str)] = &[("compact", "Compact"), ("comfortable", "Comfortable"), ("spacious", "Spacious")];

/// Every setting the Settings editor shows.
pub static SCHEMA: &[SettingDef] = &[
    // ---- Appearance
    d("workbench.colorTheme", Appearance, "The colour theme of the workbench and the editor.", Theme).titled("Colour theme").common(),
    d("editor.fontSize", Appearance, "The font size of the editor in pixels.", Number { min: 6.0, max: 100.0, step: 0.5 }).titled("Editor font size").common(),
    d("ferrum.density", Appearance, "How much room rows, tabs and bars take.", Segmented(DENSITY)).titled("Density").common(),
    d("editor.minimap.enabled", Appearance, "Show the minimap at the side of the editor.", Bool).titled("Minimap").common(),
    d("window.zoomLevel", Appearance, "The zoom level of the window: 0 is 100 %, each step above or below is 20 % larger or smaller.", Number { min: -5.0, max: 8.0, step: 1.0 }),
    d(
        "ferrum.window.renderer",
        Appearance,
        "Which renderer draws the window. Takes effect the next time Ferrum starts.",
        Enum(&[
            ("auto", "Ferrum chooses: the CPU renderer on Windows and in WSL, the GPU renderer on Linux with a graphics driver."),
            ("cpu", "Always the CPU renderer. Needs no graphics driver."),
            ("gpu", "The GPU renderer. Uses more memory; falls back to the CPU renderer if it cannot start."),
        ]),
    )
    .titled("Renderer")
    .labeled(&[("auto", "Auto"), ("cpu", "CPU"), ("gpu", "GPU")])
    .user_only(),
    d("window.commandCenter", Appearance, "Show the search box (command centre) in the title bar.", Bool),
    d("breadcrumbs.enabled", Appearance, "Show the breadcrumb row above the editor.", Bool),
    d("workbench.layoutControl.enabled", Appearance, "Show the layout buttons in the title bar.", Bool),
    d(
        "workbench.startupEditor",
        Appearance,
        "What an empty window shows.",
        Enum(&[("welcomePage", "The welcome page."), ("none", "The compact page with the shortcuts.")]),
    ),
    d("workbench.hover.delay", Appearance, "How long the pointer rests on an item before its tooltip appears, in milliseconds.", Number { min: 0.0, max: 10000.0, step: 1.0 }),
    d("workbench.iconTheme", Appearance, "The file icon theme (Ferrum draws its own file marks; kept for VS Code settings).", Text),
    d(
        "workbench.sideBar.location",
        Appearance,
        "Where the primary side bar is.",
        Enum(&[("left", "At the left of the editor."), ("right", "At the right of the editor.")]),
    ),
    // ---- Editor
    d("editor.fontFamily", Editor, "The font family of the editor.", Text).common(),
    d("editor.fontWeight", Editor, "The font weight of the editor.", Enum(&[("normal", "Regular."), ("bold", "Bold.")])),
    d("editor.lineHeight", Editor, "Line height: 0 is automatic, below 8 a multiple of the font size, from 8 pixels.", Number { min: 0.0, max: 150.0, step: 0.01 }),
    d("editor.tabSize", Editor, "The number of spaces a tab is equal to.", Number { min: 1.0, max: 16.0, step: 1.0 }).common(),
    d("editor.insertSpaces", Editor, "Insert spaces when pressing Tab.", Bool),
    d("editor.detectIndentation", Editor, "Detect Tab Size and Insert Spaces from the file's contents.", Bool),
    d("editor.wordWrap", Editor, "How lines wrap.", Enum(ON_OFF_WRAP)).common(),
    d("editor.wordWrapColumn", Editor, "The column lines wrap at when Word Wrap is wordWrapColumn or bounded.", Number { min: 1.0, max: 10000.0, step: 1.0 }),
    d(
        "editor.wrappingIndent",
        Editor,
        "The indentation of wrapped lines.",
        Enum(&[("none", "No indentation."), ("same", "The indentation of the line."), ("indent", "One more level."), ("deepIndent", "Two more levels.")]),
    ),
    d("editor.folding", Editor, "Allow folding of regions.", Bool),
    d("editor.foldingStrategy", Editor, "How folding regions are found.", Enum(&[("auto", "From the language."), ("indentation", "From indentation.")])),
    d(
        "editor.showFoldingControls",
        Editor,
        "When the folding chevrons in the gutter are shown.",
        Enum(&[("always", "Always."), ("never", "Never."), ("mouseover", "While the pointer is over the gutter.")]),
    ),
    d("editor.foldingHighlight", Editor, "Highlight folded regions.", Bool),
    d("editor.foldingMaximumRegions", Editor, "The largest number of folding regions.", Number { min: 10.0, max: 65000.0, step: 1.0 }),
    d("editor.minimap.side", Editor, "The side of the editor the minimap is on.", Enum(&[("right", "Right."), ("left", "Left.")])),
    d("editor.minimap.renderCharacters", Editor, "Draw the characters of a line instead of blocks.", Bool),
    d("editor.minimap.maxColumn", Editor, "The widest line the minimap draws, in columns.", Number { min: 1.0, max: 10000.0, step: 1.0 }),
    d("editor.minimap.scale", Editor, "The scale of the minimap's content.", Number { min: 1.0, max: 3.0, step: 1.0 }),
    d("editor.minimap.showSlider", Editor, "When the minimap's slider is shown.", Enum(&[("always", "Always."), ("mouseover", "While the pointer is over the minimap.")])),
    d(
        "editor.minimap.size",
        Editor,
        "How the minimap is sized.",
        Enum(&[("proportional", "The scale of the editor."), ("fill", "Stretched to the editor's height."), ("fit", "Shrunk to fit the editor's height.")]),
    ),
    d(
        "editor.inlayHints.enabled",
        Editor,
        "Show inlay hints from the language server.",
        Enum(&[("on", "Shown."), ("off", "Hidden."), ("onUnlessPressed", "Shown, hidden while Ctrl+Alt is held."), ("offUnlessPressed", "Hidden, shown while Ctrl+Alt is held.")]),
    ),
    d(
        "editor.lineNumbers",
        Editor,
        "How line numbers are shown.",
        Enum(&[("on", "Line numbers."), ("off", "No line numbers."), ("relative", "Distance from the caret's line."), ("interval", "Every 10 lines.")]),
    ),
    d(
        "editor.renderWhitespace",
        Editor,
        "Where whitespace characters are drawn.",
        Enum(&[("none", "Nowhere."), ("boundary", "Except single spaces between words."), ("selection", "In the selection."), ("trailing", "At the end of lines."), ("all", "Everywhere.")]),
    ),
    d(
        "editor.cursorBlinking",
        Editor,
        "How the caret blinks.",
        Enum(&[("blink", "Blinks."), ("smooth", "Blinks smoothly."), ("phase", "Fades."), ("expand", "Expands."), ("solid", "Never blinks.")]),
    ),
    d(
        "editor.cursorStyle",
        Editor,
        "The shape of the caret.",
        Enum(&[("line", "A thin line."), ("block", "A block."), ("underline", "An underline."), ("line-thin", "A thinner line."), ("block-outline", "An outlined block."), ("underline-thin", "A thin underline.")]),
    ),
    d("editor.rulers", Editor, "Vertical rulers at these columns.", Json),
    d("editor.formatOnSave", Editor, "Format a file when it is saved.", Bool).common(),
    d("editor.smoothScrolling", Editor, "Animate scrolling of the editor.", Bool),
    d("editor.guides.indentation", Editor, "Draw indentation guides.", Bool),
    d("editor.quickSuggestions", Editor, "Show suggestions while typing.", Bool),
    // ---- Agents (read from the user settings only)
    d(
        "ferrum.startupMode",
        Agents,
        "How Ferrum starts: the IDE, Agent Mode, or ask.",
        Segmented(&[("ide", "The IDE."), ("agent", "Agent Mode: a chat-first window."), ("ask", "Ask at the next start.")]),
    )
    .titled("Start in")
    .labeled(&[("ide", "IDE"), ("agent", "Agent Mode"), ("ask", "Ask")])
    .user_only(),
    d(
        "ferrum.agentMode.scratchHost",
        Agents,
        "Where chats without a project run: \"auto\" (this machine when an added agent is installed here, otherwise the WSL distribution where one is), \"local\", or a host such as \"wsl+Ubuntu\".",
        Text,
    )
    .titled("Chats without a project run on")
    .user_only(),
    d("ferrum.agent.enabled", Agents, "Allow AI agents in Ferrum.", Bool).user_only(),
    d("ferrum.features.agents", Agents, "Agents. Also in the Extensions view, Built-in section.", Bool).user_only(),
    d("ferrum.features.terminalAgents", Agents, "Terminal in chat (needs Agents). Also in the Extensions view, Built-in section.", Bool).user_only(),
    d("ferrum.features.vault", Agents, "Vault. Also in the Extensions view, Built-in section.", Bool).user_only(),
    // (the user's switch for an agent's key proposals; user layer only, so a
    // workspace file an agent can write never turns it on or off)
    d(
        VAULT_PROTECTION,
        Agents,
        "How the vault's key is protected. This shows the vault as it is and is not saved in settings.json; choosing another starts the same steps as the Vault view (a confirmation, your answers, a recovery key for Windows Hello).",
        Enum(&[
            ("credentialManager", "Kept in Windows Credential Manager: any program running as you can read it."),
            ("passphrase", "A passphrase you type the first time the vault is needed each time Ferrum runs."),
            ("windowsHello", "Windows Hello (PIN, face or fingerprint), with a recovery key."),
        ]),
    )
    .titled("Protect the Vault with")
    .labeled(&[("credentialManager", "Credential Manager"), ("passphrase", "Passphrase"), ("windowsHello", "Windows Hello")])
    .user_only()
    .front(),
    d("ferrum.vault.agentsProposeKeys", Agents, "An agent can propose a key setup in the chat. You check it and type the key yourself; the agent never sees it.", Bool).titled("Agents may propose keys").user_only(),
    d("ferrum.features.collaboration", Collaboration, "Collaboration. Also in the Extensions view, Built-in section.", Bool).user_only(),
    d("ferrum.features.remote", Remote, "Remote development. Also in the Extensions view, Built-in section.", Bool).user_only(),
    d("ferrum.features.languageServers", Editor, "Language servers. Also in the Extensions view, Built-in section.", Bool).user_only(),
    d(
        "ferrum.agent.follow",
        Agents,
        "How following the agent's edits starts in a new window.",
        Enum(&[("off", "Off."), ("side", "In a group beside the editor."), ("peek", "In the active group.")]),
    )
    .user_only(),
    d(
        "ferrum.agent.claude.defaultMode",
        Agents,
        "The mode new Claude Code chats start in.",
        Enum(&[("ask", "Manual: asks before edits and commands."), ("auto-edit", "Edit without asking."), ("auto", "Auto."), ("plan", "Plan only.")]),
    )
    .user_only()
    .labeled(&[("ask", "Manual"), ("auto-edit", "Auto-edit"), ("auto", "Auto"), ("plan", "Plan")]),
    d(
        "ferrum.agent.codex.defaultMode",
        Agents,
        "The mode new Codex chats start in.",
        Enum(&[("read-only", "Read only."), ("ask", "Manual: asks before edits and commands."), ("auto-edit", "Edit without asking."), ("auto-sandboxed", "Auto, in the sandbox.")]),
    )
    .user_only()
    .labeled(&[("read-only", "Read-only"), ("ask", "Manual"), ("auto-edit", "Auto-edit"), ("auto-sandboxed", "Auto (sandboxed)")]),
    d("ferrum.agent.openFileTool", Agents, "Let Claude Code open a file in Ferrum for you to see (an editor tab, or the side pane in Agent Mode). It never changes the file; files outside the project folder open read-only.", Bool).user_only(),
    d("ferrum.agent.claude.promptSuggestions", Agents, "Show a suggested next message in the empty message box after Claude Code answers; Tab puts it in the box. Claude Code writes it, which uses a little of your plan. Applies to chats started afterwards; turning it off hides it at once.", Bool).titled("Suggest the next message").user_only(),
    d("ferrum.agent.vendorLogos", Agents, "Show Claude Code and Codex with their own logos. When off, Ferrum's drawn marks are used.", Bool).user_only(),
    d("ferrum.agent.claude.allowPersistentRules", Agents, "Keep an \"Always allow\" rule Claude Code would save beyond the session.", Bool).user_only(),
    d("ferrum.agent.handoff.confirm", Agents, "Ask before an automatic handoff.", Bool).user_only(),
    // ---- Collaboration (user settings only)
    d("ferrum.collab.userName", Collaboration, "The name the other participants see (empty: your Git user name).", Text).user_only(),
    // ---- Files & recovery
    d("files.autoSave", Files, "When editors with changes are saved automatically.", Enum(AUTO_SAVE)).common(),
    d("files.autoSaveDelay", Files, "The delay in milliseconds after which an editor with changes is saved (Auto Save afterDelay).", Number { min: 0.0, max: 3_600_000.0, step: 1.0 }),
    d("files.eol", Files, "The default end of line character.", Enum(&[("auto", "From the operating system."), ("\n", "LF"), ("\r\n", "CRLF")])),
    d("files.enableTrash", Files, "Move deleted files to the trash instead of deleting them.", Bool),
    d("files.trimTrailingWhitespace", Files, "Trim trailing whitespace when saving.", Bool),
    d("files.insertFinalNewline", Files, "Insert a final newline when saving.", Bool),
    d("files.simpleDialog.enable", Files, "Use Ferrum's own file dialogs instead of the system's.", Bool),
    d("files.exclude", Files, "Glob patterns of files and folders the explorer and search leave out.", Json),
    d("search.exclude", Files, "Glob patterns search leaves out (in addition to Files: Exclude).", Json),
    d("search.useIgnoreFiles", Files, "Respect .gitignore and .ignore files when searching.", Bool),
    d("explorer.confirmDelete", Files, "Ask before deleting a file.", Bool),
    d("explorer.confirmDragAndDrop", Files, "Ask before moving files by drag and drop.", Bool),
    d(
        "ferrum.components.source",
        Files,
        "Where Ferrum downloads its components from: empty for the official release page, or a mirror URL or a folder. Every file is checked against the checksum built into Ferrum.",
        Text,
    )
    .user_only(),
    d("ferrum.journal.enabled", Files, "Keep unsaved changes in a crash-recovery journal.", Bool),
    // ---- Terminal
    d("terminal.integrated.fontSize", Terminal, "The font size of the terminal in pixels.", Number { min: 6.0, max: 100.0, step: 0.5 }),
    d("terminal.integrated.fontFamily", Terminal, "The font family of the terminal (empty: the editor's).", Text),
    d("terminal.integrated.shell.linux", Terminal, "The shell the terminal starts on Linux (empty: the default profile).", Text),
    d("terminal.integrated.defaultProfile.linux", Terminal, "The terminal profile used on Linux.", Text),
    d("terminal.integrated.scrollback", Terminal, "The number of lines the terminal keeps.", Number { min: 0.0, max: 1_000_000.0, step: 1.0 }),
    d("terminal.integrated.cursorStyle", Terminal, "The shape of the terminal's cursor.", Enum(&[("block", "A block."), ("line", "A line."), ("underline", "An underline.")])),
    d("terminal.integrated.cursorBlinking", Terminal, "Blink the terminal's cursor.", Bool),
    d("terminal.integrated.copyOnSelection", Terminal, "Copy text selected in the terminal to the clipboard.", Bool),
    d(
        "ferrum.terminal.ctrlCopyPaste",
        Terminal,
        "Ctrl+C copies when text is selected in the terminal, and Ctrl+V pastes text. Otherwise both keys go to the program.",
        Enum(&[("auto", "On in Windows, off elsewhere."), ("on", "On."), ("off", "Off: the program always gets both keys.")]),
    )
    .user_only(),
    // ---- Source control
    d("git.confirmSync", SourceControl, "Ask before synchronising with the remote.", Bool),
    d("git.rebaseWhenSync", SourceControl, "Rebase instead of merging when synchronising.", Bool),
    d("git.autofetch", SourceControl, "Fetch from the remote periodically.", Bool),
    d("git.autofetchPeriod", SourceControl, "Seconds between automatic fetches.", Number { min: 1.0, max: 86400.0, step: 1.0 }),
    d("git.agentWorktrees.sizeReminder", SourceControl, "Show a status bar reminder and send a notification when agent worktrees use more than this many gigabytes (0 turns it off).", Number { min: 0.0, max: 100000.0, step: 0.1 }),
    d("git.showActionButton", SourceControl, "Which action buttons the Source Control view shows.", Json),
    // ---- Remote
    d("ferrum.dialogs.wslWindowsPicker", Remote, "In WSL, use the Windows file dialogs.", Bool),
];

/// The definition of `key`.
pub fn find(key: &str) -> Option<&'static SettingDef> {
    SCHEMA.iter().find(|d| d.key == key)
}

/// Does `v` fit `def`'s type? (A value that does not is shown as its default.)
pub fn value_fits(def: &SettingDef, v: &Value) -> bool {
    match def.kind {
        Kind::Bool => v.is_boolean(),
        Kind::Number { .. } => v.is_number(),
        Kind::Text => v.is_string() || v.is_null(),
        Kind::Enum(c) | Kind::Segmented(c) => v.as_str().is_some_and(|s| c.iter().any(|(k, _)| *k == s)),
        Kind::Theme => v.is_string(),
        Kind::Json => true,
    }
}

/// Parse a number typed into a Number field: `Err` says why it is not written.
pub fn parse_number(def: &SettingDef, text: &str) -> Result<f64, String> {
    let Kind::Number { min, max, step } = def.kind else { return Err("not a number setting".into()) };
    let v: f64 = text.trim().parse().map_err(|_| "Value must be a number.".to_string())?;
    if !v.is_finite() {
        return Err("Value must be a number.".into());
    }
    if v < min {
        return Err(format!("Value must be greater than or equal to {min}."));
    }
    if v > max {
        return Err(format!("Value must be less than or equal to {max}."));
    }
    if step >= 1.0 && v.fract() != 0.0 {
        return Err("Value must be an integer.".into());
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::default_settings;

    #[test]
    fn every_default_has_a_definition_and_the_reverse() {
        let d = default_settings();
        let map = d.as_object().unwrap();
        for k in map.keys() {
            assert!(find(k).is_some(), "{k} has a default but no SettingDef");
        }
        for def in SCHEMA.iter().filter(|d| !d.front) {
            assert!(map.contains_key(def.key), "{} has a SettingDef but no default", def.key);
        }
    }

    /// A front entry is the vault's protection only, and it has no default: nothing can store a
    /// value that disagrees with the vault file.
    #[test]
    fn the_only_front_entry_is_the_vault_protection_and_it_has_no_default() {
        let fronts: Vec<&str> = SCHEMA.iter().filter(|d| d.front).map(|d| d.key).collect();
        assert_eq!(fronts, [VAULT_PROTECTION]);
        assert!(default_settings().get(VAULT_PROTECTION).is_none());
        let d = find(VAULT_PROTECTION).unwrap();
        assert_eq!(d.scope, Scope::UserOnly);
        assert_eq!(d.display_title(), "Protect the Vault with");
        let Kind::Enum(c) = d.kind else { panic!("an enum") };
        assert_eq!(c.iter().map(|c| d.display_value(c.0)).collect::<Vec<_>>(), ["Credential Manager", "Passphrase", "Windows Hello"]);
    }

    /// `ferrum.window.renderer`: a dropdown of exactly auto / cpu / gpu, default auto, one plain
    /// description per value, user layer only.
    #[test]
    fn the_renderer_setting_has_three_values_and_defaults_to_auto() {
        let def = find("ferrum.window.renderer").expect("in the schema");
        let Kind::Enum(values) = def.kind else { panic!("an enum (dropdown), got {:?}", def.kind) };
        assert_eq!(values.iter().map(|(v, _)| *v).collect::<Vec<_>>(), ["auto", "cpu", "gpu"]);
        assert!(values.iter().all(|(_, d)| d.ends_with('.') && d.len() > 15), "one sentence per value");
        assert_eq!(default_settings()["ferrum.window.renderer"], "auto");
        assert_eq!(def.scope, Scope::UserOnly);
        assert_eq!(def.category, Category::Appearance);
        assert!(def.description.ends_with("Takes effect the next time Ferrum starts."), "{}", def.description);
        assert!(values.iter().all(|(v, d)| value_fits(def, &Value::from(*v)) && !d.is_empty()));
        assert!(!value_fits(def, &Value::from("software")), "only cpu, gpu, auto");
    }

    /// The older user-defined terminal agents are not offered: no entry in the list the Settings editor shows.
    #[test]
    fn the_old_terminal_agents_setting_is_not_offered() {
        assert!(find("ferrum.agent.terminalAgents").is_none());
        assert!(SCHEMA.iter().all(|d| d.key != "ferrum.agent.terminalAgents"));
    }

    #[test]
    fn keys_are_unique_and_defaults_fit_their_kind() {
        let d = default_settings();
        for (i, a) in SCHEMA.iter().enumerate() {
            assert!(SCHEMA[i + 1..].iter().all(|b| b.key != a.key), "{} twice", a.key);
            // (a front entry has no default: the_only_front_entry_is_the_vault_protection_and_it_has_no_default)
            assert!(a.front || value_fits(a, &d[a.key]), "default of {} does not fit {:?}", a.key, a.kind);
            assert!(!a.description.is_empty(), "{}", a.key);
        }
    }

    #[test]
    fn titles_are_derived_like_vs_code() {
        assert_eq!(derived_title("editor.fontFamily"), "Editor: Font Family");
        assert_eq!(derived_title("editor.minimap.renderCharacters"), "Editor \u{203A} Minimap: Render Characters");
        assert_eq!(derived_title("files.autoSaveDelay"), "Files: Auto Save Delay");
        assert_eq!(find("workbench.colorTheme").unwrap().display_title(), "Colour theme");
        assert_eq!(find("editor.tabSize").unwrap().display_title(), "Editor: Tab Size");
    }

    #[test]
    fn commonly_used_is_the_designed_list() {
        let common: Vec<&str> = SCHEMA.iter().filter(|d| d.common).map(|d| d.key).collect();
        let mut want = vec![
            "workbench.colorTheme",
            "editor.fontSize",
            "editor.fontFamily",
            "editor.tabSize",
            "editor.wordWrap",
            "files.autoSave",
            "editor.formatOnSave",
            "ferrum.density",
            "editor.minimap.enabled",
        ];
        let mut got = common.clone();
        got.sort();
        want.sort();
        assert_eq!(got, want);
    }

    #[test]
    fn numbers_are_checked() {
        let fs = find("editor.fontSize").unwrap();
        assert_eq!(parse_number(fs, "14.5"), Ok(14.5));
        assert!(parse_number(fs, "abc").is_err());
        assert!(parse_number(fs, "2").unwrap_err().contains("greater"));
        assert!(parse_number(fs, "1000").unwrap_err().contains("less"));
        let ts = find("editor.tabSize").unwrap();
        assert!(parse_number(ts, "2.5").unwrap_err().contains("integer"));
    }
}
