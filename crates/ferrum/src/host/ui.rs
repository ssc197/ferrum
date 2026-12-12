//! What the user sees of the remote connection, VS Code style: the remote indicator at the
//! far left of the status bar, its menu, the commands ("WSL: Connect to WSL", ...), the
//! window title suffix (`[WSL: Ubuntu]`), the disconnected banner and the warnings.

use super::launch::{UncAction, UncPref};
use super::{Authority, Host, HostPath, Phase};
use crate::commands::Command;
use crate::notify::{Level, ToastAction};
use crate::quick_input::{self, QuickItem};
use crate::statusbar::StatusItem;
use crate::workbench::Workbench;
use crossbeam_channel::Receiver;
use ferrum_gfx::Cx;
use ferrum_remote::RemotePath;
use serde_json::{Value, json};

pub const STATUS_ID: &str = "status.remote";
pub const TOAST_DISCONNECTED: &str = "remote.disconnected";
pub const TOAST_FAILED: &str = "remote.failed";
pub const TOAST_MNT: &str = "remote.mntWarning";
pub const TOAST_UNC: &str = "remote.uncReopen";
/// `state.json` "don't show again" key of the `/mnt/<drive>` warning.
pub const DONT_SHOW_MNT: &str = "remote.mntWarning";
pub const TOAST_LAUNCHER: &str = "remote.launcherHint";
pub const DONT_SHOW_LAUNCHER: &str = "remote.launcherHint";

/// UI-thread state of the remote commands (the distro list is read off the UI thread).
#[derive(Default)]
pub struct RemoteUi {
    distros: Option<Receiver<Result<Vec<ferrum_remote::bootstrap::DistroInfo>, String>>>,
    /// SSH hosts / running containers / an ssh config update (`hosts.rs`).
    pub listing: Option<Receiver<super::hosts::Listing>>,
    /// Read-only views of remote files (`preview.rs`).
    pub previews: super::preview::Previews,
}

/// Where a host switch goes.
#[derive(Clone, Debug, PartialEq)]
pub enum HostTarget {
    Local(Option<std::path::PathBuf>),
    Remote(Authority, Option<RemotePath>),
}

/// The remote indicator (called from `Workbench::update_builtin_status`).
pub fn decorate_status(wb: &mut Workbench) {
    // Remote development is off: no indicator in a local window.
    if !wb.features.on(crate::features::Feature::Remote) && matches!(wb.host, Host::Local) {
        wb.status.remove(STATUS_ID);
        return;
    }
    let bg = wb.theme.status_remote_bg;
    let fg = wb.theme.status_remote_fg;
    let in_wsl = local_folder_in_wsl(wb);
    let (text, tooltip) = match &wb.host {
        // A Windows window on a folder that is inside a distro: an inviting state (VS Code's
        // remote corner): click -> "Reopen Folder in WSL".
        Host::Local if in_wsl.is_some() => {
            let d = in_wsl.as_ref().map(|x| x.0.clone()).unwrap_or_default();
            ("Open in WSL".to_string(), format!("This folder is in the WSL distribution '{d}': click to reopen it in WSL"))
        }
        Host::Local => (String::new(), "Open a Remote Window".to_string()),
        // A collaboration guest window.
        Host::Remote(r) if r.is_collab() => match &r.phase {
            Phase::Connected => (r.label(), format!("Joined {}'s collaboration session", r.distro)),
            Phase::Disconnected(why) => ("Disconnected from collaboration session".into(), format!("The connection was lost: {why}.")),
            Phase::Failed(why) => ("Collaboration: not connected".into(), why.clone()),
            _ => ("Joining…".into(), "Joining the collaboration session".into()),
        },
        Host::Remote(r) => match &r.phase {
            Phase::Connected => (r.label(), format!("Editing on {}", r.label())),
            Phase::Opening | Phase::Connecting => ("Opening Remote…".into(), format!("Connecting to {}", r.label())),
            Phase::Installing => (format!("Installing Ferrum server in {}…", r.distro_or_default()), format!("Copying the Ferrum server to {} (once per Ferrum version)", r.label())),
            Phase::NeedsServer(id) if crate::components::is_downloading(wb, id) => {
                ("Needs the Ferrum server".into(), format!("Downloading the Ferrum server for {}. It connects when the download is done.", r.label()))
            }
            Phase::NeedsServer(_) => ("Needs the Ferrum server".into(), format!("{} has no Ferrum server: download it to connect.", r.label())),
            Phase::SigningIn(why) => (format!("{}: sign in in the terminal…", r.label()), format!("ssh needs you: {why}. Answer its prompts in the terminal.")),
            Phase::Disconnected(why) => (format!("Disconnected from {}", r.label()), format!("The connection was lost: {why}. Click for options.")),
            Phase::Failed(why) => (format!("{}: not connected", r.label()), format!("Could not connect: {why}. Click for options.")),
        },
    };
    // Lost / failed: the warning colors (nothing on this host works until reconnected).
    let lost = wb.host.remote().is_some_and(|r| matches!(r.phase, Phase::Disconnected(_) | Phase::Failed(_) | Phase::NeedsServer(_)));
    let (bg, fg) = if lost {
        (wb.theme.status_warning_bg, wb.theme.status_warning_fg)
    } else {
        (bg, fg)
    };
    let mut it = StatusItem::new(STATUS_ID, text).left(i32::MAX).icon(crate::icons::Icon::Remote).command("workbench.action.remote.showMenu");
    it.tooltip = tooltip;
    it.background = Some(bg);
    it.color = Some(fg);
    wb.status.set(it);
}

