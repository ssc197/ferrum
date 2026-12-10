//! Command registry. Everything user-triggerable (keys, palette, menus, mouse) runs a
//! named command through [`crate::workbench::Workbench::run_command`].
//!
//! Register a command: `wb.commands.register(Command::new("my.id", "Title", handler))`
//! where `handler: fn(&mut Workbench, &mut Cx, &Value)` (closures work too).
//!
//! Provenance: [`Workbench::run_command`] is for the user (keys, palette, menus, scripted
//! tests). Commands requested by an external party (a language server's code action,
//! completion item, code lens, `workspace/executeCommand` round trip) go through
//! [`Workbench::run_command_from`] with [`Provenance::External`], which only runs ids on
//! [`EXTERNAL_ALLOWLIST`]. Test-only commands ([`Command::test_only`]) are registered only
//! in scripted test mode of a debug build ([`test_commands_allowed`]): a release binary run
//! with `--script` cannot answer a card or confirm settings.

/// Test-only commands exist: scripted test mode (`--script`) in a debug build only (the release scripts run `--script` with `dump-state` alone).
pub fn test_commands_allowed(test_mode: bool, debug: bool) -> bool {
    test_mode && debug
}

mod editor_cmds;
pub mod workbench_cmds;

use crate::features::{Feature, Features};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::Value;
use std::collections::HashMap;
use std::rc::Rc;

/// Command handler. `args` is `Value::Null` when the command was invoked without args.
pub type Handler = Rc<dyn Fn(&mut Workbench, &mut Cx, &Value)>;

#[derive(Clone)]
pub struct Command {
    /// VS Code command id, e.g. `workbench.action.files.save`.
    pub id: String,
    pub title: String,
    /// Palette category, e.g. `File`, `View` (shown as `File: Save`).
    pub category: Option<String>,
    /// Shown in the command palette.
    pub palette: bool,
    /// Listed in the palette only while this holds (an in-memory check, made when the palette
    /// is built): a command that does something in one state of the window only.
    pub palette_when: Option<fn(&Workbench) -> bool>,
    /// Only registered in scripted test mode (never in a normal window).
    pub test_only: bool,
    /// Available in Agent Mode: listed in its palette and run by its
    /// keybindings. Set by [`Command::in_agent_mode`] or the policy of
    /// `agent_mode::commands::flagged_by_default` when registered.
    pub agent_mode: bool,
    /// The optional feature that registered it (`None`: core). A command of a feature that is
    /// switched off is not found by [`CommandRegistry::get`] and not listed by `iter`.
    pub feature: Option<Feature>,
    pub handler: Handler,
}

/// Who asked for a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// Keys, palette, menus, mouse, scripted tests.
    User,
    /// A language server or other external party.
    External,
}

/// Commands an external party may run locally: pure UI actions with no side effects
/// beyond showing widgets. Everything else from an external party is sent back to the
/// server (`workspace/executeCommand`) or ignored.
pub const EXTERNAL_ALLOWLIST: &[&str] = &[
    "editor.action.triggerSuggest",
    "editor.action.triggerParameterHints",
    "editor.action.showHover",
    "editor.action.showReferences",
    "editor.action.goToReferences",
    "editor.action.revealDefinition",
];

pub fn externally_allowed(id: &str) -> bool {
    EXTERNAL_ALLOWLIST.contains(&id)
}

impl Command {
    pub fn new(
        id: &str,
        title: &str,
        handler: impl Fn(&mut Workbench, &mut Cx, &Value) + 'static,
    ) -> Command {
        Command {
            id: id.to_string(),
            title: title.to_string(),
            category: None,
            palette: true,
            palette_when: None,
            test_only: false,
            agent_mode: false,
            feature: None,
            handler: Rc::new(handler),
        }
    }
    pub fn category(mut self, c: &str) -> Command {
        self.category = Some(c.to_string());
        self
    }
    /// Hide from the command palette (still runnable by id / keybinding).
    pub fn hidden(mut self) -> Command {
        self.palette = false;
        self
    }
    /// Listed in the palette only while `when` is true (still runnable by id).
    pub fn palette_when(mut self, when: fn(&Workbench) -> bool) -> Command {
        self.palette_when = Some(when);
        self
    }
    /// Scripted-test-only command: registered only when the app runs with `--script`
    /// (also hidden from the palette and never reachable from external provenance).
    pub fn test_only(mut self) -> Command {
        self.test_only = true;
        self.palette = false;
        self
    }
    /// Available in Agent Mode.
    pub fn in_agent_mode(mut self) -> Command {
        self.agent_mode = true;
        self
    }
    /// `Category: Title` as shown in the palette.
    pub fn label(&self) -> String {
        match &self.category {
            Some(c) => format!("{c}: {}", self.title),
            None => self.title.clone(),
        }
    }
}

