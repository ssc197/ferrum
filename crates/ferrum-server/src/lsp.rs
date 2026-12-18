//! Language servers (the `OpenLsp` channel): one hosted `LspManager`, driven by the
//! client's calls; its events travel back as JSON objects (LSP payloads are JSON anyway and
//! the client already has the typed logic: see `ferrum_remote::lspcodec`).
//!
//! Every spawn goes through [`check_command`]: the command is resolved against the
//! distro's `PATH` with the program-resolution policy (`ferrum_lsp::resolve_program`: no
//! relative paths, no relative `PATH` entries), and a program inside the server root runs
//! only when the client said that root is trusted; one under a folder the client marked
//! untrusted never runs. A command that is not on `PATH` may be started from the host's store
//! of language servers (`lspstore`), under the rules given there.
//!
//! Before the store removes a server, it asks every language server channel of the connection
//! ([`StoreLink`]) to stop the servers that run from the stored program and waits for them to
//! end; when the removal is over they look for their program again and report it missing.

use crate::conv::{key_in, np, server_config, server_key};
use crate::host::{Cx, Host, Outbox, Service, Waker};
use crossbeam_channel::{Receiver, Sender};
use std::sync::atomic::AtomicBool;
use crate::lspstore::StoreFile;
use ferrum_lsp::lsp_types::TextDocumentContentChangeEvent;
use ferrum_lsp::manager::{LimitAction, ManagerEvent, ServerStatus, StopReason, SupervisionEvent};
use ferrum_lsp::{LspEvent, LspManager, ManagerOptions, ProgramError, ProgressUpdate, RequestId, ResourceUsage, ServerConfig, ServerKey};
use ferrum_remote_proto::msg::{self, LspServerStatusW, Msg};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Default)]
pub struct Trust {
    pub trusted: Vec<PathBuf>,
    pub untrusted: Vec<PathBuf>,
}

fn under(p: &Path, base: &Path) -> bool {
    p.starts_with(base)
}

/// The files of the editor's component list that may be started from the host's store, by the
/// command they are the program of (`ServerConfigW.installable`, checked when it arrives).
pub type Installable = RwLock<HashMap<String, StoreFile>>;

/// The spawn check (see the module docs).
pub fn check_command(trust: &RwLock<Trust>, files: &Installable, cfg: &ServerConfig, root: &Path) -> Result<PathBuf, ProgramError> {
    use ProgramError::Refused;
    let t = trust.read().unwrap_or_else(|e| e.into_inner());
    if let Some(bad) = t.untrusted.iter().find(|u| under(u, root)) {
        return Err(Refused(format!("the server root {} contains the untrusted folder {}", root.display(), bad.display())));
    }
    let root_real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let root_trusted = t.trusted.iter().any(|tr| under(root, tr) || under(&root_real, tr));
    // The login-shell PATH (adopted at startup), without the Windows entries interop appends.
    let path = cfg.env.get("PATH").cloned().or_else(|| Some(crate::loginenv::path()));
    let path_env = path.map(|p| std::ffi::OsString::from(crate::loginenv::linux_only_path(&p, &crate::env::automount_root())));
    let program = match ferrum_lsp::resolve_program(&cfg.command, path_env.as_deref(), root) {
        // What the user set and what `PATH` holds come first, under every command line of the
        // language. Only a program that is found under none of them, for a command the editor
        // named a file of its component list for, is taken from the host's store (size and
        // SHA-256 checked against that file), and only for a root the client marked trusted:
        // any other folder gets no server this way. The checks below apply to it as well.
        Err(ProgramError::NotFound(why)) => {
            let other_on_path = cfg.alternatives.iter().any(|(command, _)| ferrum_lsp::resolve_program(command, path_env.as_deref(), root).is_ok());
            let stored = if !other_on_path && root_trusted {
                let file = files.read().unwrap_or_else(|e| e.into_inner()).get(&cfg.command).cloned();
                file.as_ref().and_then(crate::lspstore::program)
            } else {
                None
            };
            // gopls is built by the user's Go into Go's own directory, which is often not on
            // `PATH`: the user's program all the same, before anything of the store.
            let in_go = (cfg.command == "gopls").then(|| ferrum_lsp::gotool::find("gopls", &|name| cfg.env.get(name).map(std::ffi::OsString::from))).flatten();
            in_go.or(stored).ok_or(ProgramError::NotFound(why))?
        }
        found => found?,
    };
    let real = std::fs::canonicalize(&program).map_err(|e| Refused(format!("{}: {e}", program.display())))?;
    // No language server for a root the client has not marked trusted in this connection
    // (enforced here as well as in the client: a confused client cannot be talked into it
    // by workspace content).
    if !root_trusted {
        return Err(Refused(format!("the folder {} is not trusted", root.display())));
    }
    for p in [program.as_path(), real.as_path()] {
        let dir = p.parent().unwrap_or(p);
        if t.untrusted.iter().any(|u| under(dir, u)) {
            return Err(Refused(format!("`{}` lies in a folder that is not trusted", p.display())));
        }
        if (under(dir, &root_real) || under(dir, root)) && !root_trusted {
            return Err(Refused(format!("`{}` lies inside the untrusted folder {}", p.display(), root.display())));
        }
    }
    Ok(program)
}

