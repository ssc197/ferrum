//! Shared LSP state (one per workbench, `Rc<RefCell<..>>`, UI thread only).
//!
//! Borrow discipline: never hold a borrow across a call back into the workbench that
//! can edit documents (`after_edit`, `edit_active`, `open_file`), because the extension's
//! `on_change` borrows the state again.

use crate::docs::DocId;
use ferrum_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, DiagnosticTag, NumberOrString, ServerCapabilities, Uri};
use super::backend::{Client, Mgr, ServerKey};
use crate::host::HostPath;
use ferrum_lsp::RequestId;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const TIMER_COMPLETION: u64 = 1101;
pub const TIMER_HOVER: u64 = 1102;
pub const TIMER_SIGNATURE: u64 = 1103;
pub const TIMER_LIGHTBULB: u64 = 1104;
pub const TIMER_FORMAT_SAVE: u64 = 1105;
pub const TIMER_ACCEPT: u64 = 1106;
/// A workspace edit job's next deadline (load / resource-operation wait).
pub const TIMER_EDIT_JOB: u64 = 1107;

/// A document that is open on a server.
#[derive(Debug)]
pub struct TrackedDoc {
    pub uri: Uri,
    pub norm: String,
    pub path: HostPath,
    pub language_id: String,
    pub version: i32,
    pub server: ServerKey,
    /// Diagnostics with byte ranges, mapped through edits since they arrived.
    pub diags: Vec<DocDiag>,
    /// `Buffer::version()` the server's copy reflects (didOpen text or last didChange).
    /// `Changed` events at or below it are already contained in the server's text.
    pub synced: u64,
}

#[derive(Clone, Debug)]
pub struct DocDiag {
    pub range: Range<usize>,
    pub severity: u8,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
    pub unnecessary: bool,
    pub deprecated: bool,
    pub lsp: Diagnostic,
}

impl DocDiag {
    pub fn from_lsp(d: &Diagnostic, buf: &ferrum_text::Buffer) -> DocDiag {
        let a = buf.lsp_to_offset(d.range.start.line, d.range.start.character);
        let b = buf.lsp_to_offset(d.range.end.line, d.range.end.character);
        let tags = d.tags.clone().unwrap_or_default();
        DocDiag {
            range: a.min(b)..a.max(b),
            severity: severity_of(d),
            message: d.message.clone(),
            source: d.source.clone(),
            code: code_str(d),
            unnecessary: tags.contains(&DiagnosticTag::UNNECESSARY),
            deprecated: tags.contains(&DiagnosticTag::DEPRECATED),
            lsp: d.clone(),
        }
    }
}

pub fn severity_of(d: &Diagnostic) -> u8 {
    match d.severity {
        Some(DiagnosticSeverity::ERROR) => 1,
        Some(DiagnosticSeverity::WARNING) => 2,
        Some(DiagnosticSeverity::INFORMATION) => 3,
        Some(DiagnosticSeverity::HINT) => 4,
        _ => 1,
    }
}

pub fn code_str(d: &Diagnostic) -> Option<String> {
    d.code.as_ref().map(|c| match c {
        NumberOrString::Number(n) => n.to_string(),
        NumberOrString::String(s) => s.clone(),
    })
}

/// (errors, warnings, infos)
pub type Counts = (usize, usize, usize);

/// Raw diagnostics of one file as published (also for files that are not open).
#[derive(Clone, Debug)]
pub struct FileDiags {
    pub uri: Uri,
    pub path: Option<HostPath>,
    pub items: Vec<Diagnostic>,
    /// The server that published them (a restart of that server clears them).
    pub server: Option<ServerKey>,
}

#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub title: String,
    pub message: Option<String>,
    pub percentage: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrvStatus {
    Starting,
    Ready,
    Restarting,
    /// Stopped for exceeding the memory limit; restarting after the backoff.
    RestartingMemory,
    /// Left stopped after repeated memory-limit kills (needs the Restart command).
    StoppedMemory,
    /// Shut down because no document was open for the idle time; starts again on the next open.
    StoppedIdle,
    NotInstalled,
    Failed,
    Stopped,
    /// The program check refused to run the configured command (relative PATH entry,
    /// a program inside an untrusted folder...).
    Refused,
}

#[derive(Debug)]
pub struct SrvState {
    pub name: String,
    pub command: String,
    pub status: SrvStatus,
    pub caps: Option<Arc<ServerCapabilities>>,
    pub progress: BTreeMap<String, Progress>,
    /// Soft memory warning in effect: the total RSS (bytes) when it fired.
    pub warned: Option<u64>,
    /// Sustained CPU use without work was reported (percent of a core).
    pub cpu_hint: Option<u32>,
    /// The last usage sample READ by the UI (at an event, on tooltip hover or in a menu;
    /// never polled).
    pub usage: Option<ferrum_lsp::ResourceUsage>,
}

impl Default for SrvState {
    fn default() -> Self {
        Self::new()
    }
}

