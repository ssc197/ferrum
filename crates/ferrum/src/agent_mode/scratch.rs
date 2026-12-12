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
//! a remote host's server can apply them there ([`ScratchHost`]; A6 adds the remote host).
//!
//! What Agent Mode's chat calls: [`new_chat`] ("New chat" with "No project"), then
//! [`before_send`] from the chat's submit (already wired). Deleting a scratch chat:
//! `agent::history` (`Remove from List` removes an empty folder; the third button moves it
//! to the trash).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ferrum_gfx::Cx;
use serde_json::{Value, json};

use crate::host::Authority;
use crate::workbench::Workbench;

/// The answer when this run has no scratch root.
pub const NOT_CONFIGURED: &str = "No scratch folder is configured for this run";

/// The user setting that says where chats without a project run:
/// `"auto"` (the default), `"local"`, or a remote authority (`wsl+Ubuntu`,
/// `ssh-remote+box`, ...).
pub const HOST_SETTING: &str = "ferrum.agentMode.scratchHost";

/// Where a chat's scratch folder is made: this machine, or a remote host whose Ferrum server
/// makes it with the same `ferrum_agent::scratch` rules (`ScratchNew`, protocol 15).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ScratchHost {
    #[default]
    Local,
    Remote(Authority),
}

impl ScratchHost {
    /// `local`, or the authority (`wsl+Ubuntu`).
    pub fn name(&self) -> String {
        match self {
            ScratchHost::Local => "local".into(),
            ScratchHost::Remote(a) => crate::host::RemoteHost::new(a.clone(), None).authority_arg(),
        }
    }
}

/// The per-window state of a chat without a project.
#[derive(Default)]
pub struct ScratchChat {
    /// A new chat without a project is shown and has no folder yet: the first message
    /// creates it.
    pub pending: bool,
    /// Where its folder was last made (or is being made).
    pub host: ScratchHost,
    /// How that host was chosen (dump-state): "setting", "local agents", "agents in WSL:
    /// Ubuntu", "no agent found".
    pub why: String,
    /// Scratch folders this window created (tests, diagnostics).
    pub created: u64,
    /// The first message waits while its scratch folder is made on a remote host.
    remote: Option<RemoteScratch>,
}

/// The first message of a chat without a project, held while its folder is made remotely:
/// the window connects to the host, asks it which added agents it has (auto), asks its
/// server for a scratch folder, opens it light, waits for detection there, then sends.
struct RemoteScratch {
    text: String,
    step: Step,
    /// Auto: the hosts still to try after this one.
    candidates: Vec<Authority>,
    authority: Authority,
    auto: bool,
}

enum Step {
    /// The setting names the host: the switch happens on the next wake (never inside the
    /// chat's own submit).
    Start,
    /// Auto: local detection still runs.
    LocalDetection,
    /// Auto: the WSL distributions are listed (`wsl.exe -l -v` on a thread).
    Listing(crossbeam_channel::Receiver<Vec<String>>),
    /// The window connects to the host (no folder).
    Connecting,
    /// `AgentFind` sent (auto).
    Finding,
    /// `ScratchNew` sent.
    Making,
    /// The folder is being opened (its facts).
    Opening(ferrum_remote::RemotePath),
    /// The folder is open; detection runs there.
    Detecting,
}

impl Step {
    fn name(&self) -> &'static str {
        match self {
            Step::Start => "start",
            Step::LocalDetection => "localDetection",
            Step::Listing(_) => "listing",
            Step::Connecting => "connecting",
            Step::Finding => "finding",
            Step::Making => "making",
            Step::Opening(_) => "opening",
            Step::Detecting => "detecting",
        }
    }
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

/// Create a new scratch folder on this machine (two `mkdir`). Returns its path.
pub fn create_local() -> Result<PathBuf, String> {
    ferrum_agent::scratch::create_in(&root()?, &ferrum_agent::scratch::today())
}

/// The `ferrum.agentMode.scratchHost` setting (user layer only): `None` = automatic.
fn host_setting(wb: &Workbench) -> Result<Option<ScratchHost>, String> {
    let v = ferrum_workspace::settings::lookup(wb.settings.user_layer(), HOST_SETTING).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    match v.trim() {
        "" | "auto" => Ok(None),
        "local" => Ok(Some(ScratchHost::Local)),
        a => match Authority::parse(a) {
            Some(Authority::Collab(_)) | None => Err(format!("{HOST_SETTING} is \u{201c}{a}\u{201d}, which is neither \u{201c}local\u{201d} nor a WSL, SSH or container host (such as \u{201c}wsl+Ubuntu\u{201d}).")),
            Some(auth) => Ok(Some(ScratchHost::Remote(auth))),
        },
    }
}

