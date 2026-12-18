//! Resource supervision of language servers in the app: what the user sees when a server
//! uses too much memory or CPU, is stopped for it, or is shut down while idle, and the
//! commands that act on it.
//!
//! * [`drain`] runs wherever the app drains `LspManager::poll` (`lsp::wake`) and applies
//!   `poll_supervision()`. It reports a VISIBLE change only for a status text change or a
//!   toast; an idle shutdown is a log line and nothing else.
//! * Usage numbers are read from the manager (`LspManager::usage*`: a lock and a map lookup,
//!   the sampler thread does the measuring) only when an event arrives, when the status item
//!   is hovered, or when a menu / quick pick opens. Never on a timer.
//! * Notifications are keyed per server and kind ([`toast_key`]): a second warning of the
//!   same kind updates the one on screen.

#[allow(unused_imports)]
use ferrum_lsp::Requests as _;
use super::state::{LspState, SrvStatus};
use crate::notify::{Level, ToastAction};
use crate::quick_input::{QuickItem, open_pick};
use crate::workbench::Workbench;
use ferrum_gfx::Cx;
use super::backend::{ServerKey, SupervisionEvent};
use ferrum_lsp::{LimitAction, ResourceLimits, ResourceUsage, StopReason};
use serde_json::{Value, json};
use std::time::Duration;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// "3.1 GB" (binary gigabytes, one decimal) from 1 GiB, whole "850 MB" below.
pub fn fmt_bytes(b: u64) -> String {
    if b >= GIB { format!("{:.1} GB", b as f64 / GIB as f64) } else { format!("{} MB", b / MIB) }
}

/// "850 ms", "12.4 s", "3 min 5 s", "1 h 2 min".
pub fn fmt_cpu(ms: u64) -> String {
    let s = ms / 1000;
    if ms < 1000 {
        format!("{ms} ms")
    } else if s < 60 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 120 && s.is_multiple_of(60) { format!("{} min", s / 60) } else if s >= 60 { format!("{:.1} min", s as f64 / 60.0) } else { format!("{s} s") }
}

/// The server's name as the status item shows it.
pub fn display_name(s: &LspState, k: &ServerKey) -> String {
    match s.servers.get(k) {
        Some(v) if !v.name.is_empty() => v.name.clone(),
        Some(v) if !v.command.is_empty() => v.command.clone(),
        _ => k.language_id.clone(),
    }
}

/// Identity of a toast: one per server and kind.
pub fn toast_key(kind: &str, k: &ServerKey) -> String {
    format!("lsp.{kind}:{}:{}", k.language_id, k.root.display())
}

fn server_args(k: &ServerKey) -> Value {
    json!({ "language": k.language_id, "root": k.root.display() })
}

fn find_server(s: &LspState, args: &Value) -> Option<ServerKey> {
    let lang = args.get("language")?.as_str()?;
    let root = args.get("root")?.as_str()?;
    s.servers.keys().find(|k| k.language_id == lang && k.root.display() == root).cloned()
}

/// Read the sampler's last numbers of every running server into the UI state. The one
/// place `usage_all` is called from; see the module docs for when.
pub fn read_usage(s: &mut LspState) {
    let Some(m) = s.manager.as_ref() else { return };
    let all = m.usage_all();
    s.usage_reads += 1;
    for (k, u) in all {
        if let Some(e) = s.servers.get_mut(&k) {
            e.usage = Some(u);
        }
    }
}

/// `(limit text, hard limit)` for a message about `k`.
fn limits_of(s: &LspState, k: &ServerKey) -> ResourceLimits {
    s.manager.as_ref().map(|m| m.limits_for_server(k)).unwrap_or_default()
}

/// Apply `poll_supervision()`; returns whether anything on screen can have changed.
pub fn drain(wb: &mut Workbench) -> bool {
    let rc = super::rc(wb);
    let events = {
        let mut s = rc.borrow_mut();
        s.manager.as_mut().map(|m| m.poll_supervision()).unwrap_or_default()
    };
    let mut visible = false;
    for ev in events {
        visible |= handle(wb, ev);
    }
    visible
}

/// What a toast says, computed while the state is borrowed and shown after.
struct Show {
    key: String,
    level: Level,
    msg: String,
    actions: Vec<ToastAction>,
    sticky: bool,
}