/// `proj [WSL: Ubuntu] - Ferrum`.
pub fn window_title(folder: Option<&str>, host: &Host) -> String {
    let label = host.label();
    match (folder, label.is_empty()) {
        (Some(f), true) => format!("{f} - Ferrum"),
        (Some(f), false) => format!("{f} [{label}] - Ferrum"),
        (None, true) => "Ferrum".into(),
        (None, false) => format!("[{label}] - Ferrum"),
    }
}

/// Does a "Reconnect" belong in the menu or notice of this window? Not while Remote is off (a
/// reconnect would only refuse again); a collaboration guest window is exempt, as it is from the
/// refusal itself (`host::refused_off`).
pub fn reconnect_offered(wb: &Workbench) -> bool {
    wb.features.on(crate::features::Feature::Remote) || wb.host.is_collab()
}

/// The non-modal "Disconnected" banner (VS Code: a notification with Reconnect / Close).
pub const TOAST_SAVE_OFFLINE: &str = "remote.saveOffline";
pub const TOAST_SAVE_INCOMPLETE: &str = "remote.saveIncomplete";

/// A remote document was saved while its host is disconnected: fail fast, no dialog.
pub fn save_offline(wb: &mut Workbench, title: &str, label: &str) {
    let msg = format!("Not connected to {label}: '{title}' was not saved. Your changes are kept (and protected by the recovery journal).");
    log::warn!("{msg}");
    let actions = if reconnect_offered(wb) { vec![ToastAction::new("Reconnect", "ferrum.remote.reconnect", Value::Null)] } else { Vec::new() };
    wb.toasts.push_keyed(TOAST_SAVE_OFFLINE, Level::Warning, &msg, actions, true);
}

/// A remote save that timed out / lost the link (non-blocking: typing goes on).
pub fn save_incomplete(wb: &mut Workbench, msg: &str) {
    let actions = if wb.host.conn().is_none() && reconnect_offered(wb) { vec![ToastAction::new("Reconnect", "ferrum.remote.reconnect", Value::Null)] } else { Vec::new() };
    wb.toasts.push_keyed(TOAST_SAVE_INCOMPLETE, Level::Error, msg, actions, true);
}

pub fn show_disconnected(wb: &mut Workbench, label: &str) {
    let mut actions = Vec::new();
    if reconnect_offered(wb) {
        actions.push(ToastAction::new("Reconnect", "ferrum.remote.reconnect", Value::Null));
    }
    actions.push(ToastAction::new("Close Remote", "workbench.action.remote.close", Value::Null));
    wb.toasts.push_keyed(TOAST_DISCONNECTED, Level::Warning, &format!("Disconnected from {label}"), actions, true);
}

