//! VS Code's Remote-SSH and "Attach to Running Container" commands: the host and container
//! picks (listed off the UI thread), "+ Add New SSH Host..." (the line is shown before it
//! is written to the user's ssh config), "Reopen Folder Locally" and the recent remotes
//! (a Remote Explorer in a Quick Pick).

use super::ui::HostTarget;
use super::{Authority, HostPath};
use crate::commands::Command;
use crate::notify::{Level, ToastAction};
use crate::quick_input::{self, QuickItem};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use ferrum_remote::RemotePath;
use ferrum_remote::launcher::{self, ContainerInfo};
use ferrum_remote::sshconfig::{self, SshHost};
use serde_json::{Value, json};

pub const TOAST_ADD_HOST: &str = "remote.ssh.addHost";

/// Answers of the background listings.
pub enum Listing {
    Hosts(Vec<SshHost>),
    Containers(Result<Vec<ContainerInfo>, String>),
    Added(Result<String, String>),
}

pub(crate) fn spawn_listing(wb: &mut Workbench, name: &str, f: impl FnOnce() -> Listing + Send + 'static) {
    if crate::features::refused(wb, crate::features::Feature::Remote, "spawn_listing") {
        wb.notify(Level::Info, crate::features::Feature::Remote.off_text());
        return;
    }
    let (tx, rx) = crossbeam_channel::bounded(1);
    let w = wb.waker.clone();
    match std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = tx.send(f());
        w();
    }) {
        Ok(_) => wb.remote_ui.listing = Some(rx),
        Err(e) => wb.notify(Level::Error, &format!("Could not start {name}: {e}")),
    }
}

/// Drain a listing (from `ui::on_wake`).
pub fn on_wake(wb: &mut Workbench) -> bool {
    let Some(rx) = wb.remote_ui.listing.as_ref() else { return false };
    let Ok(l) = rx.try_recv() else { return false };
    wb.remote_ui.listing = None;
    match l {
        Listing::Hosts(h) => host_pick(wb, h),
        Listing::Containers(Err(e)) => wb.notify(Level::Error, &format!("Could not list the running containers: {e}")),
        Listing::Containers(Ok(c)) if c.is_empty() => wb.notify(Level::Info, "There are no running containers."),
        Listing::Containers(Ok(c)) => container_pick(wb, c),
        Listing::Added(Err(e)) => wb.notify(Level::Error, &format!("Could not update the SSH configuration: {e}")),
        Listing::Added(Ok(alias)) => {
            let connect = vec![ToastAction::new("Connect", "opensshremotes.openEmptyWindowInCurrentWindow", json!({ "host": alias }))];
            wb.toasts.push_keyed(TOAST_ADD_HOST, Level::Info, &format!("Host '{alias}' added to the SSH configuration."), connect, false);
        }
    }
    true
}

fn connect(wb: &mut Workbench, cx: &mut Cx, a: Authority, folder: Option<RemotePath>) {
    wb.switch_host(cx, HostTarget::Remote(a, folder));
}

fn host_pick(wb: &mut Workbench, hosts: Vec<SshHost>) {
    let mut items: Vec<QuickItem> = hosts
        .iter()
        .map(|h| QuickItem { label: h.alias.clone(), description: h.describe(), id: format!("h{}", h.alias), icon: Some(crate::icons::Icon::Remote), ..Default::default() })
        .collect();
    items.push(QuickItem { label: "+ Add New SSH Host...".into(), id: "add".into(), ..Default::default() });
    items.push(QuickItem { label: "Connect to a Host by Name...".into(), description: "user@host".into(), id: "typed".into(), ..Default::default() });
    items.push(QuickItem { label: "Configure SSH Hosts...".into(), id: "config".into(), ..Default::default() });
    quick_input::open_pick(wb, "Select configured SSH host or enter user@host", items, |wb, cx, it| match it.id.as_str() {
        "add" => add_host_prompt(wb),
        "config" => open_config(wb, cx),
        "typed" => quick_input::open_prompt(wb, "Enter user@host (an ssh config Host name works too)", "", None, |wb, cx, text| {
            match Authority::parse(&format!("ssh-remote+{}", text.trim())) {
                Some(a) => connect(wb, cx, a, None),
                None => wb.notify(Level::Error, &format!("'{}' is not a host name Ferrum accepts (letters, digits, '.', '_', '-', optionally user@).", text.trim())),
            }
        }),
        id => {
            if let Some(a) = id.strip_prefix('h').and_then(|h| Authority::parse(&format!("ssh-remote+{h}"))) {
                connect(wb, cx, a, None);
            }
        }
    });
}