impl SrvState {
    pub fn new() -> SrvState {
        SrvState {
            name: String::new(),
            command: String::new(),
            status: SrvStatus::Starting,
            caps: None,
            progress: Default::default(),
            warned: None,
            cpu_hint: None,
            usage: None,
        }
    }
}

/// What to do with a response.
#[derive(Debug, Clone)]
pub enum Pending {
    Completion { doc: DocId, version: i32, word_start: usize, caret: usize, epoch: u64 },
    CompletionResolve { epoch: u64, index: usize },
    Hover { doc: DocId, version: i32, offset: usize, epoch: u64 },
    Signature { doc: DocId, version: i32, epoch: u64 },
    Goto { kind: GotoKind },
    References,
    DocSymbols { doc: DocId },
    WorkspaceSymbols { query: String },
    PrepareRename { doc: DocId, version: i32, offset: usize },
    /// `buf`: the buffer version the request was computed against (stale replies are dropped).
    /// `snapshot`: every open document's buffer version when the request was made.
    Rename { name: String, doc: DocId, buf: u64, snapshot: super::edits::Snapshot },
    Format { doc: DocId, version: i32, buf: u64, save_after: bool },
    CodeActions { doc: DocId, version: i32, buf: u64, menu: bool, only_apply_first: bool, row: u32, snapshot: super::edits::Snapshot },
    CodeActionResolve { index: usize },
    ExecuteCommand,
    /// `buf`: the buffer version asked for.
    FoldingRange { doc: DocId, buf: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GotoKind {
    Definition,
    TypeDefinition,
    Implementation,
    Declaration,
}

impl GotoKind {
    pub fn noun(self) -> &'static str {
        match self {
            GotoKind::Definition => "definition",
            GotoKind::TypeDefinition => "type definition",
            GotoKind::Implementation => "implementation",
            GotoKind::Declaration => "declaration",
        }
    }
}

/// A navigation history entry.
#[derive(Clone, Debug, PartialEq)]
pub struct NavEntry {
    pub path: HostPath,
    pub line: u32,
    pub col: u32,
    /// The editor group it was in (Back returns to that group while it exists).
    pub group: usize,
}

/// Where the caret was at the end of the last event (`nav::observe`).
#[derive(Clone, Debug, PartialEq)]
pub struct NavSeen {
    pub view: u64,
    pub version: u64,
    pub entry: NavEntry,
}

#[derive(Default, Debug)]
pub struct NavHistory {
    pub back: Vec<NavEntry>,
    pub forward: Vec<NavEntry>,
    pub suppress: bool,
    pub seen: Option<NavSeen>,
    /// A jump was just recorded explicitly: the next observation only re-reads the caret.
    pub resync: bool,
}

/// A save waiting for `formatOnSave` edits (bounded wait).
#[derive(Debug, Clone)]
pub struct PendingSave {
    pub doc: DocId,
    pub request: Option<RequestId>,
    pub deadline: Instant,
}


/// A completion accepted while its `completionItem/resolve` was in flight. The resolved
/// `additionalTextEdits` are positions in the text *before* the accept: they are mapped
/// through the accept's edits, and applied only if nothing else changed since.
#[derive(Debug, Clone)]
pub struct LateResolve {
    pub epoch: u64,
    pub doc: DocId,
    /// Buffer version right after the accept.
    pub after: u64,
    /// Text before the accept (O(1) rope clone).
    pub before: ferrum_text::Rope,
    /// The accept's edits (sequential).
    pub accept: Vec<ferrum_text::TextEdit>,
}

/// Per-keystroke overhead measurements (on_change + after_event work).
#[derive(Debug, Default, Clone)]
pub struct Perf {
    pub samples: Vec<f64>,
    pub current: Duration,
}

/// What the last `on_change` of the active document looked like.
#[derive(Debug, Default, Clone)]
pub struct ChangeInfo {
    pub doc: Option<DocId>,
    /// Text of the last edit if it was a single short insertion (typing).
    pub typed: Option<String>,
    /// Any deletion or multi-edit change.
    pub other: bool,
}

#[derive(Default)]
pub struct LspState {
    pub enabled: bool,
    pub installed: bool,
    pub manager: Option<Mgr>,
    pub root: Option<HostPath>,
    pub docs: HashMap<DocId, TrackedDoc>,
    pub files: BTreeMap<String, FileDiags>,
    pub servers: HashMap<ServerKey, SrvState>,
    pub notified_missing: HashSet<String>,
    pub pending: HashMap<RequestId, Pending>,
    /// What `workspace/configuration` answers (per server root, see `config::ConfigTable`).
    pub settings_json: super::config::ConfigTable,
    pub change: ChangeInfo,
    pub last_caret: Option<(DocId, usize, u64)>,
    pub epoch: u64,
    pub completion: Option<super::completion::Session>,
    pub hover: Option<super::hover::HoverState>,
    pub hover_rest: Option<super::hover::RestState>,
    pub signature: Option<super::signature::SigState>,
    pub snippet: Option<super::snippet::SnippetSession>,
    pub rename: Option<super::edits::RenameState>,
    pub nav: NavHistory,
    pub lightbulb: Option<(DocId, u32, i32)>,
    pub lightbulb_due: Option<Instant>,
    pub lightbulb_req: Option<RequestId>,
    pub lightbulb_key: Option<(DocId, u32, i32)>,
    /// A completion accepted while its resolve was in flight (late `additionalTextEdits`).
    pub late_resolve: Option<LateResolve>,
    pub code_actions: Vec<serde_json::Value>,
    /// (doc, LSP version, buffer version) the listed code actions were computed for.
    pub code_action_ctx: Option<(DocId, i32, u64)>,
    /// Open documents' versions when the listed code actions were requested.
    pub code_action_snapshot: Option<super::edits::Snapshot>,
    pub pending_saves: Vec<PendingSave>,
    /// Workspace edits in progress (waiting for files to load or resource operations).
    pub edit_jobs: Vec<super::edits::EditJob>,
    pub next_job: u64,
    pub watchers: HashMap<(ServerKey, String), Vec<String>>,
    pub fs_watcher: Option<ferrum_workspace::Watcher>,
    pub watched_dirs: HashSet<PathBuf>,
    pub link: Option<(DocId, Range<usize>)>,
    /// Ctrl+click (`nav::ctrl_click`): what to try when the server finds no definition, the
    /// answer of a resolver / search running on a worker, the last URL opened (dump-state),
    /// whether the status bar shows "No definition found", Restricted Mode told once.
    pub click_fallback: Option<super::nav::Fallback>,
    pub click_rx: Option<crossbeam_channel::Receiver<super::nav::Found>>,
    pub opened_url: Option<String>,
    /// Remote round trips of Ctrl+click workers (dump-state `clickRequests`).
    pub click_requests: usize,
    /// The caret when "No definition found" was shown: the next caret move clears it.
    pub status_msg: Option<Option<(DocId, usize, u64)>>,
    pub told_restricted: bool,
    pub perf: Perf,
    pub log: Vec<String>,
    pub reconcile_needed: bool,
    pub problems_version: u64,
    /// `(problems_version, (errors, warnings, infos))`: counts are recomputed only when the
    /// diagnostics changed, not on every wake / frame.
    pub counts_cache: std::cell::Cell<Option<(u64, Counts)>>,
    pub doc_symbols_restore: Option<(DocId, ferrum_text::SelectionSet, f32)>,
    /// The last `documentSymbol` answer per document, for the breadcrumbs.
    pub outlines: HashMap<DocId, Vec<crate::workbench::breadcrumbs::OutlineSymbol>>,
    pub ws_symbols_query: Option<String>,
    pub skipped: HashMap<DocId, (String, HostPath)>,
    /// Documents without a server because their location is not trusted (see
    /// `trust::decide`): the folder the user would have to trust.
    pub restricted: HashMap<DocId, HostPath>,
    /// Documents refused because their server root CONTAINS a folder recorded untrusted
    /// (trust rule 6): that folder.
    pub restricted_inside: HashMap<DocId, PathBuf>,
    pub colors: super::diagnostics::Colors,
    /// The limits applied to the manager (see `limits::compute`).
    pub limits: Option<super::limits::LimitSet>,
    /// How many times the UI read `LspManager::usage*` (tooltip / menu / event only).
    pub usage_reads: u64,
    /// The active document the status item was last refreshed for (`Some(None)`: none).
    pub status_doc: Option<Option<DocId>>,
    pub marker_pending: Option<(HostPath, (u32, u32), Instant)>,
}

impl LspState {
    pub fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    pub fn caps_for_doc(&self, doc: DocId) -> Option<Arc<ServerCapabilities>> {
        let d = self.docs.get(&doc)?;
        self.servers.get(&d.server)?.caps.clone()
    }