fn handle(wb: &mut Workbench, ev: SupervisionEvent) -> bool {
    let rc = super::rc(wb);
    let mut toasts: Vec<Show> = Vec::new();
    let mut dismiss: Vec<String> = Vec::new();
    let visible;
    {
        let mut s = rc.borrow_mut();
        match ev {
            SupervisionEvent::ServerMemoryWarning { server, usage, limit } => {
                // The figure the policy compared (server group, PSS where available).
                let total = usage.limit_bytes();
                let name = display_name(&s, &server);
                let hard = limits_of(&s, &server).hard_rss;
                let e = super::srv_entry(&mut s, &server);
                e.warned = Some(total);
                e.usage = Some(usage);
                let msg = match hard {
                    Some(h) => format!(
                        "{name} is using {} (limit {}). It will be restarted if it exceeds the limit.",
                        fmt_bytes(total),
                        fmt_bytes(h)
                    ),
                    None => format!("{name} is using {} (warning threshold {}).", fmt_bytes(total), fmt_bytes(limit)),
                };
                s.log_line(format!("[{}] memory warning: {msg}", server.language_id));
                toasts.push(Show { key: toast_key("mem.warn", &server), level: Level::Info, msg, actions: vec![], sticky: false });
                visible = true;
            }
            SupervisionEvent::ServerMemoryRecovered { server, usage } => {
                let e = super::srv_entry(&mut s, &server);
                visible = e.warned.take().is_some();
                e.usage = Some(usage);
                s.log_line(format!("[{}] memory back to {}", server.language_id, fmt_bytes(usage.limit_bytes())));
            }
            SupervisionEvent::ServerMemoryLimitExceeded { server, usage, limit, action, os_enforced } => {
                let name = display_name(&s, &server);
                let used = fmt_bytes(usage.limit_bytes());
                let lim = fmt_bytes(limit);
                let limits = limits_of(&s, &server);
                let e = super::srv_entry(&mut s, &server);
                e.warned = None;
                e.cpu_hint = None;
                e.progress.clear();
                e.usage = None;
                dismiss.push(toast_key("mem.warn", &server));
                let how = if os_enforced { " by the operating system's memory limit" } else { "" };
                match action {
                    LimitAction::Restarting { delay } => {
                        e.status = SrvStatus::RestartingMemory;
                        let msg = format!("{name} used {used} (limit {lim}) and was restarted.");
                        s.log_line(format!("[{}] {msg} (stopped{how}; restart in {delay:?})", server.language_id));
                        toasts.push(Show { key: toast_key("mem.restarted", &server), level: Level::Warning, msg, actions: vec![], sticky: false });
                    }
                    LimitAction::Stopped => {
                        e.status = SrvStatus::StoppedMemory;
                        let n = limits.max_restarts_for_memory + 1;
                        let msg = format!(
                            "{name} used {used} (limit {lim}) and was stopped after exceeding the limit {n} times in {}.",
                            fmt_duration(limits.memory_restart_window)
                        );
                        s.log_line(format!("[{}] {msg}", server.language_id));
                        dismiss.push(toast_key("mem.restarted", &server));
                        toasts.push(Show {
                            key: toast_key("mem.stopped", &server),
                            level: Level::Error,
                            msg,
                            actions: vec![
                                ToastAction::new("Restart Server", "ferrum.lsp.restartServer", server_args(&server)),
                                ToastAction::new("Configure Limit", "ferrum.lsp.configureLimit", server_args(&server)),
                            ],
                            sticky: true,
                        });
                    }
                }
                // Requests of the stopped process will never be answered.
                if s.servers.len() <= 1 {
                    s.pending.clear();
                }
                visible = true;
            }
            SupervisionEvent::ServerCpuRunaway { server, usage, percent, for_duration } => {
                let e = super::srv_entry(&mut s, &server);
                e.cpu_hint = Some(percent);
                e.usage = Some(usage);
                s.log_line(format!(
                    "[{}] using {percent}% of a core for {} with no request pending",
                    server.language_id,
                    fmt_duration(for_duration)
                ));
                visible = true;
            }
            SupervisionEvent::ServerCpuRecovered { server } => {
                visible = super::srv_entry(&mut s, &server).cpu_hint.take().is_some();
            }
            SupervisionEvent::ServerStopped { server, reason } => {
                let name = display_name(&s, &server);
                let e = super::srv_entry(&mut s, &server);
                e.warned = None;
                e.cpu_hint = None;
                e.progress.clear();
                e.usage = None;
                match reason {
                    StopReason::MemoryLimit => {
                        let changed = e.status != SrvStatus::StoppedMemory;
                        e.status = SrvStatus::StoppedMemory;
                        visible = changed;
                    }
                    StopReason::Idle => {
                        // The log is the only place it is mentioned: nothing was open, so the
                        // status item (which follows the active document) did not show it.
                        e.status = SrvStatus::StoppedIdle;
                        s.log_line(format!("[{}] {name} shut down: no document was open for a while (it starts again when you open a file)", server.language_id));
                        visible = false;
                    }
                }
                if s.servers.len() <= 1 {
                    s.pending.clear();
                }
            }
        }
    }
    for k in dismiss {
        wb.toasts.dismiss_key(&k);
    }
    for t in toasts {
        match t.level {
            Level::Error => log::error!("{}", t.msg),
            Level::Warning => log::warn!("{}", t.msg),
            Level::Info => log::info!("{}", t.msg),
        }
        wb.toasts.push_keyed(&t.key, t.level, &t.msg, t.actions, t.sticky);
    }
    visible
}

