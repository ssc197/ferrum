//! `RemoteLsp`: the server's `LspManager` (language servers run in the distro).
//!
//! Mirrors the manager's document calls (`did_open` / `did_change` / `did_save` /
//! `did_close`), requests and notifications by method name with JSON params (the typed
//! helpers of `LspClient` build exactly these), answers to server requests, restarts and
//! the polled events: `RemoteManagerEvent::Lsp` carries a real `ferrum_lsp::LspEvent`, so
//! the app's LSP glue consumes the same values. Request ids are allocated here (the
//! server maps them onto its client's ids), so `request_raw` returns at once.
//!
//! URIs are the distro's (`file:///home/...`, see `RemotePath::to_file_uri`): nothing is
//! translated, the language server and the client agree on Linux paths.

use crate::conn::{Chan, Connection};
use crate::lspstore::HostFile;
use crate::Waker;
use ferrum_lsp::lsp_types::{self, TextDocumentContentChangeEvent, TextDocumentSyncCapability, TextDocumentSyncKind, Uri};
use ferrum_lsp::manager::ServerStatus;
use ferrum_lsp::{LimitAction, LspEvent, MemoryMetric, ProgressUpdate, RequestId, ResourceUsage, ResponseError, ServerConfig, StopReason};
use ferrum_remote_proto::msg::{self, Msg, ServerKeyW};
use ferrum_remote_proto::RemotePath;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteServerKey {
    pub language_id: String,
    pub root: RemotePath,
}

fn key_out(k: &RemoteServerKey) -> ServerKeyW {
    ServerKeyW { language_id: k.language_id.clone(), root: k.root.clone() }
}

fn key_in(k: ServerKeyW) -> RemoteServerKey {
    RemoteServerKey { language_id: k.language_id, root: k.root }
}

#[derive(Debug, Clone)]
pub enum RemoteManagerEvent {
    Lsp { server: RemoteServerKey, event: LspEvent },
    ServerStarted { server: RemoteServerKey, restart: bool, documents: Vec<Uri> },
    ServerNotInstalled { server: RemoteServerKey, command: String },
    ServerRestarting { server: RemoteServerKey, attempt: u32, delay: Duration },
    ServerFailed { server: RemoteServerKey, reason: String },
    ServerRefused { server: RemoteServerKey, command: String, reason: String },
    /// The program the host started from its store cannot be executed there (protocol 22).
    ServerCannotRun { server: RemoteServerKey, command: String, reason: String },
}

#[derive(Debug, Clone)]
pub enum RemoteSupervisionEvent {
    ServerMemoryWarning { server: RemoteServerKey, usage: ResourceUsage, limit: u64 },
    ServerMemoryLimitExceeded { server: RemoteServerKey, usage: ResourceUsage, limit: u64, action: LimitAction, os_enforced: bool },
    ServerCpuRunaway { server: RemoteServerKey, usage: ResourceUsage, percent: u32, for_duration: Duration },
    ServerMemoryRecovered { server: RemoteServerKey, usage: ResourceUsage },
    ServerCpuRecovered { server: RemoteServerKey },
    ServerStopped { server: RemoteServerKey, reason: StopReason },
}

fn config_out(c: &ServerConfig, files: &[(String, HostFile)]) -> msg::ServerConfigW {
    let mut env: Vec<(String, String)> = c.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    env.sort();
    msg::ServerConfigW {
        command: c.command.clone(),
        args: c.args.clone(),
        env,
        init_options_json: c.initialization_options.as_ref().map(|v| v.to_string()),
        language_ids: c.language_ids.clone(),
        allow_utf8: c.allow_utf8_positions,
        alternatives: c.alternatives.clone(),
        installable: files.iter().find(|(command, _)| *command == c.command).map(|(_, f)| f.wire()),
    }
}

/// JSON (from the server) -> `LspEvent` with client-side request ids.
pub mod lspcodec {
    use super::*;

    fn s(v: &Value, k: &str) -> String {
        v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
    }
    fn os(v: &Value, k: &str) -> Option<String> {
        v.get(k).and_then(Value::as_str).map(str::to_string)
    }
    fn de<T: serde::de::DeserializeOwned>(v: &Value, k: &str) -> Option<T> {
        serde_json::from_value(v.get(k)?.clone()).ok()
    }

