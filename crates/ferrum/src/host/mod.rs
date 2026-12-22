//! The window's host: where the workspace's files, git, search and terminals live.
//!
//! `Host::Local` is this machine (the services of `ferrum_workspace` / `ferrum_term`);
//! `Host::Remote` is a `ferrum-server` inside a WSL distribution, on an SSH host or in a
//! running container, reached through `ferrum_remote::Connection` over the host's launcher
//! (`ferrum_remote::launcher`: `wsl.exe`, `ssh`, `docker exec`; or, in scripted tests, a
//! server started directly as a child process: `--remote test+direct <path>`). Views ask the host's services (`services.rs`,
//! `term.rs`) and use [`HostPath`]; they never know which host they are on.
//!
//! The connection manager (this file) owns the lifecycle: distro discovery, server
//! installation (`bundle.rs`), connect + handshake, `Disconnected` handling and explicit
//! reconnects. All of it runs off the UI thread; the UI thread only drains results in
//! [`on_wake`]. Nothing polls and nothing retries by itself.

pub mod bundle;
pub mod connect;
pub mod hosts;
pub mod launch;
pub mod path;
pub mod preview;
pub mod services;
pub mod term;
pub mod ui;

pub use path::HostPath;

use crate::notify::Level;
use crate::workbench::{Waker, Workbench};
use crossbeam_channel::{Receiver, unbounded};
use ferrum_gfx::Cx;
use ferrum_remote::msg_types as msg;
use ferrum_remote::{ConnEvent, Connection, Msg, RemotePath, ServerInfo, SpawnSpec};
use std::collections::HashMap;
use std::time::Instant;

/// Which remote: a WSL distribution (`wsl+Ubuntu`), an SSH host (`ssh-remote+box`), a
/// running container (`attached-container+<hex of its name>`, VS Code's form) or, in
/// scripted tests only, a server spawned directly as a child process (`test+<name>`, shown
/// like a distro named `<name>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authority {
    /// `None`: the default distribution (resolved by the bootstrap).
    Wsl(Option<String>),
    /// An SSH destination (`box`, `me@box`; validated: `launcher::valid_ssh_destination`).
    Ssh(String),
    /// A container name / id and the `docker exec -u` user (`None`: the image's default).
    Container { name: String, user: Option<String> },
    Test(String),
    /// A collaboration guest window: the hosting Ferrum process
    /// serves it over the secure transport (`collab+<session>`, the session id in lower-case
    /// hex). Never parsed from a command line: `--join <link>` makes it.
    Collab(String),
}

impl Authority {
    /// `wsl+Ubuntu`, `wsl` (default distro), `ssh-remote+<host>` (or VS Code's hex JSON),
    /// `attached-container+<hex>`, `test+name`.
    pub fn parse(s: &str) -> Option<Authority> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("wsl") {
            return Some(Authority::Wsl(None));
        }
        if let Some(h) = s.strip_prefix("ssh-remote+") {
            return ferrum_remote::launcher::parse_ssh_authority(h).map(Authority::Ssh);
        }
        if let Some(h) = s.strip_prefix("attached-container+") {
            return ferrum_remote::launcher::parse_container_authority(h).map(|(name, user)| Authority::Container { name, user });
        }
        if let Some(d) = s.strip_prefix("wsl+").or_else(|| s.strip_prefix("WSL+")) {
            return valid_distro_name(d).then(|| Authority::Wsl(Some(d.to_string())));
        }
        if let Some(n) = s.strip_prefix("test+") {
            let n = n.strip_prefix("direct:").unwrap_or(n);
            return valid_distro_name(n).then(|| Authority::Test(n.to_string()));
        }
        None
    }

    /// `WSL: Ubuntu`, `SSH: box`, `Container: web` (`name`: the resolved distro for a WSL
    /// authority without one).
    pub fn label_with(&self, name: &str) -> String {
        match self {
            Authority::Ssh(h) => format!("SSH: {h}"),
            Authority::Container { name, .. } => format!("Container: {name}"),
            // `Collaboration: <host name>` once the host's name is known.
            Authority::Collab(_) if name.is_empty() => "Collaboration".into(),
            Authority::Collab(_) => format!("Collaboration: {name}"),
            Authority::Wsl(_) | Authority::Test(_) => {
                if name.is_empty() {
                    "WSL".into()
                } else {
                    format!("WSL: {name}")
                }
            }
        }
    }

    /// The label of a stored key prefix (`wsl+Ubuntu` -> `WSL: Ubuntu`).
    pub fn label_of_prefix(prefix: &str) -> String {
        match Authority::parse(prefix) {
            Some(a @ (Authority::Ssh(_) | Authority::Container { .. })) => a.label_with(""),
            Some(Authority::Wsl(Some(d))) | Some(Authority::Test(d)) => format!("WSL: {d}"),
            _ => format!("WSL: {}", prefix.split_once('+').map_or(prefix, |x| x.1)),
        }
    }
}

