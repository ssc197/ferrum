//! Crash-recovery journal, format v3: an append-only file of salted, sequenced frames.
//!
//! The authoritative description (precise enough to write a reader from) is in.
//! In short:
//!
//! ```text
//! frame   = magic:u8 0xF7  type:u8  flags:u8  len:u32le  seq:u32le  hcrc:u32le
//!           payload[len]  pcrc:u32le
//!   flags = bits 0-3 record version (0), bit 4 MORE (the payload continues in the next
//!           frame, which has type CONT), bits 5-7 reserved (written 0, ignored)
//!   seq   = record sequence number: the header is 0, every later frame exactly +1
//!   hcrc  = CRC-32 over magic..seq, pcrc = CRC-32 over hcrc:u32le ‖ payload; both start
//!           from the CRC state after feeding the journal's 8 salt bytes (header payload
//!           bytes 0..8), so frames of any other journal never validate here
//!   len   <= MAX_FRAME_PAYLOAD (64 MiB); larger records are split into CONT frames
//! types   = 1 header, 2 op, 3 cont, 4 checkpoint, 5 saved, 6 close, 7 snapshot;
//!           others are skipped by length (later versions may add types)
//! ```
//!
//! Every decoder reads the fields it knows and ignores trailing payload bytes, so a later
//! version can append fields to any record; an incompatible change raises the header's
//! `min_reader`. Reading treats the input as hostile: it never panics, never allocates
//! much more than it has read, never resynchronises inside a frame whose header CRC
//! validated (a payload cut off at EOF is a torn tail), stops yielding at the first
//! damage (recovery is always a prefix of the history) and then only counts the intact
//! frames after it. [`recover`] turns a journal plus the file on disk into a text that
//! existed at some point of the session, or refuses.

use std::collections::HashMap;
use std::io::{self, Read, Write};

use ropey::Rope;

use super::encode::{DecodeError, Reader, crc_update, put_varint};
use super::replay::apply_op;
use super::{AgentId, Author, DocumentId, Frontier, GroupId, Op, OpId, OpKind, OpKindRef, OpOrigin, OpRange, OpRef, ReplicaId, ToolKind};
use crate::buffer::{Encoding, LineEnding, decode_bytes_with_report};
use crate::hash::{hash_rope, hash128};

pub const JOURNAL_MAGIC: u8 = 0xF7;
/// The journal format this module writes.
pub const JOURNAL_FORMAT: u16 = 3;
/// The oldest reader version that can read what this module writes.
pub const JOURNAL_MIN_READER: u16 = 3;
/// Version of the file decoder ([`decode_bytes_with_report`]) recorded with every disk
/// identity: bump it whenever decoding the same bytes can give a different text.
pub const LOADER_VERSION: u16 = 1;
/// Largest payload of one frame; bigger records continue in CONT frames.
pub const MAX_FRAME_PAYLOAD: usize = 64 << 20;
/// Largest reassembled record (an op or snapshot of a 1 GiB file).
pub const MAX_RECORD_BYTES: usize = (1 << 30) + (1 << 20);
/// Bytes a frame adds around its payload.
pub const FRAME_OVERHEAD: usize = HEAD + 4;
const HEAD: usize = 15;
const MAX_HEADER_PAYLOAD: usize = 1 << 16;
const MAX_TABLE: usize = 4096;
const MAX_PATH_BYTES: usize = 16 << 10;

const T_HEADER: u8 = 1;
const T_OP: u8 = 2;
const T_CONT: u8 = 3;
const T_CHECKPOINT: u8 = 4;
const T_SAVED: u8 = 5;
const T_CLOSE: u8 = 6;
const T_SNAPSHOT: u8 = 7;
const T_PATH: u8 = 8;
const F_MORE: u8 = 0x10;
/// Largest raw path (bytes) in a header / PATH record.
const MAX_RAW_PATH: usize = 32 << 10;

/// [`hash128`] of a text's UTF-8 bytes: what every `text_hash` / `base_hash` of the
/// journal covers (the buffer's decoded, LF-only text, never the disk bytes).
pub fn text_hash(s: &str) -> u128 {
    hash128(s.as_bytes())
}

// ---------------------------------------------------------------- records

/// Where the text the journal's ops apply to comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaseSource {
    /// The empty text (a new untitled document).
    Empty,
    /// The file on disk as identified by the header's `disk` (decoded with the loader).
    Disk,
    /// A SNAPSHOT record right after the header (seq 1).
    Snapshot,
}

/// Identity of the bytes of a file on disk and how they were decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskIdentity {
    /// Raw length in bytes.
    pub len: u64,
    /// [`hash128`] of the raw bytes.
    pub hash: u128,
    pub encoding: Encoding,
    pub line_ending: LineEnding,
    pub bom: bool,
    pub lossy: bool,
    pub mixed_line_endings: bool,
    pub loader_version: u16,
}

impl DiskIdentity {
    /// Identity of `bytes`, decoded with this build's loader.
    pub fn of_bytes(bytes: &[u8]) -> DiskIdentity {
        let (loaded, report) = decode_bytes_with_report(bytes.to_vec());
        DiskIdentity::from_parts(bytes.len() as u64, hash128(bytes), loaded.encoding, loaded.line_ending, loaded.lossy, report.mixed_line_endings)
    }

    pub fn from_parts(len: u64, hash: u128, encoding: Encoding, line_ending: LineEnding, lossy: bool, mixed: bool) -> DiskIdentity {
        DiskIdentity {
            len,
            hash,
            encoding,
            line_ending,
            bom: !matches!(encoding, Encoding::Utf8),
            lossy,
            mixed_line_endings: mixed,
            loader_version: LOADER_VERSION,
        }
    }

    /// Do these bytes (length + hash) match?
    pub fn matches(&self, len: u64, hash: u128) -> bool {
        self.len == len && self.hash == hash
    }
}

/// The first record: whose ops these are and what they apply to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalHeader {
    /// Random per journal; seeds every CRC of the file.
    pub salt: u64,
    pub format: u16,
    pub min_reader: u16,
    pub document: DocumentId,
    /// The editing session's replica: every op of the journal has it (implicitly).
    pub replica: ReplicaId,
    /// The process replica (`ReplicaId::local()`, what `GroupId::fresh` uses): table index 1.
    pub process_replica: ReplicaId,
    /// Wall-clock ms when the journal was created; op times are stored relative to it.
    pub created_ms: u64,
    /// Rotation counter of this document's journals in the session (0 = first).
    pub segment: u32,
    /// The frontier the base text is at (ops start right after it).
    pub base_frontier: Frontier,
    /// The base text: length in chars and [`text_hash`].
    pub base_chars: u64,
    pub base_hash: u128,
    pub base_source: BaseSource,
    /// The file on disk when the journal started (None: untitled, or not on disk).
    pub disk: Option<DiskIdentity>,
    /// The file's path at session start (for the user; never used to match a file).
    pub path: String,
    /// Untitled-N number (0 = a file document).
    pub untitled: u32,
    /// Salt of the journal this one continues (0: none). With [`JournalHeader::link`] it
    /// chains segments: the predecessor's close record names this journal as successor.
    pub predecessor: u64,
    /// How this journal continues its predecessor.
    pub link: LinkKind,
    /// The path as raw OS bytes (names that are not UTF-8 survive; `path` is for display).
    pub path_raw: Option<RawPath>,
    /// Non-zero: this journal re-journals a restore from DAMAGED recovery data that the user
    /// has not decided about yet; the value is the salt of the damaged original journal it
    /// was rebuilt from (kept on disk until the user chooses Keep or Discard). Carried by
    /// every segment of the document until then.
    pub damaged_origin: u64,
    /// Non-zero: this journal belongs to a recovered COPY the user opened ("Open Recovered
    /// Copy") of the recovery data identified by this value (the original journal's salt, or
    /// an id of a header-less file), of kind [`JournalHeader::copy_kind`] (1 the chain's text,
    /// 2 a salvaged whole version, 3 salvaged fragments): after a restart the same work is
    /// recognised as already open instead of being offered again.
    pub copy_of: u64,
    pub copy_kind: u8,
}

/// How a journal continues the journal its header names as predecessor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LinkKind {
    /// No predecessor.
    #[default]
    None,
    /// Rotation: this journal's base SNAPSHOT is the predecessor's whole text; it was made
    /// durable before the predecessor was closed as superseded.
    Rotation,
    /// The document was rebound to another path (Save As, rename): as `Rotation`, in the
    /// new path's directory.
    Rebind,
    /// A recovered document: the first complete batch of this journal re-journals the
    /// predecessor's recovered work (it covers the predecessor once that batch is durable).
    Adoption,
}

impl LinkKind {
    fn tag(self) -> u8 {
        match self {
            LinkKind::None => 0,
            LinkKind::Rotation => 1,
            LinkKind::Rebind => 2,
            LinkKind::Adoption => 3,
        }
    }
    fn from_tag(t: u8) -> LinkKind {
        match t {
            1 => LinkKind::Rotation,
            2 => LinkKind::Rebind,
            3 => LinkKind::Adoption,
            _ => LinkKind::None,
        }
    }
}

/// A path as the operating system spells it: Unix bytes (kind 1) or Windows UTF-16LE code
/// units (kind 2). Stored so a name that is not valid UTF-8 / UTF-16 round-trips exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawPath {
    pub kind: u8,
    pub bytes: Vec<u8>,
}

impl RawPath {
    pub fn of(p: &std::path::Path) -> RawPath {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            RawPath { kind: 1, bytes: p.as_os_str().as_bytes().to_vec() }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            RawPath { kind: 2, bytes: p.as_os_str().encode_wide().flat_map(u16::to_le_bytes).collect() }
        }
        #[cfg(not(any(unix, windows)))]
        {
            RawPath { kind: 1, bytes: p.to_string_lossy().as_bytes().to_vec() }
        }
    }

    /// The path on this platform (a path written on the other platform kind is decoded
    /// lossily: it is then only shown, never matched).
    pub fn to_path(&self) -> std::path::PathBuf {
        let wide = || -> Vec<u16> { self.bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect() };
        match self.kind {
            #[cfg(unix)]
            1 => {
                use std::os::unix::ffi::OsStrExt;
                std::ffi::OsStr::from_bytes(&self.bytes).into()
            }
            #[cfg(windows)]
            2 => {
                use std::os::windows::ffi::OsStringExt;
                std::ffi::OsString::from_wide(&wide()).into()
            }
            #[cfg(not(windows))]
            2 => String::from_utf16_lossy(&wide()).into(),
            _ => String::from_utf8_lossy(&self.bytes).into_owned().into(),
        }
    }
}

fn put_raw_path(p: &mut Vec<u8>, r: Option<&RawPath>) {
    match r.filter(|r| r.bytes.len() <= MAX_RAW_PATH) {
        None => p.push(0),
        Some(r) => {
            p.push(r.kind.max(1));
            put_varint(p, r.bytes.len() as u64);
            p.extend_from_slice(&r.bytes);
        }
    }
}

