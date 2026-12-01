//! The scratch folder of a chat without a project.
//!
//! * Where ([`root`]): `$FERRUM_SCRATCH_DIR`; else Linux `$XDG_DATA_HOME/ferrum/scratch`
//!   (default `~/.local/share/ferrum/scratch`), Windows `%LOCALAPPDATA%\Ferrum Scratch`,
//!   macOS `~/Library/Application Support/Ferrum Scratch`. A private run
//!   (`FERRUM_CONFIG_DIR` / `FERRUM_STATE_DIR` set, `FERRUM_SCRATCH_DIR` not) has no scratch
//!   folder: a test never touches the user's real ones. A root inside the editor's own
//!   config / state / journal folders is refused (the agent's read policy denies them).
//! * One folder per chat, `<root>/<yyyymmdd>-<6 hex>`, 0700, created when the chat's first
//!   message is submitted ([`before_send`]), on the UI thread (two `mkdir`), before the send
//!   state machine's gating. A chat that never sends has no folder.
//! * [`is_scratch`] is computed from the path (`ferrum_agent::scratch::is_scratch_in`),
//!   never recorded: the open folder's [`crate::trust::TrustState::scratch`] is set from it
//!   when the folder opens (`TrustState::of_local_folder`).
//!
//! The headless rules live in `ferrum_agent::scratch` and take the root as an argument, so
//! a remote host's server can apply them there ([`ScratchHost`]).
//!
//! What Agent Mode's chat calls: [`new_chat`] ("New chat" with "No project"), then
//! [`before_send`] from the chat's submit (already wired). Deleting a scratch chat:
//! `agent::history` (`Remove from List` removes an empty folder; the third button moves it
//! to the trash).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::workbench::Workbench;

/// The answer when this run has no scratch root.
pub const NOT_CONFIGURED: &str = "No scratch folder is configured for this run";

/// Where a chat's scratch folder is made. v1: this machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ScratchHost {
    #[default]
    Local,
}

/// The per-window state of a chat without a project.
#[derive(Clone, Debug, Default)]
pub struct ScratchChat {
    /// A new chat without a project is shown and has no folder yet: the first message
    /// creates it.
    pub pending: bool,
    /// Where its folder will be made.
    pub host: ScratchHost,
    /// Scratch folders this window created (tests, diagnostics).
    pub created: u64,
}

/// The scratch root of this machine (see the module docs). `Err`: no scratch folder can be
/// used in this run, with the reason.
pub fn root() -> Result<PathBuf, String> {
    // the environment of a process does not change: resolved once (the chat asks per frame)
    static ROOT: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| root_from(&|k| std::env::var_os(k), &editor_dirs())).clone()
}

/// The editor's own folders (the agent's read policy denies them: `hostfs::policy_places`).
fn editor_dirs() -> Vec<PathBuf> {
    vec![ferrum_workspace::settings::config_dir(), crate::journal::state_dir()]
}

/// [`root`] from an environment.
fn root_from(env: &dyn Fn(&str) -> Option<OsString>, editor_dirs: &[PathBuf]) -> Result<PathBuf, String> {
    let set = |k: &str| env(k).filter(|v| !v.is_empty());
    let root = match set("FERRUM_SCRATCH_DIR") {
        Some(d) => PathBuf::from(d),
        None if set("FERRUM_CONFIG_DIR").is_some() || set("FERRUM_STATE_DIR").is_some() => return Err(NOT_CONFIGURED.to_string()),
        None => default_root(env).ok_or_else(|| NOT_CONFIGURED.to_string())?,
    };
    if !root.is_absolute() {
        return Err(format!("The scratch folder {} is not an absolute path", root.display()));
    }
    ferrum_agent::scratch::check_root(&root, editor_dirs)?;
    Ok(root)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn default_root(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let data = env("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| env("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|h| h.join(".local/share")))?;
    Some(data.join("ferrum").join("scratch"))
}

#[cfg(target_os = "macos")]
fn default_root(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env("HOME").map(PathBuf::from).filter(|p| p.is_absolute()).map(|h| h.join("Library/Application Support/Ferrum Scratch"))
}

#[cfg(windows)]
fn default_root(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute()).map(|d| d.join("Ferrum Scratch"))
}

/// Is `path` a scratch folder of this machine? Computed from the path, owner and mode
/// every time; nothing is recorded.
pub fn is_scratch(path: &Path) -> bool {
    root().is_ok_and(|r| ferrum_agent::scratch::is_scratch_in(&r, path))
}

/// Create a new scratch folder on `host` (two `mkdir`). Returns its path.
pub fn create(host: &ScratchHost) -> Result<PathBuf, String> {
    match host {
        ScratchHost::Local => ferrum_agent::scratch::create_in(&root()?, &ferrum_agent::scratch::today()),
    }
}

/// "New chat" with "No project": the window (which has no folder) shows a new chat whose
/// first message creates its scratch folder. Nothing is created now.
pub fn new_chat(wb: &mut Workbench) {
    if wb.workspace.is_some() {
        // the caller (Agent Mode's light folder switch) closes the project first
        wb.notify(crate::notify::Level::Info, "Close the project first to start a chat without a project.");
        return;
    }
    wb.agent.scratch.pending = true;
    wb.agent.chat_dirty = true;
}

