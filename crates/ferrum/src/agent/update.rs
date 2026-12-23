//! The last row of the chat's model menu: which version of Claude Code or Codex the chat runs, on
//! which system, and the agent's own update command. The models in the menu are the ones that
//! program lists, so an old program is why a new model is missing. The command runs in a terminal,
//! in the user's home, and only when the user picks the row.

use crate::notify::Level;
use crate::quick_input::QuickItem;
use crate::workbench::Workbench;
use ferrum_agent::registry;
use ferrum_gfx::Cx;

/// The row's id. No model has it: a model id never holds a control character.
const ROW: &str = "\u{1}update";
/// The tag of the terminal command, before the agent's id.
pub const TAG: &str = "agent.update.";

pub fn is_row(id: &str) -> bool {
    id == ROW
}

/// The system the agent runs on, as the user knows it.
fn place(wb: &Workbench) -> String {
    if super::hostfs::folder_is_remote(wb) {
        wb.host.label()
    } else if cfg!(windows) {
        "Windows".into()
    } else if cfg!(target_os = "macos") {
        "macOS".into()
    } else {
        "Linux".into()
    }
}

fn detail(version: Option<&str>, place: &str) -> String {
    match version {
        Some(v) => format!("Version {v} on {place}"),
        None => format!("Installed on {place}"),
    }
}

/// The row for the agent `id`; `None` for an agent Ferrum reaches some other way than through its
/// own program (a user-defined one, an adapter).
pub fn row(wb: &Workbench, id: &str, version: Option<&str>) -> Option<QuickItem> {
    let native = wb.agent.entry(id).is_some_and(|e| e.builtin && matches!(e.kind, registry::AgentKind::Native { .. }));
    (native && super::welcome::agent_setup(wb, id).is_some()).then(|| QuickItem {
        label: format!("Update {}\u{2026}", wb.agent.display_name(id)),
        description: detail(version, &place(wb)),
        id: ROW.into(),
        ..Default::default()
    })
}

/// Run the agent's own update command in a terminal.
pub fn run(wb: &mut Workbench, cx: &mut Cx, id: &str) {
    if super::unavailable(wb).is_some() {
        return;
    }
    let name = wb.agent.display_name(id);
    let place = place(wb);
    let started = super::welcome::own_command(wb, id, |s| s.update_args).and_then(|(program, args)| {
        let remote = super::hostfs::folder_is_remote(wb);
        let home = super::hostfs::remote(wb).and_then(|r| r.home.as_deref().and_then(super::remote::to_remote));
        if remote && home.is_none() {
            return Err(format!("your home folder in {place} is not known yet"));
        }
        let task = crate::terminal::Task {
            program: program.to_string_lossy().into_owned(),
            args,
            // the user's home, never the folder: a CLI reads project configuration from its
            // working directory
            cwd: registry::neutral_dir(),
            title: format!("Update: {name}"),
            tag: format!("{TAG}{id}"),
            remote_cwd: home.filter(|_| remote),
        };
        if crate::terminal::run_task(wb, cx, task) { Ok(()) } else { Err("the terminal could not be opened".into()) }
    });
    if let Err(why) = started {
        wb.notify(Level::Warning, &format!("The update of {name} was not started: {why}. You can run its update command in a terminal of your own on {place}."));
    }
}

/// The terminal command `tag` ended with `code` (`None`: it was closed). True when it was an update.
pub fn task_exited(wb: &mut Workbench, tag: &str, code: Option<i32>) -> bool {
    let Some(id) = tag.strip_prefix(TAG) else { return false };
    let name = wb.agent.display_name(id);
    let program = if id == "codex" { "codex" } else { "claude" };
    let (level, text) = ended(&name, program, code);
    wb.notify(level, &text);
    true
}

/// What the user is told. One `codex` serves all of the window's chats, so a new chat alone does
/// not start the new version; every Claude Code chat starts its own `claude`.
fn ended(name: &str, program: &str, code: Option<i32>) -> (Level, String) {
    match code {
        Some(0) if program == "codex" => (Level::Info, format!("The update of {name} finished. Close Ferrum and open it again to use the installed version and its models.")),
        Some(0) => (Level::Info, format!("The update of {name} finished. Start a new chat to use the installed version and its models.")),
        Some(c) => (Level::Warning, format!("The update of {name} ended with code {c}. Run `{program} update` in a terminal to see why.")),
        None => (Level::Warning, format!("The update of {name} was closed before it finished.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_row_names_the_version_and_the_system() {
        assert_eq!(detail(Some("2.1.352"), "Windows"), "Version 2.1.352 on Windows");
        assert_eq!(detail(None, "WSL: Ubuntu"), "Installed on WSL: Ubuntu");
    }

    #[test]
    fn the_end_of_an_update_says_what_to_do_next() {
        assert!(ended("Claude Code", "claude", Some(0)).1.contains("Start a new chat"));
        assert!(ended("Codex", "codex", Some(0)).1.contains("Close Ferrum and open it again"));
        assert!(ended("Codex", "codex", Some(3)).1.contains("code 3. Run `codex update`"));
        assert!(ended("Codex", "codex", None).1.contains("closed before it finished"));
    }
}