/// A server (re)started: whatever was said about its previous process is stale.
pub fn server_started(wb: &mut Workbench, server: &ServerKey) {
    for kind in ["mem.warn", "mem.stopped"] {
        wb.toasts.dismiss_key(&toast_key(kind, server));
    }
}

// ---------------------------------------------------------------------------- tooltip

/// One line about the memory / CPU of a server from its last read sample.
pub fn usage_line(u: &ResourceUsage) -> String {
    let metric = match u.metric {
        ferrum_lsp::MemoryMetric::Pss => "PSS",
        ferrum_lsp::MemoryMetric::Rss => "RSS",
    };
    // The server figure is what the limits compare; build tools are shown apart.
    let mut s = format!("Memory: server {} ({metric})", fmt_bytes(u.limit_bytes()));
    if u.tools_bytes > 0 {
        s.push_str(&format!(" + build tools {}", fmt_bytes(u.tools_bytes)));
    }
    s.push_str(&format!(" · CPU time {} · {} process{}", fmt_cpu(u.cpu_time_ms), u.processes, if u.processes == 1 { "" } else { "es" }));
    s
}

/// The limits in effect, one line.
pub fn limits_line(l: &ResourceLimits) -> String {
    let mem = match (l.soft_rss, l.hard_rss) {
        (Some(s), Some(h)) => format!("warn at {}, restart above {} (stopped after {} restarts in {})", fmt_bytes(s), fmt_bytes(h), l.max_restarts_for_memory, fmt_duration(l.memory_restart_window)),
        (None, Some(h)) => format!("restart above {} (stopped after {} restarts in {})", fmt_bytes(h), l.max_restarts_for_memory, fmt_duration(l.memory_restart_window)),
        (Some(s), None) => format!("warn only, at {} (no hard limit)", fmt_bytes(s)),
        (None, None) => "no memory limit (warn only: off)".to_string(),
    };
    let idle = l.idle_shutdown.map_or("idle shutdown off".to_string(), |d| format!("idle shutdown after {}", fmt_duration(d)));
    format!("Limits: {mem}; {idle}")
}

/// The status tooltip for `k` from what is cached (no sampling).
pub fn tooltip(s: &LspState, k: &ServerKey, state_tip: &str) -> String {
    let mut t = state_tip.to_string();
    if let Some(v) = s.servers.get(k) {
        match &v.usage {
            Some(u) => t.push_str(&format!("\n{}", usage_line(u))),
            None => t.push_str("\nMemory: not sampled yet"),
        }
        if let Some(p) = v.cpu_hint {
            t.push_str(&format!("\nUsing {p}% of a core with no request pending"));
        }
    }
    t.push_str(&format!("\n{}", limits_line(&limits_of(s, k))));
    t.push_str("\nClick for: Restart Server, Show Log");
    t
}

/// The mouse reached the language-server status item: this is "the tooltip opens", so the
/// numbers are read now and the tooltip refreshed.
pub fn status_hovered(wb: &mut Workbench) {
    {
        let rc = super::rc(wb);
        let mut s = rc.borrow_mut();
        if !s.installed {
            return;
        }
        read_usage(&mut s);
    }
    super::status::update(wb);
}

// ---------------------------------------------------------------------------- commands