fn get_raw_path(r: &mut Reader<'_>) -> Result<Option<RawPath>, DecodeError> {
    let kind = r.u8()?;
    if kind == 0 {
        return Ok(None);
    }
    let n = r.varint()?;
    if n as usize > MAX_RAW_PATH {
        return Err(DecodeError::TooLarge);
    }
    Ok(Some(RawPath { kind, bytes: r.bytes(n as usize)?.to_vec() }))
}

/// The journal a superseded journal continues in (its close record names it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Successor {
    /// The successor's header salt.
    pub salt: u64,
    /// `<directory key>/<file name>` below the journals root (a rebind moves directories).
    pub name: String,
}

/// The document was rebound to another path (Save As, rename): later records belong to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRecord {
    pub path: String,
    pub raw: Option<RawPath>,
}

impl JournalHeader {
    /// A header with a fresh random salt and this build's format numbers.
    pub fn new(document: DocumentId, replica: ReplicaId, base_text: &Rope, base_source: BaseSource) -> JournalHeader {
        JournalHeader {
            salt: super::random_u64(),
            format: JOURNAL_FORMAT,
            min_reader: JOURNAL_MIN_READER,
            document,
            replica,
            process_replica: ReplicaId::local(),
            created_ms: now_ms(),
            segment: 0,
            base_frontier: Frontier::empty(),
            base_chars: base_text.len_chars() as u64,
            base_hash: hash_rope(base_text),
            base_source,
            disk: None,
            path: String::new(),
            untitled: 0,
            predecessor: 0,
            link: LinkKind::None,
            path_raw: None,
            damaged_origin: 0,
            copy_of: 0,
            copy_kind: 0,
        }
    }
}

/// A consistency point at the end of every written batch: the document at `frontier`
/// has `text_chars` chars (and [`text_hash`], when the writer computed it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub frontier: Frontier,
    pub text_chars: u64,
    pub text_hash: Option<u128>,
    /// The replica table at this point (re-declared; the reader checks it).
    pub table: Vec<ReplicaId>,
}

/// The document was written to disk at `frontier`: the file's new identity. Made durable
/// before the save's rename makes the new bytes the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedRecord {
    pub frontier: Frontier,
    pub disk: DiskIdentity,
    /// The document text at `frontier` ([`text_hash`]).
    pub text_chars: u64,
    pub text_hash: u128,
    /// Where it was written (Save As changes it).
    pub path: String,
}

/// Full text at a frontier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub frontier: Frontier,
    pub text: String,
}

/// Why the writer closed the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// The document was closed / the editor quit with nothing unsaved.
    Clean,
    /// The user discarded the changes ("Don't Save").
    Discarded,
    /// A newer journal of the document replaces this one (rotation).
    Superseded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalItem {
    Op(Op),
    Checkpoint(CheckpointRecord),
    Saved(SavedRecord),
    Snapshot(SnapshotRecord),
    Close(CloseReason),
    Path(PathRecord),
}

/// Why writing an op was refused.
#[derive(Debug)]
pub enum JournalError {
    /// The op belongs to another replica than the header's session replica.
    ForeignReplica(ReplicaId),
    /// More distinct replicas than the table allows.
    TableFull,
    Io(io::Error),
}

impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JournalError::ForeignReplica(r) => write!(f, "op of replica {:x} in another replica's journal", r.0),
            JournalError::TableFull => write!(f, "replica table full"),
            JournalError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for JournalError {}

impl From<io::Error> for JournalError {
    fn from(e: io::Error) -> Self {
        JournalError::Io(e)
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

// ---------------------------------------------------------------- field codecs

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn put_u16(p: &mut Vec<u8>, v: u16) {
    p.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(p: &mut Vec<u8>, v: u64) {
    p.extend_from_slice(&v.to_le_bytes());
}
fn put_u128(p: &mut Vec<u8>, v: u128) {
    p.extend_from_slice(&v.to_le_bytes());
}
fn put_str(p: &mut Vec<u8>, s: &str) {
    let s = &s.as_bytes()[..s.len().min(MAX_PATH_BYTES)];
    put_varint(p, s.len() as u64);
    p.extend_from_slice(s);
}

fn get_u16(r: &mut Reader<'_>) -> Result<u16, DecodeError> {
    let b = r.bytes(2)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}
fn get_u64(r: &mut Reader<'_>) -> Result<u64, DecodeError> {
    let b = r.bytes(8)?;
    Ok(u64::from_le_bytes(b.try_into().map_err(|_| DecodeError::Truncated)?))
}
fn get_u128(r: &mut Reader<'_>) -> Result<u128, DecodeError> {
    let b = r.bytes(16)?;
    Ok(u128::from_le_bytes(b.try_into().map_err(|_| DecodeError::Truncated)?))
}
fn get_bool(r: &mut Reader<'_>) -> Result<bool, DecodeError> {
    match r.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        t => Err(DecodeError::BadTag("bool", t)),
    }
}
fn get_str(r: &mut Reader<'_>) -> Result<String, DecodeError> {
    let n = r.varint()?;
    if n as usize > MAX_PATH_BYTES {
        return Err(DecodeError::TooLarge);
    }
    let b = r.bytes(n as usize)?;
    Ok(String::from_utf8_lossy(b).into_owned())
}

fn enc_tag(e: Encoding) -> u8 {
    match e {
        Encoding::Utf8 => 0,
        Encoding::Utf8Bom => 1,
        Encoding::Utf16Le => 2,
        Encoding::Utf16Be => 3,
    }
}

fn put_disk(p: &mut Vec<u8>, d: &DiskIdentity) {
    put_varint(p, d.len);
    put_u128(p, d.hash);
    p.push(enc_tag(d.encoding));
    p.push(match d.line_ending {
        LineEnding::Lf => 0,
        LineEnding::Crlf => 1,
    });
    p.push(d.bom as u8);
    p.push(d.lossy as u8);
    p.push(d.mixed_line_endings as u8);
    put_u16(p, d.loader_version);
}

fn get_disk(r: &mut Reader<'_>) -> Result<DiskIdentity, DecodeError> {
    let len = r.varint()?;
    let hash = get_u128(r)?;
    let encoding = match r.u8()? {
        0 => Encoding::Utf8,
        1 => Encoding::Utf8Bom,
        2 => Encoding::Utf16Le,
        3 => Encoding::Utf16Be,
        t => return Err(DecodeError::BadTag("encoding", t)),
    };
    let line_ending = match r.u8()? {
        0 => LineEnding::Lf,
        1 => LineEnding::Crlf,
        t => return Err(DecodeError::BadTag("line ending", t)),
    };
    let bom = get_bool(r)?;
    let lossy = get_bool(r)?;
    let mixed_line_endings = get_bool(r)?;
    let loader_version = get_u16(r)?;
    Ok(DiskIdentity { len, hash, encoding, line_ending, bom, lossy, mixed_line_endings, loader_version })
}

/// Replica table: index 0 = the session replica, 1 = the process replica (when distinct),
/// later entries declared by the op records that first name them.
#[derive(Clone, Debug, Default)]
struct Table {
    ids: Vec<ReplicaId>,
    index: HashMap<ReplicaId, u64>,
}

impl Table {
    fn for_header(h: &JournalHeader) -> Table {
        let mut t = Table::default();
        t.add(h.replica);
        if h.process_replica != h.replica {
            t.add(h.process_replica);
        }
        t
    }
    fn add(&mut self, r: ReplicaId) -> u64 {
        if let Some(&i) = self.index.get(&r) {
            return i;
        }
        let i = self.ids.len() as u64;
        self.ids.push(r);
        self.index.insert(r, i);
        i
    }
    fn get(&self, i: u64) -> Result<ReplicaId, DecodeError> {
        self.ids.get(i as usize).copied().ok_or(DecodeError::Invalid("unknown replica index"))
    }
}

fn put_frontier(p: &mut Vec<u8>, f: &Frontier, t: &Table) {
    put_varint(p, f.len() as u64);
    for id in f.as_slice() {
        // Callers only pass frontiers whose replicas are in the table (own ops).
        put_varint(p, t.index.get(&id.replica).copied().unwrap_or(0));
        put_varint(p, id.seq);
    }
}

fn get_frontier(r: &mut Reader<'_>, t: &Table) -> Result<Frontier, DecodeError> {
    let n = r.varint()?;
    if n > super::MAX_PARENTS as u64 || n as usize * 2 > r.remaining() {
        return Err(DecodeError::TooLarge);
    }
    let mut ids = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let replica = t.get(r.varint()?)?;
        ids.push(OpId { replica, seq: r.varint()? });
    }
    Ok(Frontier::from_ids(ids))
}

fn encode_header(h: &JournalHeader) -> Vec<u8> {
    let t = Table::for_header(h);
    let mut p = Vec::with_capacity(128 + h.path.len());
    put_u64(&mut p, h.salt);
    put_u16(&mut p, h.format);
    put_u16(&mut p, h.min_reader);
    put_u128(&mut p, h.document.0);
    put_u64(&mut p, h.replica.0);
    put_u64(&mut p, h.process_replica.0);
    put_u64(&mut p, h.created_ms);
    p.extend_from_slice(&h.segment.to_le_bytes());
    put_frontier(&mut p, &h.base_frontier, &t);
    put_varint(&mut p, h.base_chars);
    put_u128(&mut p, h.base_hash);
    p.push(match h.base_source {
        BaseSource::Empty => 0,
        BaseSource::Disk => 1,
        BaseSource::Snapshot => 2,
    });
    match &h.disk {
        None => p.push(0),
        Some(d) => {
            p.push(1);
            put_disk(&mut p, d);
        }
    }
    put_str(&mut p, &h.path);
    put_varint(&mut p, h.untitled as u64);
    // Appended fields (a reader of the first v3 layout ignores them as trailing bytes).
    put_u64(&mut p, h.predecessor);
    p.push(h.link.tag());
    put_raw_path(&mut p, h.path_raw.as_ref());
    // Appended later still (absent: 0).
    put_u64(&mut p, h.damaged_origin);
    // Appended later still (absent: 0).
    put_u64(&mut p, h.copy_of);
    p.push(h.copy_kind);
    p
}

fn decode_header(p: &[u8]) -> Result<JournalHeader, DecodeError> {
    let mut r = Reader { buf: p, at: 0 };
    let salt = get_u64(&mut r)?;
    let format = get_u16(&mut r)?;
    let min_reader = get_u16(&mut r)?;
    let document = DocumentId(get_u128(&mut r)?);
    let replica = ReplicaId(get_u64(&mut r)?);
    let process_replica = ReplicaId(get_u64(&mut r)?);
    let created_ms = get_u64(&mut r)?;
    let s = r.bytes(4)?;
    let segment = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let mut h = JournalHeader {
        salt,
        format,
        min_reader,
        document,
        replica,
        process_replica,
        created_ms,
        segment,
        base_frontier: Frontier::empty(),
        base_chars: 0,
        base_hash: 0,
        base_source: BaseSource::Empty,
        disk: None,
        path: String::new(),
        untitled: 0,
        predecessor: 0,
        link: LinkKind::None,
        path_raw: None,
        damaged_origin: 0,
        copy_of: 0,
        copy_kind: 0,
    };
    if min_reader > JOURNAL_FORMAT {
        return Ok(h); // the caller refuses it; nothing else can be trusted to parse
    }
    let t = Table::for_header(&h);
    h.base_frontier = get_frontier(&mut r, &t)?;
    h.base_chars = r.varint()?;
    h.base_hash = get_u128(&mut r)?;
    h.base_source = match r.u8()? {
        0 => BaseSource::Empty,
        1 => BaseSource::Disk,
        2 => BaseSource::Snapshot,
        t => return Err(DecodeError::BadTag("base source", t)),
    };
    h.disk = if get_bool(&mut r)? { Some(get_disk(&mut r)?) } else { None };
    h.path = get_str(&mut r)?;
    h.untitled = r.varint()?.min(u32::MAX as u64) as u32;
    if r.remaining() > 0 {
        h.predecessor = get_u64(&mut r)?;
        h.link = LinkKind::from_tag(r.u8()?);
        h.path_raw = get_raw_path(&mut r)?;
        if r.remaining() >= 8 {
            h.damaged_origin = get_u64(&mut r)?;
        }
        if r.remaining() >= 9 {
            h.copy_of = get_u64(&mut r)?;
            h.copy_kind = r.u8()?;
        }
    }
    if h.base_source == BaseSource::Disk && h.disk.is_none() {
        return Err(DecodeError::Invalid("disk base without a disk identity"));
    }
    Ok(h)
}

// ---------------------------------------------------------------- op encoder

/// Encodes op payloads for one journal (the editing thread's side: borrowed ops in,
/// bytes out; framing and CRCs happen on the writer thread). Declares replicas in the
/// table the first time an op names them.
#[derive(Debug)]
pub struct OpEncoder {
    replica: ReplicaId,
    created_ms: u64,
    table: Table,
    fresh: Vec<ReplicaId>,
}

impl OpEncoder {
    pub fn new(h: &JournalHeader) -> OpEncoder {
        OpEncoder { replica: h.replica, created_ms: h.created_ms, table: Table::for_header(h), fresh: Vec::new() }
    }