/// What a store channel asks of a language server channel of its connection.
pub enum StoreAsk {
    /// Stop the servers that run from a program under `dir` and keep them stopped. The answer
    /// has one flag per stopped server, set when its process tree is gone.
    Stop { dir: PathBuf, answer: Sender<Vec<Arc<AtomicBool>>> },
    /// The removal has ended: the stopped servers look for their program again.
    Resume,
}

/// A language server channel, as the store channels of its connection reach it: what is sent
/// on `tx` is taken on the channel's own thread at its next wake.
pub struct StoreLink {
    pub chan: u32,
    pub tx: Sender<StoreAsk>,
    pub waker: Waker,
}

pub struct LspSvc {
    m: LspManager,
    /// What the store channels ask ([`StoreLink`]), and the servers stopped for a removal.
    asks: Receiver<StoreAsk>,
    held: Vec<ServerKey>,
    host: Arc<Host>,
    chan: u32,
    trust: Arc<RwLock<Trust>>,
    files: Arc<Installable>,
    /// Client request id -> (server, language-client id) and back.
    reqs: HashMap<u64, (ServerKey, RequestId)>,
    back: HashMap<(ServerKey, i64), u64>,
    out: Outbox,
    status: Vec<LspServerStatusW>,
    /// Servers refused for an untrusted root (reported once per trust state).
    refused: std::collections::HashSet<ServerKey>,
}

/// Low-value events dropped while this many messages wait for the client.
const LOG_DROP_BACKLOG: usize = 5000;

impl LspSvc {
    pub fn open(cx: &Cx) -> LspSvc {
        let opts = ManagerOptions { shutdown_timeout: Duration::from_millis(1500), ..Default::default() };
        let mut m = LspManager::with_options(Vec::new(), cx.waker.clone(), opts);
        let trust = Arc::new(RwLock::new(Trust::default()));
        let files: Arc<Installable> = Default::default();
        let (t2, f2) = (trust.clone(), files.clone());
        m.set_command_check(Arc::new(move |cfg: &ServerConfig, root: &Path| check_command(&t2, &f2, cfg, root)));
        // A stored program that this host cannot execute is said once and not started again.
        m.set_own_programs(Arc::new(crate::lspstore::is_own));
        let (tx, asks) = crossbeam_channel::unbounded();
        cx.host.lsp_links.lock().unwrap_or_else(|e| e.into_inner()).push(StoreLink { chan: cx.chan, tx, waker: cx.waker.clone() });
        LspSvc { m, asks, held: Vec::new(), host: cx.host.clone(), chan: cx.chan, trust, files, reqs: HashMap::new(), back: HashMap::new(), out: Outbox::default(), status: Vec::new(), refused: Default::default() }
    }