pub fn show_failed(wb: &mut Workbench, label: &str, why: &str) {
    let mut actions = Vec::new();
    if reconnect_offered(wb) {
        actions.push(ToastAction::new("Retry", "ferrum.remote.reconnect", Value::Null));
    }
    actions.push(ToastAction::new("Show Log", "remote-wsl.showLog", Value::Null));
    actions.push(ToastAction::new("Close Remote", "workbench.action.remote.close", Value::Null));
    wb.toasts.push_keyed(TOAST_FAILED, Level::Error, &format!("Could not connect to {label}: {why}"), actions, true);
}

/// The `/mnt/<drive>` warning, once per folder open unless "Don't Show Again".
pub fn maybe_warn_mnt(wb: &mut Workbench) {
    let Some(r) = wb.host.remote_mut() else { return };
    if r.mnt_checked {
        return;
    }
    let (Some(folder), Some(env)) = (r.folder.clone(), r.env.as_ref()) else { return };
    r.mnt_checked = true;
    let root = if env.automount_root.is_empty() { "/mnt/".to_string() } else { env.automount_root.clone() };
    if wb.store.state.dont_show.iter().any(|k| k == DONT_SHOW_MNT) {
        return;
    }
    if let Some(msg) = super::launch::mnt_warning(&folder, &root) {
        wb.toasts.push_keyed(TOAST_MNT, Level::Warning, &msg, vec![ToastAction::new("Don't Show Again", "ferrum.remote.dontShowMntWarning", Value::Null)], true);
        log::warn!("remote: {msg}");
    }
}

/// Opening a local folder `path`: a `\\wsl$\<distro>\...` path asks (once) whether to reopen
/// it in WSL, or reopens it without asking when the user chose "Always". Returns true when
/// the folder is reopened in WSL instead.
pub fn check_unc_open(wb: &mut Workbench, cx: &mut Cx, path: &std::path::Path) -> bool {
    // Remote development is off: a WSL folder opens as the local folder it is, no question.
    if !wb.features.on(crate::features::Feature::Remote) {
        return false;
    }
    let pref = UncPref::from_state(wb.store.state.wsl_unc_choice.as_deref());
    match super::launch::unc_action(&path.to_string_lossy(), pref) {
        UncAction::OpenLocal => false,
        UncAction::Reopen { distro, linux } => {
            wb.switch_host(cx, HostTarget::Remote(Authority::Wsl(Some(distro)), Some(linux)));
            true
        }
        UncAction::Ask { distro, linux } => {
            let key = ferrum_remote::path::remote_key(&distro, &linux);
            if wb.store.state.wsl_unc_never_folders.contains(&key) {
                return false;
            }
            let args = json!({ "distro": distro, "path": linux.display(), "key": key });
            // Sticky: stays until answered (a WSL project opened as a Windows folder is
            // exactly the case where the user would otherwise never learn about WSL mode).
            wb.toasts.push_keyed(
                TOAST_UNC,
                Level::Info,
                &format!(
                    "This folder is in the WSL distribution '{distro}'. Reopen it in WSL to use the distribution's tools, language servers, Git and terminal, with fast file access."
                ),
                vec![
                    ToastAction::new("Reopen in WSL", "ferrum.remote.uncReopen", args.clone()),
                    ToastAction::new("Not Now", "ferrum.remote.uncNotNow", Value::Null),
                    ToastAction::new("Don't Ask Again for This Folder", "ferrum.remote.uncNeverFolder", args),
                ],
                true,
            );
            false
        }
    }
}

/// The open local folder, if it lives in a WSL distribution: (distro, Linux path).
pub fn local_folder_in_wsl(wb: &Workbench) -> Option<(String, RemotePath)> {
    if wb.host.is_remote() {
        return None;
    }
    let root = wb.workspace.as_ref()?.local_root()?;
    super::launch::wsl_location(&root.to_string_lossy())
}