/// Is `auth` (the part of a remote key before `:`) a host key prefix? (`wsl+<distro>`,
/// `test+<name>`, `ssh-remote+<host>`, `attached-container+<hex>`.)
pub fn valid_key_prefix(auth: &str) -> bool {
    let Some((scheme, name)) = auth.split_once('+') else { return false };
    match scheme {
        "wsl" | "test" => valid_distro_name(name),
        "ssh-remote" | "attached-container" => Authority::parse(auth).is_some(),
        _ => false,
    }
}

/// Distribution names as `wsl.exe` accepts them (letters, digits, `.`, `_`, `-`; the first a
/// letter or digit, so a name is never an option of `wsl.exe`).
pub fn valid_distro_name(d: &str) -> bool {
    d.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) && d.len() <= 64 && d.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Where the connection is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Finding the distribution / checking the installed server.
    Opening,
    /// Copying the server into the distribution.
    Installing,
    /// Server started, waiting for the handshake.
    Connecting,
    Connected,
    /// `ssh` needs the user (host key, password, 2FA): the connection runs in the
    /// integrated terminal; the bootstrap goes on when that command ends.
    SigningIn(String),
    /// Was connected; the server or the pipe is gone. Nothing reconnects by itself.
    Disconnected(String),
    /// Never got connected (no such distro, install failed, incompatible server...).
    Failed(String),
    /// Neither this computer nor the host has the server: waiting for the user to download it
    /// (or to cancel). Holds the component id; the bootstrap starts again when its download ends.
    NeedsServer(String),
}

/// Messages of the bootstrap thread.
enum Boot {
    Distro(String),
    Installing,
    /// The `ferrum .` launcher was installed: the PATH hint to show (once).
    Launcher(String),
    Spawned(Connection),
    Failed(String),
    /// The server is on neither side: ask the user to download it (`components::server`).
    /// `found`: what this computer had (nothing, a copy that did not match, a copy that could
    /// not be used), so the message is true.
    NeedsServer { id: &'static str, size: u64, found: bundle::Found },
    /// Run this command in the integrated terminal (the user answers ssh there), then
    /// bootstrap again.
    NeedsSignIn { program: String, args: Vec<String>, why: String },
    /// The SSH launcher (its control master is stopped when the window leaves the host).
    Ssh(ferrum_remote::launcher::SshLauncher),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pending {
    Env,
    Folder,
    Settings,
    /// Agent Mode: a scratch folder on this host (`ScratchNew`) and which added agents
    /// the host has (`AgentFind`); answered to `agent_mode::scratch::on_reply`.
    Scratch,
    Find,
}

/// What the server said about the opened folder (trust identity and checks).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderFacts {
    pub canonical: RemotePath,
    pub ident: Option<crate::trust::Identity>,
    pub mount_point: bool,
    pub contains_mount: bool,
    /// The server says the folder is a scratch folder of Agent Mode on its host
    /// (`PathInfo.scratch`, protocol 15: computed there from the path, owner and mode).
    pub scratch: bool,
}

pub struct RemoteHost {
    pub authority: Authority,
    /// Resolved distribution name (`""` until known).
    pub distro: String,
    pub phase: Phase,
    pub conn: Option<Connection>,
    pub info: Option<ServerInfo>,
    pub env: Option<msg::EnvInfo>,
    /// The folder the window opens (as asked; canonical once the server answered).
    pub folder: Option<RemotePath>,
    pub facts: Option<FolderFacts>,
    /// Bumped on every successful (re)connect: services made on an older one are dead.
    pub generation: u64,
    pub connected_at: Option<Instant>,
    boot: Option<Receiver<Boot>>,
    pending: HashMap<u64, Pending>,
    /// Expanded explorer folders to restore after a reconnect.
    pub restore_expanded: Vec<RemotePath>,
    /// The `/mnt/<drive>` warning was considered for this folder.
    pub mnt_checked: bool,
    /// The settings layer is being (re)read.
    pub settings_pending: bool,
    /// SSH: the user went through the sign-in terminal for this connect attempt.
    pub signed_in: bool,
    /// SSH: the launcher of the current connection (control master).
    pub ssh: Option<ferrum_remote::launcher::SshLauncher>,
}

pub enum Host {
    Local,
    Remote(Box<RemoteHost>),
}

impl Host {
    pub fn is_remote(&self) -> bool {
        matches!(self, Host::Remote(_))
    }

    pub fn remote(&self) -> Option<&RemoteHost> {
        match self {
            Host::Remote(r) => Some(r),
            Host::Local => None,
        }
    }

    pub fn remote_mut(&mut self) -> Option<&mut RemoteHost> {
        match self {
            Host::Remote(r) => Some(r),
            Host::Local => None,
        }
    }

    /// The live connection (`None` locally and while not connected).
    pub fn conn(&self) -> Option<&Connection> {
        match self {
            Host::Remote(r) if r.phase == Phase::Connected => r.conn.as_ref(),
            _ => None,
        }
    }

    /// `WSL: Ubuntu` (empty for the local host).
    pub fn label(&self) -> String {
        match self {
            Host::Local => String::new(),
            Host::Remote(r) => r.label(),
        }
    }