pub struct CommandRegistry {
    cmds: Vec<Command>,
    by_id: HashMap<String, usize>,
    /// Scripted test mode: test-only commands are accepted.
    pub test_mode: bool,
    /// The features whose install functions are running, innermost last: what `register` tags
    /// commands with is the last (Vault's install runs inside Agents').
    scopes: Vec<Feature>,
    /// Which features are on. `get`, `iter` and `len` skip the commands of one that is off.
    features: Features,
    /// How many commands each feature registered (an in-memory count: `len` and `counts` never
    /// walk the list).
    tagged: [usize; Feature::ALL.len()],
}

impl Default for CommandRegistry {
    fn default() -> Self {
        CommandRegistry { cmds: Vec::new(), by_id: HashMap::new(), test_mode: false, scopes: Vec::new(), features: Features::all(), tagged: [0; Feature::ALL.len()] }
    }
}

impl CommandRegistry {
    /// Registry with every built-in workbench and editor command.
    pub fn with_builtins() -> CommandRegistry {
        let mut r = CommandRegistry::default();
        workbench_cmds::register(&mut r);
        editor_cmds::register(&mut r);
        crate::terminal::register_commands(&mut r);
        r.begin_feature(Feature::Collaboration);
        crate::collab::commands::register(&mut r);
        r.end_feature();
        crate::features::register_commands(&mut r);
        r
    }

    /// Add a command. Registering an id that already exists is a mistake (the later one
    /// would silently win): it is logged and trips a debug assertion; a deliberate
    /// replacement uses [`CommandRegistry::override_command`].
    pub fn register(&mut self, c: Command) {
        if c.test_only && !test_commands_allowed(self.test_mode, cfg!(debug_assertions)) {
            return;
        }
        if self.by_id.contains_key(&c.id) {
            log::error!("command {} registered twice (use override_command to replace one on purpose)", c.id);
            debug_assert!(false, "command {} registered twice", c.id);
        }
        self.insert(c);
    }

    /// Replace the existing registration of `c.id` on purpose (an extension taking over a
    /// built-in). Overriding an id nobody registered is logged and registers it.
    pub fn override_command(&mut self, c: Command) {
        if c.test_only && !test_commands_allowed(self.test_mode, cfg!(debug_assertions)) {
            return;
        }
        if !self.by_id.contains_key(&c.id) {
            log::warn!("override_command({}): nothing to override", c.id);
        }
        self.insert(c);
    }

    fn insert(&mut self, mut c: Command) {
        c.agent_mode |= crate::agent_mode::commands::flagged_by_default(&c.id);
        c.feature = self.scopes.last().copied();
        if let Some(&i) = self.by_id.get(&c.id) {
            if let Some(f) = self.cmds[i].feature {
                self.tagged[f as usize] -= 1;
            }
            self.cmds[i] = c;
            if let Some(f) = self.cmds[i].feature {
                self.tagged[f as usize] += 1;
            }
        } else {
            if let Some(f) = c.feature {
                self.tagged[f as usize] += 1;
            }
            self.by_id.insert(c.id.clone(), self.cmds.len());
            self.cmds.push(c);
        }
    }

    /// Commands registered from here to [`CommandRegistry::end_feature`] belong to `f`. A scope
    /// can open inside another one: the innermost wins until it ends.
    pub fn begin_feature(&mut self, f: Feature) {
        self.scopes.push(f);
    }

