//! Ferrum LSP client: headless Language Server Protocol client.
//!
//! No async runtime: each server gets a reader thread, a writer thread and a
//! stderr-drain thread. Everything the UI needs arrives as [`LspEvent`]s which
//! are drained with [`LspClient::poll`] after the supplied [`Waker`] fires.

pub mod client;
pub mod completion;
pub mod edits;
pub mod gotool;
pub mod manager;
pub mod markup;
pub mod program;
pub mod resource;
pub mod snippet;
pub mod supervisor;
pub mod transport;
pub mod uri;

use std::collections::HashMap;
use std::sync::Arc;

pub use lsp_types;
use lsp_types::{
    Diagnostic, FileSystemWatcher, MessageType, ServerCapabilities, ServerInfo,
    ShowMessageRequestParams, WorkspaceEdit,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use client::{LspClient, Requests};
pub use program::{ProgramError, resolve_program};
pub use resource::{Activity, CpuRunaway, MemoryMetric, ResourceLimits, ResourceUsage};
pub use manager::{
    CommandCheck, LimitAction, LspManager, ManagerEvent, ManagerOptions, OwnPrograms, ServerKey, StopReason, SupervisionEvent,
};

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// Position encoding negotiated with the server. Positions passed to and
/// received from the client use this unit for the `character` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PositionEncoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

/// How to launch a language server and which languages it serves.
#[derive(Debug, Clone, Default)]
pub struct ServerConfig {
    pub command: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub initialization_options: Option<Value>,
    /// Language ids (e.g. `"rust"`, `"typescript"`, `"javascript"`) handled by this server.
    pub language_ids: Vec<String>,
    /// Offer `utf-8` positions in addition to `utf-16`. Off by default so
    /// callers can stick to UTF-16 columns; check [`LspClient::position_encoding`].
    pub allow_utf8_positions: bool,
    /// Other command lines for the same languages (`command`, `args`), in order. With a command
    /// check ([`LspManager::set_command_check`]) the first command line whose program is found is
    /// the one started, `command` first; when none is found, `command` is the one reported as
    /// not installed. Without a check they are not used.
    pub alternatives: Vec<(String, Vec<String>)>,
}

/// Id of a client → server request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub i64);

/// Id of a server → client request (a JSON string or number), echoed back in replies.
pub type ServerRequestId = Value;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ResponseError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LSP error {}: {}", self.code, self.message)
    }
}
impl std::error::Error for ResponseError {}

pub mod error_codes {
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INTERNAL_ERROR: i64 = -32603;
    pub const SERVER_NOT_RUNNING: i64 = -32099;
    pub const REQUEST_CANCELLED: i64 = -32800;
    pub const CONTENT_MODIFIED: i64 = -32801;
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProgressUpdate {
    Begin { title: String, message: Option<String>, percentage: Option<u32>, cancellable: bool },
    Report { message: Option<String>, percentage: Option<u32>, cancellable: Option<bool> },
    End { message: Option<String> },
}

/// Events produced by a client. Drain with [`LspClient::poll`].
#[derive(Debug, Clone)]
pub enum LspEvent {
    /// `initialize` finished; the client is now sending queued messages.
    Initialized { capabilities: Box<ServerCapabilities>, server_info: Option<ServerInfo> },
    /// Reply to a request issued by this client.
    Response { id: RequestId, method: String, result: Result<Value, ResponseError> },
    /// A request was cancelled locally (explicitly or because it was superseded).
    Cancelled { id: RequestId, method: String },
    Diagnostics { uri: lsp_types::Uri, version: Option<i32>, diagnostics: Vec<Diagnostic> },
    ShowMessage { typ: MessageType, message: String },
    LogMessage { typ: MessageType, message: String },
    Progress { token: String, update: ProgressUpdate },
    /// `workspace/applyEdit`: answer with [`LspClient::respond_apply_edit`].
    ApplyEdit { request: ServerRequestId, label: Option<String>, edit: WorkspaceEdit },
    /// `window/showMessageRequest`: answer with [`LspClient::respond_show_message`].
    ShowMessageRequest { request: ServerRequestId, params: ShowMessageRequestParams },
    /// Server registered `workspace/didChangeWatchedFiles` watchers.
    WatchedFilesRegistered { id: String, watchers: Vec<FileSystemWatcher> },
    WatchedFilesUnregistered { id: String },
    /// Server asked the client to refresh (`workspace/inlayHint/refresh`, ...).
    RefreshRequested { method: String },
    /// Something went wrong that is not fatal (e.g. initialize failed).
    Error(String),
    /// The server process ended. `expected` is true after a client-initiated shutdown.
    ServerExited { code: Option<i32>, expected: bool },
}