    /// Why the host's services are unavailable right now (`None`: they are live). Views
    /// show this instead of data that would look live.
    pub fn offline(&self) -> Option<String> {
        match self {
            Host::Local => None,
            Host::Remote(r) => match &r.phase {
                Phase::Connected => None,
                Phase::Disconnected(_) => Some(format!("Disconnected from {}", r.label())),
                Phase::Failed(why) => Some(format!("Could not connect to {}: {why}", r.label())),
                Phase::Installing => Some(format!("Installing Ferrum server in {}…", r.distro_or_default())),
                Phase::NeedsServer(_) => Some("Needs the Ferrum server".into()),
                Phase::SigningIn(_) => Some(format!("Sign in to {} in the terminal…", r.label())),
                Phase::Opening | Phase::Connecting => Some("Opening Remote…".into()),
            },
        }
    }

    pub fn generation(&self) -> u64 {
        self.remote().map_or(0, |r| r.generation)
    }

    /// A collaboration guest window.
    pub fn is_collab(&self) -> bool {
        self.remote().is_some_and(RemoteHost::is_collab)
    }

    /// The short form of the label for the explorer's root row: `Collaboration` in a guest
    /// window (`PROJ [COLLABORATION]`), else the label.
    pub fn short_label(&self) -> String {
        if self.is_collab() { "Collaboration".into() } else { self.label() }
    }

    /// Prefix of trust / recent-folder keys (`wsl+Ubuntu`), `None` locally.
    pub fn key_prefix(&self) -> Option<String> {
        self.remote().map(RemoteHost::key_prefix)
    }
}

impl RemoteHost {
    pub fn new(authority: Authority, folder: Option<RemotePath>) -> RemoteHost {
        let distro = match &authority {
            Authority::Wsl(Some(d)) => d.clone(),
            Authority::Wsl(None) => String::new(),
            Authority::Ssh(h) => h.clone(),
            Authority::Container { name, .. } => name.clone(),
            Authority::Test(n) => n.clone(),
            Authority::Collab(_) => String::new(),
        };
        RemoteHost {
            authority,
            distro,
            phase: Phase::Opening,
            conn: None,
            info: None,
            env: None,
            folder,
            facts: None,
            generation: 0,
            connected_at: None,
            boot: None,
            pending: HashMap::new(),
            restore_expanded: Vec::new(),
            mnt_checked: false,
            settings_pending: false,
            signed_in: false,
            ssh: None,
        }
    }

    /// Where the server is installed, for messages: `Ubuntu` / `the default distribution`,
    /// `box`, `container web`.
    pub fn distro_or_default(&self) -> String {
        match &self.authority {
            Authority::Container { name, .. } => format!("container {name}"),
            Authority::Collab(_) => "the host's window".into(),
            _ if self.distro.is_empty() => "the default distribution".into(),
            _ => self.distro.clone(),
        }
    }

    pub fn label(&self) -> String {
        self.authority.label_with(&self.distro)
    }

    /// Is this a WSL distribution (or the test stand-in for one)?
    pub fn is_wsl(&self) -> bool {
        matches!(self.authority, Authority::Wsl(_) | Authority::Test(_))
    }

    pub fn key_prefix(&self) -> String {
        match &self.authority {
            Authority::Test(n) => format!("test+{n}"),
            Authority::Wsl(_) => format!("wsl+{}", self.distro),
            Authority::Ssh(h) => format!("ssh-remote+{h}"),
            Authority::Container { name, .. } => format!("attached-container+{}", ferrum_remote::launcher::hex_encode(name)),
            Authority::Collab(s) => format!("collab+{s}"),
        }
    }

    /// A collaboration guest window.
    pub fn is_collab(&self) -> bool {
        matches!(self.authority, Authority::Collab(_))
    }

    /// `wsl+Ubuntu:/home/me/proj` (`ferrum_remote::path::remote_key`'s encoding).
    pub fn key_of(&self, p: &RemotePath) -> String {
        ferrum_remote::path::remote_key_for(&self.key_prefix(), p)
    }

    /// Connected: the authority names the distribution it connected to, so a
    /// reconnect stays on it and never follows a changed default distribution silently
    /// (`--remote wsl` and Connect to WSL start with the default one).
    fn pin_distribution(&mut self) {
        self.authority = self.reopen_authority();
    }

    /// The distribution named by the server's environment reply, when the bootstrap
    /// did not name one: kept, and pinned at once (not only at the next connect).
    fn learn_distribution(&mut self, d: &str) {
        // a name the SERVER supplies is data: only a name `wsl.exe` accepts (at most 64 characters
        // of letters, digits, `.`, `_`, `-`) is kept; anything else is ignored and the window keeps
        // what it knew. The name reaches titles, history rows and `wsl.exe -d`.
        if self.distro.is_empty() && valid_distro_name(d) {
            self.distro = d.to_string();
            self.pin_distribution();
        }
    }

    /// The authority to open another folder of this host with (the distro resolved).
    pub fn reopen_authority(&self) -> Authority {
        match &self.authority {
            Authority::Wsl(None) if !self.distro.is_empty() => Authority::Wsl(Some(self.distro.clone())),
            a => a.clone(),
        }
    }