fn container_pick(wb: &mut Workbench, list: Vec<ContainerInfo>) {
    let items = list
        .iter()
        .map(|c| QuickItem {
            label: c.name.clone(),
            description: c.image.clone(),
            detail: format!("{} · {}", c.id.chars().take(12).collect::<String>(), c.status),
            id: c.name.clone(),
            icon: Some(crate::icons::Icon::Remote),
            ..Default::default()
        })
        .collect();
    quick_input::open_pick(wb, "Select the container to attach to", items, |wb, cx, it| {
        if launcher::valid_container_ref(&it.id) {
            connect(wb, cx, Authority::Container { name: it.id.clone(), user: None }, None);
        }
    });
}

fn open_config(wb: &mut Workbench, cx: &mut Cx) {
    let Some(home) = sshconfig::home_dir() else {
        wb.notify(Level::Error, "The home folder is not known (HOME is not set).");
        return;
    };
    let p = sshconfig::user_config(&home);
    if !p.exists() {
        wb.notify(Level::Info, &format!("{} does not exist yet: add a host with \"+ Add New SSH Host...\".", p.display()));
        return;
    }
    wb.open_host_file(cx, &HostPath::Local(p), crate::workbench::OpenOptions::default());
}

fn add_host_prompt(wb: &mut Workbench) {
    quick_input::open_prompt(wb, "Enter SSH Connection Command (e.g. ssh -p 2222 me@build-box)", "ssh ", None, |wb, _cx, text| {
        match sshconfig::parse_ssh_command(&text) {
            Err(e) => wb.notify(Level::Error, &format!("Not added: {e}")),
            Ok(h) => {
                let Some(home) = sshconfig::home_dir() else {
                    wb.notify(Level::Error, "The home folder is not known (HOME is not set).");
                    return;
                };
                let cfg = sshconfig::user_config(&home);
                let block = sshconfig::host_block(&h);
                // Shown first; written only on "Add".
                wb.toasts.push_keyed(
                    TOAST_ADD_HOST,
                    Level::Info,
                    &format!("Add these lines to {}?\n\n{}", cfg.display(), block.trim_end()),
                    vec![
                        ToastAction::new("Add", "ferrum.remote.ssh.addHostConfirmed", json!({ "command": text })),
                        ToastAction::new("Cancel", "ferrum.remote.ssh.addHostCancel", Value::Null),
                    ],
                    true,
                );
            }
        }
    });
}

/// The remote folder of the window, opened on this machine (when that path exists here).
fn reopen_locally(wb: &mut Workbench, cx: &mut Cx) {
    let Some(f) = wb.host.remote().and_then(|r| r.folder.clone()) else {
        wb.notify(Level::Info, "No remote folder is open.");
        return;
    };
    let p = std::path::PathBuf::from(f.display().into_owned());
    if cfg!(unix) && p.is_dir() {
        wb.switch_host(cx, HostTarget::Local(Some(p)));
    } else {
        wb.notify(Level::Info, &format!("'{}' does not exist on this machine: it can only be opened on {}.", f.display(), wb.host.label()));
    }
}

/// Remote Explorer in a Quick Pick: the recent remote folders of every host.
fn recent_remotes(wb: &mut Workbench) {
    let items: Vec<QuickItem> = wb
        .store
        .state
        .recent_remote_folders
        .iter()
        .filter_map(|k| {
            let (auth, path) = crate::trust::split_remote_key(k)?;
            let name = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("/").to_string();
            Some(QuickItem {
                label: name,
                description: format!("{path} [{}]", Authority::label_of_prefix(auth)),
                id: k.clone(),
                icon: Some(crate::icons::Icon::Remote),
                ..Default::default()
            })
        })
        .collect();
    if items.is_empty() {
        wb.notify(Level::Info, "No recent remote folders yet.");
        return;
    }
    quick_input::open_pick(wb, "Select a recent remote folder", items, |wb, cx, it| {
        if let Some((auth, path)) = crate::trust::split_remote_key(&it.id)
            && let Some(a) = Authority::parse(auth)
            && let Some(p) = super::launch::percent_decoded_path(path)
        {
            connect(wb, cx, a, Some(p));
        }
    });
}

