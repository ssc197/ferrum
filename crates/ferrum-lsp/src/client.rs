//! A single language-server connection.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::{Receiver, Sender};
use lsp_types::notification::Notification;
use lsp_types::request::Request;
use lsp_types::{
    Diagnostic, FormattingOptions, MessageActionItem, Position, PublishDiagnosticsParams, Range,
    ServerCapabilities, TextDocumentContentChangeEvent, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextDocumentSyncSaveOptions, Uri,
};
use serde_json::{json, Value};

use crate::transport::{encode_message, read_message};
use crate::uri::{normalize_uri_str, uri_to_path};
use crate::{
    error_codes, LspEvent, PositionEncoding, ProgressUpdate, RequestId, ResponseError,
    ServerConfig, ServerRequestId, Waker,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Starting,
    Ready,
    Dead,
}

enum Queued {
    Raw(Vec<u8>),
    /// A `didChange` issued before the server's sync kind is known.
    Change { uri: Uri, version: i32, changes: Vec<TextDocumentContentChangeEvent>, full: String },
}

struct State {
    phase: Phase,
    queue: Vec<Queued>,
}

#[derive(Clone, Copy)]
struct SyncInfo {
    kind: TextDocumentSyncKind,
    save: bool,
    include_text: bool,
}

struct Pending {
    method: String,
    reply: Option<Sender<Result<Value, ResponseError>>>,
}

struct Inner {
    name: String,
    tx: Mutex<Option<Sender<Vec<u8>>>>,
    state: Mutex<State>,
    state_cv: Condvar,
    pending: Mutex<HashMap<i64, Pending>>,
    latest: Mutex<HashMap<(String, String), i64>>,
    init_id: i64,
    events: Sender<LspEvent>,
    waker: Waker,
    caps: Mutex<Option<Arc<ServerCapabilities>>>,
    sync: Mutex<SyncInfo>,
    encoding: Mutex<PositionEncoding>,
    diagnostics: Mutex<HashMap<String, (Uri, Vec<Diagnostic>)>>,
    settings: Mutex<Value>,
    registrations: Mutex<Vec<(String, String)>>,
    watcher_regs: Mutex<Vec<String>>,
    child: Mutex<Option<Child>>,
    /// Windows: the server's Job Object (killing it ends the whole tree; dropping it too).
    /// Unix: inert.
    tree: ferrum_platform::process::ProcessTree,
    exit_expected: AtomicBool,
    /// Set by whichever of the reader / waiter threads runs `on_exit` first.
    exited: AtomicBool,
    /// Set once the child has been waited for (no zombie left).
    reaped: AtomicBool,
    /// True once the reader thread has stopped consuming stdout.
    reader_done: Mutex<bool>,
    /// The first lines the server wrote to its standard error (bounded), and whether that
    /// stream has ended: what a program that cannot run says before it exits.
    stderr_head: Mutex<(Vec<String>, bool)>,
    stderr_cv: Condvar,
    reader_cv: Condvar,
    root: PathBuf,
    /// The server's pid (valid for process-tree calls until the child is reaped).
    pid: u32,
    /// Unix: the server leads its own process group (`kill_tree` may signal the group).
    group: bool,
    /// The server's start time as read right after the spawn, while the unreaped child
    /// still pinned the pid ([`ferrum_platform::process::process_start_time`]). Every
    /// measurement checks it: a process that now holds the pid with another start time is
    /// not our server.
    start_time: Option<u64>,
    /// Order of the steps of `on_exit` ("group-kill", "reaped"), for tests.
    trace: Mutex<Vec<&'static str>>,
    /// Messages sent plus received (monotonic): the supervisor's "is it busy" signal.
    activity: AtomicU64,
    /// Called on every message sent or received (the supervisor's `touch`).
    activity_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Open `$/progress` tokens.
    progress: Mutex<HashSet<String>>,
    /// Process tree seen by the last measurement; used to find leftovers after the kill.
    members: Mutex<Vec<ferrum_platform::process::ProcId>>,
}

/// Request ids are unique across clients (and restarts) in the process.
static NEXT_ID: AtomicI64 = AtomicI64::new(1);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Build a `didChange` content change for a range edit (positions in the
/// negotiated [`PositionEncoding`], UTF-16 unless negotiated otherwise).
pub fn range_change(range: Range, text: impl Into<String>) -> TextDocumentContentChangeEvent {
    TextDocumentContentChangeEvent { range: Some(range), range_length: None, text: text.into() }
}

/// Decode the typed result of a response.
pub fn decode_result<R: Request>(result: &Result<Value, ResponseError>) -> Result<R::Result> {
    match result {
        Ok(v) => serde_json::from_value(v.clone())
            .with_context(|| format!("decoding result of {}", R::METHOD)),
        Err(e) => Err(anyhow!(e.clone())),
    }
}

pub struct LspClient {
    inner: Arc<Inner>,
    events: Receiver<LspEvent>,
    shut: bool,
}

impl std::fmt::Debug for LspClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspClient").field("name", &self.inner.name).finish()
    }
}

fn client_capabilities(allow_utf8: bool) -> Value {
    let encodings: Vec<&str> = if allow_utf8 { vec!["utf-8", "utf-16"] } else { vec!["utf-16"] };
    let symbol_kinds: Vec<u32> = (1..=26).collect();
    let completion_kinds: Vec<u32> = (1..=25).collect();
    json!({
        "general": {
            "positionEncodings": encodings,
            "markdown": { "parser": "marked", "version": "1.1.0" },
            "staleRequestSupport": { "cancel": true, "retryOnContentModified": [] }
        },
        "window": {
            "workDoneProgress": true,
            "showMessage": { "messageActionItem": { "additionalPropertiesSupport": true } },
            "showDocument": { "support": false }
        },
        "workspace": {
            "applyEdit": true,
            "workspaceEdit": {
                "documentChanges": true,
                "resourceOperations": ["create", "rename", "delete"],
                "failureHandling": "textOnlyTransactional",
                "normalizesLineEndings": true
            },
            "didChangeConfiguration": { "dynamicRegistration": true },
            "didChangeWatchedFiles": { "dynamicRegistration": true, "relativePatternSupport": true },
            "symbol": { "dynamicRegistration": true, "symbolKind": { "valueSet": symbol_kinds } },
            "executeCommand": { "dynamicRegistration": true },
            "configuration": true,
            "workspaceFolders": true,
            "inlayHint": { "refreshSupport": true },
            "semanticTokens": { "refreshSupport": true },
            "codeLens": { "refreshSupport": true }
        },
        "textDocument": {
            "synchronization": {
                "dynamicRegistration": true,
                "willSave": false,
                "willSaveWaitUntil": false,
                "didSave": true
            },
            "completion": {
                "dynamicRegistration": true,
                "contextSupport": true,
                "completionItem": {
                    "snippetSupport": true,
                    "commitCharactersSupport": true,
                    "documentationFormat": ["markdown", "plaintext"],
                    "deprecatedSupport": true,
                    "preselectSupport": true,
                    "insertReplaceSupport": true,
                    "tagSupport": { "valueSet": [1] },
                    "resolveSupport": {
                        "properties": ["documentation", "detail", "additionalTextEdits"]
                    },
                    "insertTextModeSupport": { "valueSet": [1, 2] },
                    "labelDetailsSupport": true
                },
                "completionItemKind": { "valueSet": completion_kinds },
                "insertTextMode": 2
            },
            "hover": { "dynamicRegistration": true, "contentFormat": ["markdown", "plaintext"] },
            "signatureHelp": {
                "dynamicRegistration": true,
                "contextSupport": true,
                "signatureInformation": {
                    "documentationFormat": ["markdown", "plaintext"],
                    "parameterInformation": { "labelOffsetSupport": true },
                    "activeParameterSupport": true
                }
            },
            "declaration": { "dynamicRegistration": true, "linkSupport": true },
            "definition": { "dynamicRegistration": true, "linkSupport": true },
            "typeDefinition": { "dynamicRegistration": true, "linkSupport": true },
            "implementation": { "dynamicRegistration": true, "linkSupport": true },
            "references": { "dynamicRegistration": true },
            "documentHighlight": { "dynamicRegistration": true },
            "documentSymbol": {
                "dynamicRegistration": true,
                "hierarchicalDocumentSymbolSupport": true,
                "symbolKind": { "valueSet": (1..=26).collect::<Vec<u32>>() },
                "tagSupport": { "valueSet": [1] }
            },
            "codeAction": {
                "dynamicRegistration": true,
                "isPreferredSupport": true,
                "disabledSupport": true,
                "dataSupport": true,
                "resolveSupport": { "properties": ["edit", "command"] },
                "codeActionLiteralSupport": {
                    "codeActionKind": { "valueSet": [
                        "", "quickfix", "refactor", "refactor.extract", "refactor.inline",
                        "refactor.rewrite", "source", "source.organizeImports", "source.fixAll"
                    ] }
                }
            },
            "codeLens": { "dynamicRegistration": true },
            "formatting": { "dynamicRegistration": true },
            "rangeFormatting": { "dynamicRegistration": true },
            "rename": {
                "dynamicRegistration": true,
                "prepareSupport": true,
                "prepareSupportDefaultBehavior": 1,
                "honorsChangeAnnotations": false
            },
            "foldingRange": { "dynamicRegistration": true, "lineFoldingOnly": true },
            "selectionRange": { "dynamicRegistration": true },
            "publishDiagnostics": {
                "relatedInformation": true,
                "tagSupport": { "valueSet": [1, 2] },
                "versionSupport": true,
                "codeDescriptionSupport": true,
                "dataSupport": true
            },
            "semanticTokens": {
                "dynamicRegistration": true,
                "requests": { "range": true, "full": { "delta": true } },
                "tokenTypes": [
                    "namespace", "type", "class", "enum", "interface", "struct", "typeParameter",
                    "parameter", "variable", "property", "enumMember", "event", "function",
                    "method", "macro", "keyword", "modifier", "comment", "string", "number",
                    "regexp", "operator", "decorator"
                ],
                "tokenModifiers": [
                    "declaration", "definition", "readonly", "static", "deprecated", "abstract",
                    "async", "modification", "documentation", "defaultLibrary"
                ],
                "formats": ["relative"],
                "overlappingTokenSupport": false,
                "multilineTokenSupport": false
            },
            "inlayHint": {
                "dynamicRegistration": true,
                "resolveSupport": { "properties": ["tooltip", "textEdits", "label.tooltip", "label.location", "label.command"] }
            }
        }
    })
}