    /// The authority string of the command line / URI (`wsl+Ubuntu`).
    pub fn authority_arg(&self) -> String {
        self.key_prefix()
    }
}

impl Workbench {
    /// A path argument of a command (`{"path": ...}`, written by `HostPath::to_arg`) on the
    /// window's host: a Linux path in a remote window, a local path otherwise.
    pub fn host_path_arg(&self, s: &str) -> Option<HostPath> {
        match &self.host {
            Host::Remote(_) => RemotePath::parse(s).ok().filter(RemotePath::is_absolute).map(HostPath::Remote),
            Host::Local => Some(HostPath::Local(std::path::PathBuf::from(s))),
        }
    }
}

// ------------------------------------------------------------------------------- lifecycle

/// Start connecting `host` (bootstrap thread for WSL, a direct child process for tests).
pub fn start(host: &mut RemoteHost, waker: &Waker, test_mode: bool) {
    host.phase = Phase::Opening;
    host.pending.clear();
    let (tx, rx) = unbounded();
    host.boot = Some(rx);
    let w = waker.clone();
    let authority = host.authority.clone();
    let send = move |m: Boot| {
        let _ = tx.send(m);
        w();
    };
    let conn_waker = waker.clone();
    match authority {
        Authority::Test(_) => {
            if !test_mode {
                send(Boot::Failed("test hosts exist only in scripted test mode".into()));
                return;
            }
            let server = bundle::test_server_path();
            log::info!("remote: starting test server {}", server.display());
            match Connection::spawn(SpawnSpec::direct(server), conn_waker) {
                Ok(c) => send(Boot::Spawned(c)),
                Err(e) => send(Boot::Failed(format!("{e:#}"))),
            }
        }
        Authority::Wsl(distro) => {
            let r = std::thread::Builder::new().name("ferrum-remote-boot".into()).spawn(move || bootstrap_wsl(distro, send, conn_waker));
            if let Err(e) = r {
                log::error!("remote: cannot start the bootstrap thread: {e}");
            }
        }
        Authority::Ssh(dest) => {
            let signed_in = host.signed_in;
            let r = std::thread::Builder::new().name("ferrum-remote-boot".into()).spawn(move || connect::bootstrap_ssh(&dest, signed_in, send, conn_waker));
            if let Err(e) = r {
                log::error!("remote: cannot start the bootstrap thread: {e}");
            }
        }
        Authority::Container { name, user } => {
            let r = std::thread::Builder::new().name("ferrum-remote-boot".into()).spawn(move || connect::bootstrap_container(&name, user.as_deref(), send, conn_waker));
            if let Err(e) = r {
                log::error!("remote: cannot start the bootstrap thread: {e}");
            }
        }
        // A guest window dials instead of launching (`crate::collab::guest`): the join
        // runs on its own thread and hands over a connection over the secure stream.
        Authority::Collab(_) => {
            host.boot = None;
            host.phase = Phase::Connecting;
        }
    }
}

/// Find the distribution, make sure our server is installed in it, start it.
fn bootstrap_wsl(distro: Option<String>, send: impl Fn(Boot), conn_waker: Waker) {
    use ferrum_remote::bootstrap::{Installer, WslExe};
    let runner = WslExe;
    let t0 = Instant::now();
    let distro = match distro {
        // The canonical name is the one `wsl.exe -l -v` reports (a name typed in another case
        // is the same distribution: journal keys must not depend on how it was typed).
        Some(d) => match Installer::new(&runner, "").distros() {
            Ok(list) => list.iter().find(|x| x.name.eq_ignore_ascii_case(&d)).map_or(d, |x| x.name.clone()),
            Err(_) => d,
        },
        None => match Installer::new(&runner, "").distros() {
            Ok(list) => match list.iter().find(|d| d.default).or(list.first()) {
                Some(d) => d.name.clone(),
                None => return send(Boot::Failed("no WSL distribution is installed (wsl.exe --install)".into())),
            },
            Err(e) => return send(Boot::Failed(e.to_string())),
        },
    };
    send(Boot::Distro(distro.clone()));
    let installer = Installer::new(&runner, &distro);
    // Development builds can point at a server that is already in the distro. A build that
    // verifies its server ignores the variable: that file is on the WSL side and cannot be
    // checked here.
    let verifies = ["server-x86_64", "server-aarch64"].iter().any(|id| crate::components::entry(id).is_some());
    let from_env = std::env::var("FERRUM_WSL_SERVER").ok();
    if from_env.as_deref().is_some_and(|p| !p.is_empty()) && verifies {
        log::warn!("remote: FERRUM_WSL_SERVER is ignored: this build verifies its server");
    }
    let path = if let Some(p) = wsl_server_override(from_env, verifies) {
        log::info!("remote: using FERRUM_WSL_SERVER={p}");
        p
    } else {
        match connect::install_server(&installer, &format!("WSL: {distro}"), &send) {
            Ok(Some(p)) => p,
            // The user is asked to download the server; the bootstrap starts again after.
            Ok(None) => return,
            Err(e) => return send(Boot::Failed(e)),
        }
    };
    // `ferrum .` from a WSL shell: `~/.ferrum-server/bin/ferrum` runs this executable through
    // interop. Best effort (a failure only means no launcher); never touches rc files.
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| ferrum_remote::path::windows_to_wsl(&e.to_string_lossy(), &distro, "/mnt/")) {
        match installer.install_launcher(&exe.display()) {
            // The default install root: `$HOME/.ferrum-server/bin`.
            Ok(_) => send(Boot::Launcher(ferrum_remote::bootstrap::launcher_path_hint(""))),
            Err(e) => log::warn!("remote: launcher not installed: {e}"),
        }
    }
    log::info!("remote: server for {distro} at {path} ({} ms)", t0.elapsed().as_millis());
    match Connection::spawn(SpawnSpec::wsl(&distro, &path), conn_waker) {
        Ok(c) => send(Boot::Spawned(c)),
        Err(e) => send(Boot::Failed(format!("{e:#}"))),
    }
}