fn folder_arg(a: &Value) -> Option<RemotePath> {
    a.get("path").and_then(Value::as_str).and_then(|p| RemotePath::parse(p).ok()).filter(RemotePath::is_absolute)
}

pub fn register(wb: &mut Workbench) {
    let r = &mut wb.commands;
    let ssh_connect = |wb: &mut Workbench, cx: &mut Cx, a: &Value| {
        if let Some(h) = a.get("host").and_then(Value::as_str) {
            match Authority::parse(&format!("ssh-remote+{h}")) {
                Some(auth) => connect(wb, cx, auth, folder_arg(a)),
                None => wb.notify(Level::Error, &format!("'{h}' is not a host name Ferrum accepts.")),
            }
            return;
        }
        let home = sshconfig::home_dir();
        spawn_listing(wb, "ferrum-ssh-hosts", move || Listing::Hosts(home.map(|h| sshconfig::user_hosts(&h)).unwrap_or_default()));
    };
    r.register(Command::new("opensshremotes.openEmptyWindowInCurrentWindow", "Connect Current Window to Host...", ssh_connect).category("Remote-SSH"));
    r.register(Command::new("opensshremotes.openEmptyWindow", "Connect to Host...", ssh_connect).category("Remote-SSH"));
    r.register(Command::new("opensshremotes.addNewSshHost", "Add New SSH Host...", |wb, _cx, _| add_host_prompt(wb)).category("Remote-SSH"));
    r.register(Command::new("opensshremotes.openConfigFile", "Open SSH Configuration File...", |wb, cx, _| open_config(wb, cx)).category("Remote-SSH"));
    r.register(
        Command::new("ferrum.remote.ssh.addHostConfirmed", "Add SSH Host", |wb, _cx, a| {
            wb.toasts.dismiss_key(TOAST_ADD_HOST);
            let Some(text) = a.get("command").and_then(Value::as_str).map(str::to_string) else { return };
            let Ok(h) = sshconfig::parse_ssh_command(&text) else { return };
            let Some(home) = sshconfig::home_dir() else { return };
            spawn_listing(wb, "ferrum-ssh-add", move || {
                let cfg = sshconfig::user_config(&home);
                Listing::Added(sshconfig::append_block(&cfg, &sshconfig::host_block(&h)).map(|_| h.alias.clone()).map_err(|e| format!("{}: {e}", cfg.display())))
            });
        })
        .hidden(),
    );
    r.register(Command::new("ferrum.remote.ssh.addHostCancel", "Cancel", |wb, _cx, _| wb.toasts.dismiss_key(TOAST_ADD_HOST)).hidden());
    r.register(
        Command::new("remote-containers.attachToRunningContainer", "Attach to Running Container...", |wb, cx, a| {
            if let Some(c) = a.get("container").and_then(Value::as_str) {
                let user = a.get("user").and_then(Value::as_str).map(str::to_string);
                if !launcher::valid_container_ref(c) || user.as_deref().is_some_and(|u| !launcher::valid_container_user(u)) {
                    wb.notify(Level::Error, &format!("'{c}' is not a container (or user) Ferrum accepts."));
                    return;
                }
                connect(wb, cx, Authority::Container { name: c.to_string(), user }, folder_arg(a));
                return;
            }
            spawn_listing(wb, "ferrum-containers", || Listing::Containers(launcher::resolve_engine(super::connect::wsl_default_distro().as_deref()).and_then(|e| e.list_running())));
        })
        .category("Dev Containers"),
    );
    r.register(Command::new("ferrum.remote.showRecent", "Recent Remotes...", |wb, _cx, _| recent_remotes(wb)).category("Remote Explorer"));
}

/// The way out of a remote window, a core command (see `ui::register_exits`).
pub(super) fn register_reopen_locally(r: &mut crate::commands::CommandRegistry) {
    r.register(Command::new("ferrum.remote.reopenLocally", "Reopen Folder Locally", |wb, cx, _| reopen_locally(wb, cx)).category("Remote").palette_when(super::ui::exit_listed));
}
