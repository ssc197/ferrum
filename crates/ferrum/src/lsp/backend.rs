//! Where language servers run: locally (`ferrum_lsp::LspManager`) or inside the window's
//! remote host (`ferrum_remote::RemoteLsp`: the server-side `LspManager` in the distro).
//!
//! The glue (`lsp/*`) talks to [`Mgr`] / [`Client`] and keys servers by [`ServerKey`]
//! (`root` is a [`HostPath`]); it never branches on the host. Requests are built by the
//! same code for both (`ferrum_lsp::Requests`).
//!
//! **URI translation** (the single place, [`uri_of`] / [`host_path_of`]): a local document's
//! URI is `ferrum_lsp::uri::path_to_uri` of its path; a remote document's URI is the file
//! URI of its REMOTE path, exactly as the language server inside the distro sees it
//! (`file:///home/me/proj/src/main.rs`). A URI coming from a server is read back on the
//! window's host: in a remote window `file:///...` is always a remote path (never a local
//! one), so go-to-definition into `~/.cargo/registry/...` opens a remote document.

use crate::host::HostPath;
use ferrum_lsp::lsp_types::{self, Uri};
use ferrum_lsp::{LimitAction, LspClient, LspManager, RequestId, ResourceLimits, ResourceUsage, ServerConfig, ServerRequestId, StopReason};
use ferrum_remote::{RemoteLsp, RemoteManagerEvent, RemotePath, RemoteServerKey, RemoteSupervisionEvent};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// A language server: language + root on the window's host.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerKey {
    pub language_id: String,
    pub root: HostPath,
}

impl ServerKey {
    fn local(k: &ferrum_lsp::ServerKey) -> ServerKey {
        ServerKey { language_id: k.language_id.clone(), root: HostPath::Local(k.root.clone()) }
    }
    fn remote(k: &RemoteServerKey) -> ServerKey {
        ServerKey { language_id: k.language_id.clone(), root: HostPath::Remote(k.root.clone()) }
    }
    fn as_local(&self) -> Option<ferrum_lsp::ServerKey> {
        Some(ferrum_lsp::ServerKey { language_id: self.language_id.clone(), root: self.root.as_local()?.to_path_buf() })
    }
    fn as_remote(&self) -> Option<RemoteServerKey> {
        Some(RemoteServerKey { language_id: self.language_id.clone(), root: self.root.as_remote()?.clone() })
    }
}

/// `ferrum_lsp::ManagerEvent` with host keys.
#[derive(Debug, Clone)]
pub enum ManagerEvent {
    Lsp { server: ServerKey, event: ferrum_lsp::LspEvent },
    ServerStarted { server: ServerKey, restart: bool, documents: Vec<Uri> },
    ServerNotInstalled { server: ServerKey, command: String },
    ServerRestarting { server: ServerKey, attempt: u32, delay: Duration },
    ServerFailed { server: ServerKey, reason: String },
    ServerRefused { server: ServerKey, command: String, reason: String },
    /// An installed copy of the server cannot be executed where it was started.
    ServerCannotRun { server: ServerKey, command: String, reason: String },
}

/// `ferrum_lsp::SupervisionEvent` with host keys.
#[derive(Debug, Clone)]
pub enum SupervisionEvent {
    ServerMemoryWarning { server: ServerKey, usage: ResourceUsage, limit: u64 },
    ServerMemoryLimitExceeded { server: ServerKey, usage: ResourceUsage, limit: u64, action: LimitAction, os_enforced: bool },
    ServerCpuRunaway { server: ServerKey, usage: ResourceUsage, percent: u32, for_duration: Duration },
    ServerMemoryRecovered { server: ServerKey, usage: ResourceUsage },
    ServerCpuRecovered { server: ServerKey },
    ServerStopped { server: ServerKey, reason: StopReason },
}

impl SupervisionEvent {
    pub fn server(&self) -> &ServerKey {
        match self {
            Self::ServerMemoryWarning { server, .. }
            | Self::ServerMemoryLimitExceeded { server, .. }
            | Self::ServerCpuRunaway { server, .. }
            | Self::ServerMemoryRecovered { server, .. }
            | Self::ServerCpuRecovered { server }
            | Self::ServerStopped { server, .. } => server,
        }
    }
}