/// The server path `FERRUM_WSL_SERVER` names, if it is to be used: an absolute Linux path, and
/// only in a build with no component entry for its server (`has_entry`). With an entry the
/// build verifies its server, and a file inside the distro cannot be verified from here.
fn wsl_server_override(env: Option<String>, has_entry: bool) -> Option<String> {
    env.filter(|p| p.starts_with('/') && !has_entry)
}

/// Drain the connection manager (called from `Workbench::on_wake`). Returns true when
/// something visible changed.
pub fn on_wake(wb: &mut Workbench, cx: &mut Cx) -> bool {
    let mut changed = false;
    // A guest window's join (dial, handshake, the host's decision).
    changed |= crate::collab::guest::poll_join(wb, cx);
    // Bootstrap progress.
    let boot: Vec<Boot> = match wb.host.remote() {
        Some(r) => r.boot.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default(),
        None => return false,
    };
    for b in boot {
        changed = true;
        let Some(r) = wb.host.remote_mut() else { break };
        match b {
            Boot::Distro(d) => r.distro = d,
            Boot::Installing => r.phase = Phase::Installing,
            Boot::Launcher(hint) => {
                log::info!("remote: {hint}");
                if !wb.store.state.dont_show.iter().any(|k| k == ui::DONT_SHOW_LAUNCHER) {
                    wb.toasts.push_keyed(
                        ui::TOAST_LAUNCHER,
                        Level::Info,
                        &hint,
                        vec![crate::notify::ToastAction::new("Don't Show Again", "ferrum.remote.dontShowLauncherHint", serde_json::Value::Null)],
                        false,
                    );
                }
            }
            Boot::Spawned(c) => {
                r.phase = Phase::Connecting;
                r.conn = Some(c);
                r.boot = None;
            }
            Boot::Failed(why) => {
                r.boot = None;
                r.phase = Phase::Failed(why.clone());
                let label = r.label();
                log::error!("remote: {label}: {why}");
                ui::show_failed(wb, &label, &why);
            }
            Boot::Ssh(l) => r.ssh = Some(l),
            Boot::NeedsServer { id, size, found } => {
                r.boot = None;
                r.phase = Phase::NeedsServer(id.to_string());
                let label = r.label();
                crate::components::server::prompt(wb, &label, id, size, found);
            }
            Boot::NeedsSignIn { program, args, why } => {
                r.boot = None;
                r.phase = Phase::SigningIn(why.clone());
                let label = r.label();
                log::info!("remote: {label} needs the user to sign in ({why}): running ssh in the terminal");
                connect::start_sign_in(wb, cx, &label, program, args, &why);
            }
        }
    }
    // Connection events.
    let events = wb.host.remote().and_then(|r| r.conn.as_ref()).map(Connection::poll).unwrap_or_default();
    for ev in events {
        changed = true;
        match ev {
            ConnEvent::Connected(info) => connected(wb, cx, info),
            ConnEvent::Disconnected { reason } => disconnected(wb, cx, reason),
            ConnEvent::Reply { id, msg } => reply(wb, cx, id, msg),
        }
    }
    changed |= watcher_events(wb, cx);
    changed
}

fn connected(wb: &mut Workbench, _cx: &mut Cx, info: ServerInfo) {
    let Some(r) = wb.host.remote_mut() else { return };
    let Some(conn) = r.conn.clone() else { return };
    let was_reconnect = r.generation > 0;
    r.pin_distribution();
    r.phase = Phase::Connected;
    r.generation += 1;
    r.connected_at = Some(Instant::now());
    log::info!(
        "remote: connected to {} (server {} {}, pid {}, ready after {:?})",
        r.label(),
        info.version,
        info.build_id,
        info.pid,
        conn.ready_after()
    );
    r.info = Some(info);
    // Facts of the previous process are stale: the folder opens once both are new.
    r.env = None;
    r.facts = None;
    let id = conn.next_id();
    r.pending.insert(id, Pending::Env);
    conn.request(id, Msg::EnvQuery(msg::EnvQuery { id }));
    if let Some(f) = r.folder.clone() {
        let id = conn.next_id();
        r.pending.insert(id, Pending::Folder);
        conn.request(id, Msg::PathQuery(msg::PathQuery { id, path: f, canonicalize: true }));
    }
    // Documents: open remote documents are re-validated against the server (unchanged ->
    // continue; changed -> the external-change / conflict flow; gone -> marked deleted).
    let ident = crate::docs::RemoteIdent { prefix: r.key_prefix(), label: r.label() };
    let generation = r.generation;
    if r.is_collab() {
        // A guest window: documents come through the collaboration channel.
        crate::collab::guest::connected(wb, &conn, ident);
    } else {
        wb.docs.attach_remote(&conn, generation, ident);
    }
    wb.toasts.dismiss_key(ui::TOAST_DISCONNECTED);
    wb.toasts.dismiss_key(ui::TOAST_SAVE_OFFLINE);
    if was_reconnect {
        wb.notify(Level::Info, &format!("Reconnected to {}.", wb.host.label()));
    }
    if !wb.host.is_collab() {
        crate::journal::ui::open_remote_recoveries(wb, _cx);
    }
}