    fn idx(&mut self, r: ReplicaId) -> u64 {
        if let Some(&i) = self.table.index.get(&r) {
            return i;
        }
        self.fresh.push(r);
        self.table.add(r)
    }

    /// Append the payload of `op` to `out`. Refuses an op of another replica (the header
    /// names the session replica, which every op of the journal has).
    pub fn encode(&mut self, op: &OpRef<'_>, out: &mut Vec<u8>) -> Result<(), JournalError> {
        if op.id.replica != self.replica {
            return Err(JournalError::ForeignReplica(op.id.replica));
        }
        self.fresh.clear();
        let mut named: Vec<ReplicaId> = op.parents.as_slice().iter().map(|p| p.replica).collect();
        if let Author::Remote(r) = op.author {
            named.push(r);
        }
        named.push(op.group.replica);
        if let Some(t) = op.origin.target() {
            named.push(t.start.replica);
        }
        let before = self.table.ids.len();
        for r in named {
            self.idx(r);
        }
        if self.table.ids.len() > MAX_TABLE {
            for r in self.table.ids.drain(before..) {
                self.table.index.remove(&r);
            }
            return Err(JournalError::TableFull);
        }
        put_varint(out, self.fresh.len() as u64);
        for r in &self.fresh {
            put_u64(out, r.0);
        }
        let t = &self.table;
        let ix = |r: ReplicaId| t.index.get(&r).copied().unwrap_or(0);
        put_varint(out, op.id.seq);
        put_varint(out, op.len);
        put_varint(out, op.parents.len() as u64);
        for p in op.parents.as_slice() {
            put_varint(out, ix(p.replica));
            put_varint(out, p.seq);
        }
        match op.author {
            Author::Human => out.push(0),
            Author::Agent(a) => {
                out.push(1);
                put_varint(out, a.0);
            }
            Author::Tool(k) => {
                out.push(2);
                out.push(k as u8);
            }
            Author::Remote(r) => {
                out.push(3);
                put_varint(out, ix(r));
            }
        }
        put_varint(out, ix(op.group.replica));
        put_varint(out, op.group.counter);
        put_varint(out, zigzag(op.time_ms.wrapping_sub(self.created_ms) as i64));
        let (tag, pos, text) = match &op.kind {
            OpKindRef::Insert { pos, text } => (0u8, *pos, text),
            OpKindRef::Delete { pos, text, backward: false } => (1, *pos, text),
            OpKindRef::Delete { pos, text, backward: true } => (2, *pos, text),
        };
        out.push(tag);
        put_varint(out, pos);
        match op.origin {
            OpOrigin::Edit => out.push(0),
            OpOrigin::Undo(r) | OpOrigin::Redo(r) | OpOrigin::Revert(r) | OpOrigin::Rollback(r) => {
                out.push(match op.origin {
                    OpOrigin::Undo(_) => 1,
                    OpOrigin::Redo(_) => 2,
                    OpOrigin::Revert(_) => 3,
                    _ => 4,
                });
                put_varint(out, ix(r.start.replica));
                put_varint(out, r.start.seq);
            }
        }
        put_varint(out, text.len() as u64);
        out.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

fn decode_op(p: &[u8], t: &mut Table, h: &JournalHeader) -> Result<Op, DecodeError> {
    let mut r = Reader { buf: p, at: 0 };
    let n_new = r.varint()?;
    if n_new as usize > r.remaining() / 8 || t.ids.len() + n_new as usize > MAX_TABLE {
        return Err(DecodeError::TooLarge);
    }
    for _ in 0..n_new {
        let id = ReplicaId(get_u64(&mut r)?);
        if t.index.contains_key(&id) {
            return Err(DecodeError::Invalid("replica declared twice"));
        }
        t.add(id);
    }
    let seq = r.varint()?;
    let len = r.varint()?;
    let np = r.varint()?;
    if np > super::MAX_PARENTS as u64 || np as usize * 2 > r.remaining() {
        return Err(DecodeError::TooLarge);
    }
    let mut parents = Vec::with_capacity(np as usize);
    for _ in 0..np {
        let replica = t.get(r.varint()?)?;
        let id = OpId { replica, seq: r.varint()? };
        if parents.last().is_some_and(|l: &OpId| *l >= id) {
            return Err(DecodeError::Invalid("parents not strictly increasing"));
        }
        parents.push(id);
    }
    let author = match r.u8()? {
        0 => Author::Human,
        1 => Author::Agent(AgentId(r.varint()?)),
        2 => {
            let k = r.u8()?;
            Author::Tool(ToolKind::from_u8(k).ok_or(DecodeError::BadTag("tool", k))?)
        }
        3 => Author::Remote(t.get(r.varint()?)?),
        x => return Err(DecodeError::BadTag("author", x)),
    };
    let group = GroupId { replica: t.get(r.varint()?)?, counter: r.varint()? };
    let time_ms = h.created_ms.wrapping_add(unzigzag(r.varint()?) as u64);
    let kind_tag = r.u8()?;
    if kind_tag > 2 {
        return Err(DecodeError::BadTag("kind", kind_tag));
    }
    let pos = r.varint()?;
    let otag = r.u8()?;
    let origin = match otag {
        0 => OpOrigin::Edit,
        1..=4 => {
            let start = OpId { replica: t.get(r.varint()?)?, seq: r.varint()? };
            let range = OpRange { start, len };
            match otag {
                1 => OpOrigin::Undo(range),
                2 => OpOrigin::Redo(range),
                3 => OpOrigin::Revert(range),
                _ => OpOrigin::Rollback(range),
            }
        }
        x => return Err(DecodeError::BadTag("origin", x)),
    };
    let tlen = r.varint()?;
    if tlen as usize > r.remaining() {
        return Err(DecodeError::LengthMismatch);
    }
    let text = std::str::from_utf8(r.bytes(tlen as usize)?).map_err(|_| DecodeError::BadUtf8)?.to_string();
    // Trailing bytes: fields of a later version (ignored).
    let kind = match kind_tag {
        0 => OpKind::Insert { pos, text },
        1 => OpKind::Delete { pos, text, backward: false },
        _ => OpKind::Delete { pos, text, backward: true },
    };
    let op = Op { id: OpId { replica: h.replica, seq }, len, parents: Frontier::from_ids(parents), author, group, kind, origin, time_ms };
    op.validate().map_err(DecodeError::Invalid)?;
    Ok(op)
}

// ---------------------------------------------------------------- writer

fn seed_of(salt: u64) -> u32 {
    crc_update(0xFFFF_FFFF, &salt.to_le_bytes())
}

/// Frames records into a journal (the caller owns the IO and decides when to fsync).
#[derive(Debug)]
pub struct JournalWriter {
    seed: u32,
    next_seq: u32,
    table: Table,
    enc: OpEncoder,
    bytes: u64,
    closed: bool,
}

impl JournalWriter {
    /// Start a journal: writes the header record to `out`. A header with
    /// [`BaseSource::Snapshot`] must be followed by [`JournalWriter::write_snapshot`].
    pub fn create(h: &JournalHeader, out: &mut dyn Write) -> io::Result<JournalWriter> {
        let mut w = JournalWriter { seed: seed_of(h.salt), next_seq: 0, table: Table::for_header(h), enc: OpEncoder::new(h), bytes: 0, closed: false };
        let p = encode_header(h);
        w.record(out, T_HEADER, &mut [&p[..]].into_iter(), p.len())?;
        Ok(w)
    }

    /// Bytes written so far.
    pub fn bytes_written(&self) -> u64 {
        self.bytes
    }

    /// The sequence number the next frame gets.
    pub fn next_seq(&self) -> u32 {
        self.next_seq
    }

    /// One record of `total` payload bytes pulled from `src`, split into frames of at most
    /// [`MAX_FRAME_PAYLOAD`] (CONT frames after the first, MORE on all but the last).
    fn record(&mut self, out: &mut dyn Write, ty: u8, src: &mut dyn Iterator<Item = &[u8]>, total: usize) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::other("journal closed"));
        }
        if total > MAX_RECORD_BYTES {
            return Err(io::Error::other("record too large for the journal"));
        }
        let mut done = 0usize;
        let mut carry: &[u8] = &[];
        let mut first = true;
        loop {
            let n = (total - done).min(MAX_FRAME_PAYLOAD);
            let more = done + n < total;
            let mut head = [0u8; HEAD];
            head[0] = JOURNAL_MAGIC;
            head[1] = if first { ty } else { T_CONT };
            head[2] = if more { F_MORE } else { 0 };
            head[3..7].copy_from_slice(&(n as u32).to_le_bytes());
            head[7..11].copy_from_slice(&self.next_seq.to_le_bytes());
            let hcrc = !crc_update(self.seed, &head[..11]);
            head[11..15].copy_from_slice(&hcrc.to_le_bytes());
            out.write_all(&head)?;
            let mut c = crc_update(self.seed, &hcrc.to_le_bytes());
            let mut left = n;
            while left > 0 {
                if carry.is_empty() {
                    carry = src.next().ok_or_else(|| io::Error::other("record source ended early"))?;
                    continue;
                }
                let k = carry.len().min(left);
                c = crc_update(c, &carry[..k]);
                out.write_all(&carry[..k])?;
                carry = &carry[k..];
                left -= k;
            }
            out.write_all(&(!c).to_le_bytes())?;
            self.next_seq = self.next_seq.wrapping_add(1);
            self.bytes += (n + FRAME_OVERHEAD) as u64;
            done += n;
            first = false;
            if !more {
                break;
            }
        }
        Ok(())
    }