/// The remote menu (click on the indicator), VS Code's order.
pub fn show_menu(wb: &mut Workbench) {
    if !wb.features.on(crate::features::Feature::Remote) {
        // Remote is off: a local window has no menu, a remote one only the ways out.
        if wb.host.is_remote() {
            show_exits(wb);
        }
        return;
    }
    let reconnect = reconnect_offered(wb);
    let mut items = Vec::new();
    let mut add = |label: &str, id: &str, description: &str| {
        items.push(QuickItem { label: label.into(), id: id.into(), description: description.into(), ..Default::default() })
    };
    match &wb.host {
        // SSH / container windows: VS Code's Remote-SSH / Dev Containers entries.
        Host::Remote(r) if !r.is_wsl() => {
            if matches!(r.phase, Phase::NeedsServer(_)) {
                add("Download Ferrum server", "ferrum.remote.downloadServer", &r.label());
            }
            if reconnect && matches!(r.phase, Phase::Disconnected(_) | Phase::Failed(_) | Phase::NeedsServer(_)) {
                add("Reconnect", "ferrum.remote.reconnect", &r.label());
            }
            add("Close Remote Connection", "workbench.action.remote.close", "Remote");
            if r.folder.is_some() {
                add("Reopen Folder Locally", "ferrum.remote.reopenLocally", "Remote");
            }
            add("Connect Current Window to Host...", "opensshremotes.openEmptyWindowInCurrentWindow", "Remote-SSH");
            add("Attach to Running Container...", "remote-containers.attachToRunningContainer", "Dev Containers");
            add("Connect to WSL", "remote-wsl.connect", "WSL");
            add("Recent Remotes...", "ferrum.remote.showRecent", "Remote Explorer");
            add("Show Log", "remote-wsl.showLog", "Remote");
        }
        Host::Remote(r) => {
            if matches!(r.phase, Phase::NeedsServer(_)) {
                add("Download Ferrum server", "ferrum.remote.downloadServer", &r.label());
            }
            if reconnect && matches!(r.phase, Phase::Disconnected(_) | Phase::Failed(_) | Phase::NeedsServer(_)) {
                add("Reconnect", "ferrum.remote.reconnect", &r.label());
            }
            if r.folder.is_some() && matches!(r.authority, Authority::Wsl(_)) {
                add("Reopen Folder in Windows", "remote-wsl.reopenInWindows", "WSL");
            }
            add("Connect to WSL", "remote-wsl.connect", "WSL");
            add("Connect to WSL using Distro...", "remote-wsl.connectUsingDistro", "WSL");
            add("Close Remote Connection", "workbench.action.remote.close", "Remote");
            add("Show Log", "remote-wsl.showLog", "WSL");
        }
        Host::Local => {
            let reopen = local_folder_in_wsl(wb).is_some();
            if reopen {
                add("Reopen Folder in WSL", "remote-wsl.reopenInWSL", "WSL");
            }
            add("Connect Current Window to Host...", "opensshremotes.openEmptyWindowInCurrentWindow", "Remote-SSH");
            add("Add New SSH Host...", "opensshremotes.addNewSshHost", "Remote-SSH");
            add("Attach to Running Container...", "remote-containers.attachToRunningContainer", "Dev Containers");
            add("Connect to WSL", "remote-wsl.connect", "WSL");
            add("Connect to WSL using Distro...", "remote-wsl.connectUsingDistro", "WSL");
            add("Recent Remotes...", "ferrum.remote.showRecent", "Remote Explorer");
            add("Show Log", "remote-wsl.showLog", "WSL");
        }
    }
    quick_input::open_pick(wb, "Select an option to open a Remote Window", items, |wb, cx, it| {
        let id = it.id.clone();
        wb.run_command(cx, &id, &Value::Null);
    });
}

/// The remote menu while Remote is off: only what leaves the remote window.
fn show_exits(wb: &mut Workbench) {
    let mut items = vec![QuickItem { label: "Close Remote Connection".into(), id: "workbench.action.remote.close".into(), description: "Remote".into(), ..Default::default() }];
    if wb.host.remote().is_some_and(|r| r.folder.is_some()) {
        items.push(QuickItem { label: "Reopen Folder Locally".into(), id: "ferrum.remote.reopenLocally".into(), description: "Remote".into(), ..Default::default() });
    }
    items.push(QuickItem { label: "Show Log".into(), id: "remote-wsl.showLog".into(), description: "Remote".into(), ..Default::default() });
    quick_input::open_pick(wb, "Remote development is turned off", items, |wb, cx, it| {
        let id = it.id.clone();
        wb.run_command(cx, &id, &Value::Null);
    });
}