impl LspClient {
    /// Spawn the server and begin the `initialize` handshake. Returns as soon
    /// as the process is running; the handshake completes in the background
    /// (see [`LspEvent::Initialized`]) and messages sent meanwhile are queued.
    ///
    /// Fails if the process cannot be spawned; use [`is_not_found`] to detect
    /// a missing binary.
    pub fn start(config: ServerConfig, root: PathBuf, waker: Waker) -> Result<LspClient> {
        if !root.is_dir() {
            return Err(anyhow!("workspace root is not a directory: {}", root.display()));
        }
        let mut cmd = Command::new(&config.command);
        // Unix: the server leads a process group of its own, so the whole tree can be
        // signalled at once (and Ctrl-C in the launching terminal does not reach it).
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        cmd.args(&config.args)
            .envs(&config.env)
            .current_dir(&root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Windows: no console window; the server and everything it starts in one Job Object.
        let (mut child, tree) = ferrum_platform::process::spawn_contained(&mut cmd)
            .with_context(|| format!("failed to start language server `{}`", config.command))?;
        let exit_wait = ExitWait::new(&child);
        let pid = child.id();
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            tree.kill();
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow!("language server stdio unavailable"));
        };

        let name = std::path::Path::new(&config.command)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| config.command.clone());
        let (ev_tx, ev_rx) = crossbeam_channel::unbounded();
        let (wr_tx, wr_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
        let inner = Arc::new(Inner {
            name: name.clone(),
            tx: Mutex::new(Some(wr_tx)),
            state: Mutex::new(State { phase: Phase::Starting, queue: Vec::new() }),
            state_cv: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            latest: Mutex::new(HashMap::new()),
            init_id: 0,
            events: ev_tx,
            waker,
            caps: Mutex::new(None),
            sync: Mutex::new(SyncInfo {
                kind: TextDocumentSyncKind::INCREMENTAL,
                save: true,
                include_text: false,
            }),
            encoding: Mutex::new(PositionEncoding::Utf16),
            diagnostics: Mutex::new(HashMap::new()),
            settings: Mutex::new(Value::Null),
            registrations: Mutex::new(Vec::new()),
            watcher_regs: Mutex::new(Vec::new()),
            child: Mutex::new(Some(child)),
            tree,
            exit_expected: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            reaped: AtomicBool::new(false),
            reader_done: Mutex::new(false),
            stderr_head: Mutex::new((Vec::new(), false)),
            stderr_cv: Condvar::new(),
            reader_cv: Condvar::new(),
            root: root.clone(),
            pid,
            group: cfg!(unix),
            start_time: ferrum_platform::process::process_start_time(pid),
            trace: Mutex::new(Vec::new()),
            activity: AtomicU64::new(0),
            activity_hook: Mutex::new(None),
            progress: Mutex::new(HashSet::new()),
            members: Mutex::new(Vec::new()),
        });

        // writer
        std::thread::Builder::new().name(format!("lsp-write-{name}")).spawn(move || {
            use std::io::Write;
            let mut stdin = stdin;
            while let Ok(bytes) = wr_rx.recv() {
                if stdin.write_all(&bytes).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        })?;
        // stderr
        let n2 = name.clone();
        let ein = inner.clone();
        std::thread::Builder::new().name(format!("lsp-err-{name}")).spawn(move || {
            drain_stderr(BufReader::new(stderr), |l| {
                log::debug!("lsp[{n2}] stderr: {l}");
                let mut head = lock(&ein.stderr_head);
                if head.0.len() < STDERR_HEAD_LINES && !l.trim().is_empty() {
                    head.0.push(l.chars().take(STDERR_HEAD_CHARS).collect());
                }
            });
            lock(&ein.stderr_head).1 = true;
            ein.stderr_cv.notify_all();
        })?;
        // reader
        let rin = inner.clone();
        std::thread::Builder::new().name(format!("lsp-read-{name}")).spawn(move || {
            let mut r = BufReader::with_capacity(64 * 1024, stdout);
            loop {
                match read_message(&mut r) {
                    Ok(Some(msg)) => rin.handle_incoming(msg),
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("lsp[{}] read error: {e}", rin.name);
                        // A mid-message EOF is just the process dying. Anything
                        // else (framing violation, IO error) leaves the stream
                        // unusable: report it and kill the server so the
                        // normal crash/restart path takes over.
                        if e.kind() != std::io::ErrorKind::UnexpectedEof {
                            rin.emit(LspEvent::Error(format!("language server `{}`: {e}", rin.name)));
                            rin.kill_child();
                        }
                        break;
                    }
                }
            }
            *lock(&rin.reader_done) = true;
            rin.reader_cv.notify_all();
            rin.on_exit();
        })?;
        // waiter: detects process exit even if a grandchild keeps stdout open
        let win = inner.clone();
        std::thread::Builder::new().name(format!("lsp-wait-{name}")).spawn(move || {
            wait_for_exit(exit_wait, &win);
            // let the reader drain what the server wrote before exiting
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut done = lock(&win.reader_done);
            while !*done {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                done = win.reader_cv.wait_timeout(done, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
            }
            drop(done);
            win.on_exit();
        })?;

        // initialize
        let folder_name = root.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let root_uri = crate::uri::path_to_uri(&root).ok();
        let params = json!({
            "processId": std::process::id(),
            "clientInfo": { "name": "Ferrum", "version": env!("CARGO_PKG_VERSION") },
            "locale": "en",
            "rootPath": root.to_string_lossy(),
            "rootUri": root_uri,
            "workspaceFolders": root_uri.as_ref().map(|u| vec![json!({"uri": u, "name": folder_name})]),
            "initializationOptions": config.initialization_options,
            "capabilities": client_capabilities(config.allow_utf8_positions),
            "trace": "off"
        });
        // init id is fixed at 0 (Inner::init_id); ids for user requests start at 1.
        lock(&inner.pending).insert(inner.init_id, Pending { method: "initialize".into(), reply: None });
        inner.write_now(&json!({"jsonrpc":"2.0","id":inner.init_id,"method":"initialize","params":params}));

        Ok(LspClient { inner, events: ev_rx, shut: false })
    }

    /// Drain pending events. Call from the UI thread after the waker fires.
    pub fn poll(&self) -> Vec<LspEvent> {
        self.events.try_iter().collect()
    }

    /// Blocking receive with deadline (useful for tests and tools; not for the UI thread).
    pub fn recv_event_timeout(&self, d: Duration) -> Option<LspEvent> {
        self.events.recv_timeout(d).ok()
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }
    pub fn root(&self) -> &std::path::Path {
        &self.inner.root
    }
    /// True once `initialize` completed.
    pub fn is_ready(&self) -> bool {
        lock(&self.inner.state).phase == Phase::Ready
    }
    /// False once the server process has exited.
    pub fn is_alive(&self) -> bool {
        lock(&self.inner.state).phase != Phase::Dead
    }
    /// The first non-empty lines the server wrote to its standard error (at most a few short
    /// ones). When the server exits before it answered `initialize`, they are complete by the
    /// time [`LspEvent::ServerExited`] is polled (bounded wait for the stream's end).
    pub fn stderr_head(&self) -> Vec<String> {
        lock(&self.inner.stderr_head).0.clone()
    }

    pub fn capabilities(&self) -> Option<Arc<ServerCapabilities>> {
        lock(&self.inner.caps).clone()
    }
    /// Position encoding in effect (UTF-16 until negotiated otherwise).
    pub fn position_encoding(&self) -> PositionEncoding {
        *lock(&self.inner.encoding)
    }
    /// Text sync kind the server asked for (valid once ready).
    pub fn sync_kind(&self) -> TextDocumentSyncKind {
        lock(&self.inner.sync).kind
    }
    /// True if the server registered dynamically for `method`.
    pub fn has_registration(&self, method: &str) -> bool {
        lock(&self.inner.registrations).iter().any(|(_, m)| m == method)
    }

    // ---- requests ---------------------------------------------------------

    /// Send a typed request. Never blocks; the answer arrives as
    /// [`LspEvent::Response`].
    pub fn request<R: Request>(&self, params: R::Params) -> RequestId {
        let v = serde_json::to_value(params).unwrap_or(Value::Null);
        self.request_raw(R::METHOD, v)
    }

    /// Like [`request`](Self::request), but cancels any older in-flight
    /// request with the same method and `key` (typically the document URI).
    pub fn request_superseding<R: Request>(&self, key: &str, params: R::Params) -> RequestId {
        let v = serde_json::to_value(params).unwrap_or(Value::Null);
        self.request_raw_superseding(R::METHOD, key, v)
    }

    pub fn request_raw(&self, method: &str, params: Value) -> RequestId {
        self.inner.send_request(method, params, None)
    }

    pub fn request_raw_superseding(&self, method: &str, key: &str, params: Value) -> RequestId {
        self.inner.send_request(method, params, Some(key))
    }

    /// Cancel a request: sends `$/cancelRequest`, forgets the pending entry
    /// and emits [`LspEvent::Cancelled`]. Returns false if it was not pending.
    pub fn cancel(&self, id: RequestId) -> bool {
        self.inner.cancel(id.0)
    }

    pub fn is_pending(&self, id: RequestId) -> bool {
        lock(&self.inner.pending).contains_key(&id.0)
    }

    pub fn notify<N: Notification>(&self, params: N::Params) {
        let v = serde_json::to_value(params).unwrap_or(Value::Null);
        self.notify_raw(N::METHOD, v);
    }

    pub fn notify_raw(&self, method: &str, params: Value) {
        self.inner.send_queued(Queued::Raw(encode_message(
            &json!({"jsonrpc":"2.0","method":method,"params":params}),
        )));
    }

    // ---- document sync ----------------------------------------------------

    pub fn did_open(&self, uri: &Uri, language_id: &str, version: i32, text: &str) {
        self.notify_raw(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": language_id, "version": version, "text": text}}),
        );
    }

    /// Send a `didChange`. `changes` are incremental edits in sequence (each
    /// relative to the document after the previous one, positions in the
    /// active [`PositionEncoding`]). If the server negotiated full sync,
    /// `full_text` is called to obtain the whole document instead; if it
    /// wants no sync, nothing is sent.
    pub fn did_change(
        &self,
        uri: &Uri,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
        full_text: impl FnOnce() -> String,
    ) {
        let mut st = lock(&self.inner.state);
        match st.phase {
            Phase::Dead => {}
            Phase::Starting => {
                // sync kind is unknown yet: capture both representations.
                let full = full_text();
                st.queue.push(Queued::Change { uri: uri.clone(), version, changes, full });
            }
            Phase::Ready => {
                let kind = lock(&self.inner.sync).kind;
                drop(st);
                if kind == TextDocumentSyncKind::NONE {
                    return;
                }
                let bytes = change_message(uri, version, kind, changes, full_text);
                self.inner.send_queued(Queued::Raw(bytes));
            }
        }
    }

    /// `didSave`; `text` is attached only if the server asked for it.
    pub fn did_save(&self, uri: &Uri, text: Option<&str>) {
        let s = *lock(&self.inner.sync);
        if !s.save {
            return;
        }
        let mut p = json!({"textDocument": {"uri": uri}});
        if let (true, Some(t)) = (s.include_text, text) {
            p["text"] = json!(t);
        }
        self.notify_raw("textDocument/didSave", p);
        // forget supersede keys? no: they remain valid.
    }

    pub fn did_close(&self, uri: &Uri) {
        {
            let mut latest = lock(&self.inner.latest);
            let key = uri.as_str();
            latest.retain(|(_, k), _| k != key);
        }
        self.notify_raw("textDocument/didClose", json!({"textDocument": {"uri": uri}}));
    }

    // ---- settings / diagnostics -------------------------------------------

    /// Replace the settings returned for `workspace/configuration` and push a
    /// `workspace/didChangeConfiguration`.
    pub fn set_settings(&self, settings: Value) {
        *lock(&self.inner.settings) = settings.clone();
        self.notify_raw("workspace/didChangeConfiguration", json!({"settings": settings}));
    }

    /// Settings are used to answer `workspace/configuration` before ready too.
    pub fn set_settings_silent(&self, settings: Value) {
        *lock(&self.inner.settings) = settings;
    }

    pub fn diagnostics(&self, uri: &Uri) -> Vec<Diagnostic> {
        lock(&self.inner.diagnostics)
            .get(&normalize_uri_str(uri.as_str()))
            .map(|(_, d)| d.clone())
            .unwrap_or_default()
    }

    pub fn all_diagnostics(&self) -> Vec<(Uri, Vec<Diagnostic>)> {
        lock(&self.inner.diagnostics).values().cloned().collect()
    }

    // ---- replies to server requests ---------------------------------------

    pub fn respond(&self, id: &ServerRequestId, result: Value) {
        self.inner.write_now(&json!({"jsonrpc":"2.0","id":id,"result":result}));
    }

    pub fn respond_error(&self, id: &ServerRequestId, code: i64, message: &str) {
        self.inner.write_now(&json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}));
    }

    // ---- lifecycle --------------------------------------------------------

    /// Graceful shutdown (`shutdown` → `exit` → kill after `timeout` per step).
    /// Blocks; do not call on the UI thread. (Dropping the client does the
    /// same on a detached thread.)
    pub fn shutdown_blocking(mut self, timeout: Duration) {
        self.shut = true;
        self.inner.shutdown_sequence(timeout);
    }

    /// Kill the process immediately (no handshake).
    pub fn kill(&self) {
        self.inner.exit_expected.store(true, Ordering::SeqCst);
        self.inner.kill_child();
    }

    /// The steps the exit handler took, in order (`"group-kill"` is always before
    /// `"reaped"` on Unix: the group is signalled while the zombie still pins its id).
    /// For tests.
    #[doc(hidden)]
    pub fn exit_trace(&self) -> Vec<&'static str> {
        lock(&self.inner.trace).clone()
    }

    /// The server's process id.
    pub fn process_id(&self) -> u32 {
        self.inner.pid
    }

    /// Measure the server and all its descendants (a few `/proc` reads on Linux, the Job
    /// Object on Windows; `None` on other platforms or once the process is gone). Also
    /// remembers the tree so [`LspClient::kill`] and the exit path can remove leftovers.
    /// Cheap enough to call from a sampler thread; not meant for the UI thread's hot path.
    pub fn sample_usage(&self) -> Option<crate::ResourceUsage> {
        self.inner.sample_usage(None)
    }

    /// [`LspClient::sample_usage`] that also reads PSS (`/proc/<pid>/smaps_rollup`, Linux)
    /// of the server group when its RSS is at least `pss_if_server_rss_at_least` bytes
    /// (`Some(0)` always). Much more expensive than the RSS reading.
    pub fn sample_usage_pss(&self, pss_if_server_rss_at_least: Option<u64>) -> Option<crate::ResourceUsage> {
        self.inner.sample_usage(pss_if_server_rss_at_least)
    }

    /// Messages sent plus received so far.
    /// Called on every message sent or received (resource supervision wakes up a parked
    /// server on activity).
    pub fn set_activity_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.inner.activity_hook) = Some(hook);
    }

    pub fn message_count(&self) -> u64 {
        self.inner.activity.load(Ordering::Relaxed)
    }

    /// Requests sent and not yet answered.
    pub fn outstanding_requests(&self) -> usize {
        lock(&self.inner.pending).keys().filter(|&&id| id != self.inner.init_id).count()
    }

    /// Work-done progress currently reported by the server.
    pub fn active_progress(&self) -> usize {
        lock(&self.inner.progress).len()
    }

    /// Everything the supervisor wants to know in one probe (see [`crate::supervisor`]).
    pub(crate) fn probe(&self) -> crate::supervisor::ProbeFn {
        let weak = Arc::downgrade(&self.inner);
        Arc::new(move |req: crate::supervisor::ProbeRequest| {
            let inner = weak.upgrade()?;
            let usage = inner.sample_usage(req.pss_if_server_rss_at_least)?;
            let activity = crate::resource::Activity {
                messages: inner.activity.load(Ordering::Relaxed),
                outstanding_requests: lock(&inner.pending).keys().filter(|&&id| id != inner.init_id).count(),
                active_progress: lock(&inner.progress).len(),
            };
            Some((usage, activity))
        })
    }

    /// Windows: cap the server's Job Object memory (see [`crate::resource`]). Returns
    /// whether the OS accepted it; always false elsewhere.
    pub fn set_os_memory_limit(&self, bytes: u64) -> bool {
        self.inner.tree.set_memory_limit(bytes)
    }

    /// Windows: did the OS stop the server for exceeding the job memory limit?
    pub fn os_memory_limit_hit(&self) -> bool {
        self.inner.tree.memory_limit_hit()
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        if self.shut {
            return;
        }
        let inner = self.inner.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("lsp-shutdown-{}", inner.name))
            .spawn(move || inner.shutdown_sequence(Duration::from_secs(2)));
        if spawned.is_err() {
            self.kill();
        }
    }
}