    pub fn event(v: &Value) -> Option<LspEvent> {
        Some(match v.get("t")?.as_str()? {
            "initialized" => LspEvent::Initialized { capabilities: Box::new(de(v, "caps")?), server_info: de(v, "info") },
            "response" => {
                let id = RequestId(v.get("req")?.as_u64()? as i64);
                let method = s(v, "method");
                let result = match v.get("err") {
                    Some(e) => Err(serde_json::from_value::<ResponseError>(e.clone()).ok()?),
                    None => Ok(v.get("ok").cloned().unwrap_or(Value::Null)),
                };
                LspEvent::Response { id, method, result }
            }
            "cancelled" => LspEvent::Cancelled { id: RequestId(v.get("req")?.as_u64()? as i64), method: s(v, "method") },
            "diagnostics" => LspEvent::Diagnostics {
                uri: de(v, "uri")?,
                version: v.get("version").and_then(Value::as_i64).map(|x| x as i32),
                diagnostics: de(v, "diagnostics").unwrap_or_default(),
            },
            "showMessage" => LspEvent::ShowMessage { typ: de(v, "type").unwrap_or(lsp_types::MessageType::INFO), message: s(v, "message") },
            "logMessage" => LspEvent::LogMessage { typ: de(v, "type").unwrap_or(lsp_types::MessageType::LOG), message: s(v, "message") },
            "progress" => {
                let u = v.get("update")?;
                let pct = u.get("percentage").and_then(Value::as_u64).map(|x| x as u32);
                let update = match u.get("kind")?.as_str()? {
                    "begin" => ProgressUpdate::Begin {
                        title: s(u, "title"),
                        message: os(u, "message"),
                        percentage: pct,
                        cancellable: u.get("cancellable").and_then(Value::as_bool).unwrap_or(false),
                    },
                    "report" => ProgressUpdate::Report { message: os(u, "message"), percentage: pct, cancellable: u.get("cancellable").and_then(Value::as_bool) },
                    _ => ProgressUpdate::End { message: os(u, "message") },
                };
                LspEvent::Progress { token: s(v, "token"), update }
            }
            "applyEdit" => LspEvent::ApplyEdit { request: v.get("request")?.clone(), label: os(v, "label"), edit: de(v, "edit")? },
            "showMessageRequest" => LspEvent::ShowMessageRequest { request: v.get("request")?.clone(), params: de(v, "params")? },
            "watchedFilesRegistered" => LspEvent::WatchedFilesRegistered { id: s(v, "id"), watchers: de(v, "watchers").unwrap_or_default() },
            "watchedFilesUnregistered" => LspEvent::WatchedFilesUnregistered { id: s(v, "id") },
            "refresh" => LspEvent::RefreshRequested { method: s(v, "method") },
            "error" => LspEvent::Error(s(v, "message")),
            "exited" => LspEvent::ServerExited {
                code: v.get("code").and_then(Value::as_i64).map(|c| c as i32),
                expected: v.get("expected").and_then(Value::as_bool).unwrap_or(false),
            },
            _ => return None,
        })
    }

    pub fn usage(v: &Value) -> ResourceUsage {
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        ResourceUsage {
            rss_bytes: n("rss"),
            children_rss_bytes: n("children_rss"),
            cpu_time_ms: n("cpu_ms"),
            threads: n("threads") as u32,
            processes: n("processes") as u32,
            sampled_at: Duration::from_millis(n("sampled_ms")),
            server_bytes: n("server"),
            tools_bytes: n("tools"),
            pss_bytes: v.get("pss").and_then(Value::as_u64),
            metric: if v.get("metric").and_then(Value::as_str) == Some("pss") { MemoryMetric::Pss } else { MemoryMetric::Rss },
        }
    }