/// Distros for the picker, read on a thread (`wsl.exe -l -v` can take a second).
pub(crate) fn start_distro_list(wb: &mut Workbench) {
    if crate::features::refused(wb, crate::features::Feature::Remote, "start_distro_list") {
        wb.notify(Level::Info, crate::features::Feature::Remote.off_text());
        return;
    }
    let (tx, rx) = crossbeam_channel::bounded(1);
    let w = wb.waker.clone();
    let test = wb.start.test_mode;
    let r = std::thread::Builder::new().name("ferrum-wsl-list".into()).spawn(move || {
        let res = if test && cfg!(not(windows)) {
            // Scripted tests on Linux: the direct test server stands in for a distro.
            Ok(vec![ferrum_remote::bootstrap::DistroInfo { name: "test".into(), state: "Running".into(), version: 2, default: true }])
        } else {
            ferrum_remote::bootstrap::Installer::new(&ferrum_remote::bootstrap::WslExe, "").distros().map_err(|e| e.to_string())
        };
        let _ = tx.send(res);
        w();
    });
    match r {
        Ok(_) => wb.remote_ui.distros = Some(rx),
        Err(e) => wb.notify(Level::Error, &format!("Could not list the WSL distributions: {e}")),
    }
}

/// Drain the distro list (from `Workbench::on_wake`).
pub fn on_wake(wb: &mut Workbench) -> bool {
    let listed = super::hosts::on_wake(wb);
    let Some(rx) = wb.remote_ui.distros.as_ref() else { return listed };
    let Ok(res) = rx.try_recv() else { return listed };
    wb.remote_ui.distros = None;
    match res {
        Err(e) => wb.notify(Level::Error, &format!("Could not list the WSL distributions: {e}")),
        Ok(list) if list.is_empty() => wb.notify(Level::Info, "No WSL distribution is installed. Install one with: wsl.exe --install"),
        Ok(mut list) => {
            list.sort_by_key(|d| !d.default);
            let test = wb.start.test_mode && cfg!(not(windows));
            let items = list
                .iter()
                .map(|d| QuickItem {
                    label: d.name.clone(),
                    description: format!("{}{}", if d.default { "default distro" } else { "" }, if d.version == 1 { " (WSL 1)" } else { "" }).trim().to_string(),
                    id: if test { format!("test+{}", d.name) } else { format!("wsl+{}", d.name) },
                    ..Default::default()
                })
                .collect();
            quick_input::open_pick(wb, "Select the WSL distro to connect to", items, |wb, cx, it| {
                if let Some(a) = Authority::parse(&it.id) {
                    wb.switch_host(cx, HostTarget::Remote(a, None));
                }
            });
        }
    }
    true
}

/// Where the ways out of a remote window are listed in the palette: whenever Remote is on, and in a
/// window that is still remote with it off (a local window with Remote off lists none of them).
pub(super) fn exit_listed(wb: &Workbench) -> bool {
    wb.features.on(crate::features::Feature::Remote) || (wb.host.is_remote() && !wb.host.is_collab())
}

