//! The operation log: every mutation of a [`Buffer`](crate::Buffer) recorded as
//! position-based operations in an append-only, per-document event graph.
//!
//! # Model
//!
//! An [`Op`] is a *run* of `len` unit operations. A unit operation inserts or deletes
//! exactly one Unicode scalar value (a `char`): **positions and lengths are counted in
//! chars**, which are stable across replicas (UTF-8 byte offsets and UTF-16 units are
//! derived from the rope in O(log n)). Unit `k` of a run has the id
//! `OpId { replica, seq: id.seq + k }`; unit `k > 0` implicitly has unit `k - 1` as its
//! parent, and unit 0 has `parents` (the frontier the run was applied on; empty = the
//! base text the buffer was created with).
//!
//! * `Insert { pos, text }`: unit `k` inserts `text`'s `k`-th char at `pos + k`.
//! * `Delete { pos, text, backward: false }` (Delete key): every unit deletes the char at
//!   `pos`; unit `k` removed `text`'s `k`-th char.
//! * `Delete { pos, text, backward: true }` (Backspace): unit `k` deletes the char at
//!   `pos + len - 1 - k`.
//!
//! In both delete forms `pos..pos + len` is the removed range in the document before the
//! run and `text` is the removed text in document order (required for inversion).
//!
//! Each op is expressed in the coordinates of the version named by its parents, which
//! is what an event-graph merge (eg-walker) needs. The log itself stays linear and
//! single-replica; while a document is shared, [`merge`] keeps the event graph of every
//! replica's ops and transforms received ones,
//! [`Buffer::apply_remote`](crate::Buffer::apply_remote)).
//!
//! # Attribution
//!
//! Inserted chars are attributed to the unit op that inserted them, except for ops that
//! *restore* text: an insert whose origin is `Undo`/`Revert`/`Rollback` of a delete gives
//! its chars the attribution they had when that delete removed them, and an insert whose
//! origin is `Redo` of an insert gives them the attribution that insert gave them. So
//! undo / redo never launders authorship. Initial text is attributed to `Base`.

pub(crate) mod attr;
mod encode;
pub(crate) mod journal;
pub(crate) mod log;
pub(crate) mod merge;
mod replay;
pub(crate) mod revert;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

pub use attr::{AttrSource, Attribution, LineAttribution};
pub use encode::{DecodeError, FORMAT_VERSION, MAX_PARENTS, MAX_TEXT_BYTES, decode, encode, encode_ref};
pub use journal::{
    BaseSource, CheckpointRecord, CloseReason, DiskIdentity, FRAME_OVERHEAD, JOURNAL_FORMAT, JOURNAL_MAGIC, JOURNAL_MIN_READER, JournalError,
    JournalHeader, JournalItem, JournalReader, JournalScan, JournalWriter, LOADER_VERSION, LinkKind, Loss, LossKind, MAX_FRAME_PAYLOAD,
    MAX_RECORD_BYTES, OpEncoder, PathRecord, RawPath, RecoverOptions, Recovery, RecoveryBase, RecoveryStatus, SavedRecord, ScanReport,
    Salvage, SnapshotRecord, Successor, read_journal, recover, recover_with, salvage, text_hash,
};
pub use log::{CommittedOps, LogError, OpLogStats};
pub use merge::{CollabStats, GRAPH_MAX_RUNS, GRAPH_MAX_TEXT, MergeError};
pub use replay::{OpGraph, ReplayError, replay, replay_from, version_at};
pub use revert::{RevertConflict, RevertError};

/// Identifies one writer of ops.
///
/// Identity scheme (what persistence relies on): every `Buffer` (one *editing session*
/// of one document) gets a fresh random replica id ([`ReplicaId::random`]). Its ops are
/// `OpId { replica, seq }` with `seq` increasing for the session and never reused
/// (dropped pending ops leave gaps). Reopening a file, restarting, or a second window on
/// the same file starts a new session and so a new replica: ids never collide, and no
/// seq high-water mark has to be persisted. [`ReplicaId::local`] is the process
/// session's id; it is only used to allocate [`GroupId`]s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReplicaId(pub u64);

static LOCAL_REPLICA: OnceLock<ReplicaId> = OnceLock::new();

impl ReplicaId {
    /// The id of this process session: random, chosen on first use, never persisted (so a
    /// restart can never reuse the group ids of an earlier process).
    pub fn local() -> ReplicaId {
        *LOCAL_REPLICA.get_or_init(ReplicaId::random)
    }