/// Local detection's answer for the added agents: `None` while it runs.
fn local_installed(wb: &Workbench) -> Option<bool> {
    use crate::agent::Avail;
    let mut any = false;
    for e in wb.agent.entries.iter().filter(|e| crate::agent::added::is_added(wb, &e.id)) {
        match wb.agent.avail.get(&e.id) {
            None | Some(Avail::Unknown | Avail::Detecting) => return None,
            Some(Avail::Ready { .. } | Avail::NotSignedIn { .. }) => any = true,
            _ => {}
        }
    }
    Some(any)
}

/// The programs of the added agents, as a host resolves them (`AgentFind`).
fn added_programs(wb: &Workbench) -> Vec<ferrum_remote::msg_types::AgentProgramW> {
    let mut out = Vec::new();
    for e in wb.agent.entries.iter().filter(|e| crate::agent::added::is_added(wb, &e.id)) {
        let names: Vec<&String> = match &e.kind {
            ferrum_agent::registry::AgentKind::Native { program, .. } => vec![program],
            ferrum_agent::registry::AgentKind::Acp => e.programs.iter().collect(),
        };
        for n in names {
            let r = ferrum_agent::registry::program_ref(n, false);
            out.push(ferrum_remote::msg_types::AgentProgramW { name: r.name, user_defined: r.user_defined, terminal: false });
        }
    }
    out
}

/// The WSL distributions to try (on a thread: `wsl.exe -l -v` can take a second), the
/// default one first. Scripted tests on Linux: `FERRUM_TEST_WSL_DISTROS` (comma separated),
/// each the direct test server (`test+<name>`). Elsewhere: none.
pub(crate) fn list_distros(wb: &Workbench) -> Option<crossbeam_channel::Receiver<Vec<String>>> {
    // The later step of the scratch flow (after a wake) comes here too: wsl.exe is Remote's.
    if crate::features::refused(wb, crate::features::Feature::Remote, "list_distros") {
        return None;
    }
    let test = wb.start.test_mode && cfg!(not(windows));
    if !test && !cfg!(windows) {
        return None;
    }
    let (tx, rx) = crossbeam_channel::bounded(1);
    let w = wb.waker.clone();
    let spawned = std::thread::Builder::new().name("ferrum-wsl-list".into()).spawn(move || {
        let names: Vec<String> = if test {
            std::env::var("FERRUM_TEST_WSL_DISTROS").unwrap_or_default().split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
        } else {
            let mut l = ferrum_remote::bootstrap::Installer::new(&ferrum_remote::bootstrap::WslExe, "").distros().unwrap_or_default();
            l.sort_by_key(|d| !d.default);
            l.into_iter().map(|d| d.name).collect()
        };
        let _ = tx.send(names);
        w();
    });
    spawned.ok().map(|_| rx)
}