    pub fn supervision(server: RemoteServerKey, v: &Value) -> Option<RemoteSupervisionEvent> {
        let u = || usage(v.get("usage").unwrap_or(&Value::Null));
        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
        Some(match v.get("t")?.as_str()? {
            "memoryWarning" => RemoteSupervisionEvent::ServerMemoryWarning { server, usage: u(), limit: n("limit") },
            "memoryLimit" => RemoteSupervisionEvent::ServerMemoryLimitExceeded {
                server,
                usage: u(),
                limit: n("limit"),
                action: match v.get("action").and_then(|a| a.get("restarting_ms")).and_then(Value::as_u64) {
                    Some(ms) => LimitAction::Restarting { delay: Duration::from_millis(ms) },
                    None => LimitAction::Stopped,
                },
                os_enforced: v.get("os_enforced").and_then(Value::as_bool).unwrap_or(false),
            },
            "cpuRunaway" => RemoteSupervisionEvent::ServerCpuRunaway {
                server,
                usage: u(),
                percent: n("percent") as u32,
                for_duration: Duration::from_millis(n("for_ms")),
            },
            "memoryRecovered" => RemoteSupervisionEvent::ServerMemoryRecovered { server, usage: u() },
            "cpuRecovered" => RemoteSupervisionEvent::ServerCpuRecovered { server },
            "stopped" => RemoteSupervisionEvent::ServerStopped {
                server,
                reason: if v.get("reason").and_then(Value::as_str) == Some("idle") { StopReason::Idle } else { StopReason::MemoryLimit },
            },
            _ => return None,
        })
    }
}

/// Mirrors `LspManager` (see the module docs).
pub struct RemoteLsp {
    chan: Chan,
    configs: Vec<ServerConfig>,
    scoped: Vec<(RemotePath, Vec<ServerConfig>)>,
    status: HashMap<RemoteServerKey, ServerStatus>,
    caps: HashMap<RemoteServerKey, Arc<lsp_types::ServerCapabilities>>,
    doc_server: HashMap<String, RemoteServerKey>,
    /// Outstanding requests: id -> method (to answer timeouts / disconnects). Behind a lock
    /// so requests can be sent through `&self` (like `LspClient`).
    pending: std::sync::Mutex<HashMap<u64, (RemoteServerKey, String)>>,
    supervision: Vec<RemoteSupervisionEvent>,
    /// The files the host may start from its store, by command ([`RemoteLsp::set_host_files`]).
    host_files: Vec<(String, HostFile)>,
}

fn status_in(status: u8, reason: u8) -> ServerStatus {
    match (status, reason) {
        (0, _) => ServerStatus::Running,
        (1, _) => ServerStatus::Backoff,
        (2, _) => ServerStatus::NotInstalled,
        (3, _) => ServerStatus::GivenUp,
        (_, 2) => ServerStatus::Stopped(StopReason::Idle),
        _ => ServerStatus::Stopped(StopReason::MemoryLimit),
    }
}

impl RemoteLsp {
    pub fn new(conn: &Connection, waker: Waker) -> RemoteLsp {
        let chan = Chan::open(conn, Msg::OpenLsp(msg::OpenLsp {}), waker, None);
        RemoteLsp {
            chan,
            configs: Vec::new(),
            scoped: Vec::new(),
            status: HashMap::new(),
            caps: HashMap::new(),
            doc_server: HashMap::new(),
            pending: Default::default(),
            supervision: Vec::new(),
            host_files: Vec::new(),
        }
    }

    /// The language server files of the editor's component list for the host's platform, by
    /// the command each is the program of. They travel with the configurations sent from now
    /// on (call it before [`RemoteLsp::set_configs_scoped`]): the host starts its stored copy
    /// of one only while it equals the file named here. Leave it empty for a server without
    /// the `lsp-install` capability.
    pub fn set_host_files(&mut self, files: Vec<(String, HostFile)>) {
        self.host_files = files;
    }

    pub fn set_configs(&mut self, configs: Vec<ServerConfig>) {
        self.set_configs_scoped(configs, Vec::new());
    }