    /// A fresh random replica id (never 0, which keeps "no replica" representable).
    pub fn random() -> ReplicaId {
        ReplicaId(random_u64().max(1))
    }
}

/// 64 random bits: `RandomState`'s OS-seeded keys (distinct per call) over the clock, the
/// process id and a process-wide counter.
pub(crate) fn random_u64() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    h.write_u32(std::process::id());
    h.write_u64(CALLS.fetch_add(1, Ordering::Relaxed));
    h.finish()
}

/// Stable identity of a document, independent of its path (a moved file keeps it). For
/// the journal header; [`Buffer::set_document_id`](crate::Buffer::set_document_id) adopts
/// a persisted one before the first edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DocumentId(pub u128);

impl DocumentId {
    pub fn random() -> DocumentId {
        DocumentId(((random_u64() as u128) << 64) | random_u64() as u128)
    }
}

/// Where an op id stands in a buffer's log ([`Buffer::op_status`](crate::Buffer::op_status)).
///
/// Public queries ([`Buffer::frontier`](crate::Buffer::frontier), the attribution queries)
/// may name *pending* ops. Pending ids are never reused: once dropped they become
/// `Discarded` for good. Only committed ids reach a journal
/// ([`Buffer::take_committed`](crate::Buffer::take_committed),
/// [`Buffer::committed_frontier`](crate::Buffer::committed_frontier)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpStatus {
    Committed,
    /// Recorded but not committed yet (growing run, open atomic hold).
    Pending,
    /// An id of this session that names no op (dropped by a restore) and never will.
    Discarded,
    /// Not an id of this log.
    Unknown,
}

/// One unit operation: `seq` increases per replica per document and is never reused;
/// ops dropped before commit (an atomic restore) leave gaps, which are legal everywhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpId {
    pub replica: ReplicaId,
    pub seq: u64,
}

/// `len` consecutive unit ops of one replica starting at `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpRange {
    pub start: OpId,
    pub len: u64,
}

impl OpRange {
    pub fn contains(&self, id: OpId) -> bool {
        id.replica == self.start.replica && id.seq >= self.start.seq && id.seq - self.start.seq < self.len
    }
}

/// One logical action (a human undo transaction, an LSP rename across files, an agent
/// run). Allocated by the caller, so it can span documents: `(process session replica,
/// counter)`, unique across documents, sessions and restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId {
    pub replica: ReplicaId,
    pub counter: u64,
}

static NEXT_GROUP: AtomicU64 = AtomicU64::new(1);

/// Counter the next [`GroupId::fresh`] will get: every local group allocated so far is
/// below it (the op log's compaction watermark).
pub(crate) fn next_group_counter() -> u64 {
    NEXT_GROUP.load(Ordering::Relaxed)
}

impl GroupId {
    /// A new group: `(ReplicaId::local(), next counter)`.
    pub fn fresh() -> GroupId {
        GroupId { replica: ReplicaId::local(), counter: NEXT_GROUP.fetch_add(1, Ordering::Relaxed) }
    }
}

/// Identifies an AI agent (session) acting as an editing peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentId(pub u64);

/// A tool that edits on the user's behalf.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ToolKind {
    LspRename = 0,
    LspCodeAction = 1,
    LspCompletion = 2,
    LspFormat = 3,
    /// Server-initiated `workspace/applyEdit` and other language-server edits.
    LspOther = 4,
    /// Search: Replace / Replace All.
    Search = 5,
    /// Source control: revert hunk / discard.
    Scm = 6,
    /// Save pipeline transforms (trim trailing whitespace, final newline).
    SaveHook = 7,
    /// Contents re-read from disk.
    Reload = 8,
    /// Refresh of a virtual (non-file) document.
    Virtual = 9,
}

impl ToolKind {
    pub const ALL: [ToolKind; 10] = [
        ToolKind::LspRename,
        ToolKind::LspCodeAction,
        ToolKind::LspCompletion,
        ToolKind::LspFormat,
        ToolKind::LspOther,
        ToolKind::Search,
        ToolKind::Scm,
        ToolKind::SaveHook,
        ToolKind::Reload,
        ToolKind::Virtual,
    ];

    pub fn from_u8(v: u8) -> Option<ToolKind> {
        Self::ALL.get(v as usize).copied()
    }