/// The commands that leave a remote window. Core, outside the Remote scope: with Remote switched
/// off in a window that stays connected (the unsaved-changes prompt was cancelled, or the
/// connection dropped) they are the only way out, and the indicator and the notices run them.
pub fn register_exits(wb: &mut Workbench) {
    let r = &mut wb.commands;
    r.register(
        Command::new("workbench.action.remote.showMenu", "Show Remote Menu", |wb, _cx, _| show_menu(wb))
            .category("Remote")
            .palette_when(exit_listed),
    );
    r.register(
        Command::new("remote-wsl.reopenInWindows", "Reopen Folder in Windows", |wb, cx, _| {
            let target = wb.host.remote().and_then(|r| {
                let f = r.folder.as_ref()?;
                let auto = r.env.as_ref().map(|e| e.automount_root.clone()).unwrap_or_else(|| "/mnt/".into());
                ferrum_remote::path::wsl_to_windows(f, &r.distro, &auto)
            });
            match target {
                Some(w) if cfg!(windows) => {
                    wb.skip_wsl_prompt = true;
                    wb.switch_host(cx, HostTarget::Local(Some(std::path::PathBuf::from(w))));
                }
                _ => wb.notify(Level::Info, "Reopening a WSL folder in Windows needs the Windows build."),
            }
        })
        .category("WSL")
        .palette_when(exit_listed),
    );
    r.register(
        Command::new("workbench.action.remote.close", "Close Remote Connection", |wb, cx, _| {
            if wb.host.is_remote() {
                wb.switch_host(cx, HostTarget::Local(None));
            }
        })
        .category("Remote")
        .palette_when(exit_listed),
    );
    r.register(
        Command::new("remote-wsl.showLog", "Show Log", |wb, cx, _| {
            if let Some(i) = wb.panel.index_of(crate::output::ID) {
                wb.panel.active = i;
                wb.panel.visible = true;
            }
            cx.request_redraw();
        })
        .category("WSL")
        .palette_when(exit_listed),
    );
    super::hosts::register_reopen_locally(r);
}