    fn small(&mut self, out: &mut dyn Write, ty: u8, p: &[u8]) -> io::Result<()> {
        self.record(out, ty, &mut [p].into_iter(), p.len())
    }

    /// The full text of the document at `frontier` (rope chunks streamed, no copy).
    pub fn write_snapshot(&mut self, frontier: &Frontier, text: &Rope, out: &mut dyn Write) -> io::Result<()> {
        let mut p = Vec::new();
        put_frontier(&mut p, frontier, &self.table);
        put_varint(&mut p, text.len_chars() as u64);
        put_u128(&mut p, hash_rope(text));
        put_varint(&mut p, text.len_bytes() as u64);
        let total = p.len() + text.len_bytes();
        let mut src = std::iter::once(&p[..]).chain(text.chunks().map(str::as_bytes));
        self.record(out, T_SNAPSHOT, &mut src, total)
    }

    /// Encode and append one op (convenience over [`OpEncoder`] +
    /// [`JournalWriter::write_op_payload`]).
    pub fn write_op(&mut self, op: &OpRef<'_>, out: &mut dyn Write) -> Result<(), JournalError> {
        let mut p = Vec::with_capacity(32 + op.text().len());
        self.enc.encode(op, &mut p)?;
        self.write_op_payload(&p, out)?;
        Ok(())
    }

    /// Append an op payload made by an [`OpEncoder`] of this journal (in order).
    pub fn write_op_payload(&mut self, payload: &[u8], out: &mut dyn Write) -> io::Result<()> {
        // Keep the table in step (for checkpoints): the payload starts with the replicas
        // it declares.
        let mut r = Reader { buf: payload, at: 0 };
        if let Ok(n) = r.varint() {
            for _ in 0..n.min(MAX_TABLE as u64) {
                match get_u64(&mut r) {
                    Ok(id) => {
                        self.table.add(ReplicaId(id));
                    }
                    Err(_) => break,
                }
            }
        }
        self.record(out, T_OP, &mut [payload].into_iter(), payload.len())
    }

    /// A checkpoint: the document at `frontier` has `text_chars` chars (and `text_hash`).
    pub fn write_checkpoint(&mut self, frontier: &Frontier, text_chars: u64, text_hash: Option<u128>, out: &mut dyn Write) -> io::Result<()> {
        let mut p = Vec::with_capacity(48 + 8 * self.table.ids.len());
        put_frontier(&mut p, frontier, &self.table);
        put_varint(&mut p, text_chars);
        match text_hash {
            None => p.push(0),
            Some(h) => {
                p.push(1);
                put_u128(&mut p, h);
            }
        }
        put_varint(&mut p, self.table.ids.len() as u64);
        for r in &self.table.ids {
            put_u64(&mut p, r.0);
        }
        self.small(out, T_CHECKPOINT, &p)
    }

    /// The document was saved at `s.frontier` (write and sync it BEFORE the rename).
    pub fn write_saved(&mut self, s: &SavedRecord, out: &mut dyn Write) -> io::Result<()> {
        let mut p = Vec::with_capacity(96 + s.path.len());
        put_frontier(&mut p, &s.frontier, &self.table);
        put_disk(&mut p, &s.disk);
        put_varint(&mut p, s.text_chars);
        put_u128(&mut p, s.text_hash);
        put_str(&mut p, &s.path);
        self.small(out, T_SAVED, &p)
    }

    /// The last record of the journal.
    pub fn write_close(&mut self, reason: CloseReason, out: &mut dyn Write) -> io::Result<()> {
        let tag = match reason {
            CloseReason::Clean => 0,
            CloseReason::Discarded => 1,
            CloseReason::Superseded => 2,
        };
        self.small(out, T_CLOSE, &[tag])?;
        self.closed = true;
        Ok(())
    }

    /// Close as superseded by `next`, which must already be durable: a reader continues in
    /// it, and recovers from this journal itself when `next` is missing or damaged.
    pub fn write_close_superseded(&mut self, next: &Successor, out: &mut dyn Write) -> io::Result<()> {
        let mut p = vec![2u8];
        put_u64(&mut p, next.salt);
        put_str(&mut p, &next.name);
        self.small(out, T_CLOSE, &p)?;
        self.closed = true;
        Ok(())
    }

    /// The document now has another path (Save As / rename while this journal continues).
    pub fn write_path(&mut self, rec: &PathRecord, out: &mut dyn Write) -> io::Result<()> {
        let mut p = Vec::with_capacity(32 + rec.path.len());
        put_str(&mut p, &rec.path);
        put_raw_path(&mut p, rec.raw.as_ref());
        self.small(out, T_PATH, &p)
    }
}

// ---------------------------------------------------------------- reader

/// What went wrong first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LossKind {
    /// The file ends inside a frame (a write cut short), or in zeros (pre-allocated or
    /// zero-filled blocks after a crash): the normal end of a crashed session.
    TornTail { zero_filled: bool },
    /// A frame whose header or payload CRC does not validate.
    Corrupt,
    /// The record sequence skips from `expected` to `found` (records missing or reordered).
    MissingRecord { expected: u32, found: u32 },
    /// A sequence number seen again (a record written twice, or reordered).
    DuplicateRecord { expected: u32, found: u32 },
    /// A frame of another journal (its own header validates under its own salt).
    ForeignRecord,
    /// The header needs a newer reader.
    UnknownFutureVersion { min_reader: u16 },
    /// No valid header at the start.
    BadHeader,
    /// A CRC-valid record that cannot be used (bad field, record after close, ...).
    Invalid(String),
    /// The journal is larger than the reader's limit; the rest was not read.
    TooLarge,
    /// The file could not be read.
    ReadError(String),
    /// Replaying op `index` failed (it does not continue the history / does not fit).
    ReplayMismatch { index: usize },
    /// The replayed text differs from a checkpoint.
    CheckpointMismatch { record: u32 },
    /// The journal ends with `ops` op records after its last checkpoint: a batch whose
    /// write never completed (never acknowledged as durable). Batches are atomic: those
    /// ops are not applied.
    IncompleteBatch { ops: u64 },
}

/// Where the first loss is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loss {
    /// Byte offset in the journal.
    pub offset: u64,
    /// The record sequence number expected there.
    pub record: u32,
    pub kind: LossKind,
}

impl Loss {
    /// An unfinished final write (the normal end of a crashed session: nothing that was
    /// acknowledged as durable is missing).
    pub fn is_torn_tail(&self) -> bool {
        matches!(self.kind, LossKind::TornTail { .. } | LossKind::IncompleteBatch { .. })
    }
}

/// A precise account of a read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Bytes read.
    pub bytes: u64,
    /// Frames accepted in sequence (the header included).
    pub records: u64,
    pub ops: u64,
    pub first_loss: Option<Loss>,
    /// CRC-valid frames seen after the first loss (not used).
    pub lost_records: u64,
    /// The journal ended with a close record.
    pub clean_close: Option<CloseReason>,
    /// A superseded journal's successor (named by its close record).
    pub successor: Option<Successor>,
    /// Frames of unknown types skipped.
    pub skipped_unknown: u64,
}

/// Streaming journal reader: pulls [`JournalItem`]s from any `Read` holding at most one
/// (possibly reassembled) record plus a small window in memory.
pub struct JournalReader<R: Read> {
    src: R,
    buf: Vec<u8>,
    pos: usize,
    off: u64,
    eof: bool,
    limit: u64,
    hit_limit: bool,
    read_error: Option<String>,
    seed: u32,
    header: Option<JournalHeader>,
    table: Table,
    next_seq: u32,
    pending: Option<(u8, Vec<u8>, u64)>,
    report: ScanReport,
    done: bool,
}

enum Frame {
    End,
    Torn { zero: bool },
    BadHead,
    BadPayload { total: usize },
    Ok { ty: u8, flags: u8, seq: u32, len: usize },
}

impl<R: Read> JournalReader<R> {
    /// Read the header (at most `limit` bytes of the source are ever read).
    pub fn new(src: R, limit: u64) -> JournalReader<R> {
        let mut r = JournalReader {
            src,
            buf: Vec::new(),
            pos: 0,
            off: 0,
            eof: false,
            limit,
            hit_limit: false,
            read_error: None,
            seed: 0,
            header: None,
            table: Table::default(),
            next_seq: 0,
            pending: None,
            report: ScanReport::default(),
            done: false,
        };
        r.read_header();
        r
    }

    pub fn header(&self) -> Option<&JournalHeader> {
        self.header.as_ref()
    }

    pub fn report(&self) -> &ScanReport {
        &self.report
    }