    pub fn set_configs_scoped(&mut self, base: Vec<ServerConfig>, scoped: Vec<(RemotePath, Vec<ServerConfig>)>) {
        self.chan.send(msg::LspSetConfigs {
            base: base.iter().map(|c| config_out(c, &self.host_files)).collect(),
            scoped: scoped.iter().map(|(r, cs)| (r.clone(), cs.iter().map(|c| config_out(c, &self.host_files)).collect())).collect(),
        });
        self.configs = base;
        self.scoped = scoped;
    }

    pub fn set_settings(&self, settings: Value) {
        self.set_settings_scoped(settings, Vec::new());
    }

    pub fn set_settings_scoped(&self, base: Value, scoped: Vec<(RemotePath, Value)>) {
        self.chan.send(msg::LspSetSettings { base_json: base.to_string(), scoped: scoped.into_iter().map(|(r, v)| (r, v.to_string())).collect() });
    }

    /// The trust decisions the server-side spawn check applies (see `ferrum-server`'s
    /// `lsp` module): send them before the first `did_open`, and again when they change.
    pub fn set_trust(&self, trusted: &[RemotePath], untrusted: &[RemotePath]) {
        self.chan.send(msg::LspSetTrust { trusted: trusted.to_vec(), untrusted: untrusted.to_vec() });
    }

    fn configs_for(&self, root: &RemotePath) -> &[ServerConfig] {
        self.scoped
            .iter()
            .filter(|(r, _)| root.starts_with(r))
            .max_by_key(|(r, _)| r.as_bytes().len())
            .map(|(_, c)| c.as_slice())
            .unwrap_or(&self.configs)
    }

    /// Same rule as `LspManager::key_for`.
    pub fn key_for(&self, language_id: &str, root: &RemotePath) -> Option<RemoteServerKey> {
        let cfg = self.configs_for(root).iter().find(|c| c.language_ids.iter().any(|l| l == language_id))?;
        Some(RemoteServerKey { language_id: cfg.language_ids.first().cloned().unwrap_or_else(|| language_id.to_string()), root: root.clone() })
    }

    pub fn did_open(&mut self, root: &RemotePath, uri: &Uri, language_id: &str, version: i32, text: &str) -> Option<RemoteServerKey> {
        let key = self.key_for(language_id, root)?;
        self.doc_server.insert(uri.as_str().to_string(), key.clone());
        self.chan.send(msg::LspDidOpen { root: root.clone(), uri: uri.as_str().to_string(), language_id: language_id.to_string(), version, text: text.to_string() });
        Some(key)
    }

    fn full_sync(&self, uri: &Uri) -> bool {
        let Some(caps) = self.doc_server.get(uri.as_str()).and_then(|k| self.caps.get(k)) else { return true };
        match &caps.text_document_sync {
            Some(TextDocumentSyncCapability::Kind(k)) => *k == TextDocumentSyncKind::FULL,
            Some(TextDocumentSyncCapability::Options(o)) => o.change == Some(TextDocumentSyncKind::FULL),
            None => false,
        }
    }

    /// `full_text` is called only when the server wants full syncs (or its capabilities
    /// are not known yet): incremental changes then cost only the changes on the wire.
    pub fn did_change(&self, uri: &Uri, version: i32, changes: Vec<TextDocumentContentChangeEvent>, full_text: impl FnOnce() -> String) {
        let full = self.full_sync(uri).then(full_text);
        self.chan.send(msg::LspDidChange {
            uri: uri.as_str().to_string(),
            version,
            changes_json: serde_json::to_string(&changes).unwrap_or_else(|_| "[]".into()),
            full_text: full,
        });
    }

    pub fn did_save(&self, uri: &Uri, text: Option<&str>) {
        self.chan.send(msg::LspDidSave { uri: uri.as_str().to_string(), text: text.map(str::to_string) });
    }

    pub fn did_close(&mut self, uri: &Uri) {
        self.doc_server.remove(uri.as_str());
        self.chan.send(msg::LspDidClose { uri: uri.as_str().to_string() });
    }

    pub fn server_for_uri(&self, uri: &Uri) -> Option<&RemoteServerKey> {
        self.doc_server.get(uri.as_str())
    }

    pub fn capabilities(&self, key: &RemoteServerKey) -> Option<Arc<lsp_types::ServerCapabilities>> {
        self.caps.get(key).cloned()
    }