    pub fn name(self) -> &'static str {
        match self {
            ToolKind::LspRename => "lsp.rename",
            ToolKind::LspCodeAction => "lsp.codeAction",
            ToolKind::LspCompletion => "lsp.completion",
            ToolKind::LspFormat => "lsp.format",
            ToolKind::LspOther => "lsp.other",
            ToolKind::Search => "search",
            ToolKind::Scm => "scm",
            ToolKind::SaveHook => "saveHook",
            ToolKind::Reload => "reload",
            ToolKind::Virtual => "virtual",
        }
    }
}

/// Who made an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Author {
    Human,
    Agent(AgentId),
    Tool(ToolKind),
    /// Reserved for collaboration: ops received from another replica.
    Remote(ReplicaId),
}

impl std::fmt::Display for Author {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Author::Human => write!(f, "human"),
            Author::Agent(a) => write!(f, "agent:{}", a.0),
            Author::Tool(t) => write!(f, "tool:{}", t.name()),
            Author::Remote(r) => write!(f, "remote:{:x}", r.0),
        }
    }
}

/// Who mutations are attributed to ([`Buffer::with_context`](crate::Buffer::with_context)).
/// `group: None` = a fresh group per undo transaction (human typing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditContext {
    pub author: Author,
    pub group: Option<GroupId>,
}

impl Default for EditContext {
    fn default() -> Self {
        EditContext { author: Author::Human, group: None }
    }
}

impl EditContext {
    pub fn new(author: Author, group: GroupId) -> Self {
        EditContext { author, group: Some(group) }
    }
}

/// Why an op exists. Inverse ops name the op range they invert / re-apply (same unit
/// count as the op itself); the log is append-only, so undo, redo, selective revert and a
/// rollback of committed ops all appear as new ops with these links.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpOrigin {
    /// A direct edit.
    Edit,
    /// Undo of the transaction containing `0`.
    Undo(OpRange),
    /// Redo (re-application) of `0`.
    Redo(OpRange),
    /// Selective revert ([`Buffer::revert_group`](crate::Buffer::revert_group)).
    Revert(OpRange),
    /// Compensation of a committed op by [`Buffer::restore`](crate::Buffer::restore).
    Rollback(OpRange),
}