    /// What the store channels asked since the last wake.
    fn answer_store(&mut self) {
        let asks: Vec<StoreAsk> = self.asks.try_iter().collect();
        for ask in asks {
            match ask {
                StoreAsk::Stop { dir, answer } => {
                    let (keys, gone): (Vec<_>, Vec<_>) = self.m.stop_programs(&|program| program.starts_with(&dir)).into_iter().unzip();
                    if !keys.is_empty() {
                        log::info!("stopped {} language server(s) running from {}: it is being removed", keys.len(), dir.display());
                    }
                    self.held.extend(keys);
                    let _ = answer.send(gone);
                }
                StoreAsk::Resume => {
                    for key in std::mem::take(&mut self.held) {
                        self.m.restart(&key);
                    }
                }
            }
        }
    }

    /// The client marked a folder containing `root` trusted (and none inside it untrusted).
    fn root_trusted(&self, root: &Path) -> bool {
        let t = self.trust.read().unwrap_or_else(|e| e.into_inner());
        let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        t.trusted.iter().any(|tr| under(root, tr) || under(&real, tr)) && !t.untrusted.iter().any(|u| under(u, root) || under(root, u))
    }

    /// `LspSetLimits`: `{"default": {..}, "perLanguage": {"rust": {..}}}`.
    fn set_limits(&mut self, json: &str) {
        let Ok(v) = serde_json::from_str::<Value>(json) else { return };
        if let Some(d) = v.get("default").and_then(ferrum_lsp::ResourceLimits::from_json) {
            self.m.set_default_limits(d);
        }
        if let Some(per) = v.get("perLanguage").and_then(Value::as_object) {
            for (lang, l) in per {
                self.m.set_limits(lang, ferrum_lsp::ResourceLimits::from_json(l));
            }
        }
    }

    fn emit(&mut self, server: &ServerKey, v: Value) {
        self.out.push(msg::LspEventMsg { server: server_key(server), event_json: v.to_string() });
    }

    fn not_running(&mut self, server: &ServerKey, req: u64, method: &str) {
        let v = json!({"t": "response", "req": req, "method": method,
            "err": {"code": ferrum_lsp::error_codes::SERVER_NOT_RUNNING, "message": "the language server is not running"}});
        self.emit(server, v);
    }

    fn client_req(&mut self, server: &ServerKey, id: RequestId) -> Option<u64> {
        let r = self.back.remove(&(server.clone(), id.0))?;
        self.reqs.remove(&r);
        Some(r)
    }

    fn event_json(&mut self, server: &ServerKey, e: LspEvent) -> Option<Value> {
        Some(match e {
            LspEvent::Initialized { capabilities, server_info } => json!({"t": "initialized", "caps": capabilities, "info": server_info}),
            LspEvent::Response { id, method, result } => {
                let req = self.client_req(server, id)?;
                match result {
                    Ok(v) => json!({"t": "response", "req": req, "method": method, "ok": v}),
                    Err(e) => json!({"t": "response", "req": req, "method": method, "err": e}),
                }
            }
            LspEvent::Cancelled { id, method } => {
                let req = self.client_req(server, id)?;
                json!({"t": "cancelled", "req": req, "method": method})
            }
            LspEvent::Diagnostics { uri, version, diagnostics } => json!({"t": "diagnostics", "uri": uri, "version": version, "diagnostics": diagnostics}),
            LspEvent::ShowMessage { typ, message } => json!({"t": "showMessage", "type": typ, "message": message}),
            LspEvent::LogMessage { typ, message } => {
                if self.out.len() > LOG_DROP_BACKLOG {
                    return None;
                }
                json!({"t": "logMessage", "type": typ, "message": message})
            }
            LspEvent::Progress { token, update } => {
                let u = match update {
                    ProgressUpdate::Begin { title, message, percentage, cancellable } => {
                        json!({"kind": "begin", "title": title, "message": message, "percentage": percentage, "cancellable": cancellable})
                    }
                    ProgressUpdate::Report { message, percentage, cancellable } => {
                        if self.out.len() > LOG_DROP_BACKLOG {
                            return None;
                        }
                        json!({"kind": "report", "message": message, "percentage": percentage, "cancellable": cancellable})
                    }
                    ProgressUpdate::End { message } => json!({"kind": "end", "message": message}),
                };
                json!({"t": "progress", "token": token, "update": u})
            }
            LspEvent::ApplyEdit { request, label, edit } => json!({"t": "applyEdit", "request": request, "label": label, "edit": edit}),
            LspEvent::ShowMessageRequest { request, params } => json!({"t": "showMessageRequest", "request": request, "params": params}),
            LspEvent::WatchedFilesRegistered { id, watchers } => json!({"t": "watchedFilesRegistered", "id": id, "watchers": watchers}),
            LspEvent::WatchedFilesUnregistered { id } => json!({"t": "watchedFilesUnregistered", "id": id}),
            LspEvent::RefreshRequested { method } => json!({"t": "refresh", "method": method}),
            LspEvent::Error(m) => json!({"t": "error", "message": m}),
            LspEvent::ServerExited { code, expected } => json!({"t": "exited", "code": code, "expected": expected}),
        })
    }