    fn avail(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Make at least `n` bytes available unless the input ends first. Grows only as data
    /// actually arrives (at most 1 MiB per read).
    fn fill(&mut self, n: usize) {
        if self.pos >= (256 << 10) && self.pos * 2 > self.buf.len() {
            self.buf.drain(..self.pos);
            self.off += self.pos as u64;
            self.pos = 0;
        }
        while self.avail() < n && !self.eof {
            let total = self.off + self.buf.len() as u64;
            if total >= self.limit {
                self.eof = true;
                self.hit_limit = true;
                break;
            }
            let want = ((n - self.avail()).clamp(64 << 10, 1 << 20) as u64).min(self.limit - total) as usize;
            let start = self.buf.len();
            self.buf.resize(start + want, 0);
            match self.src.read(&mut self.buf[start..]) {
                Ok(0) => {
                    self.buf.truncate(start);
                    self.eof = true;
                }
                Ok(k) => self.buf.truncate(start + k),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => self.buf.truncate(start),
                Err(e) => {
                    self.buf.truncate(start);
                    self.read_error = Some(e.to_string());
                    self.eof = true;
                }
            }
        }
        self.report.bytes = self.off + self.buf.len() as u64;
    }

    fn at_off(&self) -> u64 {
        self.off + self.pos as u64
    }

    fn lose(&mut self, kind: LossKind) {
        // A short read caused by a read error is that error, never a torn tail (an "end"
        // that is not one: what follows may hold durable work).
        let kind = match (&self.read_error, kind) {
            (Some(e), LossKind::TornTail { .. } | LossKind::BadHeader) => LossKind::ReadError(e.clone()),
            (_, k) => k,
        };
        if self.report.first_loss.is_none() {
            self.report.first_loss = Some(Loss { offset: self.at_off(), record: self.next_seq, kind });
        }
        self.done = true;
    }

    fn read_header(&mut self) {
        self.fill(HEAD);
        if self.avail() < HEAD {
            let zero = self.buf[self.pos..].iter().all(|&b| b == 0);
            self.lose(if self.buf.is_empty() || zero { LossKind::TornTail { zero_filled: !self.buf.is_empty() } } else { LossKind::BadHeader });
            return;
        }
        let mut h = [0u8; HEAD];
        h.copy_from_slice(&self.buf[self.pos..self.pos + HEAD]);
        let len = u32::from_le_bytes([h[3], h[4], h[5], h[6]]) as usize;
        if h[0] != JOURNAL_MAGIC || h[1] != T_HEADER || !(8..=MAX_HEADER_PAYLOAD).contains(&len) {
            let zero = h.iter().all(|&b| b == 0);
            self.lose(if zero { LossKind::TornTail { zero_filled: true } } else { LossKind::BadHeader });
            return;
        }
        self.fill(HEAD + len + 4);
        if self.avail() < HEAD + len + 4 {
            self.lose(LossKind::TornTail { zero_filled: false });
            return;
        }
        let p = &self.buf[self.pos + HEAD..self.pos + HEAD + len];
        let salt = u64::from_le_bytes(p[..8].try_into().unwrap_or([0; 8]));
        let seed = seed_of(salt);
        if !frame_crcs_ok(seed, &self.buf[self.pos..self.pos + HEAD + len + 4]) {
            self.lose(LossKind::BadHeader);
            return;
        }
        let seq = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
        if seq != 0 {
            self.lose(LossKind::BadHeader);
            return;
        }
        let hdr = match decode_header(p) {
            Ok(h) => h,
            Err(_) => {
                self.lose(LossKind::BadHeader);
                return;
            }
        };
        if hdr.min_reader > JOURNAL_FORMAT {
            let min_reader = hdr.min_reader;
            self.header = Some(hdr);
            self.lose(LossKind::UnknownFutureVersion { min_reader });
            return;
        }
        self.seed = seed;
        self.table = Table::for_header(&hdr);
        self.header = Some(hdr);
        self.pos += HEAD + len + 4;
        self.next_seq = 1;
        self.report.records = 1;
    }

    fn frame_at(&mut self) -> Frame {
        self.fill(HEAD);
        let avail = self.avail();
        if avail == 0 {
            return Frame::End;
        }
        if avail < HEAD {
            return Frame::Torn { zero: self.buf[self.pos..].iter().all(|&b| b == 0) };
        }
        let h = &self.buf[self.pos..self.pos + HEAD];
        if h[0] != JOURNAL_MAGIC {
            return Frame::BadHead;
        }
        let want = u32::from_le_bytes([h[11], h[12], h[13], h[14]]);
        if !crc_update(self.seed, &h[..11]) != want {
            return Frame::BadHead;
        }
        let (ty, flags) = (h[1], h[2]);
        let len = u32::from_le_bytes([h[3], h[4], h[5], h[6]]) as usize;
        let seq = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
        if len > MAX_FRAME_PAYLOAD {
            return Frame::BadHead;
        }
        let total = HEAD + len + 4;
        self.fill(total);
        if self.avail() < total {
            // Never resynchronise inside a frame whose header validated.
            return Frame::Torn { zero: false };
        }
        if !frame_crcs_ok(self.seed, &self.buf[self.pos..self.pos + total]) {
            return Frame::BadPayload { total };
        }
        Frame::Ok { ty, flags, seq, len }
    }

    /// Is the frame at `pos` the header of ANOTHER journal (valid under its own salt)?
    fn foreign_header_at(&mut self) -> bool {
        let h = &self.buf[self.pos..self.pos + HEAD];
        let len = u32::from_le_bytes([h[3], h[4], h[5], h[6]]) as usize;
        if h[1] != T_HEADER || !(8..=MAX_HEADER_PAYLOAD).contains(&len) {
            return false;
        }
        self.fill(HEAD + len + 4);
        if self.avail() < HEAD + len + 4 {
            return false;
        }
        let f = &self.buf[self.pos..self.pos + HEAD + len + 4];
        let salt = u64::from_le_bytes(f[HEAD..HEAD + 8].try_into().unwrap_or([0; 8]));
        frame_crcs_ok(seed_of(salt), f)
    }

    /// After the first loss: count the intact frames that follow (never yielded) and tell
    /// whether everything after `pos` is zeros.
    fn count_rest(&mut self) -> bool {
        let mut all_zero = true;
        loop {
            self.fill(HEAD);
            if self.avail() < HEAD {
                all_zero &= self.buf[self.pos..].iter().all(|&b| b == 0);
                self.pos = self.buf.len();
                return all_zero;
            }
            let ok = self.buf[self.pos] == JOURNAL_MAGIC && {
                let h = &self.buf[self.pos..self.pos + HEAD];
                let want = u32::from_le_bytes([h[11], h[12], h[13], h[14]]);
                !crc_update(self.seed, &h[..11]) == want && (u32::from_le_bytes([h[3], h[4], h[5], h[6]]) as usize) <= MAX_FRAME_PAYLOAD
            };
            if ok {
                all_zero = false;
                let h = &self.buf[self.pos..self.pos + HEAD];
                let total = HEAD + u32::from_le_bytes([h[3], h[4], h[5], h[6]]) as usize + 4;
                self.fill(total);
                if self.avail() < total {
                    self.pos = self.buf.len();
                    return false;
                }
                if frame_crcs_ok(self.seed, &self.buf[self.pos..self.pos + total]) {
                    self.report.lost_records += 1;
                }
                self.pos += total;
                continue;
            }
            // Skip to the next magic byte in the window.
            let window = &self.buf[self.pos + 1..];
            let skip = window.iter().position(|&b| b == JOURNAL_MAGIC).unwrap_or(window.len());
            all_zero &= self.buf[self.pos..self.pos + 1 + skip].iter().all(|&b| b == 0);
            self.pos += 1 + skip;
        }
    }

    fn fail_and_count(&mut self, kind: LossKind) {
        self.lose(kind);
        // A tail of zeros (pre-allocated / zero-filled blocks) is the end of a crashed
        // session, not damage in the middle of the journal.
        if self.count_rest()
            && let Some(l) = &mut self.report.first_loss
            && l.kind == LossKind::Corrupt
        {
            l.kind = LossKind::TornTail { zero_filled: true };
        }
    }

    /// The next item, or None at the end / at the first loss.
    pub fn next_item(&mut self) -> Option<JournalItem> {
        loop {
            if self.done {
                return None;
            }
            match self.frame_at() {
                Frame::End => {
                    self.done = true;
                    if self.pending.is_some() {
                        self.lose(LossKind::TornTail { zero_filled: false });
                    } else if let Some(e) = self.read_error.take() {
                        self.lose(LossKind::ReadError(e));
                    } else if self.hit_limit {
                        self.lose(LossKind::TooLarge);
                    }
                    return None;
                }
                Frame::Torn { zero } => {
                    if self.hit_limit {
                        self.lose(LossKind::TooLarge);
                    } else {
                        self.lose(LossKind::TornTail { zero_filled: zero });
                    }
                    return None;
                }
                Frame::BadHead => {
                    let foreign = self.foreign_header_at();
                    self.fail_and_count(if foreign { LossKind::ForeignRecord } else { LossKind::Corrupt });
                    return None;
                }
                Frame::BadPayload { total } => {
                    self.lose(LossKind::Corrupt);
                    self.pos += total; // skip by length, never resync inside it
                    self.count_rest();
                    return None;
                }
                Frame::Ok { ty, flags, seq, len } => {
                    if seq != self.next_seq {
                        let (expected, found) = (self.next_seq, seq);
                        self.fail_and_count(if seq < expected { LossKind::DuplicateRecord { expected, found } } else { LossKind::MissingRecord { expected, found } });
                        return None;
                    }
                    if self.report.clean_close.is_some() {
                        self.fail_and_count(LossKind::Invalid("record after close".into()));
                        return None;
                    }
                    let start = self.pos + HEAD;
                    let frame_off = self.at_off();
                    // Reassembly of continued records.
                    if let Some((_, acc, _)) = &mut self.pending {
                        if ty != T_CONT {
                            self.fail_and_count(LossKind::Invalid("record continuation missing".into()));
                            return None;
                        }
                        if acc.len() + len > MAX_RECORD_BYTES {
                            self.fail_and_count(LossKind::Invalid("record too large".into()));
                            return None;
                        }
                        acc.extend_from_slice(&self.buf[start..start + len]);
                        self.accept(len);
                        if flags & F_MORE != 0 {
                            continue;
                        }
                        let Some((ty, payload, at)) = self.pending.take() else { continue };
                        match self.dispatch(ty, &payload) {
                            Ok(Some(item)) => return Some(item),
                            Ok(None) => continue,
                            Err(kind) => {
                                self.report.first_loss = Some(Loss { offset: at, record: self.next_seq - 1, kind });
                                self.done = true;
                                return None;
                            }
                        }
                    }
                    if ty == T_CONT {
                        self.fail_and_count(LossKind::Invalid("continuation without a record".into()));
                        return None;
                    }
                    if flags & F_MORE != 0 {
                        self.pending = Some((ty, self.buf[start..start + len].to_vec(), frame_off));
                        self.accept(len);
                        continue;
                    }
                    let payload = self.buf[start..start + len].to_vec();
                    match self.dispatch(ty, &payload) {
                        Ok(item) => {
                            self.accept(len);
                            if item.is_some() {
                                return item;
                            }
                        }
                        Err(kind) => {
                            self.fail_and_count(kind);
                            return None;
                        }
                    }
                }
            }
        }
    }

    fn accept(&mut self, len: usize) {
        self.pos += HEAD + len + 4;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.report.records += 1;
    }

    fn dispatch(&mut self, ty: u8, p: &[u8]) -> Result<Option<JournalItem>, LossKind> {
        let bad = |e: DecodeError| LossKind::Invalid(e.to_string());
        let Some(h) = self.header.clone() else { return Err(LossKind::BadHeader) };
        match ty {
            T_HEADER => Err(LossKind::Invalid("second header".into())),
            T_OP => {
                let op = decode_op(p, &mut self.table, &h).map_err(bad)?;
                self.report.ops += 1;
                Ok(Some(JournalItem::Op(op)))
            }
            T_CHECKPOINT => {
                let mut r = Reader { buf: p, at: 0 };
                let frontier = get_frontier(&mut r, &self.table).map_err(bad)?;
                let text_chars = r.varint().map_err(bad)?;
                let text_hash = if get_bool(&mut r).map_err(bad)? { Some(get_u128(&mut r).map_err(bad)?) } else { None };
                let n = r.varint().map_err(bad)?;
                if n as usize > r.remaining() / 8 {
                    return Err(bad(DecodeError::LengthMismatch));
                }
                let mut table = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    table.push(ReplicaId(get_u64(&mut r).map_err(bad)?));
                }
                if table != self.table.ids {
                    return Err(LossKind::Invalid("checkpoint replica table differs".into()));
                }
                Ok(Some(JournalItem::Checkpoint(CheckpointRecord { frontier, text_chars, text_hash, table })))
            }
            T_SAVED => {
                let mut r = Reader { buf: p, at: 0 };
                let frontier = get_frontier(&mut r, &self.table).map_err(bad)?;
                let disk = get_disk(&mut r).map_err(bad)?;
                let text_chars = r.varint().map_err(bad)?;
                let text_hash = get_u128(&mut r).map_err(bad)?;
                let path = get_str(&mut r).map_err(bad)?;
                Ok(Some(JournalItem::Saved(SavedRecord { frontier, disk, text_chars, text_hash, path })))
            }
            T_SNAPSHOT => {
                let mut r = Reader { buf: p, at: 0 };
                let frontier = get_frontier(&mut r, &self.table).map_err(bad)?;
                let chars = r.varint().map_err(bad)?;
                let hash = get_u128(&mut r).map_err(bad)?;
                let n = r.varint().map_err(bad)?;
                if n as usize > r.remaining() {
                    return Err(bad(DecodeError::LengthMismatch));
                }
                let raw = r.bytes(n as usize).map_err(bad)?;
                let text = std::str::from_utf8(raw).map_err(|_| bad(DecodeError::BadUtf8))?;
                if hash128(raw) != hash || text.chars().count() as u64 != chars {
                    return Err(LossKind::Invalid("snapshot text does not match its hash".into()));
                }
                Ok(Some(JournalItem::Snapshot(SnapshotRecord { frontier, text: text.to_string() })))
            }
            T_CLOSE => {
                let reason = match p.first().copied() {
                    Some(0) => CloseReason::Clean,
                    Some(1) => CloseReason::Discarded,
                    Some(2) => CloseReason::Superseded,
                    _ => return Err(LossKind::Invalid("bad close reason".into())),
                };
                if reason == CloseReason::Superseded && p.len() > 1 {
                    let mut r = Reader { buf: &p[1..], at: 0 };
                    let salt = get_u64(&mut r).map_err(bad)?;
                    let name = get_str(&mut r).map_err(bad)?;
                    self.report.successor = Some(Successor { salt, name });
                }
                self.report.clean_close = Some(reason);
                Ok(Some(JournalItem::Close(reason)))
            }
            T_PATH => {
                let mut r = Reader { buf: p, at: 0 };
                let path = get_str(&mut r).map_err(bad)?;
                let raw = get_raw_path(&mut r).map_err(bad)?;
                Ok(Some(JournalItem::Path(PathRecord { path, raw })))
            }
            _ => {
                self.report.skipped_unknown += 1;
                Ok(None)
            }
        }
    }
}

