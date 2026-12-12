//! The editor side of the mediated client capabilities. The app implements [`Host`] in
//! phase 2 over its documents (`wb.apply_edits`), its terminals and its file system; the
//! tests implement it over plain [`ferrum_text::Buffer`]s.
//!
//! The runtime calls the Host only AFTER the policy allowed the request (and the user
//! answered a prompt where one was needed). The Host contract:
//!
//! * **Reads see what the user sees.** `read_text` returns the in-memory buffer when the
//!   document is open (dirty or not), otherwise the file on disk; [`HostRead::source`] says
//!   which, and carries the document version when there is a document.
//! * **Writes go to the buffer, never behind the editor's back.** `write_text` applies the
//!   new content through the editor's single edit path as MINIMAL edits
//!   ([`crate::diff::minimal_edits`]) attributed to `Author::Agent(agent)` in the turn's
//!   group, refusing when the document changed since `expected_version`. A file that is not
//!   open is opened as a document (a new file as an unsaved document with that path) and
//!   left dirty: nothing reaches the disk until the user saves or accepts. The agent is
//!   told (an `_meta` note on the reply, and a session system prompt where supported).
//! * **Commands** run exactly the approved argv in the approved cwd, no shell, output
//!   bounded, terminal control sequences neutralized when displayed.

use std::ops::Range;
use std::path::{Path, PathBuf};

use ferrum_text::oplog::{AgentId, Frontier, GroupId};

/// Where read content came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadSource {
    /// An open document (its in-memory text, saved or not).
    Buffer { dirty: bool },
    /// The file on disk (no document open).
    Disk,
}

/// The answer to a read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRead {
    /// The whole text (LF line endings). The runtime slices `line` / `limit`.
    pub text: String,
    pub source: ReadSource,
    /// `Buffer::version()` of the document, if one is open.
    pub version: Option<u64>,
}

/// A write request (already allowed by the policy).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostWrite {
    /// The REAL path (resolved by the policy).
    pub path: PathBuf,
    pub content: String,
    pub agent: AgentId,
    pub group: GroupId,
    /// Refuse if the document's version differs (stale).
    pub expected_version: Option<u64>,
}

/// One applied piece of an edit, in byte offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditPiece {
    /// Range in the text before this edit.
    pub before: Range<usize>,
    /// Range of the inserted text after this edit.
    pub after: Range<usize>,
    /// 0-based line range touched before / after (half-open).
    pub lines_before: Range<u32>,
    pub lines_after: Range<u32>,
}

/// What a write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostWriteOutcome {
    pub version_before: u64,
    pub version_after: u64,
    /// The pieces applied (minimal edits), in order.
    pub pieces: Vec<EditPiece>,
    pub lines_added: u32,
    pub lines_removed: u32,
    /// The document did not exist before (new file, unsaved).
    pub created: bool,
    /// The document was opened for this write (it was not open).
    pub opened: bool,
    /// The edit was minimized (always true for the Host contract; false when the Host
    /// had to replace the text as one piece).
    pub minimal: bool,
    /// Sealed, committed op-log frontier right before / after the edit (replay steps,
    /// review "before" text). O(1) each.
    pub frontier_before: Frontier,
    pub frontier_after: Frontier,
    /// Lines in the document after the write.
    pub total_lines: u32,
}

/// A command the policy (and the user) approved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedCommand {
    /// argv[0] is an absolute program path.
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub output_byte_limit: u64,
}

/// Exit status of a terminal command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TermExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

/// Output so far.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TermOutput {
    pub output: String,
    pub truncated: bool,
    pub exit: Option<TermExit>,
}

/// Host-side terminal id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HostTerminal(pub u64);

/// Why the Host failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostError {
    NotFound(String),
    /// The document changed since the version the agent's edit was computed against.
    Stale { expected: u64, actual: u64 },
    ReadOnly(String),
    /// Not text (binary, undecodable).
    NotText(String),
    Io(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostError::NotFound(p) => write!(f, "not found: {p}"),
            HostError::Stale { expected, actual } => {
                write!(f, "the file changed in the editor (version {actual}, expected {expected}); read it again")
            }
            HostError::ReadOnly(p) => write!(f, "read-only: {p}"),
            HostError::NotText(p) => write!(f, "not a text file: {p}"),
            HostError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// The editor, as the agent runtime sees it. All methods run on the UI thread and must not
/// block (reads of files that are not open use the app's bounded loader).
pub trait Host {
    fn read_text(&mut self, path: &Path) -> Result<HostRead, HostError>;
    fn write_text(&mut self, w: HostWrite) -> Result<HostWriteOutcome, HostError>;
    /// The version of the open document at `path`, if any (for staleness of writes).
    fn doc_version(&self, path: &Path) -> Option<u64>;
    /// Paths of documents with unsaved agent edits (commands see the disk, not these).
    fn unsaved_agent_documents(&self, agent: AgentId) -> Vec<PathBuf>;
    fn terminal_create(&mut self, cmd: &ApprovedCommand) -> Result<HostTerminal, HostError>;
    fn terminal_output(&mut self, t: HostTerminal) -> Result<TermOutput, HostError>;
    /// Exit status if the command has finished (never blocks).
    fn terminal_exit(&mut self, t: HostTerminal) -> Option<TermExit>;
    fn terminal_kill(&mut self, t: HostTerminal) -> Result<(), HostError>;
    fn terminal_release(&mut self, t: HostTerminal) -> Result<(), HostError>;
}