fn wsl_authority(wb: &Workbench, name: &str) -> Authority {
    if wb.start.test_mode && cfg!(not(windows)) { Authority::Test(name.to_string()) } else { Authority::Wsl(Some(name.to_string())) }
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
/// `Ok(true)`: send it now. `Ok(false)`: it is held while its folder is made on a remote
/// host and sent from there (the caller clears the input box). `Err`: nothing was created,
/// the message stays in the input box.
///
/// Where (`ferrum.agentMode.scratchHost`): the setting
/// when it names a host; automatically, this machine when an added agent is installed
/// here, otherwise the first WSL distribution where one is.
pub fn before_send(wb: &mut Workbench, cx: &mut Cx, text: &str) -> Result<bool, String> {
    if !wb.agent.scratch.pending || wb.workspace.is_some() {
        return Ok(true);
    }
    if wb.agent.scratch.remote.is_some() {
        return Err("The scratch folder of this chat is still being made.".into());
    }
    // Remote development off: the scratch folder is always made here.
    let remote_ok = wb.features.on(crate::features::Feature::Remote);
    let setting = host_setting(wb)?.filter(|h| remote_ok || matches!(h, ScratchHost::Local));
    match setting {
        None if !remote_ok => {
            wb.agent.scratch.why = "remote development is off".into();
            create_and_open_local(wb, cx).map(|_| true)
        }
        Some(ScratchHost::Local) => {
            wb.agent.scratch.why = "setting".into();
            create_and_open_local(wb, cx).map(|_| true)
        }
        Some(ScratchHost::Remote(a)) => {
            wb.agent.scratch.why = "setting".into();
            wb.agent.scratch.remote = Some(RemoteScratch { text: text.to_string(), step: Step::Start, candidates: Vec::new(), authority: a, auto: false });
            (wb.waker)();
            Ok(false)
        }
        None => match local_installed(wb) {
            Some(true) => {
                wb.agent.scratch.why = "local agents".into();
                create_and_open_local(wb, cx).map(|_| true)
            }
            // no agent here (or detection still runs): look in WSL, then decide
            installed => {
                let step = if installed.is_none() {
                    Step::LocalDetection
                } else {
                    match list_distros(wb) {
                        Some(rx) => Step::Listing(rx),
                        None => {
                            wb.agent.scratch.why = "no agent found".into();
                            return create_and_open_local(wb, cx).map(|_| true);
                        }
                    }
                };
                wb.agent.scratch.remote = Some(RemoteScratch { text: text.to_string(), step, candidates: Vec::new(), authority: Authority::Wsl(None), auto: true });
                notice(wb, "Looking for your agents\u{2026}");
                Ok(false)
            }
        },
    }
}

/// A terminal chat without a project starts
/// (`termchat::new_chat`, before the first step of its start and before the chat exists: opening
/// the folder ends every chat of the window's old one): its scratch folder is made now, as the
/// first message of a chat makes it ([`before_send`]: two `mkdir` on the UI thread, then the
/// light open), and becomes the window's folder. `Ok(None)` with nothing made when the window's chat
/// is not a chat without a project still waiting for its folder; `Ok(Some(folder))`: made. A terminal agent is resolved and
/// started on this machine, so the folder is made here; a setting that names a remote host for
/// chats without a project, or a window connected to a remote host, makes nothing and refuses
/// (`Err(refused)`, the caller's sentence). `Err` of a folder that could not be made: why.
pub fn before_terminal_start(wb: &mut Workbench, cx: &mut Cx, refused: &str) -> Result<Option<std::path::PathBuf>, String> {
    if !wb.agent.scratch.pending || wb.workspace.is_some() {
        return Ok(None);
    }
    if wb.agent.scratch.remote.is_some() {
        return Err("The scratch folder of this chat is still being made.".into());
    }
    let remote_ok = wb.features.on(crate::features::Feature::Remote);
    let setting = host_setting(wb)?.filter(|h| remote_ok || matches!(h, ScratchHost::Local));
    if matches!(setting, Some(ScratchHost::Remote(_))) || wb.host.is_remote() {
        return Err(refused.to_string());
    }
    wb.agent.scratch.why = match setting {
        Some(_) => "setting".into(),
        None => "terminal agent".into(),
    };
    create_and_open_local(wb, cx)?;
    Ok(wb.workspace.as_ref().and_then(|w| w.local_root()))
}

/// The local scratch folder, opened as the window's folder.
fn create_and_open_local(wb: &mut Workbench, cx: &mut Cx) -> Result<(), String> {
    wb.agent.scratch.host = ScratchHost::Local;
    let folder = create_local()?;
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

fn notice(wb: &mut Workbench, text: &str) {
    let sel = wb.agent.selected.clone();
    crate::agent::push_extra(wb, &sel, crate::agent::Extra::Notice(text.to_string()));
    wb.agent.chat_dirty = true;
}

/// Connect the window to `authority` (no folder yet) for a scratch folder there.
fn start_remote(wb: &mut Workbench, cx: &mut Cx, text: &str, authority: Authority, candidates: Vec<Authority>, auto: bool) {
    wb.agent.scratch.host = ScratchHost::Remote(authority.clone());
    let label = crate::host::RemoteHost::new(authority.clone(), None).label();
    notice(wb, &format!("Making a scratch folder in {label}\u{2026}"));
    let connected = wb.host.remote().is_some_and(|r| r.reopen_authority() == authority && r.phase == crate::host::Phase::Connected && wb.workspace.is_none());
    if !connected {
        wb.switch_host_now(cx, crate::host::ui::HostTarget::Remote(authority.clone(), None));
        // the switch forgets the chat state: still a chat without a project
        wb.agent.scratch.pending = true;
    }
    wb.agent.scratch.remote = Some(RemoteScratch { text: text.to_string(), step: Step::Connecting, candidates, authority, auto });
    // (connected already: the next wake asks)
    (wb.waker)();
}

/// The next host to try (auto), or give up: back to this machine with the message in the
/// input box.
fn next_candidate(wb: &mut Workbench, cx: &mut Cx) {
    let Some(mut r) = wb.agent.scratch.remote.take() else { return };
    if !r.candidates.is_empty() {
        let next = r.candidates.remove(0);
        start_remote(wb, cx, &r.text, next, r.candidates, true);
        return;
    }
    // nowhere: this machine; the chat shows the "Not installed" rows of local detection
    wb.agent.scratch.why = "no agent found".into();
    wb.agent.scratch.host = ScratchHost::Local;
    if wb.host.is_remote() {
        wb.switch_host_now(cx, crate::host::ui::HostTarget::Local(None));
        wb.agent.scratch.pending = true;
    }
    give_back(wb, &r.text, "No added agent is installed on this machine or in WSL.");
}

/// The held message goes back into the input box, with why.
fn give_back(wb: &mut Workbench, text: &str, why: &str) {
    let t = text.to_string();
    crate::workbench::views::with_aux_of::<crate::agent::chat::ChatView, _>(wb, crate::agent::VIEW_ID, |v, _| {
        v.set_input(&t);
    });
    notice(wb, why);
}

/// Something else took the window to another project: the held message is given back.
pub fn cancel_remote(wb: &mut Workbench) {
    if let Some(r) = wb.agent.scratch.remote.take() {
        give_back(wb, &r.text, "The scratch folder was not made: the window opened another project.");
    }
}

fn held_step(wb: &Workbench) -> Option<&'static str> {
    wb.agent.scratch.remote.as_ref().map(|r| r.step.name())
}

/// Wake: advance a held first message (local detection done, distributions listed, the
/// connection up, detection on the remote host done). Free when nothing is held.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let Some(step) = held_step(wb) else { return false };
    match step {
        "start" => {
            let Some(r) = wb.agent.scratch.remote.take() else { return false };
            start_remote(wb, cx, &r.text, r.authority, r.candidates, r.auto);
            true
        }
        "localDetection" => match local_installed(wb) {
            None => false,
            Some(true) => {
                let Some(r) = wb.agent.scratch.remote.take() else { return false };
                wb.agent.scratch.why = "local agents".into();
                send_local(wb, cx, &r.text);
                true
            }
            Some(false) => {
                match list_distros(wb) {
                    Some(rx) => {
                        if let Some(r) = wb.agent.scratch.remote.as_mut() {
                            r.step = Step::Listing(rx);
                        }
                    }
                    None => {
                        if let Some(r) = wb.agent.scratch.remote.take() {
                            wb.agent.scratch.why = "no agent found".into();
                            send_local(wb, cx, &r.text);
                        }
                    }
                }
                true
            }
        },
        "listing" => {
            let got = match wb.agent.scratch.remote.as_ref().map(|r| &r.step) {
                Some(Step::Listing(rx)) => rx.try_recv().ok(),
                _ => None,
            };
            let Some(names) = got else { return false };
            let mut cands: Vec<Authority> = names.iter().map(|n| wsl_authority(wb, n)).collect();
            let Some(r) = wb.agent.scratch.remote.take() else { return false };
            if cands.is_empty() {
                wb.agent.scratch.why = "no agent found".into();
                send_local(wb, cx, &r.text);
            } else {
                let first = cands.remove(0);
                start_remote(wb, cx, &r.text, first, cands, true);
            }
            true
        }
        "connecting" => {
            let phase = wb.host.remote().map(|h| h.phase.clone());
            let auto = wb.agent.scratch.remote.as_ref().is_some_and(|r| r.auto);
            match phase {
                Some(crate::host::Phase::Connected) => {
                    let has = wb.host.conn().is_some_and(|c| c.server_has(ferrum_remote::version::CAP_AGENT_SCRATCH));
                    if !has {
                        if auto {
                            next_candidate(wb, cx);
                        } else if let Some(r) = wb.agent.scratch.remote.take() {
                            let label = wb.host.label();
                            give_back(wb, &r.text, &format!("The Ferrum server in {label} is too old to make a scratch folder. Reconnect to update it."));
                        }
                        return true;
                    }
                    let sent = if auto {
                        let programs = added_programs(wb);
                        crate::host::request(wb, crate::host::Pending::Find, |id| ferrum_remote::Msg::AgentFind(ferrum_remote::msg_types::AgentFind { id, programs }))
                    } else {
                        crate::host::request(wb, crate::host::Pending::Scratch, |id| ferrum_remote::Msg::ScratchNew(ferrum_remote::msg_types::ScratchNew { id }))
                    };
                    if sent && let Some(r) = wb.agent.scratch.remote.as_mut() {
                        r.step = if auto { Step::Finding } else { Step::Making };
                    }
                    true
                }
                Some(crate::host::Phase::Failed(why)) | Some(crate::host::Phase::Disconnected(why)) => {
                    if auto {
                        next_candidate(wb, cx);
                    } else if let Some(r) = wb.agent.scratch.remote.take() {
                        let label = wb.host.label();
                        give_back(wb, &r.text, &format!("Could not connect to {label}: {why}"));
                    }
                    true
                }
                Some(_) => false,
                None => {
                    // the window left the host (another project): the message comes back
                    cancel_remote(wb);
                    true
                }
            }
        }
        "detecting" => {
            let sel = wb.agent.selected.clone();
            let detecting = matches!(wb.agent.avail.get(&sel), None | Some(crate::agent::Avail::Unknown | crate::agent::Avail::Detecting));
            if detecting {
                crate::agent::ensure_detect(wb, false);
                return false;
            }
            let Some(r) = wb.agent.scratch.remote.take() else { return false };
            wb.run_command(cx, "workbench.action.chat.submit", &serde_json::json!({ "text": r.text }));
            true
        }
        _ => false,
    }
}