fn frame_crcs_ok(seed: u32, f: &[u8]) -> bool {
    if f.len() < FRAME_OVERHEAD {
        return false;
    }
    let hcrc = u32::from_le_bytes([f[11], f[12], f[13], f[14]]);
    if !crc_update(seed, &f[..11]) != hcrc {
        return false;
    }
    let n = f.len() - 4;
    let want = u32::from_le_bytes([f[n], f[n + 1], f[n + 2], f[n + 3]]);
    let c = crc_update(crc_update(seed, &hcrc.to_le_bytes()), &f[HEAD..n]);
    !c == want
}

/// A whole journal read into memory (tests and tools; recovery streams).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JournalScan {
    pub header: Option<JournalHeader>,
    pub items: Vec<JournalItem>,
    pub report: ScanReport,
}

impl JournalScan {
    pub fn ops(&self) -> impl Iterator<Item = &Op> {
        self.items.iter().filter_map(|i| match i {
            JournalItem::Op(op) => Some(op),
            _ => None,
        })
    }
}

/// Read a journal held in memory.
pub fn read_journal(buf: &[u8]) -> JournalScan {
    let mut r = JournalReader::new(buf, u64::MAX);
    let mut items = Vec::new();
    while let Some(i) = r.next_item() {
        items.push(i);
    }
    JournalScan { header: r.header.clone(), items, report: r.report.clone() }
}

/// What can still be read from a damaged journal ([`salvage`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Salvage {
    /// CRC-valid frames found after `after` (the first loss): intact records nothing used.
    pub records: u64,
    /// The text of the LAST complete, hash-verified SNAPSHOT record after `after` (a whole
    /// version of the document the session had; changes after it are not applied).
    pub snapshot: Option<String>,
    /// The text inserted by the CRC-valid op records after `after` and after that snapshot
    /// (fragments in file order: they cannot be placed without the records that were lost).
    pub inserts: Vec<String>,
    /// The bytes looked at were not the whole file (read error or the bound).
    pub incomplete: bool,
}

impl Salvage {
    /// Everything that can be shown as copies, best first: (text, it is a whole version).
    /// The last whole snapshot after the damage (the best available version), THEN the
    /// fragments inserted after it — never one instead of the other.
    pub fn offers(&self) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        if let Some(s) = &self.snapshot {
            out.push((s.clone(), true));
        }
        let parts: Vec<&str> = self.inserts.iter().map(String::as_str).filter(|s| !s.trim().is_empty()).collect();
        if !parts.is_empty() {
            out.push((parts.join("\n"), false));
        }
        out
    }

    /// The best of [`Salvage::offers`] (the whole later version when there is one).
    pub fn text(&self) -> Option<(String, bool)> {
        self.offers().into_iter().next()
    }
}

/// Look at every frame of a damaged journal (one whose header cannot be read included) that
/// is CRC-valid under the salt the file's first header names, past byte offset `after`:
/// count them and collect what they show (the last snapshot, inserted text). Reads at most
/// `max_bytes`. Never used to restore in place — only to tell the user that intact records
/// exist after the damage and to offer what they hold as a copy.
pub fn salvage(mut journal: impl Read, max_bytes: u64, after: u64) -> Salvage {
    let mut out = Salvage::default();
    let mut buf = Vec::new();
    match (&mut journal).take(max_bytes).read_to_end(&mut buf) {
        Ok(_) => out.incomplete = buf.len() as u64 >= max_bytes,
        Err(_) => out.incomplete = true,
    }
    // The header payload starts at HEAD: salt, format, min_reader, document, replica,
    // process replica, created_ms (fixed offsets even when the rest of it is damaged).
    let at = |o: usize, n: usize| buf.get(HEAD + o..HEAD + o + n);
    let (Some(salt), Some(rep), Some(proc_rep), Some(created)) = (at(0, 8), at(28, 8), at(36, 8), at(44, 8)) else { return out };
    let u64le = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or([0; 8]));
    let seed = seed_of(u64le(salt));
    let mut h = JournalHeader::new(DocumentId(0), ReplicaId(u64le(rep)), &Rope::new(), BaseSource::Empty);
    h.process_replica = ReplicaId(u64le(proc_rep));
    h.created_ms = u64le(created);
    let mut table = Table::for_header(&h);
    let mut inserted = 0usize;
    let mut pos = 0usize;
    while pos + HEAD <= buf.len() {
        let f = &buf[pos..];
        let head_ok = f[0] == JOURNAL_MAGIC && !crc_update(seed, &f[..11]) == u32::from_le_bytes([f[11], f[12], f[13], f[14]]);
        let len = u32::from_le_bytes([f[3], f[4], f[5], f[6]]) as usize;
        let total = HEAD + len + 4;
        if !head_ok || len > MAX_FRAME_PAYLOAD || total > f.len() || !frame_crcs_ok(seed, &f[..total]) {
            pos += 1;
            continue;
        }
        let (ty, flags, payload) = (f[1], f[2], &f[HEAD..HEAD + len]);
        if (pos as u64) < after && ty == T_OP && flags & F_MORE == 0 {
            let _ = decode_op(payload, &mut table, &h); // (replicas it declares)
        }
        if pos as u64 >= after && ty != T_HEADER {
            out.records += 1;
            if flags & F_MORE == 0 {
                match ty {
                    T_OP => {
                        if let Ok(op) = decode_op(payload, &mut table, &h)
                            && let OpKind::Insert { text, .. } = op.kind
                            && inserted + text.len() <= SNAPSHOT_SALVAGE_MAX
                        {
                            inserted += text.len();
                            out.inserts.push(text);
                        }
                    }
                    T_SNAPSHOT => {
                        // A whole version: what was inserted before it is in it.
                        let mut r = Reader { buf: payload, at: 0 };
                        let snap = (|| {
                            get_frontier(&mut r, &table).ok()?;
                            let chars = r.varint().ok()?;
                            let hash = get_u128(&mut r).ok()?;
                            let n = r.varint().ok()? as usize;
                            let raw = r.bytes(n.min(r.remaining())).ok()?;
                            let t = std::str::from_utf8(raw).ok()?;
                            (hash128(raw) == hash && t.chars().count() as u64 == chars).then(|| t.to_string())
                        })();
                        if snap.is_some() {
                            out.snapshot = snap;
                            out.inserts.clear();
                            inserted = 0;
                        }
                    }
                    _ => {}
                }
            }
        }
        pos += total;
    }
    out
}

/// At most this much inserted text is collected by [`salvage`].
const SNAPSHOT_SALVAGE_MAX: usize = 16 << 20;

// ---------------------------------------------------------------- recovery

/// The outcome of [`recover`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryStatus {
    /// A base matched and every durable record was used (at most an unfinished final write
    /// was lost: [`Recovery::lost`] says so).
    Exact,
    /// A base matched; recovered up to the first damage ([`Recovery::lost`]).
    Partial,
    /// Nothing to restore: the journal was closed cleanly, or no op follows the matching
    /// base, or the recovered text equals the file on disk (an empty untitled document).
    NothingToRecover,
    /// No base (header or saved record) matches the file on disk now: never apply.
    /// [`Recovery::text`] is a copy rebuilt from a snapshot when the journal has one.
    StaleOrForeign,
    /// Not a journal this reader can use (no valid header, a newer format).
    Unreadable,
}