fn disconnected(wb: &mut Workbench, cx: &mut Cx, reason: String) {
    // the Vault relay went with the link: the window's remote tokens are revoked and their
    // running requests end
    crate::vault::endpoint::relay_dropped(wb);
    let Some(r) = wb.host.remote_mut() else { return };
    // A failed handshake (incompatible server) is a connect failure, not a disconnect.
    if r.phase != Phase::Connected {
        r.phase = Phase::Failed(reason.clone());
        let label = r.label();
        ui::show_failed(wb, &label, &reason);
        return;
    }
    r.phase = Phase::Disconnected(reason.clone());
    r.pending.clear();
    let label = r.label();
    // so did the address of every Vault terminal: a new connection brings none of them back
    crate::vault::terminals::check(wb);
    // Open remote documents stay open and editable (their journals keep protecting them);
    // whatever was waiting for the server fails now (saves stay dirty).
    wb.docs.detach_remote(&reason);
    if let Some(ws) = wb.workspace.as_ref() {
        let exp: Vec<RemotePath> = ws.tree.expanded_paths().iter().filter_map(|p| p.as_remote().cloned()).collect();
        if let Some(r) = wb.host.remote_mut() {
            r.restore_expanded = exp;
        }
    }
    log::warn!("remote: disconnected from {label}: {reason}");
    if wb.host.is_collab() {
        crate::collab::guest::disconnected(wb, &reason);
    } else {
        ui::show_disconnected(wb, &label);
    }
    wb.update_builtin_status();
    cx.request_redraw();
}

fn reply(wb: &mut Workbench, cx: &mut Cx, id: u64, m: Msg) {
    // the Vault relay's answer: the endpoint's own request
    if crate::vault::endpoint::relay_reply(wb, id, &m) {
        return;
    }
    let Some(p) = wb.host.remote_mut().and_then(|r| r.pending.remove(&id)) else { return };
    match (p, m) {
        (Pending::Env, Msg::EnvInfo(e)) => {
            log::info!(
                "remote: {} {} ({}), user {}, shell {}, login environment {}",
                e.os_pretty,
                e.kernel,
                e.libc,
                e.user,
                e.shell,
                if e.login_env { "captured".to_string() } else { format!("not captured: {}", e.login_env_error.clone().unwrap_or_default()) }
            );
            if let Some(r) = wb.host.remote_mut() {
                r.learn_distribution(&e.distro);
                r.env = Some(e);
            }
            maybe_open_folder(wb, cx);
        }
        (Pending::Folder, Msg::PathInfo(info)) => {
            let Some(r) = wb.host.remote_mut() else { return };
            let asked = r.folder.clone().unwrap_or_default();
            if info.kind != 2 {
                let label = r.label();
                r.folder = None;
                wb.notify(Level::Error, &format!("'{}' is not a folder in {label}.", asked.display()));
                return;
            }
            let canonical = info.canonical.clone().unwrap_or(asked);
            r.facts = Some(crate::trust::remote_facts(&info, canonical.clone()));
            r.folder = Some(canonical);
            maybe_open_folder(wb, cx);
        }
        (Pending::Scratch | Pending::Find, m) => crate::agent_mode::scratch::on_reply(wb, cx, m),
        (Pending::Settings, Msg::SettingsLayer(l)) => {
            if let Some(r) = wb.host.remote_mut() {
                r.settings_pending = false;
            }
            apply_settings_layer(wb, cx, l);
        }
        (p, Msg::Error(e)) => {
            log::warn!("remote: request {p:?} failed: {}", e.message);
            if p == Pending::Folder {
                let shown = wb.host.remote().and_then(|r| r.folder.clone()).map(|f| f.display().into_owned()).unwrap_or_default();
                if let Some(r) = wb.host.remote_mut() {
                    r.folder = None;
                }
                wb.notify(Level::Error, &format!("Could not open '{shown}': {}", e.message));
            }
            if p == Pending::Settings
                && let Some(r) = wb.host.remote_mut()
            {
                r.settings_pending = false;
            }
        }
        _ => {}
    }
}

/// A control-channel request of Agent Mode (`p`: `Scratch` or `Find`) on the connected
/// host; its answer goes to `agent_mode::scratch::on_reply`. False: not connected.
pub(crate) fn request(wb: &mut Workbench, p: Pending, build: impl FnOnce(u64) -> Msg) -> bool {
    let Some(r) = wb.host.remote_mut() else { return false };
    let Some(conn) = r.conn.clone().filter(|_| r.phase == Phase::Connected) else { return false };
    let id = conn.next_id();
    r.pending.insert(id, p);
    conn.request(id, build(id));
    true
}