    pub fn client_for_doc(&self, doc: DocId) -> Option<Client<'_>> {
        let d = self.docs.get(&doc)?;
        self.manager.as_ref()?.client(&d.server)
    }

    pub fn doc_by_norm(&self, norm: &str) -> Option<DocId> {
        self.docs.iter().find(|(_, d)| d.norm == norm).map(|(id, _)| *id)
    }

    /// Error / warning totals over every file.
    pub fn counts(&self) -> (usize, usize, usize) {
        if let Some((v, c)) = self.counts_cache.get()
            && v == self.problems_version
        {
            return c;
        }
        let c = self.counts_uncached();
        self.counts_cache.set(Some((self.problems_version, c)));
        c
    }

    fn counts_uncached(&self) -> (usize, usize, usize) {
        let (mut e, mut w, mut i) = (0, 0, 0);
        for f in self.files.values() {
            for d in &f.items {
                match severity_of(d) {
                    1 => e += 1,
                    2 => w += 1,
                    3 => i += 1,
                    _ => {}
                }
            }
        }
        (e, w, i)
    }

    pub fn log_line(&mut self, s: String) {
        log::info!(target: "lsp", "{s}");
        self.log.push(s);
        if self.log.len() > 2000 {
            self.log.remove(0);
        }
    }
}