/// Which base the recovered ops were applied to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryBase {
    /// The disk file matched the header's identity.
    Header,
    /// The disk file matched the saved record with this record sequence number.
    Saved { record: u32 },
    /// The header's snapshot (no disk file needed / used).
    Snapshot,
    /// A SNAPSHOT record written later in the journal (record sequence number): a copy's
    /// self-contained base when no disk base matches.
    LaterSnapshot { record: u32 },
    /// The empty text (untitled).
    Empty,
}

#[derive(Clone, Debug)]
pub struct Recovery {
    pub status: RecoveryStatus,
    pub header: Option<JournalHeader>,
    pub base: Option<RecoveryBase>,
    /// The text the ops were applied to (the decoded disk file, the snapshot or "").
    pub base_text: Option<String>,
    /// The ops applied, in order.
    pub ops: Vec<Op>,
    /// The recovered text.
    pub text: Option<String>,
    /// The frontier of the last op applied (the base frontier when none was).
    pub applied_through: Frontier,
    /// The first loss (read damage, replay or checkpoint mismatch), if any.
    pub lost: Option<Loss>,
    /// Ops read from the journal but not applied (after the first loss).
    pub ops_not_applied: u64,
    pub report: ScanReport,
    /// The path recorded last (header, the latest saved record: Save As, or PATH record).
    pub path: String,
    /// Raw OS bytes of `path`, when recorded.
    pub path_raw: Option<RawPath>,
    /// A PATH record was read: the document was rebound to `path` while this journal ran.
    pub rebound: bool,
    /// Op records after the base in the journal (applied or not): 0 = the journal holds no
    /// edit at all past its base.
    pub ops_after_base: u64,
    /// Checkpoint records read (complete batches).
    pub checkpoints: u64,
}

impl Recovery {
    /// How the journal ended (None: it did not end with a close record).
    pub fn closed(&self) -> Option<CloseReason> {
        self.report.clean_close
    }

    /// The journal this one continues in (a superseded journal).
    pub fn successor(&self) -> Option<&Successor> {
        self.report.successor.as_ref()
    }
}

/// Bounds for [`recover_with`].
#[derive(Clone, Copy, Debug)]
pub struct RecoverOptions {
    /// Read at most this many journal bytes (the rest counts as lost: [`LossKind::TooLarge`]).
    pub max_bytes: u64,
}

impl Default for RecoverOptions {
    fn default() -> Self {
        RecoverOptions { max_bytes: 2 << 30 }
    }
}

/// [`recover_with`] with default bounds.
pub fn recover(journal: impl Read, disk: Option<&[u8]>) -> Recovery {
    recover_with(journal, disk, RecoverOptions::default())
}

struct Candidate {
    base: RecoveryBase,
    frontier: Frontier,
    text: String,
    /// Index of the first op after the base (when known without searching).
    start: Option<usize>,
}

/// Decide what a leftover journal restores, given the bytes of the document's file on disk
/// now (`None`: no file, or an untitled document). The rule:
/// 1. the LATEST base (saved records newest first, then the header) whose disk identity
///    (length + hash of the raw bytes) matches `disk` and whose decoded text has the
///    recorded hash is the starting point; ops after its frontier are replayed in order;
/// 2. every checkpoint after the base is verified against the replay (char count always,
///    hash where recorded, the last one and up to 64 spread over the journal);
/// 3. the first damage (read loss, replay failure, checkpoint mismatch) ends the replay at
///    the last verified checkpoint before it: the result is always a state the session had
///    at the end of one of its batches;
/// 4. no matching base: [`RecoveryStatus::StaleOrForeign`], never applied; its text is a
///    copy rebuilt from the latest SNAPSHOT of the journal (header or later) when there is
///    one; untitled journals and files never written use their own base (empty / snapshot);
/// 5. a journal closed `Clean` / `Discarded` restores nothing; one closed `Superseded` is
///    complete up to its close and recovers like any other (its successor, when present
///    and intact, holds the same work: choosing between them is the caller's chain walk).
pub fn recover_with(journal: impl Read, disk: Option<&[u8]>, opts: RecoverOptions) -> Recovery {
    let mut rd = JournalReader::new(journal, opts.max_bytes);
    let mut out = Recovery {
        status: RecoveryStatus::Unreadable,
        header: rd.header.clone(),
        base: None,
        base_text: None,
        ops: Vec::new(),
        text: None,
        applied_through: Frontier::empty(),
        lost: None,
        ops_not_applied: 0,
        report: ScanReport::default(),
        path: String::new(),
        path_raw: None,
        rebound: false,
        ops_after_base: 0,
        checkpoints: 0,
    };
    let Some(h) = rd.header.clone().filter(|h| h.min_reader <= JOURNAL_FORMAT) else {
        out.report = rd.report.clone();
        out.lost = out.report.first_loss.clone();
        return out;
    };
    out.path = h.path.clone();
    out.path_raw = h.path_raw.clone();
    // Collect (records are positioned by op index: checkpoints, saved records and later
    // snapshots refer to the ops before them in file order).
    let mut ops: Vec<Op> = Vec::new();
    let mut cps: Vec<(usize, u32, CheckpointRecord)> = Vec::new();
    let mut saved: Vec<(u32, SavedRecord)> = Vec::new();
    let mut snapshot: Option<SnapshotRecord> = None;
    let mut later: Vec<(usize, u32, SnapshotRecord)> = Vec::new();
    let mut first = true;
    loop {
        let rec = rd.next_seq;
        let Some(item) = rd.next_item() else { break };
        match item {
            JournalItem::Op(op) => ops.push(op),
            JournalItem::Checkpoint(c) => cps.push((ops.len(), rec, c)),
            JournalItem::Saved(s) => {
                out.path = s.path.clone();
                saved.push((rec, s));
            }
            JournalItem::Snapshot(s) => {
                if first && h.base_source == BaseSource::Snapshot && s.frontier == h.base_frontier {
                    snapshot = Some(s);
                } else {
                    // A later snapshot: the text at its frontier (a self-contained base). The
                    // ops after that point (written before the snapshot record by a batch
                    // that raced it) are replayed on top of it.
                    let at = if s.frontier == h.base_frontier {
                        Some(0)
                    } else {
                        match s.frontier.as_slice() {
                            [id] => ops.iter().rposition(|o| o.last_id() == *id).map(|i| i + 1),
                            _ => None,
                        }
                    };
                    if let Some(at) = at {
                        later.push((at, rec, s));
                    }
                }
            }
            JournalItem::Path(p) => {
                out.path = p.path;
                out.path_raw = p.raw;
                out.rebound = true;
            }
            JournalItem::Close(_) => {}
        }
        first = false;
    }
    out.report = rd.report.clone();
    out.lost = out.report.first_loss.clone();
    out.ops_after_base = ops.len() as u64;
    out.checkpoints = cps.len() as u64;
    let snapshot_text = snapshot.map(|s| s.text).filter(|t| text_hash(t) == h.base_hash);
    if matches!(out.report.clean_close, Some(CloseReason::Clean | CloseReason::Discarded)) && out.lost.is_none() {
        out.status = RecoveryStatus::NothingToRecover;
        return out;
    }
    // Decoding the disk file (once, only if some identity matches it).
    let (dlen, dhash) = disk.map_or((0, 0), |d| (d.len() as u64, hash128(d)));
    let decoded: std::cell::OnceCell<String> = std::cell::OnceCell::new();
    let decoded_text = || decoded.get_or_init(|| disk.map(|d| decode_bytes_with_report(d.to_vec()).0.text).unwrap_or_default()).clone();
    let mut cands: Vec<Candidate> = Vec::new();
    if h.untitled == 0 && disk.is_some() {
        for (rec, s) in saved.iter().rev() {
            if s.disk.matches(dlen, dhash) && s.disk.loader_version == LOADER_VERSION {
                let t = decoded_text();
                if text_hash(&t) == s.text_hash {
                    cands.push(Candidate { base: RecoveryBase::Saved { record: *rec }, frontier: s.frontier.clone(), text: t, start: None });
                }
            }
        }
        if let Some(d) = &h.disk
            && d.matches(dlen, dhash)
        {
            match (h.base_source, &snapshot_text) {
                (BaseSource::Snapshot, Some(t)) => cands.push(Candidate { base: RecoveryBase::Header, frontier: h.base_frontier.clone(), text: t.clone(), start: Some(0) }),
                (BaseSource::Disk, _) if d.loader_version == LOADER_VERSION => {
                    let t = decoded_text();
                    if text_hash(&t) == h.base_hash {
                        cands.push(Candidate { base: RecoveryBase::Header, frontier: h.base_frontier.clone(), text: t, start: Some(0) });
                    }
                }
                _ => {}
            }
        }
    }
    let own_base = || match (h.base_source, &snapshot_text) {
        (BaseSource::Empty, _) => Some(Candidate { base: RecoveryBase::Empty, frontier: h.base_frontier.clone(), text: String::new(), start: Some(0) }),
        (BaseSource::Snapshot, Some(t)) => Some(Candidate { base: RecoveryBase::Snapshot, frontier: h.base_frontier.clone(), text: t.clone(), start: Some(0) }),
        _ => None,
    };
    // A copy: the latest self-contained base (a later snapshot, else the header's own).
    let copy_base = |later: &mut Vec<(usize, u32, SnapshotRecord)>| match later.pop() {
        Some((at, rec, s)) => Some(Candidate { base: RecoveryBase::LaterSnapshot { record: rec }, frontier: s.frontier, text: s.text, start: Some(at) }),
        None => own_base(),
    };
    let (cand, copy_only) = match cands.into_iter().next() {
        Some(c) => (Some(c), false),
        None if h.untitled != 0 || (h.disk.is_none() && h.base_source != BaseSource::Disk && disk.is_none()) => (own_base(), false),
        None => (copy_base(&mut later), true),
    };
    let Some(cand) = cand else {
        out.status = RecoveryStatus::StaleOrForeign;
        return out;
    };
    // Where the ops after the base start.
    let start = match cand.start {
        Some(s) => Some(s),
        None if cand.frontier == h.base_frontier => Some(0),
        None => match cand.frontier.as_slice() {
            [id] => ops.iter().position(|o| o.last_id() == *id).map(|i| i + 1),
            _ => None,
        },
    };
    let Some(start) = start else {
        // A saved record whose frontier is not in the readable ops: cannot be used.
        out.status = RecoveryStatus::StaleOrForeign;
        return out;
    };
    // Batches are atomic: only the ops up to the last checkpoint count.
    let complete = cps.last().map_or(0, |c| c.0).max(start);
    let (text, applied, loss) = replay_verified(&cand.text, &cand.frontier, &ops[start..complete], &cps, start);
    let mut lost = out.lost.clone();
    if lost.is_none() && complete < ops.len() {
        lost = Some(Loss { offset: out.report.bytes, record: rd.next_seq, kind: LossKind::IncompleteBatch { ops: (ops.len() - complete) as u64 } });
    }
    if let Some(l) = loss {
        lost = Some(l);
    }
    out.applied_through = if applied == 0 { cand.frontier.clone() } else { Frontier::one(ops[start + applied - 1].last_id()) };
    out.ops_not_applied = (ops.len() - start - applied) as u64;
    out.ops = ops.drain(start..start + applied).collect();
    out.base = Some(cand.base);
    // Nothing to restore = the result equals what the document is without the journal
    // (the file on disk, or an empty untitled document).
    let reference = if disk.is_some() && h.untitled == 0 { decoded_text() } else { String::new() };
    // "Nothing to recover" needs a COMPLETE, LOSSLESS read: damage (a corrupt record, a read
    // error, a record missing...) may have hidden work, so the text equalling the file then
    // proves nothing: such a journal is Partial (kept and shown as damaged).
    let lossless = lost.as_ref().is_none_or(Loss::is_torn_tail) && out.report.lost_records == 0;
    let same = text == reference && !copy_only && lossless;
    out.base_text = Some(cand.text);
    out.text = Some(text);
    out.lost = lost.clone();
    out.status = if copy_only {
        RecoveryStatus::StaleOrForeign
    } else if same {
        RecoveryStatus::NothingToRecover
    } else if lost.as_ref().is_none_or(Loss::is_torn_tail) {
        RecoveryStatus::Exact
    } else {
        RecoveryStatus::Partial
    };
    out
}

