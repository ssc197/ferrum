//! Agent Mode's command filter: which commands exist for the user
//! in a chat-first window. A command is flagged (`Command::agent_mode`) either by
//! `Command::in_agent_mode()` at its registration or by [`flagged_by_default`], the policy
//! of 4.7 kept in one place so the IDE's own registrations stay untouched.
//!
//! In Agent Mode the command palette lists only flagged commands, a keybinding whose
//! command is not flagged does nothing (no beep, no switch), and an unflagged command run
//! by the user any other way (a script, a toast button, a stale menu) is refused with a
//! notice that names "Open in Editor".

use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use serde_json::Value;

/// Exact ids flagged for Agent Mode.
const IDS: &[&str] = &[
    "workbench.action.quit",
    "workbench.action.newWindow",
    "workbench.action.closeWindow",
    "workbench.action.zoomIn",
    "workbench.action.zoomOut",
    "workbench.action.zoomReset",
    "workbench.action.selectTheme",
    "workbench.action.showCommands",
    "workbench.action.toggleSidebarVisibility",
    "workbench.action.focusNextPart",
    "workbench.action.focusPreviousPart",
    // ctrl+0: the side bar's place is the nav; the chat is the centre
    "workbench.action.focusSideBar",
    "workbench.action.focusAuxiliaryBar",
    "workbench.action.files.openFolder",
    "workbench.action.openGlobalKeybindingsFile",
    "workbench.action.showAboutDialog",
    "workbench.view.agentCustomizations",
    "workbench.view.vault",
    "workbench.mcp.addConfiguration",
    "workbench.trust.manage",
    "workbench.trust.manageFolders",
    "remote-wsl.connect",
    "remote-wsl.connectUsingDistro",
    "remote-containers.attachToRunningContainer",
    "opensshremotes.addNewSshHost",
    "opensshremotes.openEmptyWindow",
    "opensshremotes.openEmptyWindowInCurrentWindow",
    "ferrum.remote.reconnect",
    "ferrum.remote.showRecent",
    "notifications.clearAll",
    "notifications.hideToasts",
    "notifications.focusToasts",
];

/// Id prefixes flagged for Agent Mode.
const PREFIXES: &[&str] = &[
    "workbench.action.chat.",
    "agent.",
    "agentCustomizations.",
    "routines.",
    "codexCloud.",
    "vault.",
    "workbench.action.openSettings",
    "ferrum.mode.",
    "ferrum.agentMode.",
    "ferrum.remote.ssh.",
    "ferrum.remote.unc",
    "settings.action.",
];

/// Flagged by a prefix above but needing the editor: attaching an editor
/// selection, Follow, Replay and its Pause / Step.
const EXCLUDED: &[&str] = &[
    "workbench.action.chat.attachSelection",
    "agent.followInSideGroup",
    "agent.followOff",
    "agent.followPeek",
    "agent.toggleFollow",
    "agent.resumeFollowing",
    "agent.replayTurn",
    "agent.pause",
    "agent.step",
];

/// The 4.7 policy for a command id.
pub fn flagged_by_default(id: &str) -> bool {
    if EXCLUDED.contains(&id) {
        return false;
    }
    IDS.contains(&id) || PREFIXES.iter().any(|p| id.starts_with(p))
}

/// Flagged commands that open a file in an editor tab: in Agent Mode the window first
/// becomes the IDE (Open in Editor), then the command runs there.
const NEEDS_EDITOR: &[&str] = &[
    "workbench.action.openSettingsJson",
    "workbench.action.openWorkspaceSettingsFile",
    "workbench.action.openGlobalKeybindingsFile",
    "agentCustomizations.open",
    "agentCustomizations.edit",
    "agentCustomizations.createClaudeMd",
    "agentCustomizations.newSkill",
    "agentCustomizations.newCommand",
    "agentCustomizations.newSubagent",
    "agentCustomizations.addHook",
];

/// What the user is told when an IDE command is refused in Agent Mode.
pub fn refusal(title: &str, key: Option<&str>) -> String {
    let key = key.map(|k| format!(" ({k})")).unwrap_or_default();
    format!("{title} is not available in Agent Mode. Use Open in Editor{key} to work in the editor.")
}

/// The Agent Mode gate of `Workbench::run_command_from` for a user command: true when it
/// was handled here (refused with a notice, or shown as an Agent Mode page), false when it
/// runs as usual (the IDE, a flagged command, a test-only command, an unknown id).
pub fn gate(wb: &mut Workbench, cx: &mut Cx, id: &str, args: &Value) -> bool {
    if wb.mode != super::WindowMode::Agent {
        return false;
    }
    let Some(c) = wb.commands.get(id) else { return false };
    if c.test_only {
        return false;
    }
    // a focused terminal chat's own terminal commands (copy, paste, ...)
    if !allowed(wb, id, || crate::agent::termchat::view::focused(wb)) {
        let msg = refusal(&c.label(), wb.keymap.label_for(super::OPEN_IN_EDITOR).as_deref());
        log::info!("agent mode: refused {id}");
        wb.notify(crate::notify::Level::Info, &msg);
        return true;
    }
    // Pages of Agent Mode instead of the IDE's views.
    match id {
        "workbench.view.agentCustomizations" => {
            super::pages::show(wb, cx, super::pages::AgentPage::Customize);
            return true;
        }
        "workbench.view.vault" => {
            crate::vault::show(wb, cx);
            return true;
        }
        "workbench.action.openSettings" => {
            let q = args.as_str().map(str::to_string).or_else(|| args.get("query").and_then(Value::as_str).map(str::to_string));
            super::pages::show(wb, cx, super::pages::AgentPage::Settings);
            if let Some(q) = q {
                super::pages::settings_query(wb, &q);
            }
            return true;
        }
        _ => {}
    }
    if NEEDS_EDITOR.contains(&id) {
        super::open_in_editor(wb, cx, None);
    }
    false
}