/// Why a server must not be (re)started from here (the same rules as the first start).
pub(crate) fn start_refused(wb: &Workbench, key: &ServerKey) -> Option<String> {
    let root_ok = match (&wb.workspace, &key.root) {
        (Some(ws), r) if ws.root == *r => wb.is_trusted(),
        (_, crate::host::HostPath::Local(r)) => crate::trust::code_allowed(r),
        // A remote root outside the open (trusted) folder: never.
        (_, crate::host::HostPath::Remote(_)) => false,
    };
    if !root_ok {
        return Some(format!("{} is not trusted", key.root.display()));
    }
    let local = key.root.as_local()?;
    crate::trust::untrusted_inside(local).map(|bad| format!("the server root {} contains the untrusted folder {}", key.root.display(), bad.display()))
}

/// May a server Ferrum installs be offered and started for `key`: in a trusted place that may
/// start one, on this computer, or on the connected host when its Ferrum server keeps language
/// servers and its platform is one they are built for.
pub fn installable(wb: &Workbench, key: &ServerKey) -> bool {
    if start_refused(wb, key).is_some() {
        return false;
    }
    match &key.root {
        // The recorded decision for the root is what the program check asks before it takes a
        // server from the installed components: without it nothing is offered either.
        crate::host::HostPath::Local(root) => !wb.host.is_remote() && crate::trust::code_allowed(root),
        // The host applies the same rule to the roots this window marked trusted.
        crate::host::HostPath::Remote(_) => crate::components::language_servers::host_platform(wb).is_some(),
    }
}

/// The command lines that may serve `key`, whose server was not found under `command`: that
/// command, then the other default servers of the language when `command` is the first of
/// them (a command the user set has no other).
pub fn command_lines(wb: &Workbench, key: &ServerKey, command: &str) -> Vec<String> {
    let tables = super::config::server_tables(wb);
    let serves = |c: &&ferrum_lsp::ServerConfig| c.command == command && c.language_ids.contains(&key.language_id);
    let config = tables.scoped.iter().flat_map(|(_, configs)| configs.iter()).find(serves).or_else(|| tables.base.iter().find(serves));
    std::iter::once(command.to_string()).chain(config.into_iter().flat_map(|c| c.alternatives.iter().map(|(other, _)| other.clone()))).collect()
}

/// The first of [`command_lines`] that Ferrum can install where this window's servers run.
pub fn installable_command(wb: &Workbench, key: &ServerKey, command: &str) -> Option<String> {
    command_lines(wb, key, command).into_iter().find(|c| crate::components::language_servers::component_in(wb, c).is_some())
}

/// The program of the server `command` was installed: start every server that was not
/// found under that command (or under a command line that has it as another default server), so
/// the documents that waited get it. The program check and the trust
/// rules apply as to a first start; a server that still is not found says so again.
pub fn start_installed(wb: &mut Workbench, command: &str) {
    let rc = super::rc(wb);
    let missing: Vec<(ServerKey, String)> = {
        let s = rc.borrow();
        s.servers.iter().filter(|(_, v)| v.status == SrvStatus::NotInstalled).map(|(k, v)| (k.clone(), v.command.clone())).collect()
    };
    let mut keys: Vec<ServerKey> = missing.into_iter().filter(|(k, first)| first == command || command_lines(wb, k, first).iter().any(|c| c == command)).map(|(k, _)| k).collect();
    keys.sort();
    for key in keys.iter().filter(|k| installable(wb, k)) {
        let mut s = rc.borrow_mut();
        if s.manager.as_mut().is_some_and(|m| m.restart(key)) {
            super::srv_entry(&mut s, key).status = SrvStatus::Starting;
            s.log_line(format!("[{}] `{command}` was installed; starting it", key.language_id));
        }
    }
}

/// Stop the servers of this computer that run from a program `is` accepts (the path their
/// start was checked with) and keep them stopped until [`resume`]. Each comes with a flag that
/// is set when its process tree is gone. Never blocks.
pub fn stop_programs(wb: &mut Workbench, is: &dyn Fn(&std::path::Path) -> bool) -> Vec<(ServerKey, std::sync::Arc<std::sync::atomic::AtomicBool>)> {
    let rc = super::rc(wb);
    let mut s = rc.borrow_mut();
    let stopped = s.manager.as_mut().map(|m| m.stop_programs(is)).unwrap_or_default();
    for (key, _) in &stopped {
        let e = super::srv_entry(&mut s, key);
        e.warned = None;
        e.cpu_hint = None;
        e.progress.clear();
        e.usage = None;
        s.log_line(format!("[{}] stopped: its installed program is being removed", key.language_id));
    }
    stopped
}