    fn manager_event(&mut self, e: ManagerEvent) {
        let base = |kind: u8, server: &ServerKey| msg::LspManagerMsg {
            kind,
            server: server_key(server),
            text: String::new(),
            text2: String::new(),
            num: 0,
            num2: 0,
            flag: false,
            docs: Vec::new(),
        };
        match e {
            ManagerEvent::Lsp { server, event } => {
                if let Some(v) = self.event_json(&server, event) {
                    self.emit(&server, v);
                }
            }
            ManagerEvent::ServerStarted { server, restart, documents } => {
                let mut m = base(0, &server);
                m.flag = restart;
                m.docs = documents.iter().map(|u| u.as_str().to_string()).collect();
                self.out.push(m);
            }
            ManagerEvent::ServerNotInstalled { server, command } => {
                let mut m = base(1, &server);
                m.text = command;
                self.out.push(m);
            }
            ManagerEvent::ServerRestarting { server, attempt, delay } => {
                let mut m = base(2, &server);
                m.num = attempt as u64;
                m.num2 = delay.as_millis() as u64;
                self.out.push(m);
            }
            ManagerEvent::ServerFailed { server, reason } => {
                let mut m = base(3, &server);
                m.text = reason;
                self.out.push(m);
            }
            ManagerEvent::ServerRefused { server, command, reason } => {
                let mut m = base(4, &server);
                m.text = command;
                m.text2 = reason;
                self.out.push(m);
            }
            ManagerEvent::ServerCannotRun { server, command, reason } => {
                let mut m = base(5, &server);
                m.text = command;
                m.text2 = reason;
                self.out.push(m);
            }
        }
    }
}

pub fn usage_json(u: &ResourceUsage) -> Value {
    json!({
        "rss": u.rss_bytes, "children_rss": u.children_rss_bytes, "cpu_ms": u.cpu_time_ms, "threads": u.threads,
        "processes": u.processes, "sampled_ms": u.sampled_at.as_millis() as u64, "server": u.server_bytes,
        "tools": u.tools_bytes, "pss": u.pss_bytes,
        "metric": if u.metric == ferrum_lsp::MemoryMetric::Pss { "pss" } else { "rss" },
    })
}

pub fn supervision_json(e: &SupervisionEvent) -> Value {
    match e {
        SupervisionEvent::ServerMemoryWarning { usage, limit, .. } => json!({"t": "memoryWarning", "usage": usage_json(usage), "limit": limit}),
        SupervisionEvent::ServerMemoryLimitExceeded { usage, limit, action, os_enforced, .. } => {
            let action = match action {
                LimitAction::Restarting { delay } => json!({"restarting_ms": delay.as_millis() as u64}),
                LimitAction::Stopped => json!("stopped"),
            };
            json!({"t": "memoryLimit", "usage": usage_json(usage), "limit": limit, "action": action, "os_enforced": os_enforced})
        }
        SupervisionEvent::ServerCpuRunaway { usage, percent, for_duration, .. } => {
            json!({"t": "cpuRunaway", "usage": usage_json(usage), "percent": percent, "for_ms": for_duration.as_millis() as u64})
        }
        SupervisionEvent::ServerMemoryRecovered { usage, .. } => json!({"t": "memoryRecovered", "usage": usage_json(usage)}),
        SupervisionEvent::ServerCpuRecovered { .. } => json!({"t": "cpuRecovered"}),
        SupervisionEvent::ServerStopped { reason, .. } => {
            json!({"t": "stopped", "reason": if *reason == StopReason::Idle { "idle" } else { "memory" }})
        }
    }
}