/// Replay `ops` (the first must start at `base_frontier`) over `base`, verifying the
/// checkpoints that come after them. Returns the text, how many ops were applied and the
/// replay / checkpoint loss that stopped it. After a loss the result is rolled back to a
/// checkpoint: the last hash-verified one for a checkpoint mismatch, the last one that
/// verified for a replay mismatch (so it is never a state between the ops of one batch).
fn replay_verified(base: &str, base_frontier: &Frontier, ops: &[Op], cps: &[(usize, u32, CheckpointRecord)], start: usize) -> (String, usize, Option<Loss>) {
    let later: Vec<&(usize, u32, CheckpointRecord)> = cps.iter().filter(|c| c.0 > start).collect();
    let stride = (later.len() / 64).max(1);
    let mut rope = Rope::from_str(base);
    let mut applied = 0usize;
    let mut good = 0usize; // ops applied at the last hash-verified point
    let mut at_cp = 0usize; // ops applied at the last checkpoint that verified
    let mut ci = 0usize;
    let mut last_id: Option<OpId> = None;
    let rebuild = |n: usize| {
        let mut r2 = Rope::from_str(base);
        for (k, o) in ops[..n].iter().enumerate() {
            let _ = apply_op(&mut r2, o, k);
        }
        r2.to_string()
    };
    for (i, op) in ops.iter().enumerate() {
        let parents_ok = match last_id {
            None => op.parents == *base_frontier,
            Some(l) => op.parents.as_slice() == [l],
        };
        if !parents_ok || apply_op(&mut rope, op, i).is_err() {
            let loss = Some(Loss { offset: 0, record: 0, kind: LossKind::ReplayMismatch { index: start + i } });
            // Back to the last checkpoint that verified (the rope may hold part of a batch).
            return (rebuild(at_cp), at_cp, loss);
        }
        applied = i + 1;
        last_id = Some(op.last_id());
        // Checkpoints written right after this op.
        while ci < later.len() && later[ci].0 <= start + applied {
            let (at, rec, cp) = later[ci];
            if *at == start + applied {
                let at_point = cp.frontier.as_slice() == [op.last_id()];
                let chars_ok = cp.text_chars == rope.len_chars() as u64;
                let check_hash = ci + 1 == later.len() || ci.is_multiple_of(stride);
                let hash_ok = !check_hash || cp.text_hash.is_none_or(|hh| hh == hash_rope(&rope));
                if !(at_point && chars_ok && hash_ok) {
                    let loss = Some(Loss { offset: 0, record: *rec, kind: LossKind::CheckpointMismatch { record: *rec } });
                    // Back to the last verified point.
                    return (rebuild(good), good, loss);
                }
                at_cp = applied;
                if check_hash && cp.text_hash.is_some() {
                    good = applied;
                }
            }
            ci += 1;
        }
    }
    (rope.to_string(), applied, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The copy identity round-trips; a header without it reads as 0.
    #[test]
    fn copy_identity_round_trips_and_defaults_to_none() {
        let b = crate::Buffer::new();
        let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Empty);
        h.copy_of = 0x1234_5678_9abc_def1;
        h.copy_kind = 3;
        let back = decode_header(&encode_header(&h)).unwrap();
        assert_eq!((back.copy_of, back.copy_kind), (h.copy_of, 3));
        let mut old = encode_header(&JournalHeader { copy_of: 0, copy_kind: 0, ..h.clone() });
        old.truncate(old.len() - 9); // the layout before the field
        let back = decode_header(&old).unwrap();
        assert_eq!((back.copy_of, back.copy_kind, back.damaged_origin), (0, 0, 0));
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    fn header() -> JournalHeader {
        let mut h = JournalHeader::new(DocumentId(0x1234), ReplicaId(0xdead_beef), &Rope::from_str("hello world"), BaseSource::Empty);
        h.process_replica = ReplicaId(7);
        h
    }

    fn session(rng: &mut Rng, h: &JournalHeader, n: usize) -> Vec<Op> {
        let mut seq = 0u64;
        let mut ops: Vec<Op> = Vec::new();
        for _ in 0..n {
            let len = 1 + rng.below(4);
            let text: String = (0..len).map(|_| (b'a' + rng.below(26) as u8) as char).collect();
            let parents = ops.last().map_or(Frontier::empty(), |p: &Op| Frontier::one(p.last_id()));
            let author = match rng.below(4) {
                0 => Author::Human,
                1 => Author::Agent(AgentId(rng.below(5))),
                2 => Author::Tool(ToolKind::ALL[rng.below(10) as usize]),
                _ => Author::Remote(ReplicaId(99 + rng.below(3))),
            };
            let origin = if seq > 0 && rng.below(3) == 0 { OpOrigin::Undo(OpRange { start: OpId { replica: h.replica, seq: rng.below(seq) }, len }) } else { OpOrigin::Edit };
            let pos = rng.below(1000);
            let kind = if rng.below(2) == 0 { OpKind::Insert { pos, text } } else { OpKind::Delete { pos, text, backward: rng.below(2) == 0 } };
            ops.push(Op {
                id: OpId { replica: h.replica, seq },
                len,
                parents,
                author,
                group: GroupId { replica: [h.process_replica, ReplicaId(55)][rng.below(2) as usize], counter: rng.below(100) },
                kind,
                origin,
                time_ms: h.created_ms.wrapping_add(rng.below(1 << 30)).wrapping_sub(1000),
            });
            seq += len + rng.below(2);
        }
        ops
    }

    #[test]
    fn round_trip_every_record_type() {
        let mut rng = Rng(0x5EED_0001);
        let h = header();
        let ops = session(&mut rng, &h, 200);
        let mut buf = Vec::new();
        let mut w = JournalWriter::create(&h, &mut buf).unwrap();
        let mut want = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            w.write_op(&op.as_ref(), &mut buf).unwrap();
            want.push(JournalItem::Op(op.clone()));
            if i % 50 == 49 {
                w.write_checkpoint(&Frontier::one(op.last_id()), i as u64, Some(i as u128 * 3), &mut buf).unwrap();
                want.push(JournalItem::Checkpoint(CheckpointRecord {
                    frontier: Frontier::one(op.last_id()),
                    text_chars: i as u64,
                    text_hash: Some(i as u128 * 3),
                    table: w.table.ids.clone(),
                }));
            }
        }
        let s = SavedRecord { frontier: Frontier::one(ops[10].last_id()), disk: DiskIdentity::of_bytes(b"\xEF\xBB\xBFa\r\nb\r\n"), text_chars: 4, text_hash: 9, path: "/x/y.rs".into() };
        w.write_saved(&s, &mut buf).unwrap();
        want.push(JournalItem::Saved(s));
        w.write_close(CloseReason::Clean, &mut buf).unwrap();
        want.push(JournalItem::Close(CloseReason::Clean));
        let scan = read_journal(&buf);
        assert_eq!(scan.header.as_ref(), Some(&h));
        assert_eq!(scan.items, want);
        assert_eq!(scan.report.first_loss, None);
        assert_eq!(scan.report.clean_close, Some(CloseReason::Clean));
        assert_eq!(scan.report.records as u32, w.next_seq());
        // A record after close is refused by the writer.
        assert!(w.write_checkpoint(&Frontier::empty(), 0, None, &mut buf).is_err());
    }

    #[test]
    fn foreign_replica_is_refused_by_the_writer() {
        let h = header();
        let mut w = JournalWriter::create(&h, &mut Vec::new()).unwrap();
        let op = Op {
            id: OpId { replica: ReplicaId(999), seq: 0 },
            len: 1,
            parents: Frontier::empty(),
            author: Author::Human,
            group: GroupId::default(),
            kind: OpKind::Insert { pos: 0, text: "z".into() },
            origin: OpOrigin::Edit,
            time_ms: 0,
        };
        assert!(matches!(w.write_op(&op.as_ref(), &mut Vec::new()), Err(JournalError::ForeignReplica(_))));
    }

    #[test]
    fn large_records_are_chunked() {
        let h = header();
        let mut buf = Vec::new();
        let mut w = JournalWriter::create(&h, &mut buf).unwrap();
        // 3 frames for a record just over 2 * MAX_FRAME_PAYLOAD would take 128 MiB of test
        // memory; the frame logic is exercised the same with a smaller cap through the
        // snapshot of a multi-chunk rope.
        let text: String = "0123456789abcdef\n".repeat(200_000);
        let rope = Rope::from_str(&text);
        w.write_snapshot(&Frontier::empty(), &rope, &mut buf).unwrap();
        let scan = read_journal(&buf);
        assert_eq!(scan.report.first_loss, None);
        assert_eq!(scan.items, vec![JournalItem::Snapshot(SnapshotRecord { frontier: Frontier::empty(), text })]);
    }

    #[test]
    fn crc_slicing_matches_bytewise() {
        let mut rng = Rng(3);
        let data: Vec<u8> = (0..1000).map(|_| rng.next() as u8).collect();
        for n in [0, 1, 7, 8, 9, 63, 1000] {
            let mut c = 0xFFFF_FFFFu32;
            for &b in &data[..n] {
                c ^= b as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            assert_eq!(crc_update(0xFFFF_FFFF, &data[..n]), c, "n {n}");
        }
    }

    #[test]
    fn zigzag_round_trips() {
        for v in [0i64, 1, -1, 1000, -1000, i64::MAX, i64::MIN] {
            assert_eq!(unzigzag(zigzag(v)), v);
        }
    }
}