/// The servers stopped by [`stop_programs`] look for their program again: one whose program is
/// gone is "not installed" from here on, one whose program is still there runs again.
pub fn resume(wb: &mut Workbench, keys: &[ServerKey]) {
    let rc = super::rc(wb);
    let mut s = rc.borrow_mut();
    for key in keys {
        if s.manager.as_mut().is_some_and(|m| m.restart(key)) {
            super::srv_entry(&mut s, key).status = SrvStatus::Starting;
        }
    }
}

/// Restart one server through `LspManager::restart` (clears the memory-stopped state; the
/// program check and trust rules apply to the new process as to the first).
pub fn restart_server(wb: &mut Workbench, key: &ServerKey) {
    if let Some(why) = start_refused(wb, key) {
        wb.notify(Level::Warning, &format!("Not restarting the {} language server: {why}.", key.language_id));
        return;
    }
    let rc = super::rc(wb);
    let name = {
        let mut s = rc.borrow_mut();
        let name = display_name(&s, key);
        let ok = s.manager.as_mut().is_some_and(|m| m.restart(key));
        if !ok {
            drop(s);
            wb.notify(Level::Info, &format!("The {} language server is not running.", key.language_id));
            return;
        }
        let e = super::srv_entry(&mut s, key);
        e.status = SrvStatus::Restarting;
        e.warned = None;
        e.cpu_hint = None;
        e.progress.clear();
        e.usage = None;
        s.log_line(format!("[{}] restart requested", key.language_id));
        name
    };
    for kind in ["mem.warn", "mem.restarted", "mem.stopped"] {
        wb.toasts.dismiss_key(&toast_key(kind, key));
    }
    wb.notify(Level::Info, &format!("Restarting {name}..."));
}

/// `Language Server: Restart`: `args` `{language, root}` restarts that server; otherwise the
/// only server restarts at once and several ask which.
pub fn restart_command(wb: &mut Workbench, args: &Value) {
    let rc = super::rc(wb);
    let (target, mut candidates) = {
        let s = rc.borrow();
        let mut c: Vec<ServerKey> = s.servers.keys().cloned().collect();
        c.sort();
        (find_server(&s, args), c)
    };
    if let Some(k) = target {
        return restart_server(wb, &k);
    }
    match candidates.len() {
        0 => wb.notify(Level::Info, "No language server is running."),
        1 => restart_server(wb, &candidates.remove(0)),
        _ => {
            let items = {
                let s = rc.borrow();
                candidates
                    .iter()
                    .map(|k| QuickItem {
                        label: display_name(&s, k),
                        description: format!("{} · {}", k.language_id, crate::pathfmt::escape(&k.root.display())),
                        id: server_args(k).to_string(),
                        ..Default::default()
                    })
                    .collect::<Vec<_>>()
            };
            open_pick(wb, "Restart which language server?", items, |wb, cx, it| {
                if let Ok(v) = serde_json::from_str::<Value>(&it.id) {
                    wb.run_command(cx, "ferrum.lsp.restartServer", &v);
                }
            });
        }
    }
}

/// `Language Server: Show Resource Usage`: one quick pick row per server, sampled once now.
pub fn usage_command(wb: &mut Workbench) {
    let rc = super::rc(wb);
    let items = {
        let mut s = rc.borrow_mut();
        read_usage(&mut s);
        let mut keys: Vec<ServerKey> = s.servers.keys().cloned().collect();
        keys.sort();
        keys.iter()
            .map(|k| {
                let v = &s.servers[k];
                let state = match (&v.status, &v.usage) {
                    (SrvStatus::StoppedIdle, _) => "not running (idle)".to_string(),
                    (SrvStatus::StoppedMemory, _) => "stopped (memory limit)".to_string(),
                    (_, Some(u)) => usage_line(u),
                    (_, None) => "not running or not sampled yet".to_string(),
                };
                QuickItem {
                    label: format!("{}: {state}", display_name(&s, k)),
                    description: format!("{} · {}", k.language_id, crate::pathfmt::escape(&k.root.display())),
                    detail: limits_line(&limits_of(&s, k)),
                    id: server_args(k).to_string(),
                    ..Default::default()
                }
            })
            .collect::<Vec<_>>()
    };
    let items = if items.is_empty() {
        vec![QuickItem { label: "No language server is running".into(), ..Default::default() }]
    } else {
        items
    };
    open_pick(wb, "Language server resource usage", items, |_, _, _| {});
}