fn manager_event_local(e: ferrum_lsp::ManagerEvent) -> ManagerEvent {
    use ferrum_lsp::ManagerEvent as M;
    match e {
        M::Lsp { server, event } => ManagerEvent::Lsp { server: ServerKey::local(&server), event },
        M::ServerStarted { server, restart, documents } => ManagerEvent::ServerStarted { server: ServerKey::local(&server), restart, documents },
        M::ServerNotInstalled { server, command } => ManagerEvent::ServerNotInstalled { server: ServerKey::local(&server), command },
        M::ServerRestarting { server, attempt, delay } => ManagerEvent::ServerRestarting { server: ServerKey::local(&server), attempt, delay },
        M::ServerFailed { server, reason } => ManagerEvent::ServerFailed { server: ServerKey::local(&server), reason },
        M::ServerRefused { server, command, reason } => ManagerEvent::ServerRefused { server: ServerKey::local(&server), command, reason },
        M::ServerCannotRun { server, command, reason } => ManagerEvent::ServerCannotRun { server: ServerKey::local(&server), command, reason },
    }
}

fn manager_event_remote(e: RemoteManagerEvent) -> ManagerEvent {
    use RemoteManagerEvent as M;
    match e {
        M::Lsp { server, event } => ManagerEvent::Lsp { server: ServerKey::remote(&server), event },
        M::ServerStarted { server, restart, documents } => ManagerEvent::ServerStarted { server: ServerKey::remote(&server), restart, documents },
        M::ServerNotInstalled { server, command } => ManagerEvent::ServerNotInstalled { server: ServerKey::remote(&server), command },
        M::ServerRestarting { server, attempt, delay } => ManagerEvent::ServerRestarting { server: ServerKey::remote(&server), attempt, delay },
        M::ServerFailed { server, reason } => ManagerEvent::ServerFailed { server: ServerKey::remote(&server), reason },
        M::ServerRefused { server, command, reason } => ManagerEvent::ServerRefused { server: ServerKey::remote(&server), command, reason },
        M::ServerCannotRun { server, command, reason } => ManagerEvent::ServerCannotRun { server: ServerKey::remote(&server), command, reason },
    }
}

fn supervision_local(e: ferrum_lsp::SupervisionEvent) -> SupervisionEvent {
    use ferrum_lsp::SupervisionEvent as S;
    match e {
        S::ServerMemoryWarning { server, usage, limit } => SupervisionEvent::ServerMemoryWarning { server: ServerKey::local(&server), usage, limit },
        S::ServerMemoryLimitExceeded { server, usage, limit, action, os_enforced } => {
            SupervisionEvent::ServerMemoryLimitExceeded { server: ServerKey::local(&server), usage, limit, action, os_enforced }
        }
        S::ServerCpuRunaway { server, usage, percent, for_duration } => SupervisionEvent::ServerCpuRunaway { server: ServerKey::local(&server), usage, percent, for_duration },
        S::ServerMemoryRecovered { server, usage } => SupervisionEvent::ServerMemoryRecovered { server: ServerKey::local(&server), usage },
        S::ServerCpuRecovered { server } => SupervisionEvent::ServerCpuRecovered { server: ServerKey::local(&server) },
        S::ServerStopped { server, reason } => SupervisionEvent::ServerStopped { server: ServerKey::local(&server), reason },
    }
}