pub fn register(wb: &mut Workbench) {
    super::hosts::register(wb);
    let r = &mut wb.commands;
    r.register(
        Command::new("remote-wsl.connect", "Connect to WSL", |wb, cx, _| {
            let a = if wb.start.test_mode && cfg!(not(windows)) { Authority::Test("test".into()) } else { Authority::Wsl(None) };
            wb.switch_host(cx, HostTarget::Remote(a, None));
        })
        .category("WSL"),
    );
    r.register(
        Command::new("remote-wsl.connectUsingDistro", "Connect to WSL using Distro...", |wb, cx, a| {
            if let Some(d) = a.get("distro").and_then(Value::as_str).and_then(|d| Authority::parse(&format!("wsl+{d}"))) {
                wb.switch_host(cx, HostTarget::Remote(d, None));
            } else {
                start_distro_list(wb);
            }
        })
        .category("WSL"),
    );
    r.register(
        Command::new("remote-wsl.reopenInWSL", "Reopen Folder in WSL", |wb, cx, _| match local_folder_in_wsl(wb) {
            Some((distro, linux)) => wb.switch_host(cx, HostTarget::Remote(Authority::Wsl(Some(distro)), Some(linux))),
            None => wb.notify(Level::Info, "The open folder is not in a WSL distribution (\\\\wsl$\\ or \\\\wsl.localhost\\)."),
        })
        .category("WSL"),
    );
    r.register(
        Command::new("ferrum.remote.downloadServer", "Download Ferrum Server", |wb, cx, _| {
            crate::components::server::download_for_window(wb);
            cx.request_redraw();
        })
        .category("Remote")
        // Listed only in a window that waits for its server: anywhere else it does nothing.
        .palette_when(crate::components::server::waiting_for_server),
    );
    r.register(Command::new("ferrum.remote.reconnect", "Reconnect", |wb, cx, _| super::reconnect(wb, cx)).category("Remote"));
    r.register(
        Command::new("ferrum.remote.dontShowMntWarning", "Don't Show the Windows Drive Warning Again", |wb, _cx, _| {
            if !wb.store.state.dont_show.iter().any(|k| k == DONT_SHOW_MNT) {
                wb.store.state.dont_show.push(DONT_SHOW_MNT.into());
                wb.store.save_in_background();
            }
        })
        .hidden(),
    );
    r.register(
        Command::new("ferrum.remote.dontShowLauncherHint", "Don't Show the Launcher Hint Again", |wb, _cx, _| {
            if !wb.store.state.dont_show.iter().any(|k| k == DONT_SHOW_LAUNCHER) {
                wb.store.state.dont_show.push(DONT_SHOW_LAUNCHER.into());
                wb.store.save_in_background();
            }
        })
        .hidden(),
    );
    let reopen = |wb: &mut Workbench, cx: &mut Cx, a: &Value| {
        let d = a.get("distro").and_then(Value::as_str).filter(|d| super::valid_distro_name(d)).map(str::to_string);
        let p = a.get("path").and_then(Value::as_str).and_then(|p| RemotePath::parse(p).ok()).filter(RemotePath::is_absolute);
        if let (Some(d), Some(p)) = (d, p) {
            wb.switch_host(cx, HostTarget::Remote(Authority::Wsl(Some(d)), Some(p)));
        }
    };
    r.register(Command::new("ferrum.remote.uncReopen", "Reopen Folder in WSL", reopen).hidden());
    r.register(Command::new("ferrum.remote.uncNotNow", "Not Now", |wb, _cx, _| wb.toasts.dismiss_key(TOAST_UNC)).hidden());
    r.register(
        Command::new("ferrum.remote.uncNeverFolder", "Don't Ask Again for This Folder", |wb, _cx, a| {
            if let Some(k) = a.get("key").and_then(Value::as_str)
                && !wb.store.state.wsl_unc_never_folders.iter().any(|x| x == k)
            {
                wb.store.state.wsl_unc_never_folders.push(k.to_string());
                wb.store.save_in_background();
            }
            wb.toasts.dismiss_key(TOAST_UNC);
        })
        .hidden(),
    );
    r.register(
        Command::new("ferrum.remote.uncAlways", "Always Reopen WSL Folders in WSL", move |wb, cx, a| {
            wb.store.state.wsl_unc_choice = Some("always".into());
            wb.store.save_in_background();
            reopen(wb, cx, a);
        })
        .hidden(),
    );
    r.register(
        Command::new("ferrum.remote.uncNever", "Never Ask to Reopen WSL Folders in WSL", |wb, _cx, _| {
            wb.store.state.wsl_unc_choice = Some("never".into());
            wb.store.save_in_background();
        })
        .hidden(),
    );
    // Scripted tests: kill the server process (a crash / `wsl --shutdown`).
    r.register(
        Command::new("workbench.test.remote.kill", "Kill Remote Server (test)", |wb, _cx, _| {
            if let Some(c) = wb.host.remote().and_then(|r| r.conn.as_ref()) {
                c.kill();
            }
        })
        .test_only(),
    );
    // Scripted tests: stall / resume the server (SIGSTOP / SIGCONT of the direct child) and
    // shorten the request deadline (`{"ms": n}`), to test that typing never waits for it.
    for (id, sig) in [("workbench.test.remote.stop", "-STOP"), ("workbench.test.remote.cont", "-CONT")] {
        r.register(
            Command::new(id, "Signal Remote Server (test)", move |wb, _cx, _| {
                if let Some(pid) = wb.host.remote().and_then(|r| r.conn.as_ref()).and_then(|c| c.child_pid()) {
                    let _ = std::process::Command::new("kill").arg(sig).arg(pid.to_string()).status();
                }
            })
            .test_only(),
        );
    }
    r.register(
        Command::new("workbench.test.remote.timeout", "Remote Request Timeout (test)", |wb, _cx, a| {
            if let (Some(c), Some(ms)) = (wb.host.remote().and_then(|r| r.conn.as_ref()), a.get("ms").and_then(Value::as_u64)) {
                c.set_request_timeout(std::time::Duration::from_millis(ms));
            }
        })
        .test_only(),
    );
}