impl OpOrigin {
    pub fn target(&self) -> Option<OpRange> {
        match *self {
            OpOrigin::Edit => None,
            OpOrigin::Undo(r) | OpOrigin::Redo(r) | OpOrigin::Revert(r) | OpOrigin::Rollback(r) => Some(r),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpKind {
    /// Insert `text` at char position `pos`.
    Insert { pos: u64, text: String },
    /// Delete the chars `pos..pos + len` (`text`, in document order).
    Delete { pos: u64, text: String, backward: bool },
}

/// The parents of an op run: the frontier (set of latest unit ops) it was applied on.
/// Usually one id; empty means the base text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Frontier(FrontierRepr);

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
enum FrontierRepr {
    #[default]
    Empty,
    One(OpId),
    Many(Box<[OpId]>),
}

impl Frontier {
    pub fn empty() -> Self {
        Frontier(FrontierRepr::Empty)
    }

    pub fn one(id: OpId) -> Self {
        Frontier(FrontierRepr::One(id))
    }

    /// From any ids (sorted, deduplicated).
    pub fn from_ids(mut ids: Vec<OpId>) -> Self {
        ids.sort_unstable();
        ids.dedup();
        match ids.len() {
            0 => Frontier::empty(),
            1 => Frontier::one(ids[0]),
            _ => Frontier(FrontierRepr::Many(ids.into_boxed_slice())),
        }
    }

    pub fn as_slice(&self) -> &[OpId] {
        match &self.0 {
            FrontierRepr::Empty => &[],
            FrontierRepr::One(id) => std::slice::from_ref(id),
            FrontierRepr::Many(v) => v,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }
}

/// One op run (see the module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Op {
    /// Id of the first unit op.
    pub id: OpId,
    /// Number of unit ops (chars inserted / deleted).
    pub len: u64,
    pub parents: Frontier,
    pub author: Author,
    pub group: GroupId,
    pub kind: OpKind,
    pub origin: OpOrigin,
    /// Wall-clock milliseconds since the Unix epoch when the run started.
    pub time_ms: u64,
}

/// An [`Op`] whose text is borrowed from the log ([`Buffer::take_committed`](crate::Buffer::take_committed)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpRef<'a> {
    pub id: OpId,
    pub len: u64,
    pub parents: Frontier,
    pub author: Author,
    pub group: GroupId,
    pub kind: OpKindRef<'a>,
    pub origin: OpOrigin,
    pub time_ms: u64,
}

/// [`OpKind`] with borrowed text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpKindRef<'a> {
    Insert { pos: u64, text: std::borrow::Cow<'a, str> },
    Delete { pos: u64, text: std::borrow::Cow<'a, str>, backward: bool },
}

impl OpRef<'_> {
    pub fn text(&self) -> &str {
        match &self.kind {
            OpKindRef::Insert { text, .. } | OpKindRef::Delete { text, .. } => text,
        }
    }

    pub fn to_op(&self) -> Op {
        let kind = match &self.kind {
            OpKindRef::Insert { pos, text } => OpKind::Insert { pos: *pos, text: text.to_string() },
            OpKindRef::Delete { pos, text, backward } => OpKind::Delete { pos: *pos, text: text.to_string(), backward: *backward },
        };
        Op { id: self.id, len: self.len, parents: self.parents.clone(), author: self.author, group: self.group, kind, origin: self.origin, time_ms: self.time_ms }
    }
}

impl Op {
    /// Borrowing view (for [`encode_ref`]).
    pub fn as_ref(&self) -> OpRef<'_> {
        let kind = match &self.kind {
            OpKind::Insert { pos, text } => OpKindRef::Insert { pos: *pos, text: text.as_str().into() },
            OpKind::Delete { pos, text, backward } => OpKindRef::Delete { pos: *pos, text: text.as_str().into(), backward: *backward },
        };
        OpRef { id: self.id, len: self.len, parents: self.parents.clone(), author: self.author, group: self.group, kind, origin: self.origin, time_ms: self.time_ms }
    }

    pub fn pos(&self) -> u64 {
        match &self.kind {
            OpKind::Insert { pos, .. } | OpKind::Delete { pos, .. } => *pos,
        }
    }

    pub fn text(&self) -> &str {
        match &self.kind {
            OpKind::Insert { text, .. } | OpKind::Delete { text, .. } => text,
        }
    }

    pub fn is_insert(&self) -> bool {
        matches!(self.kind, OpKind::Insert { .. })
    }

    /// Id of the last unit op.
    pub fn last_id(&self) -> OpId {
        OpId { replica: self.id.replica, seq: self.id.seq + self.len.saturating_sub(1) }
    }

    pub fn range(&self) -> OpRange {
        OpRange { start: self.id, len: self.len }
    }

    /// Structural validity (everything checkable without the document).
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.len == 0 {
            return Err("empty op");
        }
        if self.id.seq.checked_add(self.len).is_none() {
            return Err("seq overflow");
        }
        let text = self.text();
        if text.chars().count() as u64 != self.len {
            return Err("len differs from the text's char count");
        }
        if self.pos().checked_add(self.len).is_none() {
            return Err("pos overflow");
        }
        if self.parents.len() > MAX_PARENTS {
            return Err("too many parents");
        }
        for p in self.parents.as_slice() {
            if p.replica == self.id.replica && p.seq >= self.id.seq {
                return Err("parent is not older than the op");
            }
        }
        if let Some(t) = self.origin.target() {
            if t.len != self.len {
                return Err("origin range length differs from the op length");
            }
            if t.start.seq.checked_add(t.len).is_none() {
                return Err("origin range overflow");
            }
        }
        Ok(())
    }
}

/// Identifies a document for an [`OpSink`] within this process (a routing key; the
/// persistent identity is [`DocumentId`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DocKey(pub u64);

/// Push receiver of committed ops ([`Buffer::set_op_sink`](crate::Buffer::set_op_sink)).
///
/// Called with the committed ops not delivered yet, in log order, as ONE batch, and only
/// from [`Buffer::flush_ops`](crate::Buffer::flush_ops) and
/// [`Buffer::commit`](crate::Buffer::commit): never per keystroke or per seal. Each op is
/// delivered at most once: the delivery cursor moves before the call, so a sink that
/// panics loses that batch instead of receiving it again. A sink should only enqueue (the
/// call runs on the editing thread); IO belongs on another thread. Consumers that want
/// no copies pull borrowed batches with
/// [`Buffer::take_committed`](crate::Buffer::take_committed) instead (same cursor).
pub trait OpSink: Send {
    fn committed(&mut self, doc: DocKey, ops: &[Op]);
}