fn supervision_remote(e: RemoteSupervisionEvent) -> SupervisionEvent {
    use RemoteSupervisionEvent as S;
    match e {
        S::ServerMemoryWarning { server, usage, limit } => SupervisionEvent::ServerMemoryWarning { server: ServerKey::remote(&server), usage, limit },
        S::ServerMemoryLimitExceeded { server, usage, limit, action, os_enforced } => {
            SupervisionEvent::ServerMemoryLimitExceeded { server: ServerKey::remote(&server), usage, limit, action, os_enforced }
        }
        S::ServerCpuRunaway { server, usage, percent, for_duration } => SupervisionEvent::ServerCpuRunaway { server: ServerKey::remote(&server), usage, percent, for_duration },
        S::ServerMemoryRecovered { server, usage } => SupervisionEvent::ServerMemoryRecovered { server: ServerKey::remote(&server), usage },
        S::ServerCpuRecovered { server } => SupervisionEvent::ServerCpuRecovered { server: ServerKey::remote(&server) },
        S::ServerStopped { server, reason } => SupervisionEvent::ServerStopped { server: ServerKey::remote(&server), reason },
    }
}

/// The URI of a document on its host (see the module docs).
pub fn uri_of(p: &HostPath) -> Option<Uri> {
    match p {
        HostPath::Local(l) => ferrum_lsp::uri::path_to_uri(l).ok(),
        HostPath::Remote(r) => r.to_file_uri().parse::<Uri>().ok(),
    }
}

/// A server's URI as a path on the window's host (`remote`: a remote window). `None` for
/// anything that is not a `file:` URI of that host.
pub fn host_path_of(uri: &Uri, remote: bool) -> Option<HostPath> {
    if remote {
        RemotePath::from_file_uri(uri.as_str()).filter(RemotePath::is_absolute).map(|p| HostPath::Remote(crate::host::path::normalize_remote(&p)))
    } else {
        ferrum_lsp::uri::uri_to_path(uri).map(HostPath::Local)
    }
}

/// The remote side: the server-side manager plus what the glue asks of a manager locally.
pub struct RemoteMgr {
    pub lsp: RemoteLsp,
    /// Connection generation it was made for (a reconnect makes a new one).
    pub generation: u64,
    /// Trust roots last sent (`LspSetTrust`).
    pub trust_sent: Option<(Vec<RemotePath>, Vec<RemotePath>)>,
    default_limits: ResourceLimits,
    per_language: Vec<(String, Option<ResourceLimits>)>,
}

// One per window: boxing the common (local) variant would only add an indirection.
#[allow(clippy::large_enum_variant)]
pub enum Mgr {
    Local(LspManager),
    Remote(Box<RemoteMgr>),
}

/// A client of one server (`ferrum_lsp::Requests` for both).
pub enum Client<'a> {
    Local(&'a LspClient),
    Remote(&'a RemoteLsp, RemoteServerKey),
}

impl ferrum_lsp::Requests for Client<'_> {
    fn request_raw(&self, method: &str, params: Value) -> RequestId {
        match self {
            Client::Local(c) => c.request_raw(method, params),
            Client::Remote(l, k) => l.request_raw(k, method, params),
        }
    }
    fn request_raw_superseding(&self, method: &str, key: &str, params: Value) -> RequestId {
        match self {
            Client::Local(c) => c.request_raw_superseding(method, key, params),
            Client::Remote(l, k) => l.request_raw_superseding(k, method, key, params),
        }
    }
    fn notify_raw(&self, method: &str, params: Value) {
        match self {
            Client::Local(c) => c.notify_raw(method, params),
            Client::Remote(l, k) => l.notify_raw(k, method, params),
        }
    }
    fn respond(&self, id: &ServerRequestId, result: Value) {
        match self {
            Client::Local(c) => c.respond(id, result),
            Client::Remote(l, k) => l.respond(k, id, result),
        }
    }
    fn respond_error(&self, id: &ServerRequestId, code: i64, message: &str) {
        match self {
            Client::Local(c) => c.respond_error(id, code, message),
            Client::Remote(l, k) => l.respond_error(k, id, code, message),
        }
    }
    fn cancel(&self, id: RequestId) -> bool {
        match self {
            Client::Local(c) => c.cancel(id),
            Client::Remote(l, _) => l.cancel(id),
        }
    }
}

impl Client<'_> {
    pub fn capabilities(&self) -> Option<Arc<lsp_types::ServerCapabilities>> {
        match self {
            Client::Local(c) => c.capabilities(),
            Client::Remote(l, k) => l.capabilities(k),
        }
    }
}