/// The click menu of the status item: the numbers first (read now), then the actions.
pub fn status_menu(wb: &mut Workbench) {
    let rc = super::rc(wb);
    let mut items = Vec::new();
    {
        let mut s = rc.borrow_mut();
        read_usage(&mut s);
        let mut keys: Vec<ServerKey> = s.servers.keys().cloned().collect();
        keys.sort();
        for k in &keys {
            let v = &s.servers[k];
            if let Some(u) = &v.usage {
                items.push(QuickItem { label: format!("{}: {}", display_name(&s, k), usage_line(u)), ..Default::default() });
            }
        }
        if let Some(k) = keys.first() {
            items.push(QuickItem { label: limits_line(&limits_of(&s, k)), ..Default::default() });
        }
    }
    // A server that was not found and that Ferrum can install: one entry per server.
    let missing: Vec<(ServerKey, String)> = {
        let s = rc.borrow();
        let mut m: Vec<(ServerKey, String)> = s.servers.iter().filter(|(_, v)| v.status == SrvStatus::NotInstalled).map(|(k, v)| (k.clone(), v.command.clone())).collect();
        m.sort();
        m
    };
    let mut offered: Vec<&str> = Vec::new();
    for (k, command) in &missing {
        if !installable(wb, k) {
            continue;
        }
        // The server that was not found, or another default server of the language.
        let Some(command) = installable_command(wb, k, command) else { continue };
        if let Some((server, label)) = crate::components::language_servers::install_label(wb, &command)
            && !offered.contains(&server)
        {
            offered.push(server);
            items.push(QuickItem { label, id: format!("{INSTALL}{server}"), ..Default::default() });
        }
    }
    // gopls is built by the user's Go.
    if let Some((label, command)) = super::gopls::menu_item(wb) {
        items.push(QuickItem { label: label.into(), id: command.into(), ..Default::default() });
    }
    items.push(QuickItem { label: "Restart Server".into(), id: "ferrum.lsp.restartServer".into(), ..Default::default() });
    items.push(QuickItem { label: "Show Log".into(), id: "ferrum.lsp.showLog".into(), ..Default::default() });
    items.push(QuickItem { label: "Show Resource Usage".into(), id: "ferrum.lsp.showResourceUsage".into(), ..Default::default() });
    items.push(QuickItem { label: "Show Problems".into(), id: "workbench.actions.view.problems".into(), ..Default::default() });
    items.push(QuickItem { label: "Language Servers...".into(), id: "ferrum.lsp.manageServers".into(), ..Default::default() });
    open_pick(wb, "Language server", items, |wb, cx, it| {
        if let Some(server) = it.id.strip_prefix(INSTALL) {
            crate::components::language_servers::install(wb, server);
            cx.request_redraw();
        } else if !it.id.is_empty() {
            wb.run_command(cx, &it.id, &Value::Null);
        }
    });
}

/// The payload of the status menu's "Install <server>" entry: this, then the server's name.
const INSTALL: &str = "install:";

/// "Configure Limit": open the user's settings.json at the memory limit key.
pub fn configure_limit(wb: &mut Workbench, cx: &mut Cx) {
    let path = ferrum_workspace::settings::config_dir().join("settings.json");
    wb.run_command(cx, "workbench.action.openSettingsJson", &Value::Null);
    let text = std::fs::metadata(&path)
        .ok()
        .filter(|m| m.len() <= 1 << 20)
        .and_then(|_| std::fs::read_to_string(&path).ok())
        .unwrap_or_default();
    let found = [super::limits::MEMORY_LIMIT, "\"memoryLimitMB\""].iter().find_map(|needle| {
        text.lines().position(|l| l.contains(needle)).map(|row| (row, text.lines().nth(row).and_then(|l| l.find(needle)).unwrap_or(0)))
    });
    match found {
        Some((row, col)) => {
            // `col` is a byte offset into an ASCII-prefixed JSON line; the editor takes chars.
            let line = text.lines().nth(row).unwrap_or("");
            let chars = line[..col.min(line.len())].chars().count();
            wb.open_file(
                cx,
                &path,
                crate::workbench::OpenOptions { goto: Some((row as u32 + 1, chars as u32 + 1)), focus: true, ..Default::default() },
            );
        }
        None => wb.notify(
            Level::Info,
            &format!("Add \"{}\": <megabytes> to settings.json to change the limit (null turns it off).", super::limits::MEMORY_LIMIT),
        ),
    }
}