/// Open the folder `folder` of the connected host (Agent Mode's remote scratch folder, made
/// by the server after the connection): its facts are asked, then it opens as any folder.
pub(crate) fn open_folder(wb: &mut Workbench, folder: RemotePath) {
    let Some(r) = wb.host.remote_mut() else { return };
    let Some(conn) = r.conn.clone().filter(|_| r.phase == Phase::Connected) else { return };
    r.folder = Some(folder.clone());
    r.facts = None;
    let id = conn.next_id();
    r.pending.insert(id, Pending::Folder);
    conn.request(id, Msg::PathQuery(msg::PathQuery { id, path: folder, canonicalize: true }));
}

/// Open the remote folder once the environment and the folder facts are known.
fn maybe_open_folder(wb: &mut Workbench, cx: &mut Cx) {
    let Some(r) = wb.host.remote() else { return };
    let (Some(_), Some(facts)) = (&r.env, &r.facts) else { return };
    let root = facts.canonical.clone();
    let reopen = wb.workspace.as_ref().is_some_and(|w| w.root == HostPath::Remote(root.clone()));
    wb.open_remote_folder_now(cx, root, reopen);
}

/// Ask the server for the workspace settings layer of the open remote folder.
pub fn request_settings(wb: &mut Workbench) {
    let Some(r) = wb.host.remote_mut() else { return };
    // A guest window never applies the host folder's workspace settings.
    if r.is_collab() {
        return;
    }
    let (Some(conn), Some(root)) = (r.conn.clone().filter(|_| r.phase == Phase::Connected), r.folder.clone()) else { return };
    let id = conn.next_id();
    r.pending.insert(id, Pending::Settings);
    r.settings_pending = true;
    conn.request(id, Msg::SettingsQuery(msg::SettingsQuery { id, root }));
}

fn apply_settings_layer(wb: &mut Workbench, cx: &mut Cx, l: msg::SettingsLayer) {
    let map = match serde_json::from_str::<serde_json::Value>(&l.json) {
        Ok(serde_json::Value::Object(m)) => m,
        _ => {
            log::warn!("remote: workspace settings are not a JSON object");
            serde_json::Map::new()
        }
    };
    if let Some(e) = &l.error {
        wb.notify(Level::Error, &format!("Failed to parse workspace settings: {e}"));
    }
    if wb.settings.workspace_layer_external() == Some(&map) {
        return;
    }
    wb.settings.set_workspace_layer_external(map);
    wb.apply_settings(cx);
}

/// Remote watcher events: explorer, finder / git (unless the server feeds them itself),
/// the workspace settings file.
fn watcher_events(wb: &mut Workbench, _cx: &mut Cx) -> bool {
    let Some(ws) = wb.workspace.as_mut() else { return false };
    let Some(w) = ws.remote_watcher.as_ref() else { return false };
    let events = w.poll();
    if events.is_empty() {
        return false;
    }
    // Agent turns: note which changes may be the agent's (the agent runs on this host).
    crate::agent::attribution::remote_fs_events(wb, &events);
    let Some(ws) = wb.workspace.as_mut() else { return false };
    ws.tree.apply_remote_events(&events);
    ws.finder.apply_remote_events(&events);
    ws.git.handle_remote_events(&events);
    let settings_file = ws.root.as_remote().map(|r| r.join_str(".vscode/settings.json"));
    let vscode_dir = ws.root.as_remote().map(|r| r.join_str(".vscode"));
    if events.iter().any(|e| Some(&e.path) == settings_file.as_ref() || Some(&e.path) == vscode_dir.as_ref()) {
        request_settings(wb);
    }
    false
}

/// Remote development is off and this window is a remote window that is not a collaboration
/// guest's: say so, fail the window's connection with the reason and tell the caller to stop.
/// Every caller of [`start`] that has a `Workbench` asks this after its own phase checks (a guest
/// uses the remote machinery and is never refused by this switch).
pub(crate) fn refused_off(wb: &mut Workbench, site: &'static str) -> bool {
    if !wb.host.is_remote() || wb.host.is_collab() || !crate::features::refused(wb, crate::features::Feature::Remote, site) {
        return false;
    }
    log::info!("Remote development is turned off: the connection was not started");
    let why = crate::features::Feature::Remote.off_text();
    // The window must not wait for a connection that will never start: it is failed, with the
    // reason, and the remote menu offers its way out.
    if let Some(r) = wb.host.remote_mut() {
        r.phase = Phase::Failed(why.to_string());
    }
    wb.notify(Level::Info, why);
    wb.update_builtin_status();
    true
}