/// What the waiter thread blocks on: the pid (Unix `waitid`) or a duplicated process
/// handle (Windows `WaitForSingleObject`): never a polling loop where the OS can wait.
struct ExitWait {
    #[cfg(unix)]
    pid: u32,
    #[cfg(windows)]
    handle: Option<std::os::windows::io::OwnedHandle>,
}

impl ExitWait {
    fn new(child: &Child) -> ExitWait {
        #[cfg(unix)]
        {
            ExitWait { pid: child.id() }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsHandle;
            ExitWait { handle: child.as_handle().try_clone_to_owned().ok() }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = child;
            ExitWait {}
        }
    }
}

/// Has our child exited (is it a zombie)? Never reaps. Unix: `waitid(WNOHANG | WNOWAIT)`.
/// Elsewhere (and when the child is already gone) `false`.
#[cfg(unix)]
fn child_has_exited(pid: u32) -> bool {
    // SAFETY: `siginfo_t` is plain data for which all-zero is valid; waitid only writes it.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
    // SAFETY: reading si_pid of the initialised siginfo; it is 0 when nothing has exited.
    r == 0 && unsafe { info.si_pid() } != 0
}

#[cfg(not(unix))]
fn child_has_exited(_pid: u32) -> bool {
    false
}

/// Block until our child has exited, without reaping it (Unix: the zombie stays until
/// `on_exit` calls `try_wait`, so the pid cannot be recycled meanwhile; Windows: the
/// duplicated handle keeps the process object alive).
#[cfg(unix)]
fn wait_for_exit(w: ExitWait, _inner: &Inner) {
    let pid = w.pid;
    loop {
        // SAFETY: `siginfo_t` is plain data for which all-zero is valid, and
        // waitid only writes into it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let r = unsafe {
            libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT)
        };
        if r == 0 {
            return;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return; // ECHILD: already reaped elsewhere
        }
    }
}