/// A keystroke in Agent Mode: only bindings of flagged commands take part, and a
/// single key bound under `ferrumAgentMode` (`ctrl+k`, `ctrl+n`) beats the IDE chords that
/// start with it, so it never waits for a second key.
pub fn resolve(wb: &Workbench, pending: &[ferrum_gfx::Keystroke], ks: ferrum_gfx::Keystroke, ctx: &crate::keymap::ContextKeys) -> crate::keymap::Resolution {
    resolve_where(wb, pending, ks, ctx, &|_| true)
}

/// Is command `id` allowed in Agent Mode now: flagged, or one of the integrated terminal's
/// commands that act on a focused terminal chat (copy, paste, select all, scroll),
/// while one has the keyboard?
/// `chat_terminal`: the context key `chatTerminalFocus`.
pub fn allowed(wb: &Workbench, id: &str, chat_terminal: impl FnOnce() -> bool) -> bool {
    wb.commands.get(id).is_some_and(|c| c.agent_mode) || (crate::agent::termchat::view::CHAT_COMMANDS.contains(&id) && chat_terminal())
}

/// [`resolve`] with `also`: only commands it lets through take part as well (a terminal chat's
/// terminal: the skip-shell list).
pub fn resolve_where(wb: &Workbench, pending: &[ferrum_gfx::Keystroke], ks: ferrum_gfx::Keystroke, ctx: &crate::keymap::ContextKeys, also: &dyn Fn(&str) -> bool) -> crate::keymap::Resolution {
    let chat_terminal = ctx.get("chatTerminalFocus");
    let allow = |c: &str| allowed(wb, c, || chat_terminal) && also(c);
    if pending.is_empty()
        && let Some(b) = wb.keymap.bindings().iter().rev().find(|b| b.keys.len() == 1 && b.keys[0] == ks && b.when_src.contains(super::CONTEXT_KEY) && allow(&b.command) && b.when.eval(ctx))
    {
        return crate::keymap::Resolution::Command(b.command.clone(), b.args.clone());
    }
    wb.keymap.resolve_filtered(pending, ks, ctx, &allow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_of_4_7() {
        for id in [
            "workbench.action.chat.submit",
            "workbench.action.chat.newChat",
            "agent.stop",
            "agent.revertTurn",
            "agentCustomizations.turnOff",
            "routines.runNow",
            "codexCloud.diff",
            "workbench.action.quit",
            "workbench.action.newWindow",
            "workbench.action.zoomIn",
            "workbench.action.selectTheme",
            "workbench.action.showCommands",
            "workbench.action.toggleSidebarVisibility",
            "workbench.action.focusNextPart",
            "workbench.action.openSettings",
            "workbench.action.openSettingsJson",
            "workbench.trust.manage",
            "remote-wsl.connect",
            "workbench.action.files.openFolder",
            "ferrum.mode.openInEditor",
            "ferrum.mode.chooseStartup",
            "ferrum.agentMode.search",
            // The side pane and the reverts that save
            "ferrum.agentMode.toggleChanges",
            "ferrum.agentMode.closePane",
            "ferrum.agentMode.openChanges",
            "ferrum.agentMode.revealProject",
            "agent.revertFile",
            "agent.revertHunk",
        ] {
            assert!(flagged_by_default(id), "{id} must be flagged");
        }
        for id in [
            "workbench.action.quickOpen",
            "workbench.action.chat.attachSelection",
            "agent.followInSideGroup",
            "agent.replayTurn",
            "agent.pause",
            "agent.step",
            "workbench.action.files.newUntitledFile",
            "workbench.action.terminal.toggleTerminal",
            "workbench.action.togglePanel",
            "workbench.view.explorer",
            "workbench.view.search",
            "workbench.action.gotoLine",
            "editor.action.formatDocument",
            "workbench.action.closeActiveEditor",
            "ferrum.collab.share",
        ] {
            assert!(!flagged_by_default(id), "{id} must not be flagged");
        }
    }

    #[test]
    fn refusal_names_the_way_to_the_editor() {
        let m = refusal("Go to File...", Some("Ctrl+Alt+E"));
        assert!(m.contains("Open in Editor (Ctrl+Alt+E)"), "{m}");
        assert!(!refusal("x", None).contains("()"));
        assert!(m.starts_with("Go to File... is not available in Agent Mode"), "{m}");
        assert!(m.contains("Open in Editor"), "{m}");
    }
}