/// The chat's message is about to be submitted: a chat without a project gets its scratch
/// folder now, which becomes the window's folder, then the message goes the normal way.
/// `Err`: nothing was created, the message stays in the input box.
pub fn before_send(wb: &mut Workbench, cx: &mut Cx) -> Result<(), String> {
    if !wb.agent.scratch.pending || wb.workspace.is_some() {
        return Ok(());
    }
    let folder = create(&wb.agent.scratch.host)?;
    wb.agent.scratch.pending = false;
    wb.agent.scratch.created += 1;
    // What detection found does not depend on an empty folder just made (no program can be
    // in it): keep it across the folder open, which resets the agent state.
    let avail = wb.agent.avail.clone();
    let unsupported = wb.agent.unsupported.clone();
    // In Agent Mode this is the light open (`open_folder_now`'s Agent Mode branch: dormant
    // services, user settings only); trust comes from `TrustState::of_local_folder` either
    // way, so the scratch state applies.
    wb.open_folder(cx, &folder, false);
    if wb.workspace.as_ref().and_then(|w| w.local_root()).is_none_or(|r| !ferrum_platform::paths::eq(&r, &folder)) || !wb.trust.scratch {
        return Err(format!("The scratch folder {} could not be opened.", crate::pathfmt::path(&folder)));
    }
    if wb.agent.avail.is_empty() {
        wb.agent.avail = avail;
        wb.agent.unsupported = unsupported;
    }
    log::info!("scratch folder {} created for a chat without a project", folder.display());
    Ok(())
}

/// The empty chat's second intro line (`agent::intro`) while it works, or will work, in a
/// scratch folder.
pub const INTRO: &str = "No project: it works in a private scratch folder. It still runs with your user's permissions.";

/// Is the window's chat a chat without a project (pending, or in its scratch folder)?
pub fn chat_without_project(wb: &Workbench) -> bool {
    (wb.workspace.is_none() && wb.agent.scratch.pending) || (wb.workspace.is_some() && wb.trust.scratch)
}

/// dump-state `/agentMode/project` and `/agentMode/scratch`.
pub fn dump(wb: &Workbench) -> (Value, Value) {
    let root = wb.workspace.as_ref().map(|w| match &w.root {
        crate::host::HostPath::Local(p) => p.to_string_lossy().into_owned(),
        crate::host::HostPath::Remote(r) => r.display().into_owned(),
    });
    let host = if wb.host.is_remote() { json!(wb.host.label()) } else { json!("local") };
    let project = json!({
        "root": root,
        "scratch": wb.workspace.is_some() && wb.trust.scratch,
        "host": host,
        "trusted": wb.workspace.is_some() && wb.is_trusted(),
        "agentsTrusted": wb.workspace.is_some() && wb.agents_trusted(),
    });
    let scratch = json!({
        "pending": wb.agent.scratch.pending,
        "created": wb.agent.scratch.created,
        "root": root_display(),
        "unavailable": self::root().err(),
    });
    (project, scratch)
}

fn root_display() -> Option<String> {
    root().ok().map(|r| r.to_string_lossy().into_owned())
}

/// Scripted tests only: `ferrum.agentMode.test.newChatNoProject`
pub fn register_commands(wb: &mut Workbench) {
    wb.commands.register(crate::commands::Command::new("ferrum.agentMode.test.newChatNoProject", "New Chat Without a Project (test)", |wb, _cx, _| new_chat(wb)).test_only());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let m: HashMap<String, String> = vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).map(OsString::from)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn where_the_root_is() {
        let dirs = vec![PathBuf::from("/home/me/.config/ferrum"), PathBuf::from("/home/me/.local/state/ferrum")];
        assert_eq!(root_from(&env_of(&[("HOME", "/home/me")]), &dirs), Ok(PathBuf::from("/home/me/.local/share/ferrum/scratch")));
        assert_eq!(root_from(&env_of(&[("HOME", "/home/me"), ("XDG_DATA_HOME", "/data")]), &dirs), Ok(PathBuf::from("/data/ferrum/scratch")));
        assert_eq!(root_from(&env_of(&[("HOME", "/home/me"), ("XDG_DATA_HOME", "rel")]), &dirs), Ok(PathBuf::from("/home/me/.local/share/ferrum/scratch")), "a relative XDG_DATA_HOME is ignored");
        assert_eq!(root_from(&env_of(&[("FERRUM_SCRATCH_DIR", "/t/scratch"), ("FERRUM_CONFIG_DIR", "/t/cfg")]), &dirs), Ok(PathBuf::from("/t/scratch")));
        // a private run without its own scratch root: none
        assert_eq!(root_from(&env_of(&[("HOME", "/home/me"), ("FERRUM_CONFIG_DIR", "/t/cfg")]), &dirs), Err(NOT_CONFIGURED.to_string()));
        assert_eq!(root_from(&env_of(&[("HOME", "/home/me"), ("FERRUM_STATE_DIR", "/t/state")]), &dirs), Err(NOT_CONFIGURED.to_string()));
        // never inside the editor's own folders, never relative
        assert!(root_from(&env_of(&[("FERRUM_SCRATCH_DIR", "/home/me/.config/ferrum/scratch")]), &dirs).is_err());
        assert!(root_from(&env_of(&[("FERRUM_SCRATCH_DIR", "scratch")]), &dirs).is_err());
        assert!(root_from(&env_of(&[]), &dirs).is_err(), "no home");
    }
}