#[cfg(windows)]
fn wait_for_exit(w: ExitWait, inner: &Inner) {
    match &w.handle {
        Some(h) => ferrum_platform::process::wait_handle(h),
        None => poll_for_exit(inner),
    }
}

#[cfg(not(any(unix, windows)))]
fn wait_for_exit(_w: ExitWait, inner: &Inner) {
    poll_for_exit(inner)
}

/// Portable fallback: poll `try_wait`.
#[cfg(not(unix))]
fn poll_for_exit(inner: &Inner) {
    loop {
        match lock(&inner.child).as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => {}
            _ => return,
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Longest stderr line kept; the rest of an over-long line is discarded.
const MAX_STDERR_LINE: usize = 8 * 1024;

/// How much of the start of a server's standard error is kept ([`LspClient::stderr_head`]).
const STDERR_HEAD_LINES: usize = 8;
const STDERR_HEAD_CHARS: usize = 300;
/// How long an exit before `initialize` was answered waits for the end of standard error.
const STDERR_HEAD_WAIT: Duration = Duration::from_millis(300);

/// Read `r` to EOF line by line, passing lossily-decoded, length-capped lines
/// to `f`. Never stops on invalid UTF-8 (closing the pipe would kill the
/// server with SIGPIPE) and never buffers more than `MAX_STDERR_LINE` bytes of
/// one line. Stops only on EOF or an IO error.
fn drain_stderr<R: BufRead>(mut r: R, mut f: impl FnMut(&str)) {
    let mut line: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let (used, done) = match r.fill_buf() {
            Ok([]) => break,
            Ok(buf) => {
                let (chunk, done, used) = match buf.iter().position(|&b| b == b'\n') {
                    Some(i) => (&buf[..i], true, i + 1),
                    None => (buf, false, buf.len()),
                };
                let room = MAX_STDERR_LINE.saturating_sub(line.len());
                if chunk.len() > room {
                    truncated = true;
                }
                line.extend_from_slice(&chunk[..chunk.len().min(room)]);
                (used, done)
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        r.consume(used);
        if done {
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches('\r');
            if truncated {
                f(&format!("{text}... [truncated]"));
            } else {
                f(text);
            }
            line.clear();
            truncated = false;
        }
    }
    if !line.is_empty() {
        f(&String::from_utf8_lossy(&line));
    }
}

/// True if `err` came from a missing executable.
pub fn is_not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|c| {
        c.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

fn change_message(
    uri: &Uri,
    version: i32,
    kind: TextDocumentSyncKind,
    changes: Vec<TextDocumentContentChangeEvent>,
    full: impl FnOnce() -> String,
) -> Vec<u8> {
    let content_changes = if kind == TextDocumentSyncKind::FULL {
        json!([{ "text": full() }])
    } else {
        serde_json::to_value(&changes).unwrap_or(Value::Array(vec![]))
    };
    encode_message(&json!({
        "jsonrpc": "2.0",
        "method": "textDocument/didChange",
        "params": {
            "textDocument": {"uri": uri, "version": version},
            "contentChanges": content_changes
        }
    }))
}

impl Inner {
    fn emit(&self, ev: LspEvent) {
        let _ = self.events.send(ev);
        (self.waker)();
    }

    /// Write immediately, bypassing the pre-initialize queue.
    fn write_now(&self, msg: &Value) -> bool {
        self.write_bytes(encode_message(msg))
    }

    fn note_activity(&self) {
        self.activity.fetch_add(1, Ordering::Relaxed);
        let hook = lock(&self.activity_hook).clone();
        if let Some(h) = hook {
            h();
        }
    }

    fn write_bytes(&self, bytes: Vec<u8>) -> bool {
        self.note_activity();
        match lock(&self.tx).as_ref() {
            Some(tx) => tx.send(bytes).is_ok(),
            None => false,
        }
    }

    /// Send respecting phase: queue while starting, drop when dead.
    fn send_queued(&self, q: Queued) -> bool {
        let mut st = lock(&self.state);
        match st.phase {
            Phase::Dead => false,
            Phase::Starting => {
                st.queue.push(q);
                true
            }
            Phase::Ready => {
                // hold the state lock so ordering with the initial flush is kept
                match q {
                    Queued::Raw(b) => self.write_bytes(b),
                    Queued::Change { uri, version, changes, full } => {
                        let kind = lock(&self.sync).kind;
                        if kind == TextDocumentSyncKind::NONE {
                            return true;
                        }
                        self.write_bytes(change_message(&uri, version, kind, changes, || full))
                    }
                }
            }
        }
    }

    fn send_request(&self, method: &str, params: Value, supersede_key: Option<&str>) -> RequestId {
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        if let Some(key) = supersede_key {
            let old = lock(&self.latest).insert((method.to_string(), key.to_string()), id);
            if let Some(old) = old {
                self.cancel(old);
            }
        }
        lock(&self.pending).insert(id, Pending { method: method.to_string(), reply: None });
        let bytes = encode_message(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        if !self.send_queued(Queued::Raw(bytes)) {
            self.fail_request(id, "language server is not running");
        }
        RequestId(id)
    }

    fn fail_request(&self, id: i64, msg: &str) {
        let p = lock(&self.pending).remove(&id);
        if let Some(p) = p {
            let err = ResponseError { code: error_codes::SERVER_NOT_RUNNING, message: msg.into(), data: None };
            match p.reply {
                Some(tx) => {
                    let _ = tx.send(Err(err));
                }
                None => self.emit(LspEvent::Response { id: RequestId(id), method: p.method, result: Err(err) }),
            }
        }
    }

    fn cancel(&self, id: i64) -> bool {
        let p = lock(&self.pending).remove(&id);
        let Some(p) = p else { return false };
        // $/cancelRequest is sent regardless of the starting queue so the
        // server sees it right after the request itself.
        self.send_queued(Queued::Raw(encode_message(
            &json!({"jsonrpc":"2.0","method":"$/cancelRequest","params":{"id":id}}),
        )));
        if let Some(tx) = p.reply {
            let _ = tx.send(Err(ResponseError {
                code: error_codes::REQUEST_CANCELLED,
                message: "cancelled".into(),
                data: None,
            }));
        } else {
            self.emit(LspEvent::Cancelled { id: RequestId(id), method: p.method });
        }
        true
    }

    fn handle_incoming(self: &Arc<Self>, msg: Value) {
        self.note_activity();
        let has_method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
        let id = msg.get("id").cloned().filter(|v| !v.is_null());
        match (has_method, id) {
            (Some(method), Some(id)) => self.handle_server_request(&method, id, msg),
            (Some(method), None) => self.handle_notification(&method, msg),
            (None, Some(id)) => self.handle_response(id, msg),
            (None, None) => log::warn!("lsp[{}] ignoring malformed message", self.name),
        }
    }

    fn handle_response(self: &Arc<Self>, id: Value, mut msg: Value) {
        let Some(num) = id.as_i64().or_else(|| id.as_str().and_then(|s| s.parse().ok())) else {
            return;
        };
        let result: Result<Value, ResponseError> = match msg.get_mut("error").map(Value::take) {
            Some(e) if !e.is_null() => Err(serde_json::from_value(e).unwrap_or(ResponseError {
                code: error_codes::INTERNAL_ERROR,
                message: "malformed error response".into(),
                data: None,
            })),
            _ => Ok(msg.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
        };
        let Some(p) = lock(&self.pending).remove(&num) else {
            return; // cancelled or unknown
        };
        if num == self.init_id {
            self.handle_initialize(result);
            return;
        }
        match p.reply {
            Some(tx) => {
                let _ = tx.send(result);
            }
            None => self.emit(LspEvent::Response { id: RequestId(num), method: p.method, result }),
        }
    }

    fn handle_initialize(self: &Arc<Self>, result: Result<Value, ResponseError>) {
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                self.emit(LspEvent::Error(format!("initialize failed: {e}")));
                self.tree.kill();
                if let Some(c) = lock(&self.child).as_mut() {
                    let _ = c.kill();
                }
                return;
            }
        };
        let caps: ServerCapabilities = match value.get("capabilities").cloned().map(serde_json::from_value) {
            Some(Ok(c)) => c,
            other => {
                if let Some(Err(e)) = other {
                    log::warn!("lsp[{}] could not parse server capabilities: {e}", self.name);
                }
                ServerCapabilities::default()
            }
        };
        let server_info = value.get("serverInfo").cloned().and_then(|v| serde_json::from_value(v).ok());
        let enc = match caps.position_encoding.as_ref().map(|e| e.as_str()) {
            Some("utf-8") => PositionEncoding::Utf8,
            Some("utf-32") => PositionEncoding::Utf32,
            _ => PositionEncoding::Utf16,
        };
        *lock(&self.encoding) = enc;
        let sync = match &caps.text_document_sync {
            Some(TextDocumentSyncCapability::Kind(k)) => {
                SyncInfo { kind: *k, save: true, include_text: false }
            }
            Some(TextDocumentSyncCapability::Options(o)) => {
                let (save, include_text) = match &o.save {
                    Some(TextDocumentSyncSaveOptions::Supported(b)) => (*b, false),
                    Some(TextDocumentSyncSaveOptions::SaveOptions(s)) => {
                        (true, s.include_text.unwrap_or(false))
                    }
                    None => (false, false),
                };
                SyncInfo { kind: o.change.unwrap_or(TextDocumentSyncKind::NONE), save, include_text }
            }
            None => SyncInfo { kind: TextDocumentSyncKind::NONE, save: false, include_text: false },
        };
        *lock(&self.sync) = sync;
        let caps = Arc::new(caps);
        *lock(&self.caps) = Some(caps.clone());

        // initialized + flush queue atomically w.r.t. other senders
        {
            let mut st = lock(&self.state);
            self.write_now(&json!({"jsonrpc":"2.0","method":"initialized","params":{}}));
            let settings = lock(&self.settings).clone();
            if !settings.is_null() {
                self.write_now(&json!({"jsonrpc":"2.0","method":"workspace/didChangeConfiguration","params":{"settings":settings}}));
            }
            st.phase = Phase::Ready;
            for q in std::mem::take(&mut st.queue) {
                match q {
                    Queued::Raw(b) => {
                        self.write_bytes(b);
                    }
                    Queued::Change { uri, version, changes, full } => {
                        if sync.kind != TextDocumentSyncKind::NONE {
                            self.write_bytes(change_message(&uri, version, sync.kind, changes, || full));
                        }
                    }
                }
            }
            self.state_cv.notify_all();
        }
        self.emit(LspEvent::Initialized { capabilities: Box::new((*caps).clone()), server_info });
    }

    fn handle_notification(&self, method: &str, mut msg: Value) {
        let params = msg.get_mut("params").map(Value::take).unwrap_or(Value::Null);
        match method {
            "textDocument/publishDiagnostics" => {
                match serde_json::from_value::<PublishDiagnosticsParams>(params) {
                    Ok(p) => {
                        let key = normalize_uri_str(p.uri.as_str());
                        {
                            let mut d = lock(&self.diagnostics);
                            if p.diagnostics.is_empty() {
                                d.remove(&key);
                            } else {
                                d.insert(key, (p.uri.clone(), p.diagnostics.clone()));
                            }
                        }
                        self.emit(LspEvent::Diagnostics {
                            uri: p.uri,
                            version: p.version,
                            diagnostics: p.diagnostics,
                        });
                    }
                    Err(e) => log::warn!("lsp[{}] bad publishDiagnostics: {e}", self.name),
                }
            }
            "window/showMessage" | "window/logMessage" => {
                let typ = serde_json::from_value(params["type"].clone()).unwrap_or(lsp_types::MessageType::INFO);
                let message = params["message"].as_str().unwrap_or_default().to_string();
                if method == "window/logMessage" {
                    log::debug!("lsp[{}] log: {message}", self.name);
                    self.emit(LspEvent::LogMessage { typ, message });
                } else {
                    self.emit(LspEvent::ShowMessage { typ, message });
                }
            }
            "$/progress" => {
                let token = match &params["token"] {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => return,
                };
                let v = &params["value"];
                let msg = || v.get("message").and_then(Value::as_str).map(str::to_owned);
                let pct = v.get("percentage").and_then(Value::as_u64).map(|p| p as u32);
                match v.get("kind").and_then(Value::as_str) {
                    Some("begin") => {
                        lock(&self.progress).insert(token.clone());
                    }
                    Some("end") => {
                        lock(&self.progress).remove(&token);
                    }
                    _ => {}
                }
                let update = match v.get("kind").and_then(Value::as_str) {
                    Some("begin") => ProgressUpdate::Begin {
                        title: v["title"].as_str().unwrap_or_default().to_string(),
                        message: msg(),
                        percentage: pct,
                        cancellable: v["cancellable"].as_bool().unwrap_or(false),
                    },
                    Some("report") => ProgressUpdate::Report {
                        message: msg(),
                        percentage: pct,
                        cancellable: v["cancellable"].as_bool(),
                    },
                    Some("end") => ProgressUpdate::End { message: msg() },
                    _ => return, // partial results etc.
                };
                self.emit(LspEvent::Progress { token, update });
            }
            other => log::trace!("lsp[{}] ignoring notification {other}", self.name),
        }
    }

    fn handle_server_request(&self, method: &str, id: Value, mut msg: Value) {
        let params = msg.get_mut("params").map(Value::take).unwrap_or(Value::Null);
        let reply = |result: Value| {
            self.write_now(&json!({"jsonrpc":"2.0","id":id,"result":result}));
        };
        match method {
            "workspace/configuration" => {
                let settings = lock(&self.settings).clone();
                let items = params["items"].as_array().cloned().unwrap_or_default();
                let out: Vec<Value> = items
                    .iter()
                    .map(|it| lookup_section(&settings, it.get("section").and_then(Value::as_str)))
                    .collect();
                reply(Value::Array(out));
            }
            "client/registerCapability" => {
                for r in params["registrations"].as_array().into_iter().flatten() {
                    let rid = r["id"].as_str().unwrap_or_default().to_string();
                    let m = r["method"].as_str().unwrap_or_default().to_string();
                    lock(&self.registrations).push((rid.clone(), m.clone()));
                    if m == "workspace/didChangeWatchedFiles" {
                        let watchers = r["registerOptions"]["watchers"].clone();
                        match serde_json::from_value(watchers) {
                            Ok(watchers) => {
                                lock(&self.watcher_regs).push(rid.clone());
                                self.emit(LspEvent::WatchedFilesRegistered { id: rid, watchers });
                            }
                            Err(e) => log::warn!("lsp[{}] bad watcher registration: {e}", self.name),
                        }
                    }
                }
                reply(Value::Null);
            }
            "client/unregisterCapability" => {
                let regs = params
                    .get("unregisterations")
                    .or_else(|| params.get("unregistrations"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for r in regs {
                    let rid = r["id"].as_str().unwrap_or_default().to_string();
                    lock(&self.registrations).retain(|(i, _)| *i != rid);
                    let was_watcher = {
                        let mut w = lock(&self.watcher_regs);
                        let had = w.contains(&rid);
                        w.retain(|i| *i != rid);
                        had
                    };
                    if was_watcher {
                        self.emit(LspEvent::WatchedFilesUnregistered { id: rid });
                    }
                }
                reply(Value::Null);
            }
            "window/workDoneProgress/create" => reply(Value::Null),
            "workspace/workspaceFolders" => {
                let uri = crate::uri::path_to_uri(&self.root).ok();
                let name = self.root.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                reply(json!([{"uri": uri, "name": name}]));
            }
            "window/showDocument" => reply(json!({"success": false})),
            "workspace/inlayHint/refresh"
            | "workspace/semanticTokens/refresh"
            | "workspace/codeLens/refresh"
            | "workspace/diagnostic/refresh" => {
                reply(Value::Null);
                self.emit(LspEvent::RefreshRequested { method: method.to_string() });
            }
            "workspace/applyEdit" => {
                match serde_json::from_value::<lsp_types::ApplyWorkspaceEditParams>(params) {
                    Ok(p) => self.emit(LspEvent::ApplyEdit { request: id, label: p.label, edit: p.edit }),
                    Err(e) => {
                        self.write_now(&json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":format!("invalid params: {e}")}}));
                    }
                }
            }
            "window/showMessageRequest" => {
                match serde_json::from_value::<lsp_types::ShowMessageRequestParams>(params) {
                    Ok(p) => self.emit(LspEvent::ShowMessageRequest { request: id, params: p }),
                    Err(_) => reply(Value::Null),
                }
            }
            _ => {
                self.write_now(&json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": error_codes::METHOD_NOT_FOUND, "message": format!("method not found: {method}")}
                }));
            }
        }
    }

    /// The process is gone (or going): stdout EOF / read error (reader thread)
    /// or process exit (waiter thread), whichever comes first; runs once.
    fn on_exit(&self) {
        if self.exited.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut st = lock(&self.state);
            st.phase = Phase::Dead;
            st.queue.clear();
            self.state_cv.notify_all();
        }
        *lock(&self.tx) = None;
        // Reap. Order matters: while the exited child is a zombie its pid and group id are
        // still ours, so the group is killed THEN reaped; nothing signals a pid or group
        // after the reap (that id may already belong to someone else).
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut code = None;
        let mut group_killed = false;
        loop {
            let mut g = lock(&self.child);
            let Some(c) = g.as_mut() else { break };
            if !group_killed && child_has_exited(self.pid) {
                group_killed = true;
                self.kill_group_while_pinned();
            }
            // Unix: never reap before the group kill. `try_wait` can win the race against
            // the exit becoming visible (stdout EOF arrives while the server is still
            // exiting, so the check above can say "running" and `try_wait` then reap the
            // fresh zombie): the group would be left alive and its id free for reuse.
            // So until the zombie was seen (and the group killed) only wait, up to the
            // grace period, which falls through to the kill-then-reap path below.
            let may_reap = group_killed || !cfg!(unix);
            let waited = if may_reap { c.try_wait() } else { Ok(None) };
            match waited {
                Ok(Some(status)) => {
                    lock(&self.trace).push("reaped");
                    code = status.code();
                    *g = None;
                    break;
                }
                Ok(None) if Instant::now() < deadline => {
                    drop(g);
                    std::thread::sleep(Duration::from_millis(5));
                }
                _ => {
                    // still running after the grace period: kill, unreaped, then reap
                    self.tree.kill();
                    self.refresh_members();
                    ferrum_platform::process::kill_tree(self.pid, self.group);
                    ferrum_platform::process::kill_members(&lock(&self.members));
                    let _ = c.kill();
                    code = c.wait().ok().and_then(|s| s.code());
                    lock(&self.trace).push("reaped");
                    *g = None;
                    break;
                }
            }
        }
        self.kill_leftovers();
        {
            let _st = lock(&self.state);
            self.reaped.store(true, Ordering::SeqCst);
            self.state_cv.notify_all();
        }
        let drained: Vec<(i64, Pending)> = lock(&self.pending).drain().collect();
        for (id, p) in drained {
            let err = ResponseError {
                code: error_codes::SERVER_NOT_RUNNING,
                message: "language server exited".into(),
                data: None,
            };
            match p.reply {
                Some(tx) => {
                    let _ = tx.send(Err(err));
                }
                None if id == self.init_id => {}
                None => self.emit(LspEvent::Response { id: RequestId(id), method: p.method, result: Err(err) }),
            }
        }
        let expected = self.exit_expected.load(Ordering::SeqCst);
        // A program that could not run said why on its standard error and is gone: let that
        // be read before the exit is reported (never longer than the bound; a process that
        // inherited the stream may keep it open).
        if !expected && lock(&self.caps).is_none() {
            let deadline = Instant::now() + STDERR_HEAD_WAIT;
            let mut head = lock(&self.stderr_head);
            while !head.1 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                head = self.stderr_cv.wait_timeout(head, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        self.emit(LspEvent::ServerExited { code, expected });
    }

    fn wait_not_starting(&self, deadline: Instant) -> Phase {
        let mut st = lock(&self.state);
        while st.phase == Phase::Starting {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = self.state_cv.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        st.phase
    }

    fn wait_dead(&self, deadline: Instant) -> bool {
        let mut st = lock(&self.state);
        while st.phase != Phase::Dead || !self.reaped.load(Ordering::SeqCst) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            st = self.state_cv.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }

    fn kill_child(&self) {
        self.tree.kill(); // Windows: the whole Job Object
        let mut g = lock(&self.child);
        if let Some(c) = g.as_mut() {
            // Unix: `g` still holds the child, so it is not reaped and its pid is still ours.
            self.refresh_members();
            ferrum_platform::process::kill_tree(self.pid, self.group);
            ferrum_platform::process::kill_members(&lock(&self.members));
            let _ = c.kill();
        }
    }

    fn refresh_members(&self) {
        // union: once the server has exited, a fresh walk would find only the zombie
        if let Some(s) = ferrum_platform::process::sample_tree(self.pid) {
            let mut m = lock(&self.members);
            for p in s.members {
                if !m.contains(&p) {
                    m.push(p);
                }
            }
        }
    }

    fn sample_usage(&self, pss_min: Option<u64>) -> Option<crate::ResourceUsage> {
        if self.exited.load(Ordering::SeqCst) {
            return None; // the pid may be reused once the child is reaped
        }
        let opts = ferrum_platform::process::SampleOptions {
            expect_start: self.start_time,
            pss_if_server_rss_at_least: pss_min,
            ..Default::default()
        };
        // `None` for a pid whose start time is not ours: it was reaped and recycled
        // between the `exited` check and the read, which means "exited", not a reading.
        let s = self
            .tree
            .sample_with(self.pid, &opts)
            .or_else(|| ferrum_platform::process::sample_tree_with(self.pid, &opts))?;
        if !s.members.is_empty() {
            *lock(&self.members) = s.members.clone();
        }
        let u = s.usage;
        Some(crate::ResourceUsage {
            rss_bytes: u.rss_bytes,
            children_rss_bytes: u.children_rss_bytes,
            cpu_time_ms: u.cpu_time_ms,
            threads: u.threads,
            processes: u.processes,
            sampled_at: Duration::ZERO,
            server_bytes: u.server_bytes(),
            tools_bytes: u.tools_rss_bytes,
            pss_bytes: u.server_pss_bytes,
            metric: u.metric(),
        })
    }

    /// Descendants that outlive the server, from the last measurement (matched by pid AND
    /// start time, so a recycled pid is never touched). Safe after the reap. The process
    /// GROUP is deliberately not signalled here: after the reap its id is free for reuse
    /// (see [`Inner::kill_group_while_pinned`]).
    fn kill_leftovers(&self) {
        ferrum_platform::process::kill_members(&lock(&self.members));
    }

    /// Kill what is left of the server's process group while the exited child is still an
    /// unreaped zombie: a zombie keeps its pid, and with it the group id, reserved, so the
    /// signal cannot reach a recycled group. The caller holds the `child` lock and has not
    /// reaped. Also kills members seen by earlier measurements (identity-checked).
    fn kill_group_while_pinned(&self) {
        lock(&self.trace).push("group-kill");
        #[cfg(unix)]
        if self.group {
            // SAFETY: `self.pid` is our own unreaped child (see above), so no other process
            // can own that pid or group id.
            unsafe {
                libc::kill(-(self.pid as libc::pid_t), libc::SIGKILL);
            }
        }
        self.refresh_members();
        ferrum_platform::process::kill_members(&lock(&self.members));
    }

    fn shutdown_sequence(&self, timeout: Duration) {
        self.exit_expected.store(true, Ordering::SeqCst);
        self.refresh_members(); // so descendants that outlive the server can still be found
        let phase = self.wait_not_starting(Instant::now() + timeout);
        if phase == Phase::Ready {
            let (tx, rx) = crossbeam_channel::bounded(1);
            let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
            lock(&self.pending).insert(id, Pending { method: "shutdown".into(), reply: Some(tx) });
            if self.write_now(&json!({"jsonrpc":"2.0","id":id,"method":"shutdown","params":null})) {
                let _ = rx.recv_timeout(timeout);
            }
            lock(&self.pending).remove(&id);
            self.write_now(&json!({"jsonrpc":"2.0","method":"exit","params":null}));
            // closing stdin lets well-behaved servers exit even if they ignore `exit`
            *lock(&self.tx) = None;
        }
        if !self.wait_dead(Instant::now() + timeout) {
            self.kill_child();
            self.wait_dead(Instant::now() + Duration::from_secs(2));
        }
    }
}

fn lookup_section(settings: &Value, section: Option<&str>) -> Value {
    let Some(section) = section.filter(|s| !s.is_empty()) else {
        return settings.clone();
    };
    let mut cur = settings;
    for part in section.split('.') {
        match cur.get(part) {
            Some(v) => cur = v,
            None => {
                // flat keys like {"a.b": 1}
                return settings.get(section).cloned().unwrap_or(Value::Null);
            }
        }
    }
    cur.clone()
}

/// Convert a file path to the URI used for documents (convenience re-export).
pub fn path_uri(path: &std::path::Path) -> Result<Uri> {
    crate::uri::path_to_uri(path)
}

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>() {}
    is_send::<LspClient>();
    let _ = uri_to_path;
}

fn doc_pos(uri: &Uri, pos: Position) -> Value {
    json!({"textDocument": {"uri": uri}, "position": pos})
}

/// The request surface of a language client: the raw sends plus every convenience request
/// built on them. Implemented by [`LspClient`] (a local server) and by the app's remote
/// client (the same JSON forwarded to a server-side `LspManager`), so callers build requests
/// identically for both. Bring it into scope (`use ferrum_lsp::Requests`) to call the
/// convenience methods.
pub trait Requests {
    fn request_raw(&self, method: &str, params: Value) -> RequestId;
    fn request_raw_superseding(&self, method: &str, key: &str, params: Value) -> RequestId;
    fn notify_raw(&self, method: &str, params: Value);
    fn respond(&self, id: &ServerRequestId, result: Value);
    fn respond_error(&self, id: &ServerRequestId, code: i64, message: &str);
    fn cancel(&self, id: RequestId) -> bool;

    /// Send a typed request.
    fn request<R: Request>(&self, params: R::Params) -> RequestId
    where
        Self: Sized,
    {
        let v = serde_json::to_value(params).unwrap_or(Value::Null);
        self.request_raw(R::METHOD, v)
    }

    fn notify<N: Notification>(&self, params: N::Params)
    where
        Self: Sized,
    {
        let v = serde_json::to_value(params).unwrap_or(Value::Null);
        self.notify_raw(N::METHOD, v);
    }

    // ---- convenience requests --------------------------------------------
    // Decode with `decode_result::<lsp_types::request::X>(&result)`.


    /// `textDocument/completion`. Supersedes an older completion for `uri`.
    /// Decode as `lsp_types::request::Completion`.
    fn completion(&self, uri: &Uri, pos: Position) -> RequestId {
        self.completion_with_context(uri, pos, None, None)
    }

    fn completion_with_context(
        &self,
        uri: &Uri,
        pos: Position,
        trigger_kind: Option<u32>,
        trigger_character: Option<&str>,
    ) -> RequestId {
        let mut p = doc_pos(uri, pos);
        if let Some(k) = trigger_kind {
            p["context"] = json!({"triggerKind": k, "triggerCharacter": trigger_character});
        }
        self.request_raw_superseding("textDocument/completion", uri.as_str(), p)
    }

    /// `completionItem/resolve`. Decode as `ResolveCompletionItem`.
    fn completion_resolve(&self, item: &lsp_types::CompletionItem) -> RequestId {
        self.request_raw("completionItem/resolve", serde_json::to_value(item).unwrap_or_default())
    }

    /// Decode as `HoverRequest`.
    fn hover(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/hover", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `SignatureHelpRequest`.
    fn signature_help(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/signatureHelp", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `GotoDefinition` (`GotoDefinitionResponse`).
    fn definition(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/definition", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `GotoTypeDefinition`.
    fn type_definition(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/typeDefinition", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `GotoImplementation`.
    fn implementation(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/implementation", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `GotoDeclaration`.
    fn declaration(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/declaration", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `References` (`Option<Vec<Location>>`).
    fn references(&self, uri: &Uri, pos: Position, include_declaration: bool) -> RequestId {
        let mut p = doc_pos(uri, pos);
        p["context"] = json!({"includeDeclaration": include_declaration});
        self.request_raw("textDocument/references", p)
    }

    /// Decode as `DocumentSymbolRequest`.
    fn document_symbol(&self, uri: &Uri) -> RequestId {
        self.request_raw_superseding(
            "textDocument/documentSymbol",
            uri.as_str(),
            json!({"textDocument": {"uri": uri}}),
        )
    }

    /// Decode as `WorkspaceSymbolRequest`. Supersedes an older query.
    fn workspace_symbol(&self, query: &str) -> RequestId {
        self.request_raw_superseding("workspace/symbol", "", json!({"query": query}))
    }

    /// Decode as `CodeActionRequest`.
    fn code_action(
        &self,
        uri: &Uri,
        range: Range,
        diagnostics: &[Diagnostic],
        only: Option<&[&str]>,
    ) -> RequestId {
        let mut ctx = json!({"diagnostics": diagnostics});
        if let Some(o) = only {
            ctx["only"] = json!(o);
        }
        self.request_raw_superseding(
            "textDocument/codeAction",
            uri.as_str(),
            json!({"textDocument": {"uri": uri}, "range": range, "context": ctx}),
        )
    }

    /// Decode as `CodeActionResolveRequest`.
    fn code_action_resolve(&self, action: &lsp_types::CodeAction) -> RequestId {
        self.request_raw("codeAction/resolve", serde_json::to_value(action).unwrap_or_default())
    }

    /// Decode as `PrepareRenameRequest`.
    fn prepare_rename(&self, uri: &Uri, pos: Position) -> RequestId {
        self.request_raw_superseding("textDocument/prepareRename", uri.as_str(), doc_pos(uri, pos))
    }

    /// Decode as `Rename` (`Option<WorkspaceEdit>`).
    fn rename(&self, uri: &Uri, pos: Position, new_name: &str) -> RequestId {
        let mut p = doc_pos(uri, pos);
        p["newName"] = json!(new_name);
        self.request_raw("textDocument/rename", p)
    }

    /// Decode as `Formatting` (`Option<Vec<TextEdit>>`).
    fn formatting(&self, uri: &Uri, options: &FormattingOptions) -> RequestId {
        self.request_raw(
            "textDocument/formatting",
            json!({"textDocument": {"uri": uri}, "options": options}),
        )
    }

    /// Decode as `RangeFormatting`.
    fn range_formatting(&self, uri: &Uri, range: Range, options: &FormattingOptions) -> RequestId {
        self.request_raw(
            "textDocument/rangeFormatting",
            json!({"textDocument": {"uri": uri}, "range": range, "options": options}),
        )
    }

    /// Decode as `InlayHintRequest`.
    fn inlay_hint(&self, uri: &Uri, range: Range) -> RequestId {
        self.request_raw_superseding(
            "textDocument/inlayHint",
            uri.as_str(),
            json!({"textDocument": {"uri": uri}, "range": range}),
        )
    }

    /// Decode as `FoldingRangeRequest` (`Option<Vec<FoldingRange>>`). Supersedes an older one.
    fn folding_range(&self, uri: &Uri) -> RequestId {
        self.request_raw_superseding(
            "textDocument/foldingRange",
            uri.as_str(),
            json!({"textDocument": {"uri": uri}}),
        )
    }

    /// Decode as `SemanticTokensFullRequest`.
    fn semantic_tokens_full(&self, uri: &Uri) -> RequestId {
        self.request_raw_superseding(
            "textDocument/semanticTokens/full",
            uri.as_str(),
            json!({"textDocument": {"uri": uri}}),
        )
    }

    /// Decode as `ExecuteCommand` (`Option<Value>`).
    fn execute_command(&self, command: &str, arguments: Vec<Value>) -> RequestId {
        self.request_raw("workspace/executeCommand", json!({"command": command, "arguments": arguments}))
    }

    /// `workspace/didChangeWatchedFiles`. `kind`: 1 created, 2 changed, 3 deleted.
    fn did_change_watched_files(&self, changes: &[(Uri, u32)]) {
        let ch: Vec<Value> = changes.iter().map(|(u, t)| json!({"uri": u, "type": t})).collect();
        self.notify_raw("workspace/didChangeWatchedFiles", json!({"changes": ch}));
    }

    fn respond_apply_edit(&self, id: &ServerRequestId, applied: bool, failure_reason: Option<&str>) {
        let mut r = json!({"applied": applied});
        if let Some(f) = failure_reason {
            r["failureReason"] = json!(f);
        }
        self.respond(id, r);
    }

    fn respond_show_message(&self, id: &ServerRequestId, choice: Option<&MessageActionItem>) {
        self.respond(id, serde_json::to_value(choice).unwrap_or(Value::Null));
    }

}

impl Requests for LspClient {
    fn request_raw(&self, method: &str, params: Value) -> RequestId {
        LspClient::request_raw(self, method, params)
    }
    fn request_raw_superseding(&self, method: &str, key: &str, params: Value) -> RequestId {
        LspClient::request_raw_superseding(self, method, key, params)
    }
    fn notify_raw(&self, method: &str, params: Value) {
        LspClient::notify_raw(self, method, params)
    }
    fn respond(&self, id: &ServerRequestId, result: Value) {
        LspClient::respond(self, id, result)
    }
    fn respond_error(&self, id: &ServerRequestId, code: i64, message: &str) {
        LspClient::respond_error(self, id, code, message)
    }
    fn cancel(&self, id: RequestId) -> bool {
        LspClient::cancel(self, id)
    }
}