    pub fn status(&self, key: &RemoteServerKey) -> Option<ServerStatus> {
        self.status.get(key).copied()
    }

    pub fn servers(&self) -> impl Iterator<Item = (&RemoteServerKey, ServerStatus)> {
        self.status.iter().map(|(k, s)| (k, *s))
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, (RemoteServerKey, String)>> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn request_inner(&self, key: &RemoteServerKey, method: &str, params: Value, supersede: Option<&str>) -> RequestId {
        let id = self.chan.conn.next_id();
        self.pending().insert(id, (key.clone(), method.to_string()));
        self.chan.request(
            id,
            msg::LspRequest { server: key_out(key), req: id, method: method.to_string(), params_json: params.to_string(), supersede: supersede.map(str::to_string) },
        );
        RequestId(id as i64)
    }

    /// Answer: `RemoteManagerEvent::Lsp { event: LspEvent::Response { id, .. } }`.
    pub fn request_raw(&self, key: &RemoteServerKey, method: &str, params: Value) -> RequestId {
        self.request_inner(key, method, params, None)
    }

    /// Typed request (what `LspClient::request::<R>` does locally).
    pub fn request<R: lsp_types::request::Request>(&self, key: &RemoteServerKey, params: R::Params) -> RequestId {
        let p = serde_json::to_value(params).unwrap_or(Value::Null);
        self.request_inner(key, R::METHOD, p, None)
    }

    /// Typed notification (what `LspClient::notify::<N>` does locally).
    pub fn notify<N: lsp_types::notification::Notification>(&self, key: &RemoteServerKey, params: N::Params) {
        self.notify_raw(key, N::METHOD, serde_json::to_value(params).unwrap_or(Value::Null));
    }

    pub fn request_raw_superseding(&self, key: &RemoteServerKey, method: &str, supersede_key: &str, params: Value) -> RequestId {
        self.request_inner(key, method, params, Some(supersede_key))
    }

    pub fn cancel(&self, id: RequestId) -> bool {
        let known = self.pending().contains_key(&(id.0 as u64));
        if known {
            self.chan.send(msg::LspCancel { req: id.0 as u64 });
        }
        known
    }

    pub fn is_pending(&self, id: RequestId) -> bool {
        self.pending().contains_key(&(id.0 as u64))
    }

    /// Requests waiting for an answer.
    pub fn pending_requests(&self) -> usize {
        self.pending().len()
    }

    /// Resource limits for the hosted manager (`LspSetLimits`; a server without the
    /// `lsp-limits` capability ignores the message).
    pub fn set_limits(&self, default: &ferrum_lsp::ResourceLimits, per_language: &[(String, Option<ferrum_lsp::ResourceLimits>)]) {
        let per: serde_json::Map<String, Value> = per_language.iter().map(|(l, v)| (l.clone(), v.map_or(Value::Null, |x| x.to_json()))).collect();
        let json = serde_json::json!({"default": default.to_json(), "perLanguage": per});
        self.chan.send(msg::LspSetLimits { json: json.to_string() });
    }

    pub fn notify_raw(&self, key: &RemoteServerKey, method: &str, params: Value) {
        self.chan.send(msg::LspNotify { server: key_out(key), method: method.to_string(), params_json: params.to_string() });
    }

    pub fn respond(&self, key: &RemoteServerKey, id: &Value, result: Value) {
        self.chan.send(msg::LspRespond { server: key_out(key), request_json: id.to_string(), result_json: Some(result.to_string()), error: None });
    }

    pub fn respond_error(&self, key: &RemoteServerKey, id: &Value, code: i64, message: &str) {
        self.chan.send(msg::LspRespond { server: key_out(key), request_json: id.to_string(), result_json: None, error: Some((code, message.to_string())) });
    }

    pub fn respond_apply_edit(&self, key: &RemoteServerKey, id: &Value, applied: bool, failure_reason: Option<&str>) {
        let mut r = serde_json::json!({ "applied": applied });
        if let Some(f) = failure_reason {
            r["failureReason"] = Value::String(f.to_string());
        }
        self.respond(key, id, r);
    }

    pub fn respond_show_message(&self, key: &RemoteServerKey, id: &Value, choice: Option<&lsp_types::MessageActionItem>) {
        self.respond(key, id, choice.and_then(|c| serde_json::to_value(c).ok()).unwrap_or(Value::Null));
    }

    pub fn restart(&self, key: &RemoteServerKey) {
        self.chan.send(msg::LspRestart { server: key_out(key) });
    }

    /// Stop every language server (on the server; does not block here).
    pub fn shutdown(&self) {
        self.chan.send(msg::LspShutdown {});
    }

    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }

    pub fn poll(&mut self) -> Vec<RemoteManagerEvent> {
        let mut out = Vec::new();
        for m in self.chan.drain() {
            match m {
                Msg::LspEventMsg(e) => {
                    let server = key_in(e.server);
                    let Ok(v) = serde_json::from_str::<Value>(&e.event_json) else { continue };
                    let Some(event) = lspcodec::event(&v) else { continue };
                    match &event {
                        LspEvent::Initialized { capabilities, .. } => {
                            self.caps.insert(server.clone(), Arc::new((**capabilities).clone()));
                        }
                        LspEvent::Response { id, .. } | LspEvent::Cancelled { id, .. } => {
                            self.pending().remove(&(id.0 as u64));
                            self.chan.done(id.0 as u64);
                        }
                        LspEvent::ServerExited { .. } => {
                            self.caps.remove(&server);
                        }
                        _ => {}
                    }
                    out.push(RemoteManagerEvent::Lsp { server, event });
                }
                Msg::LspManagerMsg(m) => {
                    let server = key_in(m.server);
                    out.push(match m.kind {
                        0 => RemoteManagerEvent::ServerStarted {
                            server,
                            restart: m.flag,
                            documents: m.docs.iter().filter_map(|d| d.parse::<Uri>().ok()).collect(),
                        },
                        1 => RemoteManagerEvent::ServerNotInstalled { server, command: m.text },
                        2 => RemoteManagerEvent::ServerRestarting { server, attempt: m.num as u32, delay: Duration::from_millis(m.num2) },
                        3 => RemoteManagerEvent::ServerFailed { server, reason: m.text },
                        5 => RemoteManagerEvent::ServerCannotRun { server, command: m.text, reason: m.text2 },
                        _ => RemoteManagerEvent::ServerRefused { server, command: m.text, reason: m.text2 },
                    });
                }
                Msg::LspStatus(s) => {
                    self.status = s.servers.into_iter().map(|w| (key_in(w.server), status_in(w.status, w.reason))).collect();
                }
                Msg::LspSupervision(s) => {
                    if let Ok(v) = serde_json::from_str::<Value>(&s.event_json)
                        && let Some(e) = lspcodec::supervision(key_in(s.server), &v)
                    {
                        self.supervision.push(e);
                    }
                }
                Msg::Error(e) => {
                    // A timed-out (or refused) request: answer it like a failed response.
                    let p = self.pending().remove(&e.id);
                    if let Some((server, method)) = p {
                        out.push(RemoteManagerEvent::Lsp {
                            server,
                            event: LspEvent::Response {
                                id: RequestId(e.id as i64),
                                method,
                                result: Err(ResponseError { code: ferrum_lsp::error_codes::REQUEST_CANCELLED, message: e.message, data: None }),
                            },
                        });
                    }
                }
                _ => {}
            }
        }
        if let Some(reason) = self.chan.dead() {
            let all = std::mem::take(&mut *self.pending());
            for (id, (server, method)) in all {
                out.push(RemoteManagerEvent::Lsp {
                    server,
                    event: LspEvent::Response {
                        id: RequestId(id as i64),
                        method,
                        result: Err(ResponseError { code: ferrum_lsp::error_codes::SERVER_NOT_RUNNING, message: reason.clone(), data: None }),
                    },
                });
            }
        }
        out
    }

    pub fn poll_supervision(&mut self) -> Vec<RemoteSupervisionEvent> {
        std::mem::take(&mut self.supervision)
    }
}