/// Dump-state `/remote`.
pub fn dump(wb: &Workbench) -> Value {
    let mut v = dump_host(wb);
    // The explorer rows as relative paths (`src/`, `src/main.rs`), and probes of the
    // effective settings (the workspace layer and its trust restriction).
    if let Some(ws) = wb.workspace.as_ref() {
        let rows: Vec<String> = ws
            .tree
            .visible_rows()
            .iter()
            .filter(|r| r.more == 0)
            .take(500)
            .map(|r| {
                let p = ws.tree.entry_path(r.entry_id);
                let rel = p.relative_to(&ws.root).unwrap_or_else(|| p.display());
                if r.is_dir { format!("{rel}/") } else { rel }
            })
            .collect();
        v["tree"] = json!(rows);
        v["gitTrusted"] = json!(ws.git.is_trusted());
        v["serverEvents"] = json!(ws.git.remote_service().map(|g| g.server_events()));
    }
    // Test hosts (a local child process): the server's context switches, all threads
    // (the idle-energy tests compare two dumps).
    if let Some(r) = wb.host.remote()
        && (matches!(r.authority, Authority::Test(_)) || wb.start.test_mode)
        && let Some(pid) = r.info.as_ref().map(|i| i.pid)
    {
        v["serverCtxt"] = json!(ctxt_switches(pid));
        // which services the server runs (in Agent Mode none of the folder's)
        v["serverThreads"] = json!(thread_names(pid));
    }
    // Bytes on the link (sent, received): an idle window moves none.
    if let Some(c) = wb.host.conn() {
        let (tx, rx) = c.traffic();
        v["linkBytes"] = json!({"sent": tx, "received": rx});
    }
    v["settings"] = json!({
        "tabSize": wb.settings.tab_size(),
        "shell": wb.settings.terminal_shell(),
        "workspaceLayer": wb.settings.workspace_layer_external().is_some(),
    });
    v
}

/// The names of the threads of `pid`, sorted (Linux; else empty).
fn thread_names(pid: u32) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/task")).map(|d| d.flatten().filter_map(|t| std::fs::read_to_string(t.path().join("comm")).ok()).map(|s| s.trim().to_string()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Voluntary + involuntary context switches of every thread of `pid` (Linux; else None).
fn ctxt_switches(pid: u32) -> Option<u64> {
    let rd = std::fs::read_dir(format!("/proc/{pid}/task")).ok()?;
    let mut n = 0u64;
    for t in rd.flatten() {
        let s = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
        for l in s.lines() {
            if let Some(v) = l.strip_prefix("voluntary_ctxt_switches:").or_else(|| l.strip_prefix("nonvoluntary_ctxt_switches:")) {
                n += v.trim().parse::<u64>().unwrap_or(0);
            }
        }
    }
    Some(n)
}

fn dump_host(wb: &Workbench) -> Value {
    match &wb.host {
        Host::Local => json!({ "host": "local" }),
        Host::Remote(r) => json!({
            "host": "remote",
            "authority": r.key_prefix(),
            "label": r.label(),
            "distro": r.distro,
            "state": match &r.phase {
                Phase::Opening => "opening",
                Phase::Installing => "installing",
                Phase::Connecting => "connecting",
                Phase::SigningIn(_) => "signingIn",
                Phase::NeedsServer(_) => "needsServer",
                Phase::Connected => "connected",
                Phase::Disconnected(_) => "disconnected",
                Phase::Failed(_) => "failed",
            },
            "reason": match &r.phase { Phase::Disconnected(w) | Phase::Failed(w) | Phase::SigningIn(w) | Phase::NeedsServer(w) => Value::from(w.clone()), _ => Value::Null },
            "generation": r.generation,
            "folder": r.folder.as_ref().map(|f| f.display().into_owned()),
            "home": r.env.as_ref().map(|e| e.home.display().into_owned()),
            "shell": r.env.as_ref().map(|e| e.shell.clone()),
            "serverPid": r.info.as_ref().map(|i| i.pid),
            "childPid": r.conn.as_ref().and_then(|c| c.child_pid()),
            "traffic": r.conn.as_ref().map(|c| { let (s, rcv) = c.traffic(); json!([s, rcv]) }),
            "trustKey": r.folder.as_ref().map(|f| r.key_of(f)),
            "offline": wb.host.offline(),
            "title": window_title(wb.workspace.as_ref().and_then(|w| w.root.file_name()).as_deref(), &wb.host),
        }),
    }
}

/// The trust record key of a host path (`wsl+Ubuntu:/home/me/proj`, or the local path).
pub fn trust_key(host: &Host, p: &HostPath) -> String {
    match (host, p) {
        (Host::Remote(r), HostPath::Remote(rp)) => r.key_of(rp),
        (_, p) => p.display(),
    }
}