impl Mgr {
    pub fn remote(lsp: RemoteLsp, generation: u64) -> Mgr {
        Mgr::Remote(Box::new(RemoteMgr { lsp, generation, trust_sent: None, default_limits: ResourceLimits::default(), per_language: Vec::new() }))
    }

    pub fn is_remote(&self) -> bool {
        matches!(self, Mgr::Remote(_))
    }

    pub fn remote_mut(&mut self) -> Option<&mut RemoteMgr> {
        match self {
            Mgr::Remote(r) => Some(r),
            Mgr::Local(_) => None,
        }
    }

    pub fn key_for(&self, language_id: &str, root: &HostPath) -> Option<ServerKey> {
        match (self, root) {
            (Mgr::Local(m), HostPath::Local(r)) => m.key_for(language_id, r).map(|k| ServerKey::local(&k)),
            (Mgr::Remote(m), HostPath::Remote(r)) => m.lsp.key_for(language_id, r).map(|k| ServerKey::remote(&k)),
            _ => None,
        }
    }

    pub fn did_open(&mut self, root: &HostPath, uri: &Uri, language_id: &str, version: i32, text: &str) -> Option<ServerKey> {
        match (self, root) {
            (Mgr::Local(m), HostPath::Local(r)) => m.did_open(r, uri, language_id, version, text).map(|k| ServerKey::local(&k)),
            (Mgr::Remote(m), HostPath::Remote(r)) => m.lsp.did_open(r, uri, language_id, version, text).map(|k| ServerKey::remote(&k)),
            _ => None,
        }
    }

    pub fn did_change(&self, uri: &Uri, version: i32, changes: Vec<lsp_types::TextDocumentContentChangeEvent>, full_text: impl FnOnce() -> String) {
        match self {
            Mgr::Local(m) => m.did_change(uri, version, changes, full_text),
            Mgr::Remote(m) => m.lsp.did_change(uri, version, changes, full_text),
        }
    }

    pub fn did_save(&self, uri: &Uri, text: Option<&str>) {
        match self {
            Mgr::Local(m) => m.did_save(uri, text),
            Mgr::Remote(m) => m.lsp.did_save(uri, text),
        }
    }

    pub fn did_close(&mut self, uri: &Uri) {
        match self {
            Mgr::Local(m) => m.did_close(uri),
            Mgr::Remote(m) => m.lsp.did_close(uri),
        }
    }