/// Send the held message in a local scratch folder (made now).
fn send_local(wb: &mut Workbench, cx: &mut Cx, text: &str) {
    match create_and_open_local(wb, cx) {
        Ok(()) => {
            wb.run_command(cx, "workbench.action.chat.submit", &serde_json::json!({ "text": text }));
        }
        Err(e) => give_back(wb, text, &e),
    }
}

/// A control-channel answer of the host (`ScratchMade`, `AgentFound`, or an error).
pub fn on_reply(wb: &mut Workbench, cx: &mut Cx, m: ferrum_remote::Msg) {
    use ferrum_remote::Msg;
    if wb.agent.scratch.remote.is_none() {
        return;
    }
    match m {
        Msg::AgentFound(f) => {
            if f.found.iter().any(|b| *b) {
                let label = wb.host.label();
                wb.agent.scratch.why = format!("agents in {label}");
                let sent = crate::host::request(wb, crate::host::Pending::Scratch, |id| Msg::ScratchNew(ferrum_remote::msg_types::ScratchNew { id }));
                if sent && let Some(r) = wb.agent.scratch.remote.as_mut() {
                    r.step = Step::Making;
                }
            } else {
                next_candidate(wb, cx);
            }
        }
        Msg::ScratchMade(made) => match made.path {
            Some(p) => {
                log::info!("scratch folder {} made in {}", p.display(), wb.host.label());
                if let Some(r) = wb.agent.scratch.remote.as_mut() {
                    r.step = Step::Opening(p.clone());
                }
                crate::host::open_folder(wb, p);
            }
            None => {
                if let Some(r) = wb.agent.scratch.remote.take() {
                    let label = wb.host.label();
                    give_back(wb, &r.text, &format!("No scratch folder could be made in {label}: {}", made.error));
                }
            }
        },
        Msg::Error(e) => {
            if let Some(r) = wb.agent.scratch.remote.take() {
                let label = wb.host.label();
                give_back(wb, &r.text, &format!("No scratch folder could be made in {label}: {}", e.message));
            }
        }
        _ => {}
    }
    cx.request_redraw();
}