/// Explicit reconnect ("Reconnect" on the banner, or the command).
pub fn reconnect(wb: &mut Workbench, cx: &mut Cx) {
    let Some(r) = wb.host.remote_mut() else { return };
    if matches!(r.phase, Phase::Connected | Phase::Opening | Phase::Installing | Phase::Connecting | Phase::SigningIn(_)) {
        return;
    }
    if refused_off(wb, "reconnect") {
        return;
    }
    let waker = wb.waker.clone();
    let test_mode = wb.start.test_mode;
    let Some(r) = wb.host.remote_mut() else { return };
    // A new attempt: ssh is tried non-interactively first again.
    r.signed_in = false;
    wb.toasts.dismiss_key(ui::TOAST_DISCONNECTED);
    wb.toasts.dismiss_key(ui::TOAST_FAILED);
    wb.toasts.dismiss_key(crate::components::server::TOAST);
    let Some(r) = wb.host.remote_mut() else { return };
    // The old process is gone; its proxies stay dead and are replaced once connected.
    if let Some(c) = r.conn.take() {
        c.kill();
    }
    log::info!("remote: reconnecting to {}", r.label());
    start(r, &waker, test_mode);
    wb.update_builtin_status();
    cx.request_redraw();
}

/// Stop the server at exit or when the window goes back to the local host.
pub fn shutdown(host: &mut Host) {
    if let Host::Remote(r) = host {
        if let Some(c) = r.conn.take() {
            c.shutdown();
        }
        // The ssh control master would otherwise stay for its ControlPersist time.
        if let Some(l) = r.ssh.take() {
            let _ = std::thread::Builder::new().name("ferrum-ssh-exit".into()).spawn(move || l.exit_master());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a WSL window opened on the default distribution names it once connected; a reconnect
    /// starts on that one (its bootstrap gets `Some`), whatever the default is then. The labels and
    /// keys are the same as before (they were the distribution's already).
    #[test]
    fn a_connected_wsl_window_stays_on_its_distribution() {
        let mut r = RemoteHost::new(Authority::Wsl(None), None);
        // not resolved yet (the bootstrap failed before it named one): nothing to pin
        r.pin_distribution();
        assert_eq!(r.authority, Authority::Wsl(None));
        r.distro = "Ubuntu".into(); // `Boot::Distro`
        let (label, key) = (r.label(), r.key_prefix());
        r.pin_distribution();
        assert_eq!(r.authority, Authority::Wsl(Some("Ubuntu".into())));
        assert_eq!((r.label(), r.key_prefix()), (label, key));
        assert_eq!(r.reopen_authority(), Authority::Wsl(Some("Ubuntu".into())));
        // another host's authority is unchanged
        let mut s = RemoteHost::new(Authority::Ssh("box".into()), None);
        s.pin_distribution();
        assert_eq!(s.authority, Authority::Ssh("box".into()));
        let mut t = RemoteHost::new(Authority::Test("Ubuntu".into()), None);
        t.pin_distribution();
        assert_eq!(t.authority, Authority::Test("Ubuntu".into()));
    }

    /// The distribution learned from the environment reply (the bootstrap named none) is
    /// pinned at once; one the bootstrap named is not replaced.
    #[test]
    fn a_distribution_learned_from_the_environment_is_pinned_at_once() {
        let mut r = RemoteHost::new(Authority::Wsl(None), None);
        r.learn_distribution("Debian");
        assert_eq!(r.authority, Authority::Wsl(Some("Debian".into())));
        let mut n = RemoteHost::new(Authority::Wsl(Some("Ubuntu".into())), None);
        n.learn_distribution("Debian");
        assert_eq!((n.distro.as_str(), n.authority.clone()), ("Ubuntu", Authority::Wsl(Some("Ubuntu".into()))));
        let mut x = RemoteHost::new(Authority::Wsl(None), None);
        x.learn_distribution("");
        assert_eq!(x.authority, Authority::Wsl(None));
    }

    /// (Terminal in chat) A distribution name the SERVER supplies is kept only when it is
    /// a name `wsl.exe` accepts and at most 64 characters; anything else is ignored and the
    /// window keeps what it knew.
    #[test]
    fn a_distribution_name_the_server_supplies_must_be_a_valid_short_name() {
        let long = "a".repeat(65);
        for bad in [long.as_str(), "Ub untu", "Ubuntu\n", "Ubu\u{202e}ntu", "-d", "..", "Ubuntu\u{200b}", "\u{c9}tienne", "a/b", "a:b"] {
            let mut r = RemoteHost::new(Authority::Wsl(None), None);
            r.learn_distribution(bad);
            assert_eq!((r.distro.as_str(), r.authority.clone()), ("", Authority::Wsl(None)), "{bad:?} was taken");
        }
        for good in ["Ubuntu", "Ubuntu-22.04", "docker_desktop", &"a".repeat(64)] {
            let mut r = RemoteHost::new(Authority::Wsl(None), None);
            r.learn_distribution(good);
            assert_eq!(r.distro, good);
            assert_eq!(r.authority, Authority::Wsl(Some(good.to_string())));
        }
    }

    #[test]
    fn wsl_override_is_ignored_with_a_manifest_entry() {
        assert_eq!(wsl_server_override(Some("/x/ferrum-server".into()), true), None);
    }

    #[test]
    fn wsl_override_works_without_an_entry() {
        assert_eq!(wsl_server_override(Some("/x/ferrum-server".into()), false), Some("/x/ferrum-server".into()));
        assert_eq!(wsl_server_override(None, false), None);
    }

    #[test]
    fn wsl_override_must_be_absolute() {
        assert_eq!(wsl_server_override(Some("relative".into()), false), None);
        assert_eq!(wsl_server_override(Some(String::new()), false), None);
    }
}
