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
//! in scripted test mode.

mod editor_cmds;
pub mod workbench_cmds;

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
    /// Only registered in scripted test mode (never in a normal window).
    pub test_only: bool,
    /// Available in Agent Mode: listed in its palette and run by its
    /// keybindings. Set by [`Command::in_agent_mode`] or the policy of
    /// `agent_mode::commands::flagged_by_default` when registered.
    pub agent_mode: bool,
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
            test_only: false,
            agent_mode: false,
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

#[derive(Default)]
pub struct CommandRegistry {
    cmds: Vec<Command>,
    by_id: HashMap<String, usize>,
    /// Scripted test mode: test-only commands are accepted.
    pub test_mode: bool,
}

impl CommandRegistry {
    /// Registry with every built-in workbench and editor command.
    pub fn with_builtins() -> CommandRegistry {
        let mut r = CommandRegistry::default();
        workbench_cmds::register(&mut r);
        editor_cmds::register(&mut r);
        crate::terminal::register_commands(&mut r);
        crate::collab::commands::register(&mut r);
        r
    }

    /// Add a command. Registering an id that already exists is a mistake (the later one
    /// would silently win): it is logged and trips a debug assertion; a deliberate
    /// replacement uses [`CommandRegistry::override_command`].
    pub fn register(&mut self, c: Command) {
        if c.test_only && !self.test_mode {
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
        if c.test_only && !self.test_mode {
            return;
        }
        if !self.by_id.contains_key(&c.id) {
            log::warn!("override_command({}): nothing to override", c.id);
        }
        self.insert(c);
    }

    fn insert(&mut self, mut c: Command) {
        c.agent_mode |= crate::agent_mode::commands::flagged_by_default(&c.id);
        if let Some(&i) = self.by_id.get(&c.id) {
            self.cmds[i] = c;
        } else {
            self.by_id.insert(c.id.clone(), self.cmds.len());
            self.cmds.push(c);
        }
    }

    pub fn get(&self, id: &str) -> Option<&Command> {
        self.by_id.get(id).map(|&i| &self.cmds[i])
    }

    pub fn iter(&self) -> impl Iterator<Item = &Command> {
        self.cmds.iter()
    }

    pub fn len(&self) -> usize {
        self.cmds.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(id: &str, title: &str) -> Command {
        Command::new(id, title, |_, _, _| {})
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