/// The window's folder opened (light): the remote scratch folder of a held message, when it
/// is that one and the server says it is a scratch folder.
pub fn opened(wb: &mut Workbench) {
    let root = wb.workspace.as_ref().and_then(|w| w.root.as_remote().cloned());
    let scratch = wb.trust.scratch;
    let Some(r) = wb.agent.scratch.remote.as_mut() else { return };
    let Step::Opening(p) = &r.step else { return };
    if root.as_ref() != Some(p) || !scratch {
        return;
    }
    r.step = Step::Detecting;
    wb.agent.scratch.pending = false;
    wb.agent.scratch.created += 1;
    (wb.waker)();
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
        "host": wb.agent.scratch.host.name(),
        "why": wb.agent.scratch.why,
        "held": wb.agent.scratch.remote.as_ref().map(|r| json!({ "step": r.step.name(), "host": ScratchHost::Remote(r.authority.clone()).name(), "candidates": r.candidates.len() })),
        "root": root_display(),
        "unavailable": self::root().err(),
    });
    (project, scratch)
}

fn root_display() -> Option<String> {
    root().ok().map(|r| r.to_string_lossy().into_owned())
}

/// Scripted tests only: `ferrum.agentMode.test.newChatNoProject` (Agent Mode's "New Chat
/// Without a Project" is a command of A5; this one reaches [`new_chat`] before it exists).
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