    pub fn end_feature(&mut self) {
        self.scopes.pop();
    }

    /// Set which features are on (at start-up, and by `features::set_state` when a switch changes).
    pub fn set_features(&mut self, f: Features) {
        self.features = f;
    }

    /// `(registered, available)` commands of `f`: what the feature registered, and how many
    /// of them are found now (0 while it is off).
    pub fn counts(&self, f: Feature) -> (usize, usize) {
        let n = self.tagged[f as usize];
        (n, if self.features.on(f) { n } else { 0 })
    }

    /// Is there a command with this id that is found now (its feature, if any, is on)?
    pub fn exists(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    fn visible(&self, c: &Command) -> bool {
        c.feature.is_none_or(|f| self.features.on(f))
    }

    /// The command with this id, unless its feature is off. Every path that looks a command
    /// up or runs one by id goes through here (one hash lookup and one bit test).
    pub fn get(&self, id: &str) -> Option<&Command> {
        self.by_id.get(id).map(|&i| &self.cmds[i]).filter(|c| self.visible(c))
    }

    /// The commands whose feature is on. Walks the list once per call: used when a list is
    /// built (the palette opens), never per frame.
    pub fn iter(&self) -> impl Iterator<Item = &Command> {
        self.cmds.iter().filter(|c| self.visible(c))
    }

    pub fn len(&self) -> usize {
        self.cmds.len() - Feature::ALL.iter().filter(|f| !self.features.on(**f)).map(|f| self.tagged[*f as usize]).sum::<usize>()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(id: &str, title: &str) -> Command {
        Command::new(id, title, |_, _, _| {})
    }

    /// Test-only commands exist only in scripted test mode of a debug
    /// build; a release binary started with `--script` registers none.
    #[test]
    fn test_only_commands_need_a_debug_build_and_a_script() {
        assert!(test_commands_allowed(true, true));
        assert!(!test_commands_allowed(true, false), "a release build with --script");
        assert!(!test_commands_allowed(false, true));
        assert!(!test_commands_allowed(false, false));
        // this (debug) build: registered in scripted test mode only
        let mut r = CommandRegistry { test_mode: true, ..Default::default() };
        r.register(cmd("x.test.answer", "T").test_only());
        assert_eq!(r.get("x.test.answer").is_some(), cfg!(debug_assertions));
        let mut r = CommandRegistry::default();
        r.register(cmd("x.test.answer", "T").test_only());
        assert!(r.get("x.test.answer").is_none());
    }

    /// No command of a terminal chat can be run by an external party.
    #[test]
    fn the_new_commands_are_not_externally_callable() {
        for id in EXTERNAL_ALLOWLIST {
            for p in ["workbench.action.chat.terminal.", "workbench.action.chat.addTerminalAgent", "workbench.action.chat.manageTerminalAgents", "workbench.action.chat.filterHistoryByAgent"] {
                assert!(!id.starts_with(p), "{id}");
            }
        }
        assert!(!externally_allowed("workbench.action.chat.terminal.stop"));
        // the Terminal entry's New Terminal
        assert!(!externally_allowed("workbench.action.chat.newTerminal"));
        assert!(!EXTERNAL_ALLOWLIST.iter().any(|a| "workbench.action.chat.newTerminal".starts_with(a)));
        // the History filter's id is named too
        assert!(!externally_allowed("workbench.action.chat.filterHistoryByAgent"));
        // the add form, the list in settings.json, and the skipped custom agents' Show
        for id in ["workbench.action.chat.addTerminalAgent", "workbench.action.chat.manageTerminalAgents", "workbench.action.chat.manageCustomAgents"] {
            assert!(!externally_allowed(id), "{id}");
            assert!(!EXTERNAL_ALLOWLIST.iter().any(|a| id.starts_with(a) || a.starts_with(id)), "{id}");
        }
    }

    /// No `vault.*` command can be run by an external party (a language server): every id
    /// pinned in `tests/commands.txt` (which `tests/features.rs` holds equal to the registry),
    /// Review and confirm's `vault.confirmSettings` among them.
    #[test]
    fn no_vault_command_is_externally_allowed() {
        let pinned = include_str!("../../tests/commands.txt");
        let ids: Vec<&str> = pinned.lines().filter_map(|l| l.split_whitespace().next()).filter(|id| id.starts_with("vault.")).collect();
        assert!(ids.contains(&"vault.confirmSettings"), "vault.confirmSettings is registered");
        assert!(ids.len() > 30, "{ids:?}");
        for id in ids {
            assert!(!externally_allowed(id), "{id} is externally allowed");
        }
    }

    #[test]
    fn scoped_commands_are_tagged_and_filtered() {
        use crate::features::{Feature, Features};
        let mut r = CommandRegistry::default();
        r.register(cmd("core.x", "Core"));
        r.begin_feature(Feature::Collaboration);
        r.register(cmd("a.b", "Scoped"));
        r.end_feature();
        r.register(cmd("core.y", "Core 2"));
        assert_eq!(r.get("a.b").map(|c| c.feature), Some(Some(Feature::Collaboration)));
        assert_eq!(r.get("core.x").map(|c| c.feature), Some(None));
        assert_eq!(r.counts(Feature::Collaboration), (1, 1));
        r.set_features(Features::all().with(Feature::Collaboration, false));
        assert!(r.get("a.b").is_none());
        assert!(r.iter().all(|c| c.id != "a.b"));
        assert_eq!(r.len(), 2);
        assert_eq!(r.counts(Feature::Collaboration), (1, 0));
        // another feature's switch does not touch it
        r.set_features(Features::all().with(Feature::Remote, false));
        assert!(r.get("a.b").is_some());
        assert_eq!(r.len(), 3);
        r.set_features(Features::all());
        assert!(r.get("a.b").is_some());
    }

    #[test]
    fn the_innermost_scope_tags_and_the_outer_one_comes_back() {
        use crate::features::Feature;
        let mut r = CommandRegistry::default();
        r.begin_feature(Feature::Agents);
        r.register(cmd("a.one", "One"));
        r.begin_feature(Feature::Vault);
        r.register(cmd("v.one", "Vault"));
        r.end_feature();
        r.register(cmd("a.two", "Two"));
        r.end_feature();
        r.register(cmd("core.z", "Core"));
        assert_eq!(r.get("v.one").map(|c| c.feature), Some(Some(Feature::Vault)));
        assert_eq!(r.get("a.two").map(|c| c.feature), Some(Some(Feature::Agents)));
        assert_eq!(r.get("core.z").map(|c| c.feature), Some(None));
        assert_eq!((r.counts(Feature::Agents).0, r.counts(Feature::Vault).0), (2, 1));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "registered twice")]
    fn a_duplicate_inside_one_feature_trips_the_assertion_too() {
        use crate::features::Feature;
        let mut r = CommandRegistry::default();
        r.begin_feature(Feature::Remote);
        r.register(cmd("a.b", "First"));
        r.register(cmd("a.b", "Second"));
    }

    #[test]
    fn an_override_inside_a_feature_keeps_the_counts_right() {
        use crate::features::Feature;
        let mut r = CommandRegistry::default();
        r.begin_feature(Feature::Remote);
        r.register(cmd("a.b", "First"));
        r.override_command(cmd("a.b", "Second"));
        r.end_feature();
        assert_eq!(r.get("a.b").map(|c| c.title.as_str()), Some("Second"));
        assert_eq!(r.counts(Feature::Remote), (1, 1));
        assert!(r.exists("a.b") && !r.exists("nope"));
    }

    #[test]
    fn override_replaces_on_purpose() {
        let mut r = CommandRegistry::default();
        r.register(cmd("a.b", "First"));
        r.override_command(cmd("a.b", "Second"));
        assert_eq!(r.get("a.b").map(|c| c.title.as_str()), Some("Second"));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "registered twice")]
    fn accidental_duplicate_trips_a_debug_assertion() {
        let mut r = CommandRegistry::default();
        r.register(cmd("a.b", "First"));
        r.register(cmd("a.b", "Second"));
    }
}