fn status_code(s: ServerStatus) -> (u8, u8) {
    match s {
        ServerStatus::Running => (0, 0),
        ServerStatus::Backoff => (1, 0),
        ServerStatus::NotInstalled => (2, 0),
        ServerStatus::GivenUp => (3, 0),
        ServerStatus::Stopped(StopReason::MemoryLimit) => (4, 1),
        ServerStatus::Stopped(StopReason::Idle) => (4, 2),
    }
}

fn parse_uri(s: &str) -> Option<ferrum_lsp::lsp_types::Uri> {
    ferrum_lsp::uri::parse_uri(s).ok()
}

impl Service for LspSvc {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::LspSetConfigs(c) => {
                // The login environment is the base; a configuration's own `env` wins.
                let with_env = |w: &msg::ServerConfigW| {
                    let mut cfg = server_config(w);
                    for (k, v) in crate::loginenv::vars() {
                        cfg.env.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                    cfg
                };
                // The files the editor's component list has for this host, by command: only
                // the bare name of the catalogue server the file is the program of.
                let mut files = HashMap::new();
                for w in c.base.iter().chain(c.scoped.iter().flat_map(|(_, cs)| cs.iter())) {
                    let Some(f) = &w.installable else { continue };
                    match crate::lspstore::checked(f) {
                        Ok(file) if file.server == w.command => {
                            files.insert(w.command.clone(), file);
                        }
                        Ok(_) => log::warn!("the file {} is not the program of `{}`: not used", f.id, w.command),
                        Err(why) => log::warn!("the file named for `{}` is not used: {why}", w.command),
                    }
                }
                *self.files.write().unwrap_or_else(|e| e.into_inner()) = files;
                let base: Vec<ServerConfig> = c.base.iter().map(with_env).collect();
                let scoped = c.scoped.iter().map(|(r, cs)| (np(r), cs.iter().map(with_env).collect())).collect();
                self.m.set_configs_scoped(base, scoped);
            }
            Msg::LspSetSettings(s) => {
                let base = serde_json::from_str(&s.base_json).unwrap_or(Value::Null);
                let scoped = s.scoped.iter().map(|(r, j)| (np(r), serde_json::from_str(j).unwrap_or(Value::Null))).collect();
                self.m.set_settings_scoped(base, scoped);
            }
            Msg::LspSetTrust(t) => {
                let mut g = self.trust.write().unwrap_or_else(|e| e.into_inner());
                g.trusted = t.trusted.iter().map(np).collect();
                g.untrusted = t.untrusted.iter().map(np).collect();
                drop(g);
                self.refused.clear();
            }
            Msg::LspDidOpen(o) => {
                let root = np(&o.root);
                if !self.root_trusted(&root) {
                    // Refused before anything starts (the spawn check refuses too).
                    if let Some(key) = self.m.key_for(&o.language_id, &root) {
                        let command = self.m.configs_for(&root).iter().find(|c| c.language_ids.contains(&o.language_id)).map(|c| c.command.clone()).unwrap_or_default();
                        let refused = msg::LspManagerMsg {
                            kind: 4,
                            server: server_key(&key),
                            text: command,
                            text2: format!("the folder {} is not trusted", root.display()),
                            num: 0,
                            num2: 0,
                            flag: false,
                            docs: Vec::new(),
                        };
                        if self.refused.insert(key) {
                            self.out.push(refused);
                        }
                    }
                } else if let Some(uri) = parse_uri(&o.uri) {
                    self.m.did_open(&root, &uri, &o.language_id, o.version, &o.text);
                }
            }
            Msg::LspSetLimits(l) => self.set_limits(&l.json),
            Msg::LspDidChange(c) => {
                if let Some(uri) = parse_uri(&c.uri) {
                    let changes: Vec<TextDocumentContentChangeEvent> = serde_json::from_str(&c.changes_json).unwrap_or_default();
                    let full = c.full_text.unwrap_or_default();
                    self.m.did_change(&uri, c.version, changes, move || full);
                }
            }
            Msg::LspDidSave(s) => {
                if let Some(uri) = parse_uri(&s.uri) {
                    self.m.did_save(&uri, s.text.as_deref());
                }
            }
            Msg::LspDidClose(c) => {
                if let Some(uri) = parse_uri(&c.uri) {
                    self.m.did_close(&uri);
                }
            }
            Msg::LspRequest(r) => {
                let key = key_in(&r.server);
                let params: Value = serde_json::from_str(&r.params_json).unwrap_or(Value::Null);
                let id = match self.m.client(&key) {
                    Some(c) => Some(match &r.supersede {
                        Some(k) => c.request_raw_superseding(&r.method, k, params),
                        None => c.request_raw(&r.method, params),
                    }),
                    None => None,
                };
                match id {
                    Some(id) => {
                        self.reqs.insert(r.req, (key.clone(), id));
                        self.back.insert((key, id.0), r.req);
                    }
                    None => self.not_running(&key, r.req, &r.method),
                }
            }
            Msg::LspCancel(c) => {
                if let Some((key, id)) = self.reqs.get(&c.req)
                    && let Some(client) = self.m.client(key)
                {
                    client.cancel(*id);
                }
            }
            Msg::LspNotify(n) => {
                if let Some(c) = self.m.client(&key_in(&n.server)) {
                    c.notify_raw(&n.method, serde_json::from_str(&n.params_json).unwrap_or(Value::Null));
                }
            }
            Msg::LspRespond(r) => {
                if let Some(c) = self.m.client(&key_in(&r.server)) {
                    let id: Value = serde_json::from_str(&r.request_json).unwrap_or(Value::Null);
                    match (r.result_json, r.error) {
                        (_, Some((code, message))) => c.respond_error(&id, code, &message),
                        (Some(res), None) => c.respond(&id, serde_json::from_str(&res).unwrap_or(Value::Null)),
                        (None, None) => c.respond(&id, Value::Null),
                    }
                }
            }
            Msg::LspRestart(r) => {
                self.m.restart(&key_in(&r.server));
            }
            Msg::LspShutdown(_) => self.m.shutdown_blocking(Duration::from_millis(1500)),
            _ => {}
        }
        self.on_wake(cx);
    }

    fn on_wake(&mut self, cx: &Cx) {
        self.answer_store();
        for e in self.m.poll() {
            self.manager_event(e);
        }
        for e in self.m.poll_supervision() {
            let server = e.server().clone();
            self.out.push(msg::LspSupervision { server: server_key(&server), event_json: supervision_json(&e).to_string() });
        }
        let mut st: Vec<LspServerStatusW> = self
            .m
            .servers()
            .map(|(k, s)| {
                let (status, reason) = status_code(s);
                LspServerStatusW { server: server_key(k), status, reason }
            })
            .collect();
        st.sort_by(|a, b| (&a.server.language_id, &a.server.root).cmp(&(&b.server.language_id, &b.server.root)));
        if st != self.status {
            self.status = st.clone();
            self.out.push(msg::LspStatus { servers: st });
        }
        self.out.flush(cx);
    }

    fn shutdown(&mut self, _cx: &Cx) {
        self.m.shutdown_blocking(Duration::from_millis(1500));
    }
}

impl Drop for LspSvc {
    /// The channel is gone: the store channels no longer ask it anything.
    fn drop(&mut self) {
        self.host.lsp_links.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| l.chan != self.chan);
    }
}