    pub fn client(&self, key: &ServerKey) -> Option<Client<'_>> {
        match self {
            Mgr::Local(m) => m.client(&key.as_local()?).map(Client::Local),
            // Requests before the server is up are answered by the server side (queued
            // there, or "not running").
            Mgr::Remote(m) => Some(Client::Remote(&m.lsp, key.as_remote()?)),
        }
    }

    pub fn poll(&mut self) -> Vec<ManagerEvent> {
        match self {
            Mgr::Local(m) => m.poll().into_iter().map(manager_event_local).collect(),
            Mgr::Remote(m) => m.lsp.poll().into_iter().map(manager_event_remote).collect(),
        }
    }

    pub fn poll_supervision(&mut self) -> Vec<SupervisionEvent> {
        match self {
            Mgr::Local(m) => m.poll_supervision().into_iter().map(supervision_local).collect(),
            Mgr::Remote(m) => m.lsp.poll_supervision().into_iter().map(supervision_remote).collect(),
        }
    }

    pub fn restart(&mut self, key: &ServerKey) -> bool {
        match self {
            Mgr::Local(m) => key.as_local().is_some_and(|k| m.restart(&k)),
            Mgr::Remote(m) => match key.as_remote() {
                Some(k) => {
                    m.lsp.restart(&k);
                    true
                }
                None => false,
            },
        }
    }

    /// Stop the servers of this computer that run from a program `is` accepts and keep them
    /// stopped until [`restart`](Self::restart) ([`LspManager::stop_programs`]). A server on a
    /// host is its Ferrum server's to stop: nothing here.
    pub fn stop_programs(&mut self, is: &dyn Fn(&std::path::Path) -> bool) -> Vec<(ServerKey, Arc<std::sync::atomic::AtomicBool>)> {
        match self {
            Mgr::Local(m) => m.stop_programs(is).into_iter().map(|(k, gone)| (ServerKey::local(&k), gone)).collect(),
            Mgr::Remote(_) => Vec::new(),
        }
    }

    pub fn set_configs_scoped(&mut self, base: Vec<ServerConfig>, scoped: Vec<(HostPath, Vec<ServerConfig>)>) {
        match self {
            Mgr::Local(m) => m.set_configs_scoped(base, scoped.into_iter().filter_map(|(p, c)| Some((p.as_local()?.to_path_buf(), c))).collect()),
            Mgr::Remote(m) => m.lsp.set_configs_scoped(base, scoped.into_iter().filter_map(|(p, c)| Some((p.as_remote()?.clone(), c))).collect()),
        }
    }

    pub fn set_settings_scoped(&mut self, base: Value, scoped: Vec<(HostPath, Value)>) {
        match self {
            Mgr::Local(m) => m.set_settings_scoped(base, scoped.into_iter().filter_map(|(p, c)| Some((p.as_local()?.to_path_buf(), c))).collect()),
            Mgr::Remote(m) => m.lsp.set_settings_scoped(base, scoped.into_iter().filter_map(|(p, c)| Some((p.as_remote()?.clone(), c))).collect()),
        }
    }

    pub fn set_default_limits(&mut self, l: ResourceLimits) {
        match self {
            Mgr::Local(m) => m.set_default_limits(l),
            Mgr::Remote(m) => {
                m.default_limits = l;
                m.lsp.set_limits(&m.default_limits, &m.per_language);
            }
        }
    }

    pub fn set_limits(&mut self, language_id: &str, l: Option<ResourceLimits>) {
        match self {
            Mgr::Local(m) => m.set_limits(language_id, l),
            Mgr::Remote(m) => {
                m.per_language.retain(|(k, _)| k != language_id);
                m.per_language.push((language_id.to_string(), l));
                m.lsp.set_limits(&m.default_limits, &m.per_language);
                m.per_language.retain(|(_, v)| v.is_some());
            }
        }
    }

    pub fn limits_for_server(&self, key: &ServerKey) -> ResourceLimits {
        match self {
            Mgr::Local(m) => key.as_local().map(|k| m.limits_for_server(&k)).unwrap_or_default(),
            Mgr::Remote(m) => m.per_language.iter().find(|(l, _)| *l == key.language_id).and_then(|(_, v)| *v).unwrap_or(m.default_limits),
        }
    }

    /// Last usage sample (local servers only: a remote server's numbers arrive with its
    /// supervision events).
    pub fn usage(&self, key: &ServerKey) -> Option<ResourceUsage> {
        match self {
            Mgr::Local(m) => m.usage(&key.as_local()?),
            Mgr::Remote(_) => None,
        }
    }

    pub fn usage_all(&self) -> Vec<(ServerKey, ResourceUsage)> {
        match self {
            Mgr::Local(m) => m.usage_all().into_iter().map(|(k, u)| (ServerKey::local(&k), u)).collect(),
            Mgr::Remote(_) => Vec::new(),
        }
    }

    pub fn supervision_stats(&self) -> ferrum_lsp::supervisor::SamplerStats {
        match self {
            Mgr::Local(m) => m.supervision_stats(),
            Mgr::Remote(_) => Default::default(),
        }
    }

    /// Stop every server (bounded wait locally; a remote manager is told to and returns).
    pub fn shutdown_blocking(&mut self, timeout: Duration) {
        match self {
            Mgr::Local(m) => m.shutdown_blocking(timeout),
            Mgr::Remote(m) => m.lsp.shutdown(),
        }
    }

    /// Requests waiting for an answer (diagnostics).
    pub fn is_dead(&self) -> bool {
        match self {
            Mgr::Local(_) => false,
            Mgr::Remote(m) => m.lsp.dead().is_some(),
        }
    }
}
