//! The rope-backed text buffer.

use std::borrow::Cow;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use ropey::{Rope, RopeSlice};

use crate::chars::{self, normalize_newlines, utf16_len};
use crate::history::{EditKind, History, NO_NODE, UndoNodeId};
use crate::oplog::attr::{self, AttrMap, Seg};
use crate::oplog::log::{NONE, OpLog, Origin, OriginKind, RunKind};
use crate::oplog::merge::{CollabStats, MergeError, Merger, Piece};
use crate::oplog::revert;
use crate::oplog::{
    AttrSource, Attribution, Author, CommittedOps, DocKey, DocumentId, EditContext, Frontier, GroupId, LineAttribution, LogError, Op, OpId,
    OpLogStats, OpSink, OpStatus, ReplicaId,
    RevertConflict, RevertError,
};
use crate::save::{SaveError, SaveOptions};
use crate::selection::SelectionSet;

/// Largest local run of a shared buffer (bytes of text): the largest wire op.
const COLLAB_RUN_MAX: usize = 4 << 20;

/// A position as (row, byte column). Both zero based.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Point {
    pub row: u32,
    pub col: u32,
}

impl Point {
    #[inline]
    pub const fn new(row: u32, col: u32) -> Self {
        Point { row, col }
    }
}

/// Line-ending style of the file on disk. The rope always holds `\n`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

impl LineEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::Crlf => "\r\n",
        }
    }
}

/// On-disk encoding, preserved on save.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

/// Indentation unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndentStyle {
    Tabs,
    Spaces(u32),
}

impl Default for IndentStyle {
    fn default() -> Self {
        IndentStyle::Spaces(4)
    }
}

impl IndentStyle {
    /// The text of one indentation level.
    pub fn unit(self) -> String {
        match self {
            IndentStyle::Tabs => "\t".to_string(),
            IndentStyle::Spaces(n) => " ".repeat(n.max(1) as usize),
        }
    }

    /// Width in columns of one indentation level.
    pub fn width(self, tab_width: u32) -> u32 {
        match self {
            IndentStyle::Tabs => tab_width.max(1),
            IndentStyle::Spaces(n) => n.max(1),
        }
    }
}

/// One applied edit. A `Vec<TextEdit>` returned by the buffer is in ascending order
/// and expressed *sequentially*: edit `i` is in the coordinates of the document
/// after edits `0..i` were applied. Feed them in order to tree-sitter's
/// `InputEdit` (byte/point fields) or to LSP incremental `didChange`
/// (`start_lsp`, `old_end_lsp`, `new_text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    pub start_point: Point,
    pub old_end_point: Point,
    pub new_end_point: Point,
    /// LSP position (line, UTF-16 column) of the start.
    pub start_lsp: (u32, u32),
    /// LSP position (line, UTF-16 column) of the replaced range's end, before the edit.
    pub old_end_lsp: (u32, u32),
    /// The inserted text (LF line endings).
    pub new_text: String,
}

/// Why [`Buffer::try_edit`] rejected its input. `index` refers to the input slice.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EditError {
    /// `range.start > range.end`.
    Reversed { index: usize, range: Range<usize> },
    /// `range.end` is past the end of the buffer (`len` bytes).
    OutOfBounds { index: usize, range: Range<usize>, len: usize },
    /// An offset falls inside a UTF-8 char.
    NotCharBoundary { index: usize, offset: usize },
    /// Two edits overlap.
    Overlapping { first: usize, second: usize },
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::Reversed { index, range } => write!(f, "edit {index}: reversed range {range:?}"),
            EditError::OutOfBounds { index, range, len } => {
                write!(f, "edit {index}: range {range:?} out of bounds (len {len})")
            }
            EditError::NotCharBoundary { index, offset } => {
                write!(f, "edit {index}: offset {offset} is not on a char boundary")
            }
            EditError::Overlapping { first, second } => write!(f, "edits {first} and {second} overlap"),
        }
    }
}

impl std::error::Error for EditError {}

/// Result of [`Buffer::undo`] / [`Buffer::redo`].
#[derive(Clone, Debug)]
pub struct UndoResult {
    pub edits: Vec<TextEdit>,
    /// Selections to restore (before the transaction for undo, after it for redo).
    /// `None` when the edit was made without selection tracking; map the current
    /// selections through `edits` in that case.
    pub selections: Option<SelectionSet>,
}

/// Decoded file contents, ready to become a [`Buffer`] (can be produced on a
/// background thread with [`decode_bytes`]).
#[derive(Clone, Debug)]
pub struct LoadedText {
    /// LF-normalized text.
    pub text: String,
    pub line_ending: LineEnding,
    pub encoding: Encoding,
    /// Invalid UTF-8/16 was replaced with U+FFFD.
    pub lossy: bool,
}

/// Facts about a decoded file that are not part of [`LoadedText`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LoadReport {
    /// The file mixed CRLF and LF line endings; saving writes the majority style
    /// ([`LoadedText::line_ending`]) everywhere.
    pub mixed_line_endings: bool,
}

/// Decode raw file bytes: BOM detection (UTF-8, UTF-16 LE/BE), lossy UTF-8,
/// line-ending detection and normalization to `\n`.
pub fn decode_bytes(bytes: Vec<u8>) -> LoadedText {
    decode_bytes_with_report(bytes).0
}

/// Like [`decode_bytes`], also returning a [`LoadReport`]; pass both to
/// [`Buffer::from_loaded_with_report`].
pub fn decode_bytes_with_report(bytes: Vec<u8>) -> (LoadedText, LoadReport) {
    let (text, encoding, lossy) = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let (t, lossy) = utf8_lossy(rest.to_vec());
        (t, Encoding::Utf8Bom, lossy)
    } else if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units = bytes[2..].chunks(2).map(|c| {
            if c.len() < 2 {
                0xFFFD
            } else if le {
                u16::from_le_bytes([c[0], c[1]])
            } else {
                u16::from_be_bytes([c[0], c[1]])
            }
        });
        let mut lossy = !(bytes.len() - 2).is_multiple_of(2);
        let text: String = char::decode_utf16(units)
            .map(|r| {
                r.unwrap_or_else(|_| {
                    lossy = true;
                    char::REPLACEMENT_CHARACTER
                })
            })
            .collect();
        (text, if le { Encoding::Utf16Le } else { Encoding::Utf16Be }, lossy)
    } else {
        let (t, lossy) = utf8_lossy(bytes);
        (t, Encoding::Utf8, lossy)
    };
    let (text, line_ending, mixed) = normalize_loaded(text);
    (LoadedText { text, line_ending, encoding, lossy }, LoadReport { mixed_line_endings: mixed })
}

fn utf8_lossy(bytes: Vec<u8>) -> (String, bool) {
    match String::from_utf8(bytes) {
        Ok(s) => (s, false),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), true),
    }
}

/// Detect the dominant line ending and normalise every line break to `\n`, in one pass.
///
/// Line breaks are `\r\n`, a lone `\r` and `\n` (as in VS Code, and as the edit path
/// normalises inserted text): so `"\r\r\n"` is two line breaks (a lone CR, then CRLF) and
/// the rope never contains `\r` at all — loading is a fixpoint. The ending written on save
/// is CRLF when CR-terminated breaks (CRLF or lone CR) are the majority (VS Code's rule),
/// else LF; every line break is written with it, so lone CRs and `\r\r\n` do not survive
/// a save byte for byte. The flag is true when more than one kind of break occurred, so
/// the app can warn before such a file is rewritten.
fn normalize_loaded(text: String) -> (String, LineEnding, bool) {
    if !text.contains('\r') {
        return (text, LineEnding::Lf, false);
    }
    let bytes = text.as_bytes();
    let (mut crlf, mut lf, mut cr) = (0usize, 0usize, 0usize);
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                out.push_str(&text[from..i]);
                out.push('\n');
                if bytes.get(i + 1) == Some(&b'\n') {
                    crlf += 1;
                    i += 2;
                } else {
                    cr += 1;
                    i += 1;
                }
                from = i;
            }
            b'\n' => {
                lf += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    out.push_str(&text[from..]);
    let le = if crlf + cr > (crlf + cr + lf) / 2 { LineEnding::Crlf } else { LineEnding::Lf };
    let mixed = [crlf, lf, cr].iter().filter(|&&n| n > 0).count() > 1;
    (out, le, mixed)
}

/// Guess the indentation style from leading whitespace of up to 10k lines.
pub(crate) fn detect_indent(rope: &Rope) -> Option<IndentStyle> {
    let mut tabs = 0usize;
    let mut spaces = 0usize;
    let mut deltas = [0usize; 9];
    let mut prev_spaces = 0usize;
    for line in rope.lines().take(10_000) {
        let mut chars = line.chars();
        let first = chars.next();
        match first {
            Some('\t') => {
                tabs += 1;
                prev_spaces = 0;
            }
            Some(' ') => {
                let mut n = 1;
                for c in chars {
                    if c == ' ' {
                        n += 1;
                    } else {
                        if c == '\n' || c == '\t' {
                            n = usize::MAX;
                        }
                        break;
                    }
                }
                if n == usize::MAX {
                    continue; // blank or mixed line: ignore
                }
                spaces += 1;
                let d = n.abs_diff(prev_spaces);
                if (2..=8).contains(&d) {
                    deltas[d] += 1;
                }
                prev_spaces = n;
            }
            Some('\n') | None => {}
            Some(_) => prev_spaces = 0,
        }
    }
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs > spaces {
        return Some(IndentStyle::Tabs);
    }
    let best = (2..=8).max_by_key(|&d| (deltas[d], d == 4, d == 2)).unwrap_or(4);
    if deltas[best] == 0 {
        return Some(IndentStyle::Spaces(4));
    }
    Some(IndentStyle::Spaces(best as u32))
}

/// An immutable copy of buffer state for saving on a background thread.
/// Cloning a rope is O(1).
#[derive(Clone, Debug)]
pub struct SaveSnapshot {
    pub rope: Rope,
    pub line_ending: LineEnding,
    pub encoding: Encoding,
    pub path: PathBuf,
    /// Pass back to [`Buffer::mark_saved`] once the write succeeded.
    pub state_id: u64,
}

impl SaveSnapshot {
    /// Write with default [`SaveOptions`]: refuses read-only files
    /// ([`SaveError::ReadOnly`]); see [`SaveSnapshot::write_with`].
    pub fn write(&self) -> anyhow::Result<()> {
        self.write_with(&SaveOptions::default())
    }

    /// Write to `path`, restoring line endings and encoding, preserving the file's
    /// identity: symlinks are written through (the link stays), mode / owner are
    /// kept, hard-linked files and files in non-writable directories are rewritten
    /// in place, otherwise a uniquely named temp file is fsynced and renamed over
    /// the target. Errors downcast to [`SaveError`].
    ///
    /// (Lossy buffers are refused earlier, by [`Buffer::save_snapshot`].)
    pub fn write_with(&self, opts: &SaveOptions) -> anyhow::Result<()> {
        crate::save::write_file(&self.path, opts, &|w| self.encode_into(w))
    }

    /// [`SaveSnapshot::write_with`], calling `hook` with the length and
    /// [`hash128`](crate::hash::hash128) of the exact bytes written once they are durable in
    /// the temp file and before the rename makes them the file (in-place writes: before the
    /// file is truncated). The crash journal records the save there.
    pub fn write_with_hook(&self, opts: &SaveOptions, hook: crate::save::CommitHook<'_>) -> anyhow::Result<()> {
        crate::save::write_file_hooked(&self.path, opts, &|w| self.encode_into(w), Some(hook))
    }

    /// [`SaveSnapshot::write_with_hook`] whose `gate` can stop the save before the new
    /// bytes become the file (`false`: [`SaveError::Aborted`](crate::SaveError::Aborted), the
    /// temp file removed, the target untouched).
    pub fn write_with_gate(&self, opts: &SaveOptions, gate: crate::save::CommitGate<'_>) -> anyhow::Result<()> {
        crate::save::write_file_gated(&self.path, opts, &|w| self.encode_into(w), Some(gate))
    }

    /// [`SaveSnapshot::write_with_gate`] on the file system `fs` (the effects seam: the
    /// operating system in production, an in-memory one in the model test). Returns the
    /// stamp of the file WRITTEN, taken from the handle the bytes went through — what the
    /// document adopts as "what I believe is on disk".
    pub fn write_on(&self, fs: &dyn ferrum_platform::vfs::Vfs, opts: &SaveOptions, gate: Option<crate::save::CommitGate<'_>>) -> anyhow::Result<crate::save::FileStamp> {
        crate::save::write_file_on(fs, &self.path, opts, &|w| self.encode_into(w), gate)
    }

    /// Encode the text into `w` (BOM, line endings, encoding).
    pub fn write_to(&self, w: &mut dyn Write) -> anyhow::Result<()> {
        Ok(self.encode_into(w)?)
    }

    fn encode_into(&self, w: &mut dyn Write) -> std::io::Result<()> {
        match self.encoding {
            Encoding::Utf8 => {}
            Encoding::Utf8Bom => w.write_all(&[0xEF, 0xBB, 0xBF])?,
            Encoding::Utf16Le => w.write_all(&[0xFF, 0xFE])?,
            Encoding::Utf16Be => w.write_all(&[0xFE, 0xFF])?,
        }
        let eol = self.line_ending.as_str();
        let mut buf16: Vec<u8> = Vec::new();
        let mut emit = |w: &mut dyn Write, s: &str| -> std::io::Result<()> {
            match self.encoding {
                Encoding::Utf8 | Encoding::Utf8Bom => w.write_all(s.as_bytes()),
                Encoding::Utf16Le | Encoding::Utf16Be => {
                    buf16.clear();
                    for u in s.encode_utf16() {
                        let b = if self.encoding == Encoding::Utf16Le {
                            u.to_le_bytes()
                        } else {
                            u.to_be_bytes()
                        };
                        buf16.extend_from_slice(&b);
                    }
                    w.write_all(&buf16)
                }
            }
        };
        for chunk in self.rope.chunks() {
            if eol == "\n" {
                emit(w, chunk)?;
            } else {
                let mut parts = chunk.split('\n');
                if let Some(first) = parts.next() {
                    emit(w, first)?;
                }
                for p in parts {
                    emit(w, eol)?;
                    emit(w, p)?;
                }
            }
        }
        w.flush()
    }
}

static NEXT_BUFFER_ID: AtomicU64 = AtomicU64::new(1);

/// [`Buffer::display_col_of`]'s memo: (version, line start, offset, tab width, column).
type ColMemo = (u64, usize, usize, u32, u32);

/// The text buffer.
#[derive(Debug)]
pub struct Buffer {
    rope: Rope,
    version: u64,
    line_ending: LineEnding,
    encoding: Encoding,
    path: Option<PathBuf>,
    lossy: bool,
    mixed_line_endings: bool,
    /// Process-unique identity (cache key together with `version`).
    id: u64,
    /// Indentation unit (detected on load, else the default).
    pub indent: IndentStyle,
    /// Display width of a tab character.
    pub tab_width: u32,
    history: History,
    state_id: u64,
    next_state_id: u64,
    saved_state_id: Option<u64>,
    /// While capturing: the sequential `TextEdit`s of every edit applied (see
    /// [`Buffer::begin_capture`]) and how many edit calls produced them.
    capture: Option<(Vec<TextEdit>, u64)>,
    /// The op log (see [`crate::oplog`]).
    log: OpLog,
    /// Which op produced each char.
    attr: AttrMap,
    /// Author / group of the mutations being made.
    ctx: EditContext,
    /// Scratch for removed attribution segments (no allocation per keystroke).
    seg_buf: Vec<Seg>,
    /// Path-independent identity of the document (journal header).
    document_id: DocumentId,
    /// The last exact display column computed ([`Buffer::display_col_of`]): (version, line
    /// start, offset, tab width, column). A caret far into a huge line is asked for several
    /// times per keystroke (status bar, caret, rulers): one scan, the others reuse or
    /// continue it.
    col_memo: std::sync::Mutex<Option<ColMemo>>,
    /// The merge state while the document is shared; `None` costs
    /// nothing.
    merger: Option<Box<Merger>>,
    /// The buffer was shared since its history was last cleared: echo runs may sit behind
    /// transactions of the undo tree, so undo and redo keep the lenient revert of
    ///  after `collab_end` (the plain inverse would apply at stale
    /// positions).
    lenient_undo: bool,
}

impl Default for Buffer {
    fn default() -> Self {
        Buffer::new()
    }
}

impl Buffer {
    /// An empty, clean buffer.
    pub fn new() -> Self {
        let id = NEXT_BUFFER_ID.fetch_add(1, Ordering::Relaxed);
        Buffer {
            rope: Rope::new(),
            version: 0,
            line_ending: LineEnding::Lf,
            encoding: Encoding::Utf8,
            path: None,
            lossy: false,
            mixed_line_endings: false,
            id,
            indent: IndentStyle::default(),
            tab_width: 4,
            history: History::new(0),
            state_id: 0,
            next_state_id: 1,
            saved_state_id: Some(0),
            capture: None,
            log: OpLog::new(DocKey(id)),
            attr: AttrMap::new(0),
            ctx: EditContext::default(),
            seg_buf: Vec::new(),
            document_id: DocumentId::random(),
            col_memo: std::sync::Mutex::new(None),
            merger: None,
            lenient_undo: false,
        }
    }

    /// A clean buffer sharing `rope` (LF text, taken as it is: nothing is detected or
    /// normalised). O(1). A collaboration guest shows a document's last text with it while
    /// the host's fresh snapshot loads.
    pub fn from_rope(rope: Rope) -> Self {
        let mut b = Buffer::new();
        b.attr = AttrMap::new(rope.len_chars() as u64);
        b.rope = rope;
        b
    }

    /// A clean buffer from text. CRLF is detected and normalized; indent detected.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Self {
        let (text, le, mixed) = normalize_loaded(text.to_string());
        Self::from_loaded_with_report(
            LoadedText { text, line_ending: le, encoding: Encoding::Utf8, lossy: false },
            LoadReport { mixed_line_endings: mixed },
        )
    }

    /// Build from decoded text and the report from [`decode_bytes_with_report`].
    pub fn from_loaded_with_report(loaded: LoadedText, report: LoadReport) -> Self {
        let mut b = Buffer::from_loaded(loaded);
        b.mixed_line_endings = report.mixed_line_endings;
        b
    }

    /// Build from decoded text. (Use [`Buffer::from_loaded_with_report`] to keep
    /// [`Buffer::had_mixed_line_endings`].)
    pub fn from_loaded(loaded: LoadedText) -> Self {
        let mut b = Buffer::new();
        b.rope = Rope::from_str(&loaded.text);
        b.attr = AttrMap::new(b.rope.len_chars() as u64);
        b.line_ending = loaded.line_ending;
        b.encoding = loaded.encoding;
        b.lossy = loaded.lossy;
        if let Some(style) = detect_indent(&b.rope) {
            b.indent = style;
        }
        b
    }

    /// Read and decode a file (blocking IO: call off the UI thread for big files,
    /// or use [`decode_bytes`] + [`Buffer::from_loaded`]).
    pub fn from_file(path: impl AsRef<Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let (loaded, report) = decode_bytes_with_report(bytes);
        if loaded.lossy {
            log::warn!("{}: invalid encoding, replaced with U+FFFD", path.display());
        }
        let mut b = Buffer::from_loaded_with_report(loaded, report);
        b.path = Some(path.to_path_buf());
        Ok(b)
    }

    /// Snapshot for saving elsewhere (e.g. on a worker thread). Fails with
    /// [`SaveError::LossyEncoding`] when the buffer [was lossy](Buffer::was_lossy);
    /// see [`Buffer::save_snapshot_with`].
    pub fn save_snapshot(&self) -> anyhow::Result<SaveSnapshot> {
        self.save_snapshot_with(&SaveOptions::default())
    }

    /// Snapshot honouring `opts.allow_lossy`. Write it with
    /// [`SaveSnapshot::write_with`] (same options), then call [`Buffer::mark_saved`]
    /// and, after a deliberate lossy save, [`Buffer::clear_lossy`].
    pub fn save_snapshot_with(&self, opts: &SaveOptions) -> anyhow::Result<SaveSnapshot> {
        let path = self.path.clone().context("buffer has no path")?;
        if self.lossy && !opts.allow_lossy {
            return Err(SaveError::LossyEncoding { path }.into());
        }
        Ok(SaveSnapshot {
            rope: self.rope.clone(),
            line_ending: self.line_ending,
            encoding: self.encoding,
            path,
            state_id: self.state_id,
        })
    }

    /// [`Buffer::save_snapshot_with`] for a buffer whose file lives elsewhere (a remote
    /// document: the text is written by another process). The snapshot's `path` is EMPTY:
    /// writing it locally fails; only its text, encoding, line ending and state id are meant
    /// to be used. The lossy refusal applies as usual (reported against `label`).
    pub fn content_snapshot_with(&self, opts: &SaveOptions, label: &str) -> anyhow::Result<SaveSnapshot> {
        if self.lossy && !opts.allow_lossy {
            return Err(SaveError::LossyEncoding { path: PathBuf::from(label) }.into());
        }
        Ok(SaveSnapshot {
            rope: self.rope.clone(),
            line_ending: self.line_ending,
            encoding: self.encoding,
            path: PathBuf::new(),
            state_id: self.state_id,
        })
    }

    /// Mark the state captured by a snapshot as saved. Does not clear
    /// [`Buffer::was_lossy`] (use [`Buffer::clear_lossy`] after an override save).
    pub fn mark_saved(&mut self, state_id: u64) {
        self.saved_state_id = Some(state_id);
    }

    /// No state of this buffer is known to be on disk (it was bound to another file — Save
    /// As — that does not hold its text yet): it has unsaved changes until a save lands.
    pub fn mark_unsaved(&mut self) {
        self.saved_state_id = None;
    }

    /// Save to the buffer's path (blocking) with default [`SaveOptions`]: fails with
    /// [`SaveError::ReadOnly`] / [`SaveError::LossyEncoding`] (downcast the error)
    /// instead of overwriting; retry with [`Buffer::save_with`].
    pub fn save(&mut self) -> anyhow::Result<()> {
        self.save_with(&SaveOptions::default())
    }

    /// Save with overrides. A successful save with `allow_lossy` clears the lossy flag.
    pub fn save_with(&mut self, opts: &SaveOptions) -> anyhow::Result<()> {
        let snap = self.save_snapshot_with(opts)?;
        snap.write_with(opts)?;
        self.mark_saved(snap.state_id);
        if opts.allow_lossy {
            self.lossy = false;
        }
        Ok(())
    }

    /// Set the path and save (blocking).
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> anyhow::Result<()> {
        self.save_as_with(path, &SaveOptions::default())
    }

    /// [`Buffer::save_as`] with overrides.
    pub fn save_as_with(&mut self, path: impl AsRef<Path>, opts: &SaveOptions) -> anyhow::Result<()> {
        let old = self.path.replace(path.as_ref().to_path_buf());
        if let Err(e) = self.save_with(opts) {
            self.path = old;
            return Err(e);
        }
        Ok(())
    }

    // ---------------------------------------------------------------- metadata

    /// Bumps on every content change (edits, undo, redo).
    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Content differs from the last save (undoing back to it makes it clean again).
    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.saved_state_id != Some(self.state_id)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn set_path(&mut self, path: Option<PathBuf>) {
        self.path = path;
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// Changing the line ending makes the buffer dirty.
    pub fn set_line_ending(&mut self, le: LineEnding) {
        if le != self.line_ending {
            self.line_ending = le;
            self.saved_state_id = None;
        }
    }

    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// Changing the encoding makes the buffer dirty and clears the lossy flag
    /// (the user deliberately chose how to write the text).
    pub fn set_encoding(&mut self, enc: Encoding) {
        if enc != self.encoding {
            self.encoding = enc;
            self.saved_state_id = None;
            self.lossy = false;
        }
    }

    /// The file contained invalid bytes that were replaced on load. Stays set until
    /// the encoding is changed, a save with [`SaveOptions::with_allow_lossy`]
    /// succeeds, or [`Buffer::clear_lossy`] is called.
    pub fn was_lossy(&self) -> bool {
        self.lossy
    }

    /// Accept the U+FFFD replacements (e.g. after a background override save):
    /// later saves no longer fail with [`SaveError::LossyEncoding`].
    pub fn clear_lossy(&mut self) {
        self.lossy = false;
    }

    /// The loaded text mixed CRLF and LF line endings; saving normalizes them all
    /// to [`Buffer::line_ending`] (like VS Code). Lets the app warn the user.
    pub fn had_mixed_line_endings(&self) -> bool {
        self.mixed_line_endings
    }

    /// Process-unique identity of this buffer (never reused).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Text of one indentation level.
    pub fn indent_unit(&self) -> String {
        self.indent.unit()
    }

    // ---------------------------------------------------------------- reading

    #[inline]
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rope.len_bytes() == 0
    }

    /// Number of lines; a trailing `\n` starts a final empty line. Always ≥ 1.
    #[inline]
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }

    /// Last valid row.
    #[inline]
    pub fn max_row(&self) -> u32 {
        (self.rope.len_lines() - 1) as u32
    }

    /// The whole text (allocates).
    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    /// Byte offset where `row` starts (clamped to the last row).
    #[inline]
    pub fn line_start(&self, row: u32) -> usize {
        let row = (row as usize).min(self.rope.len_lines() - 1);
        self.rope.line_to_byte(row)
    }

    /// Byte offset of the end of `row`, before its `\n`.
    #[inline]
    pub fn line_end(&self, row: u32) -> usize {
        self.line_start(row) + self.line_len(row)
    }

    /// Byte length of `row` excluding the newline.
    pub fn line_len(&self, row: u32) -> usize {
        let n = self.rope.len_lines();
        let row = (row as usize).min(n - 1);
        let start = self.rope.line_to_byte(row);
        if row + 1 < n {
            self.rope.line_to_byte(row + 1) - start - 1
        } else {
            self.rope.len_bytes() - start
        }
    }

    /// Slice of `row` without its trailing newline.
    pub fn line_slice(&self, row: u32) -> RopeSlice<'_> {
        let s = self.line_start(row);
        self.rope.byte_slice(s..s + self.line_len(row))
    }

    /// Text of `row` without its trailing newline (borrowed when contiguous).
    pub fn line(&self, row: u32) -> Cow<'_, str> {
        slice_to_cow(self.line_slice(row))
    }

    /// Text of a byte range (clipped to char boundaries).
    pub fn slice(&self, range: Range<usize>) -> Cow<'_, str> {
        slice_to_cow(self.rope_slice(range))
    }

    /// Rope slice of a byte range (clipped to char boundaries).
    pub fn rope_slice(&self, range: Range<usize>) -> RopeSlice<'_> {
        let s = self.clip_offset(range.start);
        let e = self.clip_offset(range.end).max(s);
        self.rope.byte_slice(s..e)
    }

    /// Chunks covering a byte range, in order (for tree-sitter / hashing / streaming).
    pub fn chunks_in_range(&self, range: Range<usize>) -> impl Iterator<Item = &str> + '_ {
        self.rope_slice(range).chunks()
    }

    /// The text from `offset` to the end of the chunk containing it ("" at the end).
    /// Suitable for tree-sitter's `parse_with` callback.
    pub fn chunk_at(&self, offset: usize) -> &str {
        if offset >= self.rope.len_bytes() {
            return "";
        }
        let offset = self.clip_offset(offset);
        let (chunk, start, _, _) = self.rope.chunk_at_byte(offset);
        &chunk[offset - start..]
    }

    /// Char starting at `offset`, if any (an offset inside a char yields that char).
    pub fn char_at(&self, offset: usize) -> Option<char> {
        if offset >= self.rope.len_bytes() {
            return None;
        }
        let offset = self.clip_offset(offset);
        let (chunk, start, _, _) = self.rope.chunk_at_byte(offset);
        chunk[offset - start..].chars().next()
    }

    /// Char ending at `offset`, if any.
    pub fn char_before(&self, offset: usize) -> Option<char> {
        if offset == 0 || offset > self.rope.len_bytes() {
            return None;
        }
        let ci = self.rope.byte_to_char(offset);
        if ci == 0 {
            return None;
        }
        Some(self.rope.char(ci - 1))
    }

    // ---------------------------------------------------------------- conversions

    /// Clamp to the buffer and move back to the nearest char boundary.
    #[inline]
    pub fn clip_offset(&self, offset: usize) -> usize {
        let len = self.rope.len_bytes();
        if offset >= len {
            return len;
        }
        self.rope.char_to_byte(self.rope.byte_to_char(offset))
    }

    /// Clamp and move forward to the next char boundary.
    pub fn clip_offset_forward(&self, offset: usize) -> usize {
        let c = self.clip_offset(offset);
        if c == offset || c >= self.rope.len_bytes() {
            return c.max(offset.min(self.rope.len_bytes()));
        }
        self.rope.char_to_byte(self.rope.byte_to_char(c) + 1)
    }

    pub fn offset_to_point(&self, offset: usize) -> Point {
        let offset = offset.min(self.rope.len_bytes());
        let row = self.rope.byte_to_line(offset);
        let col = offset - self.rope.line_to_byte(row);
        Point { row: row as u32, col: col as u32 }
    }

    /// Clamps the row to the document and the column to the line (excluding the
    /// newline), then to a char boundary.
    pub fn point_to_offset(&self, p: Point) -> usize {
        let start = self.line_start(p.row);
        let len = self.line_len(p.row);
        self.clip_offset(start + (p.col as usize).min(len))
    }

    /// Row containing `offset`.
    #[inline]
    pub fn row_of(&self, offset: usize) -> u32 {
        self.rope.byte_to_line(offset.min(self.rope.len_bytes())) as u32
    }

    /// LSP position: (line, UTF-16 column).
    pub fn offset_to_lsp(&self, offset: usize) -> (u32, u32) {
        let offset = self.clip_offset(offset);
        let row = self.rope.byte_to_line(offset);
        let line_char = self.rope.line_to_char(row);
        let ch = self.rope.byte_to_char(offset);
        let col = self.rope.char_to_utf16_cu(ch) - self.rope.char_to_utf16_cu(line_char);
        (row as u32, col as u32)
    }

    /// Byte offset from an LSP position. Clamps the line and the column (to the end
    /// of the line); a column inside a surrogate pair snaps to the char start.
    pub fn lsp_to_offset(&self, line: u32, utf16_col: u32) -> usize {
        let n = self.rope.len_lines();
        if line as usize >= n {
            return self.rope.len_bytes();
        }
        let row = line as usize;
        let start_char = self.rope.line_to_char(row);
        let end_byte = self.line_end(line);
        let end_char = self.rope.byte_to_char(end_byte);
        let start_cu = self.rope.char_to_utf16_cu(start_char);
        let end_cu = self.rope.char_to_utf16_cu(end_char);
        let cu = (start_cu + utf16_col as usize).min(end_cu);
        self.rope.char_to_byte(self.rope.utf16_cu_to_char(cu))
    }

    /// Display column of an offset (tabs expanded with `tab_width`).
    ///
    /// Walks the rope without allocating. Columns are exact for the first
    /// [`Buffer::EXACT_DISPLAY_COL_LIMIT`] bytes of a line; beyond that (absurdly
    /// long lines) every further byte counts as one column.
    pub fn display_col_of(&self, offset: usize) -> u32 {
        let offset = self.clip_offset(offset);
        let start = self.line_start(self.row_of(offset));
        let exact_end = self.clip_offset(offset.min(start + Self::EXACT_DISPLAY_COL_LIMIT));
        let tw = self.tab_width.max(1);
        // (Short spans are scanned directly; a long one reuses or continues the last scan of
        // this line at this version.)
        let memo = (exact_end - start > 4096).then(|| *self.col_memo.lock().unwrap_or_else(|e| e.into_inner())).flatten();
        let (mut from, mut col) = (start, 0u32);
        if let Some((v, ls, o, t, c)) = memo
            && v == self.version
            && ls == start
            && t == tw
            && o <= exact_end
        {
            (from, col) = (o, c);
        }
        for c in self.rope.byte_slice(from..exact_end).chars() {
            col = chars::advance_col(col, c, tw);
        }
        if exact_end - start > 4096 {
            *self.col_memo.lock().unwrap_or_else(|e| e.into_inner()) = Some((self.version, start, exact_end, tw, col));
        }
        let rest = u32::try_from(offset - exact_end).unwrap_or(u32::MAX);
        col.saturating_add(rest)
    }

    /// Lines longer than this many bytes get approximate display columns past it
    /// (see [`Buffer::display_col_of`]); keeps vertical movement cheap on huge lines.
    pub const EXACT_DISPLAY_COL_LIMIT: usize = 1 << 20;

    /// Offset on `row` closest to display column `col` (inverse of
    /// [`Buffer::display_col_of`]; never splits a cluster). Reads the line in small
    /// windows, so the cost is bounded by the target column, not the line length.
    pub fn offset_at_display_col(&self, row: u32, col: u32) -> usize {
        const W: usize = 4096;
        let target = col;
        let start = self.line_start(row);
        let end = start + self.line_len(row);
        let tw = self.tab_width.max(1);
        let mut col = 0u32;
        let mut pos = start;
        loop {
            if pos >= end {
                return end;
            }
            if col >= target {
                return pos;
            }
            if pos - start >= Self::EXACT_DISPLAY_COL_LIMIT {
                let rest = (target - col) as usize;
                return self.clip_offset(pos.saturating_add(rest).min(end));
            }
            let we = self.clip_offset_forward((pos + W).min(end));
            let text = self.slice(pos..we);
            let full = we >= end;
            let mut i = 0usize;
            while i < text.len() {
                if col >= target {
                    return pos + i;
                }
                let next = chars::next_cluster_boundary(&text, i);
                if next == text.len() && !full && i > 0 {
                    break; // the cluster may continue in the next window
                }
                let mut after = col;
                for c in text[i..next].chars() {
                    after = chars::advance_col(after, c, tw);
                }
                if after > target {
                    return pos + if target - col <= after - target { i } else { next };
                }
                col = after;
                i = next;
            }
            pos += i;
        }
    }

    /// Leading whitespace of `row`.
    pub fn indent_of_line(&self, row: u32) -> String {
        let s = self.line_start(row);
        let len = self.line_len(row);
        let mut out = String::new();
        for c in self.rope.byte_slice(s..s + len).chars() {
            if c == ' ' || c == '\t' {
                out.push(c);
            } else {
                break;
            }
        }
        out
    }

    /// Byte column of the first non-whitespace (non space/tab) char of `row` (line
    /// length if blank). Does not materialize the line.
    pub fn first_non_whitespace_col(&self, row: u32) -> usize {
        self.line_slice(row).bytes().take_while(|&b| b == b' ' || b == b'\t').count()
    }

    /// Range of the word touching `offset` (see [`chars::word_range_at`]).
    pub fn word_range_at(&self, offset: usize) -> Option<Range<usize>> {
        let (text, base) = self.line_context(offset);
        chars::word_range_at(&text, offset - base).map(|r| r.start + base..r.end + base)
    }

    /// Text of the line containing `offset` (or a window of it around `offset` for
    /// very long lines) and the absolute offset where that text starts.
    pub(crate) fn line_context(&self, offset: usize) -> (Cow<'_, str>, usize) {
        const MAX: usize = 1 << 16;
        let offset = self.clip_offset(offset);
        let row = self.row_of(offset);
        let start = self.line_start(row);
        let len = self.line_len(row);
        if len <= MAX {
            return (slice_to_cow(self.rope.byte_slice(start..start + len)), start);
        }
        let s = self.clip_offset(offset.saturating_sub(MAX / 2).max(start));
        let e = self.clip_offset((offset + MAX / 2).min(start + len));
        (slice_to_cow(self.rope.byte_slice(s..e)), s)
    }

    /// Offset of the bracket matching the one at/before `offset`;
    /// see [`crate::bracket::matching_bracket`].
    pub fn matching_bracket(&self, offset: usize) -> Option<(usize, usize)> {
        crate::bracket::matching_bracket(self, offset)
    }

    // ---------------------------------------------------------------- editing

    /// Apply non-overlapping edits given in *original* coordinates atomically.
    /// Ranges are clamped to the buffer and to char boundaries, inserted text has its
    /// line endings normalized to `\n`, no-op edits are dropped. Records one undo
    /// step (kind [`EditKind::Other`], no selection tracking).
    ///
    /// Never panics: after sorting by start, an edit overlapping an earlier one is
    /// skipped (and logged). Use [`Buffer::try_edit`] to reject bad input instead.
    pub fn edit<S: AsRef<str>>(&mut self, edits: &[(Range<usize>, S)]) -> Vec<TextEdit> {
        self.edit_inner(edits, EditKind::Other, None)
    }

    /// Strict [`Buffer::edit`] (e.g. for LSP `TextEdit`s): fails without touching
    /// the buffer if any range is reversed, out of bounds, not on char boundaries,
    /// or overlaps another one. Two insertions at the same offset are allowed and
    /// applied in the given order.
    pub fn try_edit<S: AsRef<str>>(&mut self, edits: &[(Range<usize>, S)]) -> Result<Vec<TextEdit>, EditError> {
        self.validate_edits(edits)?;
        Ok(self.edit_inner(edits, EditKind::Other, None))
    }

    /// Start recording the `TextEdit`s of every edit applied from now on (including the ones
    /// the editing commands make internally, undo / redo, restore and selective revert).
    /// [`Buffer::end_capture`] returns them, exact and in application order, at a cost
    /// proportional to the edits: callers that need to tell others what a command changed
    /// need not diff the text.
    pub fn begin_capture(&mut self) {
        self.capture = Some((Vec::new(), 0));
    }

    /// Stop recording. Returns the recorded edits and the number of edit applications
    /// (each bumps [`Buffer::version`] by one, so `version - version_at_begin == calls`:
    /// every content change goes through the one recording path, so the record is always
    /// complete).
    pub fn end_capture(&mut self) -> (Vec<TextEdit>, u64) {
        self.capture.take().unwrap_or_default()
    }

    /// Check edits for [`Buffer::try_edit`] without applying them.
    pub fn validate_edits<S: AsRef<str>>(&self, edits: &[(Range<usize>, S)]) -> Result<(), EditError> {
        let len = self.rope.len_bytes();
        let mut ranges: Vec<(usize, Range<usize>)> = Vec::with_capacity(edits.len());
        for (i, (r, _)) in edits.iter().enumerate() {
            if r.start > r.end {
                return Err(EditError::Reversed { index: i, range: r.clone() });
            }
            if r.end > len {
                return Err(EditError::OutOfBounds { index: i, range: r.clone(), len });
            }
            for o in [r.start, r.end] {
                if self.clip_offset(o) != o {
                    return Err(EditError::NotCharBoundary { index: i, offset: o });
                }
            }
            ranges.push((i, r.clone()));
        }
        ranges.sort_by_key(|(_, r)| (r.start, r.end));
        for w in ranges.windows(2) {
            let ((a, ra), (b, rb)) = (&w[0], &w[1]);
            // Sorted by (start, end): an insertion at the start of a replaced range
            // sorts before it and does not overlap; anything starting before the
            // previous end does.
            if rb.start < ra.end {
                return Err(EditError::Overlapping { first: *a.min(b), second: *a.max(b) });
            }
        }
        Ok(())
    }

    /// Like [`Buffer::edit`], but records `kind` for undo grouping and the
    /// selections before the edit. Follow with [`Buffer::set_selections_after`].
    pub fn edit_with_selections<S: AsRef<str>>(
        &mut self,
        edits: &[(Range<usize>, S)],
        kind: EditKind,
        before: &SelectionSet,
    ) -> Vec<TextEdit> {
        self.edit_inner(edits, kind, Some(before))
    }

    /// Record the selections after the most recent edit (restored by redo, and used
    /// to decide whether the next typing step can merge).
    pub fn set_selections_after(&mut self, sels: &SelectionSet) {
        self.history.set_after(sels);
    }

    // ---------------------------------------------------------------- edit context

    /// Run `f` with every mutation (edits, commands, undo / redo, revert) attributed to
    /// `ctx` (author and group); the previous context is restored afterwards. Without a
    /// context edits are [`Author::Human`] with a fresh group per undo transaction.
    pub fn with_context<R>(&mut self, ctx: EditContext, f: impl FnOnce(&mut Buffer) -> R) -> R {
        let prev = std::mem::replace(&mut self.ctx, ctx);
        let r = f(self);
        self.ctx = prev;
        r
    }

    /// The context mutations are attributed to now.
    pub fn context(&self) -> EditContext {
        self.ctx
    }

    /// Set the context for all following mutations (see [`Buffer::with_context`]).
    pub fn set_context(&mut self, ctx: EditContext) {
        self.ctx = ctx;
    }

    fn edit_inner<S: AsRef<str>>(
        &mut self,
        edits: &[(Range<usize>, S)],
        kind: EditKind,
        before: Option<&SelectionSet>,
    ) -> Vec<TextEdit> {
        let len = self.rope.len_bytes();
        let mut norm: Vec<(Range<usize>, Cow<'_, str>)> = edits
            .iter()
            .map(|(r, t)| {
                let s = self.clip_offset(r.start.min(len));
                let e = self.clip_offset(r.end.min(len)).max(s);
                (s..e, normalize_newlines(t.as_ref()))
            })
            .collect();
        norm.sort_by_key(|(r, _)| (r.start, r.end));
        let mut prev_end = 0usize;
        norm.retain(|(r, _)| {
            if r.start < prev_end {
                log::warn!("Buffer::edit: skipping edit {r:?} overlapping an earlier edit ending at {prev_end}");
                return false;
            }
            prev_end = r.end;
            true
        });
        norm.retain(|(r, t)| !(r.is_empty() && t.is_empty()));
        if norm.is_empty() {
            return Vec::new();
        }
        let now = Instant::now();
        let (node, group, merged) = self.prepare_node(kind, before, now);
        let lg = Logged { ctx: self.ctx, group, node };
        let changes: Vec<Change<'_>> = norm.iter().map(|(r, t)| Change::edit(r.clone(), t.as_ref())).collect();
        let out = self.apply_changes(&changes, &lg);
        let text_bytes: usize = out.iter().map(|e| e.old_end_byte - e.start_byte + e.new_text.len()).sum();
        let state_after = self.next_state_id;
        self.next_state_id += 1;
        self.state_id = state_after;
        self.history.finish_edit(self.log.len() as u32, text_bytes, state_after, before, now, merged);
        self.log.try_commit();
        self.enforce_undo_budget();
        out
    }

    /// The undo node the next edit goes into (merging into the current transaction or a
    /// new child of it).
    fn prepare_node(&mut self, kind: EditKind, before: Option<&SelectionSet>, now: Instant) -> (u64, GroupId, bool) {
        let ctx = self.ctx;
        let cur = self.history.current;
        let n = self.history.node(cur);
        // Merging needs the same context and contiguous runs (nothing logged since).
        let first = (n.runs.start < n.runs.end && n.runs.end as usize == self.log.len()).then(|| self.log.runs[n.runs.start as usize]);
        if let Some(r) = first {
            let same_ctx = self.log.author(&r) == ctx.author && if n.auto_group { ctx.group.is_none() } else { ctx.group == Some(r.group) };
            if self.history.should_merge(kind, before, now, same_ctx) {
                return (cur, r.group, true);
            }
        }
        let group = ctx.group.unwrap_or_else(GroupId::fresh);
        let id = self.history.begin_node(kind, before, self.log.len() as u32, self.state_id, ctx.group.is_none());
        (id, group, false)
    }

    /// Apply sorted, non-overlapping changes given in original coordinates, logging their
    /// ops. Returns sequential `TextEdit`s; bumps the version once.
    fn apply_changes(&mut self, changes: &[Change<'_>], lg: &Logged) -> Vec<TextEdit> {
        self.apply_changes_ordered(changes, lg, false)
    }

    /// [`Buffer::apply_changes`]; `forward`: apply in document order (positions shifted by
    /// the earlier changes) instead of last to first. Only the order of the logged unit ops
    /// differs (and with it the placement relative to deleted text that later reverts see).
    fn apply_changes_ordered(&mut self, changes: &[Change<'_>], lg: &Logged, forward: bool) -> Vec<TextEdit> {
        let now = now_ms();
        let mut olds = vec![OldText::default(); changes.len()];
        if forward {
            let mut shift: isize = 0;
            for (i, c) in changes.iter().enumerate() {
                let start = (c.range.start as isize + shift) as usize;
                let end = (c.range.end as isize + shift) as usize;
                let cs = self.rope.byte_to_char(start) as u64;
                let ce = if c.range.is_empty() { cs } else { self.rope.byte_to_char(end) as u64 };
                olds[i] = self.prim(cs, ce - cs, c.text, c.attr, Some((lg, c.del, c.ins, now)));
                shift += c.text.len() as isize - olds[i].bytes as isize;
            }
        } else {
            for (i, c) in changes.iter().enumerate().rev() {
                let cs = self.rope.byte_to_char(c.range.start) as u64;
                let ce = if c.range.is_empty() { cs } else { self.rope.byte_to_char(c.range.end) as u64 };
                olds[i] = self.prim(cs, ce - cs, c.text, c.attr, Some((lg, c.del, c.ins, now)));
            }
        }
        let mut out = Vec::with_capacity(changes.len());
        let mut delta: isize = 0;
        for (c, old) in changes.iter().zip(&olds) {
            let start = (c.range.start as isize + delta) as usize;
            let start_point = self.offset_to_point(start);
            let start_lsp = self.offset_to_lsp(start);
            let new_end = start + c.text.len();
            out.push(TextEdit {
                start_byte: start,
                old_end_byte: start + old.bytes,
                new_end_byte: new_end,
                start_point,
                old_end_point: old.extend_point(start_point),
                new_end_point: self.offset_to_point(new_end),
                start_lsp,
                old_end_lsp: old.extend_lsp(start_lsp),
                new_text: c.text.to_string(),
            });
            delta += c.text.len() as isize - old.bytes as isize;
        }
        self.bumped(&out);
        out
    }

    /// One content change was applied: bump the version, record it for capture.
    fn bumped(&mut self, out: &[TextEdit]) {
        self.version += 1;
        if let Some((edits, calls)) = self.capture.as_mut() {
            edits.extend(out.iter().cloned());
            *calls += 1;
        }
    }

    /// The primitive every text mutation goes through: at char `cs` delete `del` chars,
    /// then insert `text`, keeping rope, attribution map and (when `log` is given) the op
    /// log in step. `attr`: explicit attribution of the inserted chars (else the new op's
    /// own units). Returns facts about the removed text.
    fn prim(&mut self, cs: u64, del: u64, text: &str, attr: Option<&[Seg]>, log: Option<(&Logged, Origin, Origin, u64)>) -> OldText {
        let mut old = OldText::default();
        if del > 0 {
            let (a, b) = (cs as usize, (cs + del) as usize);
            old = OldText::of(self.rope.slice(a..b));
            self.seg_buf.clear();
            let segs = &mut self.seg_buf;
            self.attr.remove(cs, cs + del, &mut |s| segs.push(s));
            if let Some((lg, d, _, now)) = log {
                let sl = self.rope.slice(a..b);
                self.log.push_delete(cs, del, sl, &self.seg_buf, &lg.ctx, lg.group, lg.node, d, now);
            }
            self.rope.remove(a..b);
        }
        if !text.is_empty() {
            let n = text.chars().count() as u64;
            self.rope.insert(cs as usize, text);
            match log {
                Some((lg, _, ins, now)) if attr.is_none() && ins.kind == OriginKind::Edit && self.merger.is_some() && text.len() > COLLAB_RUN_MAX => {
                    // A shared buffer seals local runs at 4 MiB: every replica's
                    // graph then has the run boundaries of the wire ops.
                    let (mut at, mut rest) = (cs, text);
                    while !rest.is_empty() {
                        let mut cut = rest.len().min(COLLAB_RUN_MAX);
                        while !rest.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        let (piece, tail) = rest.split_at(cut);
                        let k = piece.chars().count() as u64;
                        self.log.seal();
                        let (run, unit) = self.log.push_insert(at, k, piece, &lg.ctx, lg.group, lg.node, ins, None, now);
                        self.attr.insert(at, &mut std::iter::once(Seg { run, unit, chars: k }));
                        at += k;
                        rest = tail;
                    }
                    self.log.seal();
                }
                Some((lg, _, ins, now)) => {
                    let (run, unit) = self.log.push_insert(cs, n, text, &lg.ctx, lg.group, lg.node, ins, attr, now);
                    match attr {
                        None => self.attr.insert(cs, &mut std::iter::once(Seg { run, unit, chars: n })),
                        Some(s) => self.attr.insert(cs, &mut s.iter().copied()),
                    }
                }
                None => {
                    debug_assert!(attr.is_some(), "unlogged insert without attribution");
                    self.attr.insert(cs, &mut attr.unwrap_or(&[]).iter().copied());
                }
            }
        }
        debug_assert_eq!(self.attr.len_chars(), self.rope.len_chars() as u64, "attribution out of step");
        old
    }

    // ---------------------------------------------------------------- history

    /// Author / group of inverse ops (undo, redo, rollback): the current context, with a
    /// fresh group per action unless the context names one.
    fn inverse_ctx(&self) -> Logged {
        Logged { ctx: self.ctx, group: self.ctx.group.unwrap_or_else(GroupId::fresh), node: NO_NODE }
    }

    /// Apply the inverse of log run `r` (as an op with origin `kind` of `r`).
    fn invert_run(&mut self, r: u32, kind: OriginKind, lg: &Logged) -> Vec<TextEdit> {
        let run = self.log.runs[r as usize];
        let origin = Origin::of(kind, r, 0);
        let a = self.rope.char_to_byte(run.pos as usize);
        if run.is_insert() {
            let b = self.rope.char_to_byte((run.pos + run.len as u64) as usize);
            return self.apply_changes(&[Change { range: a..b, text: "", del: origin, ins: Origin::EDIT, attr: None }], lg);
        }
        let Ok(text) = self.log.text_shared(r) else {
            log::error!("undo: text of op run {r} is not in memory");
            return Vec::new();
        };
        let mut segs = Vec::new();
        self.log.segs(r, &mut segs);
        self.apply_changes(&[Change { range: a..a, text: text.as_str(), del: Origin::EDIT, ins: origin, attr: Some(&segs) }], lg)
    }

    /// Apply log run `r` again (redo).
    fn reapply_run(&mut self, r: u32, lg: &Logged) -> Vec<TextEdit> {
        let run = self.log.runs[r as usize];
        let origin = Origin::of(OriginKind::Redo, r, 0);
        let a = self.rope.char_to_byte(run.pos as usize);
        if !run.is_insert() {
            let b = self.rope.char_to_byte((run.pos + run.len as u64) as usize);
            return self.apply_changes(&[Change { range: a..b, text: "", del: origin, ins: Origin::EDIT, attr: None }], lg);
        }
        let Ok(text) = self.log.text_shared(r) else {
            log::error!("redo: text of op run {r} is not in memory");
            return Vec::new();
        };
        let mut segs = Vec::new();
        self.log.segs(r, &mut segs);
        self.apply_changes(&[Change { range: a..a, text: text.as_str(), del: Origin::EDIT, ins: origin, attr: Some(&segs) }], lg)
    }

    /// Undo the last transaction: move to the parent node of the undo tree, appending the
    /// inverse ops (authored by the current context) to the log.
    pub fn undo(&mut self) -> Option<UndoResult> {
        if self.merger.is_some() || self.lenient_undo {
            return self.shared_undo();
        }
        self.history.break_group();
        self.history.depth = 0;
        self.history.explicit_open = false;
        let cur = self.history.current;
        if cur == self.history.root {
            return None;
        }
        self.log.seal();
        let runs = self.history.node(cur).runs.clone();
        let lg = self.inverse_ctx();
        let mut edits = Vec::new();
        for r in runs.rev() {
            edits.extend(self.invert_run(r, OriginKind::Undo, &lg));
        }
        let parent = self.history.node(cur).parent;
        self.state_id = self.history.node(parent).state;
        let selections = self.history.node(cur).before.get();
        self.history.moved_up();
        self.log.try_commit();
        self.compact_if_due();
        Some(UndoResult { edits, selections })
    }

    /// Redo: follow the most recently used child of the current node.
    pub fn redo(&mut self) -> Option<UndoResult> {
        self.history.break_group();
        let c = self.history.redo_target(self.history.current)?;
        self.redo_into(c)
    }

    fn redo_into(&mut self, c: u64) -> Option<UndoResult> {
        if self.merger.is_some() || self.lenient_undo {
            return self.shared_redo_into(c);
        }
        self.history.break_group();
        self.log.seal();
        self.history.set_undone(c, None);
        let runs = self.history.node(c).runs.clone();
        let lg = self.inverse_ctx();
        let mut edits = Vec::new();
        for r in runs {
            edits.extend(self.reapply_run(r, &lg));
        }
        self.state_id = self.history.node(c).state;
        let selections = self.history.node(c).after.get();
        self.history.moved_down(c);
        self.log.try_commit();
        self.compact_if_due();
        Some(UndoResult { edits, selections })
    }

    pub fn can_undo(&self) -> bool {
        self.history.current != self.history.root
    }

    pub fn can_redo(&self) -> bool {
        self.history.redo_target(self.history.current).is_some()
    }

    /// The branches redo can take from the current node (its children, oldest first).
    pub fn undo_branches(&self) -> Vec<UndoBranch> {
        let cur = self.history.current;
        let target = self.history.redo_target(cur);
        self.history.children(cur).into_iter().map(|c| self.branch_info(c, target == Some(c))).collect()
    }

    /// The alternatives to the current node: its siblings including itself (children of
    /// its parent; empty at the root). Reach one with [`Buffer::goto`].
    pub fn sibling_branches(&self) -> Vec<UndoBranch> {
        let cur = self.history.current;
        if cur == self.history.root {
            return Vec::new();
        }
        let p = self.history.node(cur).parent;
        self.history.children(p).into_iter().map(|c| self.branch_info(c, c == cur)).collect()
    }

    fn branch_info(&self, c: u64, marked: bool) -> UndoBranch {
        let n = self.history.node(c);
        let mut preview = String::new();
        for r in n.runs.clone() {
            if preview.chars().count() >= 60 {
                break;
            }
            let run = &self.log.runs[r as usize];
            preview.push_str(if run.is_insert() { "+" } else { "-" });
            match self.log.text(r) {
                Ok(t) => {
                    for ch in t.chars().take(40) {
                        match ch {
                            '\n' => preview.push('⏎'),
                            '\t' => preview.push('→'),
                            c if c.is_control() => preview.push('·'),
                            c => preview.push(c),
                        }
                    }
                }
                Err(_) => preview.push('…'),
            }
            preview.push(' ');
        }
        let preview = preview.trim_end().to_string();
        let first = (n.runs.start < n.runs.end).then(|| self.log.runs[n.runs.start as usize]);
        UndoBranch {
            node: UndoNodeId(c),
            preview,
            author: first.map_or(Author::Human, |r| self.log.author(&r)),
            group: first.map_or_else(GroupId::default, |r| r.group),
            time_ms: first.map_or(0, |r| r.time_ms),
            marked,
            redo_steps: {
                let mut k = 1;
                let mut x = c;
                while let Some(y) = self.history.redo_target(x) {
                    k += 1;
                    x = y;
                }
                k
            },
        }
    }

    /// Redo into the `i`-th branch of [`Buffer::undo_branches`] (making it the redo choice).
    pub fn switch_branch(&mut self, i: usize) -> Option<UndoResult> {
        let c = *self.history.children(self.history.current).get(i)?;
        self.redo_into(c)
    }

    /// Move to any node of the undo tree: undo up to the common ancestor, then redo down.
    /// `None` when the node is not in memory.
    pub fn goto(&mut self, target: UndoNodeId) -> Option<UndoResult> {
        let t = target.0;
        self.history.get(t)?;
        let top = self.history.lca(self.history.current, t);
        let mut edits = Vec::new();
        let mut selections = None;
        while self.history.current != top {
            let r = self.undo()?;
            edits.extend(r.edits);
            selections = r.selections;
        }
        let mut path = Vec::new();
        let mut x = t;
        while x != self.history.current {
            path.push(x);
            x = self.history.node(x).parent;
        }
        for c in path.into_iter().rev() {
            let r = self.redo_into(c)?;
            edits.extend(r.edits);
            selections = r.selections;
        }
        Some(UndoResult { edits, selections })
    }

    /// The node of the undo tree the buffer is at.
    pub fn current_undo_node(&self) -> UndoNodeId {
        UndoNodeId(self.history.current)
    }

    /// The parent of an undo node (`None` for the root or an evicted node).
    pub fn undo_parent(&self, node: UndoNodeId) -> Option<UndoNodeId> {
        let n = self.history.get(node.0)?;
        (node.0 != self.history.root).then_some(UndoNodeId(n.parent))
    }

    /// Every undo node in memory.
    pub fn undo_nodes(&self) -> Vec<UndoNodeId> {
        self.history.ids().map(UndoNodeId).collect()
    }

    /// Begin an explicit transaction: every edit until the matching
    /// [`Buffer::end_transaction`] becomes one undo step. Nests.
    pub fn start_transaction(&mut self) {
        if self.history.depth == 0 {
            self.history.break_group();
            self.history.explicit_open = false;
        }
        self.history.depth += 1;
    }

    pub fn end_transaction(&mut self) {
        if self.history.depth > 0 {
            self.history.depth -= 1;
            if self.history.depth == 0 {
                self.history.explicit_open = false;
                self.history.break_group();
            }
        }
    }

    /// Force the next edit to start a new undo step.
    pub fn break_undo_group(&mut self) {
        self.history.break_group();
    }

    /// How long consecutive typing keeps merging (default 300 ms).
    pub fn set_undo_merge_timeout(&mut self, d: Duration) {
        self.history.merge_timeout = d;
    }

    /// Drop all undo/redo history (the op log and attribution are kept; the text of ops
    /// only the history needed is released).
    pub fn clear_history(&mut self) {
        self.log.seal();
        self.log.try_commit();
        let ids: Vec<u64> = self.history.ids().collect();
        for id in ids {
            let log = &mut self.log;
            // Pending runs keep their text until committed (`OpLog::needs_text`).
            self.history.for_each_held(id, |r| log.evict_text(r));
        }
        let t = self.history.merge_timeout;
        let budget = self.history.budget;
        self.history = History::new(self.state_id);
        // No transaction is left behind an echo run (until the next sharing).
        self.lenient_undo = self.merger.is_some();
        self.history.merge_timeout = t;
        self.history.budget = budget;
        self.history.journal_on = !self.log.holds.is_empty();
    }

    /// Limit the memory used by undo/redo (approximate bytes; default 64 MiB). When
    /// over budget the least recently visited branches are dropped first, then the
    /// oldest steps (the current step is always kept). If the saved state is dropped the
    /// buffer stays dirty until next save.
    pub fn set_undo_budget(&mut self, bytes: usize) {
        self.history.budget = bytes;
        self.enforce_undo_budget();
    }

    /// See [`Buffer::set_undo_budget`].
    pub fn undo_budget(&self) -> usize {
        self.history.budget
    }

    /// Approximate bytes currently held by undo/redo history: tree nodes, selections, the
    /// run records and text of their transactions, and the text kept for a consumer
    /// (sink / `take_committed`) that has not received it yet. Retention rule: op text is
    /// kept only while a live undo node needs it, or while it is pending, or — with a
    /// consumer attached — committed but not handed out; all of it is counted here, and
    /// the undo budget is enforced against this number.
    pub fn history_bytes(&self) -> usize {
        self.history.bytes + self.log.retained_bytes()
    }

    fn enforce_undo_budget(&mut self) {
        if !self.log.holds.is_empty() {
            return; // pending ops must keep their text; enforced after the commit
        }
        while self.history.bytes + self.log.retained_bytes() > self.history.budget {
            let Some((state, runs, held)) = self.history.evict_one() else { break };
            for r in runs.chain(held) {
                if (r as usize) < self.log.len() {
                    self.log.evict_text(r);
                }
            }
            if self.saved_state_id == Some(state) {
                // The saved state can no longer be reached by undo.
                self.saved_state_id = None;
            }
        }
        self.compact_if_due();
    }

    /// Bound the op log's run metadata (see `OpLog::compact`): amortised O(1) per run.
    /// Keeps the runs of live undo nodes, the runs the attribution map refers to and a
    /// window of the newest runs worth an eighth of the undo budget; the trigger grows
    /// with what survived, so the cost of one compaction (runs + attribution segments +
    /// nodes) is paid for by the runs recorded since the last one.
    fn compact_if_due(&mut self) {
        if !self.log.holds.is_empty() || self.log.len() < self.log.next_compact {
            return;
        }
        let n = self.log.len();
        let mut keep = vec![false; n];
        for id in self.history.ids() {
            self.history.for_each_held(id, |r| keep[r as usize] = true);
        }
        self.attr.for_each(&mut |_, s| {
            if s.run != attr::BASE {
                keep[s.run as usize] = true;
            }
        });
        let window = self.log.compact_window.unwrap_or((self.history.budget / 8 / std::mem::size_of::<crate::oplog::log::Run>()).max(64));
        if let Some(lower) = self.log.compact(&mut keep, window) {
            self.history.remap_runs(&lower);
            self.attr.remap_runs(&|r| lower[r as usize]);
        }
        let kept = self.log.len();
        self.log.next_compact = kept + (kept / 2).max(window / 2).max(self.log.min_compact) + self.attr.segments() / 2;
    }

    /// Test hook: compact the op log after `min_runs` new runs, keeping a window of
    /// `window` unreferenced runs (default: 4096 runs, an eighth of the undo budget), so
    /// model tests exercise compaction in short sessions.
    #[doc(hidden)]
    pub fn set_compaction(&mut self, min_runs: usize, window: Option<usize>) {
        self.log.min_compact = min_runs.max(1);
        self.log.compact_window = window;
        self.log.next_compact = self.log.len() + self.log.min_compact;
    }

    /// Number of undo steps available.
    pub fn undo_depth(&self) -> usize {
        self.history.undo_depth()
    }

    /// Number of redo steps available (following the most recently used branch).
    pub fn redo_depth(&self) -> usize {
        self.history.redo_depth()
    }

    /// The state id of the current text and of the last save (`None`: unreachable).
    pub fn state_ids(&self) -> (u64, Option<u64>) {
        (self.state_id, self.saved_state_id)
    }

    // ---------------------------------------------------------------- op log

    /// Identity of this buffer for an [`OpSink`].
    pub fn doc_key(&self) -> DocKey {
        DocKey(self.id)
    }

    /// The document's path-independent identity (random for a new buffer).
    pub fn document_id(&self) -> DocumentId {
        self.document_id
    }

    /// Adopt a persisted document identity. Only before the first edit (returns false and
    /// changes nothing afterwards): ops already recorded belong to the old identity.
    pub fn set_document_id(&mut self, id: DocumentId) -> bool {
        if self.log.len() > 0 {
            return false;
        }
        self.document_id = id;
        true
    }

    /// The replica of this editing session: every op this buffer records has it.
    pub fn replica(&self) -> ReplicaId {
        self.log.own_replica()
    }

    /// Whether `id` names a committed, pending, discarded or unknown op of this log.
    pub fn op_status(&self, id: OpId) -> OpStatus {
        self.log.status(id)
    }

    /// The latest committed unit op (what a journal may reference; [`Buffer::frontier`]
    /// can name pending ops).
    pub fn committed_frontier(&self) -> Frontier {
        self.log.committed_frontier()
    }

    /// Deliver committed ops to `sink` from now on (ops committed earlier are not
    /// delivered to it), in batches at [`Buffer::flush_ops`] and [`Buffer::commit`] only;
    /// see [`OpSink`] for the contract. While a sink (or a [`Buffer::take_committed`]
    /// puller) is attached, the text of ops not handed out yet is kept even if the undo
    /// budget drops their history. Without either, committing costs nothing.
    pub fn set_op_sink(&mut self, sink: Option<Box<dyn OpSink>>) {
        self.log.set_sink(sink);
    }

    /// Seal the growing op run, commit every op that can be committed and deliver the
    /// undelivered ones to the sink as one batch. The journal calls this on its timer;
    /// typing alone keeps the last run open and never calls the sink.
    pub fn flush_ops(&mut self) {
        self.log.flush();
        self.log.deliver();
    }

    /// Seal the growing run and take the committed ops not handed out yet (to the sink
    /// or by an earlier call), borrowed: nothing is copied until the caller encodes them
    /// ([`encode_ref`](crate::oplog::encode_ref)). Shares the delivery cursor with the sink.
    pub fn take_committed(&mut self) -> CommittedOps<'_> {
        self.log.set_pulled();
        self.log.evict_deferred();
        self.log.flush();
        let range = self.log.take_range();
        CommittedOps::new(&self.log, range)
    }

    /// The latest unit op (empty: no ops since the base text).
    pub fn frontier(&self) -> Frontier {
        self.log.frontier()
    }

    /// Every op run in memory, committed and pending, in log order.
    pub fn ops(&self) -> Result<Vec<Op>, LogError> {
        (0..self.log.len() as u32).map(|i| self.log.materialize(i)).collect()
    }

    /// Op runs `start..` (e.g. the pending ones: `ops_from(committed_ops())`).
    pub fn ops_from(&self, start: usize) -> Result<Vec<Op>, LogError> {
        (start.min(self.log.len()) as u32..self.log.len() as u32).map(|i| self.log.materialize(i)).collect()
    }

    /// Whether any op of `group` is in this buffer's log: O(1).
    pub fn has_group(&self, group: GroupId) -> bool {
        self.log.has_group(group)
    }

    /// The distinct groups in the log with the author of their first op, in log order:
    /// O(groups), from an index maintained incrementally.
    pub fn groups(&self) -> Vec<(GroupId, Author)> {
        self.log.groups().collect()
    }

    /// Number of committed op runs (the first `n` of [`Buffer::ops`]).
    pub fn committed_ops(&self) -> usize {
        self.log.committed
    }

    pub fn op_log_stats(&self) -> OpLogStats {
        self.log.stats()
    }

    /// The document at `frontier` (any unit op of this log, or empty for the base text),
    /// rebuilt from the current text by inverting the later ops: O(later ops · log n).
    pub fn version_at(&self, frontier: &Frontier) -> Result<Rope, LogError> {
        let (stop_run, keep_units) = match frontier.as_slice() {
            [] if self.log.compacted_since(None) => return Err(LogError::Evicted),
            [] => (0u32, 0u32),
            [id] => {
                // Compacted ops (or later ones) are no longer in memory to invert.
                if self.log.compacted_since(Some(id.seq)) && id.replica == self.log.own_replica() {
                    return Err(LogError::Evicted);
                }
                let (r, u) = self.log.find(*id).ok_or(LogError::UnknownOp(*id))?;
                (r, u + 1)
            }
            [first, ..] => return Err(LogError::UnknownOp(*first)),
        };
        let mut rope = self.rope.clone();
        for i in (stop_run..self.log.len() as u32).rev() {
            let from = if i == stop_run { keep_units } else { 0 };
            if from >= self.log.runs[i as usize].len {
                continue;
            }
            let (pos, del, text) = self.log.undo_units(i, from)?;
            if del > 0 {
                rope.remove(pos as usize..(pos + del) as usize);
            }
            if !text.is_empty() {
                rope.insert(pos as usize, &text);
            }
        }
        Ok(rope)
    }

    // ---------------------------------------------------------------- attribution

    fn source(&self, seg: Seg) -> AttrSource {
        if seg.run == attr::BASE {
            return AttrSource::Base;
        }
        let r = &self.log.runs[seg.run as usize];
        AttrSource::Op { id: self.log.op_id(seg.run, seg.unit), author: self.log.author(r), group: r.group, time_ms: r.time_ms }
    }

    /// Which op produced the char at byte `offset` (`None` at or past the end).
    pub fn attribution_at(&self, offset: usize) -> Option<Attribution> {
        if offset >= self.rope.len_bytes() {
            return None;
        }
        let c = self.rope.byte_to_char(self.clip_offset(offset)) as u64;
        let (seg, start) = self.attr.seg_at(c)?;
        let mut s = seg;
        if s.run != attr::BASE {
            s.unit += (c - start) as u32;
        }
        Some(self.source(s))
    }

    /// Attribution of the chars in a byte range, as maximal runs: adjacent chars from
    /// consecutive unit ops of the same run are reported once, with the id of the first
    /// one (char `k` of a reported range has seq `id.seq + k`). Chars of one run whose
    /// units are not consecutive (the text between them was deleted) are separate ranges.
    pub fn attribution_runs(&self, range: Range<usize>) -> std::vec::IntoIter<(Range<usize>, Attribution)> {
        let s = self.rope.byte_to_char(self.clip_offset(range.start)) as u64;
        let e = self.rope.byte_to_char(self.clip_offset(range.end.min(self.rope.len_bytes()))) as u64;
        let mut segs: Vec<(u64, Seg)> = Vec::new();
        self.attr.for_each_in(s, e, &mut |at, seg| {
            if let Some((_, last)) = segs.last_mut()
                && last.run == seg.run
                && (seg.run == attr::BASE || last.unit as u64 + last.chars == seg.unit as u64)
            {
                last.chars += seg.chars;
                return;
            }
            segs.push((at, seg));
        });
        let out: Vec<(Range<usize>, Attribution)> = segs
            .into_iter()
            .map(|(at, seg)| {
                let a = self.rope.char_to_byte(at as usize);
                let b = self.rope.char_to_byte((at + seg.chars) as usize);
                (a..b, self.source(seg))
            })
            .collect();
        out.into_iter()
    }

    /// Summary of row `row` for a gutter: O(log n + runs on the line).
    pub fn line_attribution(&self, row: u32) -> LineAttribution {
        let a = self.line_start(row);
        let b = a + self.line_len(row);
        let s = self.rope.byte_to_char(a) as u64;
        let e = self.rope.byte_to_char(b) as u64;
        let mut out = LineAttribution::default();
        let mut last_run = NONE;
        let mut latest: Option<(u64, u32, Seg)> = None;
        self.attr.for_each_in(s, e, &mut |_, seg| {
            if seg.run != last_run {
                out.runs += 1;
                last_run = seg.run;
            }
            if seg.run == attr::BASE {
                out.has_base = true;
                return;
            }
            let r = &self.log.runs[seg.run as usize];
            let au = self.log.author(r);
            if !out.authors.contains(&au) {
                out.authors.push(au);
            }
            let key = (r.time_ms, seg.run);
            if latest.is_none_or(|(t, run, _)| key > (t, run)) {
                latest = Some((r.time_ms, seg.run, seg));
            }
        });
        out.latest = latest.map(|(_, _, seg)| self.source(seg));
        out
    }

    fn ranges_where(&self, f: impl Fn(&crate::oplog::log::Run) -> bool) -> Vec<Range<usize>> {
        let mut chars: Vec<Range<u64>> = Vec::new();
        self.attr.for_each(&mut |at, seg| {
            if seg.run == attr::BASE || !f(&self.log.runs[seg.run as usize]) {
                return;
            }
            match chars.last_mut() {
                Some(r) if r.end == at => r.end = at + seg.chars,
                _ => chars.push(at..at + seg.chars),
            }
        });
        chars
            .into_iter()
            .map(|r| self.rope.char_to_byte(r.start as usize)..self.rope.char_to_byte(r.end as usize))
            .collect()
    }

    /// Current byte ranges of text produced by group `group` (O(attribution runs)).
    pub fn ranges_of_group(&self, group: GroupId) -> Vec<Range<usize>> {
        self.ranges_where(|r| r.group == group)
    }

    /// Current byte ranges of text produced by `author` (O(attribution runs)).
    pub fn ranges_of_author(&self, author: Author) -> Vec<Range<usize>> {
        let Some(ix) = self.log.author_index(author) else { return Vec::new() };
        self.ranges_where(|r| r.author == ix)
    }

    /// (attribution segments, heap bytes of the attribution map).
    pub fn attribution_stats(&self) -> (usize, usize) {
        (self.attr.segments(), self.attr.heap_bytes())
    }

    // ---------------------------------------------------------------- selective revert

    /// Undo one group (an agent run, an LSP rename) on its own, keeping later edits:
    /// computes the inverse of the group's ops in current coordinates and applies it as
    /// a new undoable transaction authored by the current context. Fails, changing
    /// nothing, when later ops depend on the group (see [`crate::oplog::RevertConflict`]).
    pub fn revert_group(&mut self, group: GroupId) -> Result<Vec<TextEdit>, RevertError> {
        self.group_in_reach(group)?;
        self.log.seal();
        let in_set = revert::closure(&self.log, &|i| self.log.runs[i as usize].group == group);
        self.revert_set(&in_set)
    }

    /// [`Buffer::revert_group`] for the transaction of one undo node.
    pub fn revert_transaction(&mut self, node: UndoNodeId) -> Result<Vec<TextEdit>, RevertError> {
        let runs = self.history.get(node.0).ok_or(RevertError::NotFound)?.runs.clone();
        if runs.is_empty() {
            return Err(RevertError::NotFound);
        }
        self.log.seal();
        let in_set = revert::closure(&self.log, &|i| runs.contains(&i));
        self.revert_set(&in_set)
    }

    /// What [`Buffer::revert_group`] would report, without changing anything: `Ok` when it
    /// would succeed now (so a multi-document revert can validate every document first).
    pub fn check_revert_group(&mut self, group: GroupId) -> Result<(), RevertError> {
        self.group_in_reach(group)?;
        self.log.seal();
        let in_set = revert::closure(&self.log, &|i| self.log.runs[i as usize].group == group);
        match revert::plan(&self.log, &in_set, self.rope.len_chars() as u64)? {
            Ok(_) => Ok(()),
            Err(conflicts) => Err(RevertError::Conflicts(self.revert_conflicts(conflicts))),
        }
    }

    /// A group some of whose ops the log compacted away cannot be reverted exactly; one
    /// with no ops left after a compaction may have had some (`Evicted`, not `NotFound`).
    fn group_in_reach(&self, group: GroupId) -> Result<(), RevertError> {
        match self.log.group_first_seq(group) {
            Some(s) if self.log.compacted_since(Some(s)) => Err(RevertError::Evicted),
            None if self.log.group_maybe_compacted(group) => Err(RevertError::Evicted),
            _ => Ok(()),
        }
    }

    fn revert_conflicts(&self, conflicts: Vec<revert::ConflictAt>) -> Vec<RevertConflict> {
        conflicts
            .into_iter()
            .map(|c| {
                let r = &self.log.runs[c.run as usize];
                RevertConflict {
                    range: self.rope.char_to_byte(c.chars.start as usize)..self.rope.char_to_byte(c.chars.end as usize),
                    op: self.log.op_id(c.run, 0),
                    author: self.log.author(r),
                    group: r.group,
                }
            })
            .collect()
    }

    /// The revert pieces of a plan as the material of changes (byte range, text, origins,
    /// attribution): inverse ops of origin `kind`.
    fn revert_material(&self, pieces: &[revert::Piece], kind: OriginKind) -> Result<Vec<RevertMat>, RevertError> {
        let mut ps: Vec<RevertMat> = Vec::with_capacity(pieces.len());
        let mut all_segs = Vec::new();
        for p in pieces {
            match *p {
                revert::Piece::Delete { at, chars, run, unit } => {
                    let a = self.rope.char_to_byte(at as usize);
                    let b = self.rope.char_to_byte((at + chars) as usize);
                    ps.push(RevertMat { range: a..b, text: None, off: 0..0, del: Origin::of(kind, run, unit), ins: Origin::EDIT, segs: Vec::new() });
                }
                revert::Piece::Insert { at, chars, run, off } => {
                    let a = self.rope.char_to_byte(at as usize);
                    let text = self.log.text_shared(run).map_err(|_| RevertError::Evicted)?;
                    let s = text.as_str();
                    let b0 = s.char_indices().nth(off as usize).map_or(s.len(), |(b, _)| b);
                    let b1 = s.char_indices().nth((off + chars) as usize).map_or(s.len(), |(b, _)| b);
                    self.log.segs(run, &mut all_segs);
                    let segs = slice_segs(&all_segs, off, chars);
                    let r = &self.log.runs[run as usize];
                    let unit = if r.kind == RunKind::DelB { r.len as u64 - off - chars } else { off } as u32;
                    ps.push(RevertMat { range: a..a, text: Some(text), off: b0..b1, del: Origin::EDIT, ins: Origin::of(kind, run, unit), segs });
                }
            }
        }
        Ok(ps)
    }

    fn revert_set(&mut self, in_set: &[bool]) -> Result<Vec<TextEdit>, RevertError> {
        let plan = revert::plan(&self.log, in_set, self.rope.len_chars() as u64)?;
        let pieces = match plan {
            Ok(p) => p,
            Err(conflicts) => return Err(RevertError::Conflicts(self.revert_conflicts(conflicts))),
        };
        self.apply_revert_transaction(&pieces)
    }

    /// Apply revert pieces as a new undoable transaction authored by the current context.
    fn apply_revert_transaction(&mut self, pieces: &[revert::Piece]) -> Result<Vec<TextEdit>, RevertError> {
        let ps = self.revert_material(pieces, OriginKind::Revert)?;
        // Every piece is applied, even a delete + re-insert of the same text: the revert's
        // ops must be in the log so that later reverts see them.
        if ps.is_empty() {
            return Ok(Vec::new());
        }
        let changes = RevertMat::changes(&ps);
        self.history.break_group();
        self.history.depth = 0;
        self.history.explicit_open = false;
        let now = Instant::now();
        let (node, group, _) = self.prepare_node(EditKind::Other, None, now);
        let lg = Logged { ctx: self.ctx, group, node };
        // Document order: pieces at the same position (one block of restored text split by
        // source run) are logged as the block's forward unit ops, however they were split.
        let out = self.apply_changes_ordered(&changes, &lg, true);
        let text_bytes: usize = out.iter().map(|e| e.old_end_byte - e.start_byte + e.new_text.len()).sum();
        let state_after = self.next_state_id;
        self.next_state_id += 1;
        self.state_id = state_after;
        self.history.finish_edit(self.log.len() as u32, text_bytes, state_after, None, now, false);
        self.history.break_group();
        self.log.try_commit();
        self.enforce_undo_budget();
        Ok(out)
    }

    /// [`Buffer::revert_transaction`] in the **lenient** mode an undo of a shared buffer
    /// uses: never a conflict. A char of the transaction that a
    /// later edit deleted is skipped; text a later edit typed inside the transaction's text
    /// stays (the transaction's chars on both sides go); text deleted by the transaction
    /// comes back before text a later edit typed at that place. With no later edits the
    /// result equals the strict revert. A new undoable transaction, like the strict one.
    pub fn revert_transaction_lenient(&mut self, node: UndoNodeId) -> Result<Vec<TextEdit>, RevertError> {
        let runs = self.history.get(node.0).ok_or(RevertError::NotFound)?.runs.clone();
        if runs.is_empty() {
            return Err(RevertError::NotFound);
        }
        self.log.seal();
        let in_set = revert::closure(&self.log, &|i| runs.contains(&i));
        let pieces = revert::plan_lenient(&self.log, &in_set, self.rope.len_chars() as u64)?;
        self.apply_revert_transaction(&pieces)
    }

    /// The lenient revert of `in_set` applied as inverse ops of origin `kind` (undo / redo
    /// of a shared buffer: no undo node). Returns the edits and the log runs it made.
    fn lenient_inverse(&mut self, in_set: &[bool], kind: OriginKind) -> Result<(Vec<TextEdit>, Range<u32>), RevertError> {
        let pieces = revert::plan_lenient(&self.log, in_set, self.rope.len_chars() as u64)?;
        let ps = self.revert_material(&pieces, kind)?;
        let first = self.log.len() as u32;
        if ps.is_empty() {
            return Ok((Vec::new(), first..first));
        }
        let changes = RevertMat::changes(&ps);
        let lg = self.inverse_ctx();
        let out = self.apply_changes_ordered(&changes, &lg, true);
        Ok((out, first..self.log.len() as u32))
    }

    /// Undo in a shared buffer: the transaction's own chars only,
    /// by the lenient selective revert of it (with its undo / redo history) up to the end
    /// of the log, so later edits of other participants stay. `None` when its history is no
    /// longer in memory (compaction, undo budget). The state id is always fresh, and the
    /// selections are not restored (`selections: None`: they may sit in text that moved).
    fn shared_undo(&mut self) -> Option<UndoResult> {
        self.history.break_group();
        self.history.depth = 0;
        self.history.explicit_open = false;
        let cur = self.history.current;
        if cur == self.history.root {
            return None;
        }
        self.log.seal();
        let runs = self.history.node(cur).runs.clone();
        let in_set = self.history_set(runs.start);
        let (edits, made) = match self.lenient_inverse(&in_set, OriginKind::Undo) {
            Ok(x) => x,
            Err(e) => {
                log::warn!("undo in a shared document: {e}");
                return None;
            }
        };
        self.adopt_inverse(cur, made.clone());
        self.history.set_undone(cur, Some(made));
        let parent = self.history.node(cur).parent;
        let s = self.fresh_state();
        self.history.node_mut(parent).state = s;
        self.history.moved_up();
        self.log.try_commit();
        self.compact_if_due();
        Some(UndoResult { edits, selections: None })
    }

    /// Redo in a shared buffer: the lenient revert of the ops of the transaction's last undo.
    fn shared_redo_into(&mut self, c: u64) -> Option<UndoResult> {
        self.history.break_group();
        self.log.seal();
        let Some(undone) = self.history.undone(c).or_else(|| self.plain_undo_of(c)) else {
            log::warn!("redo in a shared document: the undo of this step is not in memory");
            return None;
        };
        let edits = if undone.is_empty() {
            // The undo changed nothing: neither does the redo.
            Vec::new()
        } else {
            // (Released below, once the redo no longer needs it.)
            let in_set = self.history_set(undone.start);
            match self.lenient_inverse(&in_set, OriginKind::Redo) {
                Ok((e, made)) => {
                    self.adopt_inverse(c, made);
                    e
                }
                Err(e) => {
                    log::warn!("redo in a shared document: {e}");
                    return None;
                }
            }
        };
        self.history.set_undone(c, None);
        let s = self.fresh_state();
        self.history.node_mut(c).state = s;
        self.history.moved_down(c);
        self.log.try_commit();
        self.compact_if_due();
        Some(UndoResult { edits, selections: None })
    }

    /// The revert set of one undo / redo step of a shared buffer: every local run from
    /// the step's first run on. The step is the latest thing the user did that is still
    /// in effect (an undo: the current transaction; a redo: the undo it reverts), so every
    /// other local run after it has no net effect (transactions undone since, undo / redo
    /// pairs, compensated rollbacks); with them in the set they cancel out in the lenient
    /// replay instead of looking like someone else's edits. Echo runs (received ops,
    /// authored by `Author::Remote`, which is reserved for them) are never in it: other
    /// participants' edits stay.
    fn history_set(&self, start: u32) -> Vec<bool> {
        (0..self.log.len()).map(|i| i >= start as usize && !matches!(self.log.author(&self.log.runs[i]), Author::Remote(_))).collect()
    }

    /// Node `node` keeps the text of the inverse ops `runs` that copied it (pieces of its
    /// runs): a later undo or redo of a shared buffer may restore from them.
    fn adopt_inverse(&mut self, node: u64, runs: Range<u32>) {
        let mut bytes = 0usize;
        for r in runs {
            let own = self.log.runs[r as usize].own_bytes as usize;
            if own > 0 {
                self.log.adopt_text(r);
                self.history.push_extra(node, r);
                bytes += own;
            }
        }
        if bytes > 0 {
            self.history.node_mut(node).text += bytes;
            self.history.recost(node);
        }
    }

    /// The runs of the last undo of node `c` made while the buffer was not shared (plain
    /// inverse ops: origin `Undo` of one of its runs, contiguous at the end of the log's
    /// last such group).
    fn plain_undo_of(&self, c: u64) -> Option<Range<u32>> {
        let runs = self.history.node(c).runs.clone();
        let is_undo = |i: usize| {
            let r = &self.log.runs[i];
            r.origin.kind == OriginKind::Undo && runs.contains(&r.origin.run)
        };
        let end = (0..self.log.len()).rev().find(|&i| is_undo(i))? + 1;
        let mut start = end - 1;
        while start > 0 && is_undo(start - 1) {
            start -= 1;
        }
        Some(start as u32..end as u32)
    }

    /// A new state id for the current text (not any saved or undo state).
    fn fresh_state(&mut self) -> u64 {
        let s = self.next_state_id;
        self.next_state_id += 1;
        self.state_id = s;
        s
    }

    // ---------------------------------------------------------------- collaboration

    /// Start sharing: the merger is created with floor = the
    /// current text, an empty graph and an empty frontier. Seals and commits the open run
    /// first. `Busy` while an atomic hold is open (its pending ops are in the text but would
    /// be neither in the floor nor in the graph). A no-op when already shared.
    pub fn collab_begin(&mut self) -> Result<(), MergeError> {
        if self.merger.is_some() {
            return Ok(());
        }
        if !self.log.holds.is_empty() {
            return Err(MergeError::Busy);
        }
        self.log.flush();
        self.history.break_group();
        self.log.collab = Some(Vec::new());
        self.merger = Some(Box::new(Merger::new(self.rope.len_chars() as u64)));
        self.lenient_undo = true;
        Ok(())
    }

    /// A guest's start: `floor` and `floor_chars` (the document length at
    /// the floor) and `tail`, the wire ops after the floor in the host's storage order. The
    /// text must already be the snapshot text (floor + tail). The walker is built and
    /// checked against the text; on any error the buffer is not shared.
    pub fn collab_begin_from(&mut self, floor: Option<OpId>, floor_chars: u64, tail: &[Op]) -> Result<(), MergeError> {
        if self.merger.is_some() {
            return Err(MergeError::Invalid("the document is already shared"));
        }
        if !self.log.holds.is_empty() {
            return Err(MergeError::Busy);
        }
        let m = Merger::from_tail(floor, floor_chars, tail, self.replica(), self.rope.len_chars() as u64)?;
        self.log.flush();
        self.history.break_group();
        self.log.collab = Some(Vec::new());
        self.merger = Some(Box::new(m));
        self.lenient_undo = true;
        Ok(())
    }

    /// Stop sharing: the merge state is dropped (the log, history and text stay).
    pub fn collab_end(&mut self) {
        self.merger = None;
        self.log.collab = None;
        self.log.collab_echo = false;
    }

    pub fn is_shared(&self) -> bool {
        self.merger.is_some()
    }

    /// An atomic hold or an explicit transaction is open: the text holds edits the graph
    /// does not have yet, so it is not the graph's state (a snapshot or a convergence hash
    /// taken now would be wrong) and [`Buffer::apply_remote`] would answer `Busy`. The
    /// collaboration layer waits for the end of the turn.
    pub fn collab_busy(&self) -> bool {
        !self.log.holds.is_empty() || self.history.depth > 0
    }

    /// The graph frontier (wire op ids; what travels). Not [`Buffer::frontier`], the log's.
    pub fn collab_frontier(&self) -> Frontier {
        match (&self.merger, self.log.collab.as_ref().and_then(|c| c.last())) {
            (None, _) => Frontier::empty(),
            // Committed local runs the merger has not taken yet: the last one is the head.
            (Some(_), Some(op)) => Frontier::one(op.last_id()),
            (Some(m), None) => m.frontier(),
        }
    }

    /// Hand the local runs committed since the last call to the merger (in order; their
    /// parents are the graph frontier).
    fn collab_drain(&mut self) {
        let Some(m) = self.merger.as_mut() else { return };
        let Some(ops) = self.log.collab.as_mut().map(std::mem::take) else { return };
        for op in ops {
            m.local(op);
        }
    }

    /// Seal the open run, commit, and return the local wire ops produced since the last
    /// call, in order (what a guest sends). Empty while an atomic hold is open.
    pub fn collab_take_local(&mut self) -> Vec<Op> {
        if self.merger.is_none() || !self.log.holds.is_empty() {
            return Vec::new();
        }
        self.log.flush();
        self.collab_drain();
        self.merger.as_mut().map(|m| m.take_local()).unwrap_or_default()
    }

    /// Storage index one past the last graph run (after sealing and committing).
    pub fn collab_index(&mut self) -> u64 {
        if self.merger.is_none() {
            return 0;
        }
        if self.log.holds.is_empty() {
            self.log.flush();
        }
        self.collab_drain();
        self.merger.as_ref().map_or(0, |m| m.index())
    }

    /// The graph runs with storage index in `from..collab_index()`, in storage order (what
    /// the host relays; it skips the runs of the receiving guest's replica). Call after
    /// [`Buffer::collab_index`], which hands the merger the local runs committed since.
    pub fn collab_ops_since(&self, from: u64) -> Result<Vec<Op>, MergeError> {
        self.merger.as_ref().ok_or(MergeError::Invalid("the document is not shared"))?.ops_since(from)
    }

    /// The floor, the document length at the floor, and every graph run after it (a
    /// snapshot's tail). Call after [`Buffer::collab_index`], at the instant the text is
    /// taken.
    pub fn collab_tail(&self) -> (Option<OpId>, u64, Vec<Op>) {
        self.merger.as_ref().map_or((None, self.rope.len_chars() as u64, Vec::new()), |m| m.tail())
    }

    /// The host's floor choice: the last unit of the latest critical run stored
    /// before `stable` (the minimum storage index every participant acknowledged).
    pub fn collab_floor_candidate(&mut self, stable: u64) -> Option<OpId> {
        self.collab_index();
        self.merger.as_ref()?.critical_before(stable)
    }

    /// Integrate wire ops of other replicas (causally ordered; 5.6). Returns the text edits
    /// in application order, exactly like an edit made by a tool (sequential coordinates).
    /// Each op is recorded in the log as an echo run authored by `Author::Remote(replica)`
    /// in a local group mapped from its own. All-or-nothing up to the failing op: the ops
    /// before it stay applied and the caller resynchronises the document.
    pub fn apply_remote(&mut self, ops: &[Op]) -> Result<Vec<TextEdit>, MergeError> {
        if self.merger.is_none() {
            return Err(MergeError::Invalid("the document is not shared"));
        }
        if !self.log.holds.is_empty() || self.history.depth > 0 {
            return Err(MergeError::Busy);
        }
        // No remote integration inside a local run: seal, commit, end the merge group.
        self.log.flush();
        self.history.break_group();
        self.collab_drain();
        let own = self.replica();
        let now = now_ms();
        let mut out = Vec::new();
        let mut changed = false;
        let mut res = Ok(());
        let first_echo = self.log.len();
        self.log.collab_echo = true;
        for op in ops {
            let doc_chars = self.rope.len_chars() as u64;
            let m = self.merger.as_mut().expect("shared");
            match m.integrate(op, own, doc_chars) {
                Ok(None) => {}
                Ok(Some(pieces)) => {
                    let group = m.map_group(op.id.replica, op.group);
                    let ctx = EditContext { author: Author::Remote(op.id.replica), group: Some(group) };
                    let lg = Logged { ctx, group, node: NO_NODE };
                    out.extend(self.apply_echo(op, &pieces, &lg, now));
                    changed = true;
                }
                Err(e) => {
                    res = Err(e);
                    break;
                }
            }
        }
        // Echo runs commit now (never as local ops). They belong to no undo node: their
        // text goes as soon as no consumer (journal) needs it, like an evicted node's.
        self.log.seal();
        self.log.try_commit();
        self.log.collab_echo = false;
        for i in first_echo..self.log.len() {
            self.log.evict_text(i as u32);
        }
        if changed {
            let s = self.fresh_state();
            let cur = self.history.current;
            self.history.node_mut(cur).state = s;
            self.enforce_undo_budget();
        }
        res.map(|_| out)
    }

    /// Apply the pieces of one wire op to the rope as echo runs.
    fn apply_echo(&mut self, op: &Op, pieces: &[Piece], lg: &Logged, now: u64) -> Vec<TextEdit> {
        let mut out = Vec::with_capacity(pieces.len());
        for p in pieces {
            let (cs, del, text) = match *p {
                Piece::Insert { pos } => (pos, 0, op.text()),
                Piece::Delete { pos, len } => (pos, len, ""),
            };
            let start = self.rope.char_to_byte(cs as usize);
            let start_point = self.offset_to_point(start);
            let start_lsp = self.offset_to_lsp(start);
            let old = self.prim(cs, del, text, None, Some((lg, Origin::EDIT, Origin::EDIT, now)));
            let new_end = start + text.len();
            out.push(TextEdit {
                start_byte: start,
                old_end_byte: start + old.bytes,
                new_end_byte: new_end,
                start_point,
                old_end_point: old.extend_point(start_point),
                new_end_point: self.offset_to_point(new_end),
                start_lsp,
                old_end_lsp: old.extend_lsp(start_lsp),
                new_text: text.to_string(),
            });
        }
        self.bumped(&out);
        out
    }

    /// Drop graph ops at or before `floor` (a wire op id every participant has: the last
    /// unit of a stable critical run). Refused (`Invalid`) when `floor` is not a
    /// version that every op stored before it leads to and every op stored after it
    /// descends from.
    pub fn collab_set_floor(&mut self, floor: OpId) -> Result<(), MergeError> {
        if self.merger.is_none() {
            return Err(MergeError::Invalid("the document is not shared"));
        }
        if self.log.holds.is_empty() {
            self.log.flush();
        }
        self.collab_drain();
        self.merger.as_mut().expect("shared").set_floor(floor)
    }

    /// Graph runs, units, walker records, floor (zeros when not shared).
    pub fn collab_stats(&self) -> CollabStats {
        self.merger.as_ref().map(|m| m.stats()).unwrap_or_default()
    }

    /// Consistency check of every structure (tests): undo tree links and budget totals,
    /// attribution length equals the text length.
    #[doc(hidden)]
    pub fn debug_check(&self) -> Result<(), String> {
        self.history.check()?;
        self.log.check_groups()?;
        self.log.check_text()?;
        let mut in_node = vec![false; self.log.len()];
        for id in self.history.ids() {
            self.history.for_each_held(id, |r| in_node[r as usize] = true);
        }
        self.log.check_retention(&in_node)?;
        if self.attr.len_chars() != self.rope.len_chars() as u64 {
            return Err(format!("attribution covers {} chars, text has {}", self.attr.len_chars(), self.rope.len_chars()));
        }
        if self.history.node(self.history.current).state != self.state_id {
            return Err("current node state differs from the buffer state".into());
        }
        if let Some(m) = &self.merger {
            // Local runs committed but not handed to the merger yet, and runs not committed
            // yet (open, held), are in the text only.
            let taken: i64 = self.log.collab.iter().flatten().map(|op| if op.is_insert() { op.len as i64 } else { -(op.len as i64) }).sum();
            let open: i64 = self.log.runs[self.log.committed..].iter().map(|r| if r.is_insert() { r.len as i64 } else { -(r.len as i64) }).sum();
            let pending = taken + open;
            m.check((self.rope.len_chars() as i64 - pending) as u64)?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- checkpoints

    /// Remember the complete editing state (text, undo tree position, saved state) so
    /// that [`Buffer::restore`] can return to it exactly. Cheap: the rope is shared and of
    /// the history only the current node's mutable fields are copied. Ops recorded after a
    /// plain checkpoint commit as usual; a restore then appends compensating
    /// [`OpOrigin::Rollback`] ops. Use [`Buffer::begin_atomic`] to hold them back instead.
    pub fn checkpoint(&self) -> Checkpoint {
        self.log.seal_floor_here();
        let h = &self.history;
        let cur = h.node(h.current);
        Checkpoint {
            buffer: self.id,
            rope: self.rope.clone(),
            state_id: self.state_id,
            next_state_id: self.next_state_id,
            saved_state_id: self.saved_state_id,
            line_ending: self.line_ending,
            current: h.current,
            root: h.root,
            next_node: h.next_id(),
            alive: h.alive,
            journal_len: h.journal.len(),
            cur_runs_end: self.log.seq_at(cur.runs.end as usize),
            cur_state: cur.state,
            cur_before: cur.before.clone(),
            cur_after: cur.after.clone(),
            cur_kind: cur.kind,
            cur_text: cur.text,
            cur_mru: cur.mru,
            depth: h.depth,
            explicit_open: h.explicit_open,
            force_break: h.force_break,
            after_pending: h.after_pending,
            last_time: h.last_time,
            runs: self.log.seq_at(self.log.len()),
            truncations: self.log.truncations.len(),
            hold: None,
        }
    }

    /// Start an all-or-nothing edit: a checkpoint, and every op recorded from now on stays
    /// *pending* (not committed, not delivered to the sink) until [`Buffer::commit`] with
    /// this checkpoint; [`Buffer::restore`] drops them from the log as if they never
    /// happened, and also rolls back redo choices made in between.
    pub fn begin_atomic(&mut self) -> Checkpoint {
        self.log.flush();
        let token = self.log.new_hold();
        self.history.journal_on = true;
        let mut cp = self.checkpoint();
        cp.hold = Some(token);
        cp
    }

    /// Commit the ops recorded since `cp` ([`Buffer::begin_atomic`]); a no-op for a plain
    /// checkpoint or one already committed / restored.
    pub fn commit(&mut self, cp: &Checkpoint) {
        if let Some(t) = cp.hold
            && cp.buffer == self.id
        {
            self.log.release_hold(t);
            self.after_hold_change();
            self.log.try_commit();
            self.log.deliver();
            self.enforce_undo_budget();
        }
    }

    fn after_hold_change(&mut self) {
        if self.log.holds.is_empty() {
            self.history.journal_on = false;
            self.history.journal.clear();
        }
    }

    /// Return to `cp` exactly: the text, the attribution, the undo tree (nodes created
    /// since are removed — not undoable afterwards — and the current node is what it
    /// was), the saved state (so dirty is what it was) and the line ending. Ops recorded
    /// since an atomic checkpoint are dropped from the log; committed ones are compensated
    /// by appended `Rollback` ops (the log is append-only). The version still moves
    /// FORWARD (observers see one more change: the returned `TextEdit`s, a minimal middle
    /// replacement). Fails without touching anything when the history no longer contains
    /// the checkpoint (another buffer, or nodes or op text were evicted by the undo budget
    /// in between: [`RestoreError::HistoryChanged`]).
    pub fn restore(&mut self, cp: &Checkpoint) -> Result<Vec<TextEdit>, RestoreError> {
        if cp.buffer != self.id {
            return Err(RestoreError::OtherBuffer);
        }
        let h = &self.history;
        let old_alive = h.alive - h.alive_from(cp.next_node);
        if h.root != cp.root || h.get(cp.current).is_none() || old_alive != cp.alive {
            return Err(RestoreError::HistoryChanged);
        }
        // A truncation since that cut into ops before `cp`, or a compaction that dropped ops
        // recorded since it: the log no longer holds the way back.
        if self.log.truncations[cp.truncations..].iter().any(|&(t, _)| t < cp.runs) || self.log.compacted_since(Some(cp.runs)) {
            return Err(RestoreError::HistoryChanged);
        }
        let cp_runs = self.log.index_of_seq(cp.runs);
        let cur_runs_end = self.log.index_of_seq(cp.cur_runs_end) as u32;
        // Every op since `cp` is inverted exactly (with its attribution). If the undo budget
        // evicted the text of one of them (an off-path branch created since `cp`), an exact
        // restore is impossible: refuse rather than fabricate a replacement authored by the
        // current context (it would re-attribute Base / other authors' text).
        let end = self.log.len();
        if !(cp_runs..end).all(|i| self.log.runs[i].is_insert() || self.log.has_text(i as u32)) {
            return Err(RestoreError::HistoryChanged);
        }
        self.log.seal();
        let all_pending = self.log.committed <= cp_runs;
        let mut compensated = false;
        let edits = {
            let pre_rope = self.rope.clone();
            let len_before = self.rope.len_bytes();
            let lg = self.inverse_ctx();
            let now = now_ms();
            let mut hull: Option<(usize, usize)> = None;
            let mut segs = Vec::new();
            for i in (cp_runs..end).rev() {
                let run = self.log.runs[i];
                let (del, text) = if run.is_insert() {
                    (run.len as u64, None)
                } else {
                    (0, Some(self.log.text_shared(i as u32).map_err(|_| RestoreError::HistoryChanged)?))
                };
                self.log.segs(i as u32, &mut segs);
                let s = self.rope.char_to_byte(run.pos as usize);
                let t = text.as_ref().map_or("", |t| t.as_str());
                let origin = Origin::of(OriginKind::Rollback, i as u32, 0);
                let logged = if all_pending { None } else { Some((&lg, origin, origin, now)) };
                let attr = if run.is_insert() { None } else { Some(&segs[..]) };
                let old = self.prim(run.pos, del, t, attr, logged);
                let (oe, ne) = (s + old.bytes, s + t.len());
                hull = Some(match hull {
                    None => (s, ne),
                    Some((lo, hi)) => {
                        let lo2 = if lo <= s { lo } else if lo >= oe { lo - oe + ne } else { s };
                        let hi2 = if hi <= s { hi } else if hi >= oe { hi - oe + ne } else { ne };
                        (lo2.min(s), hi2.max(ne))
                    }
                });
            }
            if all_pending {
                let own: Vec<usize> = self.log.runs[cp_runs..].iter().map(|r| r.own_bytes as usize).collect();
                self.history.forget_runs_from(cp_runs as u32, &|r| own.get(r as usize - cp_runs).copied().unwrap_or(0));
                self.log.truncate(cp_runs);
            } else {
                compensated = true;
                // The undo nodes of these ops are removed below: their text goes (once the
                // pending Rollback ops that borrow it are committed / delivered).
                for i in cp_runs..end {
                    self.log.evict_text(i as u32);
                }
            }
            match hull {
                None => Vec::new(),
                Some((lo, hi)) => {
                    let suffix = self.rope.len_bytes() - hi;
                    let old_end = len_before - suffix;
                    let old_s = pre_rope.byte_slice(lo..old_end).to_string();
                    let new_s = self.rope.byte_slice(lo..hi).to_string();
                    let p = common_prefix(&old_s, &new_s);
                    let q = common_suffix(&old_s[p..], &new_s[p..]);
                    let old_t = &old_s[p..old_s.len() - q];
                    let new_t = &new_s[p..new_s.len() - q];
                    if old_t.is_empty() && new_t.is_empty() {
                        Vec::new()
                    } else {
                        let start = lo + p;
                        let start_point = self.offset_to_point(start);
                        let start_lsp = self.offset_to_lsp(start);
                        let out = vec![TextEdit {
                            start_byte: start,
                            old_end_byte: start + old_t.len(),
                            new_end_byte: start + new_t.len(),
                            start_point,
                            old_end_point: extend_point(start_point, old_t),
                            new_end_point: self.offset_to_point(start + new_t.len()),
                            start_lsp,
                            old_end_lsp: extend_lsp(start_lsp, old_t),
                            new_text: new_t.to_string(),
                        }];
                        self.bumped(&out);
                        out
                    }
                }
            }
        };
        // The undo tree.
        let hist = &mut self.history;
        hist.set_current(cp.current);
        hist.remove_from(cp.next_node);
        if cp.hold.is_some() {
            hist.rewind_journal(cp.journal_len);
        }
        {
            let n = hist.node_mut(cp.current);
            n.runs.end = cur_runs_end;
            n.state = cp.cur_state;
            n.before = cp.cur_before.clone();
            n.after = cp.cur_after.clone();
            n.kind = cp.cur_kind;
            n.text = cp.cur_text;
            n.mru = cp.cur_mru;
        }
        hist.recost(cp.current);
        hist.depth = cp.depth;
        hist.explicit_open = cp.explicit_open;
        // Compensating ops follow the node's runs: the next edit must start a new node.
        hist.force_break = cp.force_break || compensated;
        hist.after_pending = cp.after_pending && !compensated;
        hist.last_time = cp.last_time;
        self.state_id = cp.state_id;
        self.next_state_id = self.next_state_id.max(cp.next_state_id);
        self.saved_state_id = cp.saved_state_id;
        self.line_ending = cp.line_ending;
        if let Some(t) = cp.hold {
            self.log.release_hold(t);
            self.after_hold_change();
        }
        // (The budget is enforced by the next edit: a restore leaves the tree as it was.)
        self.log.try_commit();
        Ok(edits)
    }
}

/// One change for [`Buffer::apply_changes`]: replace a byte range (original coordinates)
/// with `text`; the delete / insert ops get the given origins.
struct Change<'a> {
    range: Range<usize>,
    text: &'a str,
    del: Origin,
    ins: Origin,
    attr: Option<&'a [Seg]>,
}

impl<'a> Change<'a> {
    fn edit(range: Range<usize>, text: &'a str) -> Change<'a> {
        Change { range, text, del: Origin::EDIT, ins: Origin::EDIT, attr: None }
    }
}

/// The material of one revert change ([`Buffer::revert_material`]).
struct RevertMat {
    range: Range<usize>,
    text: Option<crate::oplog::log::Shared>,
    off: Range<usize>,
    del: Origin,
    ins: Origin,
    segs: Vec<Seg>,
}

impl RevertMat {
    fn changes(ps: &[RevertMat]) -> Vec<Change<'_>> {
        ps.iter()
            .map(|p| Change {
                range: p.range.clone(),
                text: p.text.as_ref().map_or("", |t| &t.as_str()[p.off.clone()]),
                del: p.del,
                ins: p.ins,
                attr: if p.text.is_some() { Some(&p.segs) } else { None },
            })
            .collect()
    }
}

/// Author, group and undo node of the ops being recorded.
struct Logged {
    ctx: EditContext,
    group: GroupId,
    node: u64,
}

/// What a TextEdit needs to know about removed text.
#[derive(Clone, Copy, Debug, Default)]
struct OldText {
    bytes: usize,
    newlines: u32,
    /// Bytes / UTF-16 units after the last newline (the whole text without one).
    last_bytes: usize,
    last_utf16: usize,
}

impl OldText {
    fn of(s: RopeSlice<'_>) -> OldText {
        let nl = s.len_lines() - 1;
        let last = s.line(nl);
        OldText { bytes: s.len_bytes(), newlines: nl as u32, last_bytes: last.len_bytes(), last_utf16: last.len_utf16_cu() }
    }

    fn extend_point(&self, p: Point) -> Point {
        if self.newlines == 0 {
            Point { row: p.row, col: p.col + self.bytes as u32 }
        } else {
            Point { row: p.row + self.newlines, col: self.last_bytes as u32 }
        }
    }

    fn extend_lsp(&self, p: (u32, u32)) -> (u32, u32) {
        if self.newlines == 0 { (p.0, p.1 + self.last_utf16 as u32) } else { (p.0 + self.newlines, self.last_utf16 as u32) }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Chars `off..off + chars` of a document-order segment list.
fn slice_segs(segs: &[Seg], off: u64, chars: u64) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut at = 0u64;
    let end = off + chars;
    for s in segs {
        let (a, b) = (at, at + s.chars);
        at = b;
        if b <= off || a >= end {
            continue;
        }
        let x = a.max(off);
        let y = b.min(end);
        let mut piece = *s;
        if piece.run != attr::BASE {
            piece.unit += (x - a) as u32;
        }
        piece.chars = y - x;
        attr::push_seg(&mut out, piece);
    }
    out
}

/// A branch of the undo tree ([`Buffer::undo_branches`], [`Buffer::sibling_branches`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoBranch {
    pub node: UndoNodeId,
    /// One line: `+inserted -deleted` texts of the transaction (newlines as `⏎`).
    pub preview: String,
    pub author: Author,
    pub group: GroupId,
    pub time_ms: u64,
    /// The redo choice (for `undo_branches`) / the current node (for `sibling_branches`).
    pub marked: bool,
    /// Transactions along this branch following redo choices.
    pub redo_steps: usize,
}

/// Saved editing state of one buffer ([`Buffer::checkpoint`], [`Buffer::begin_atomic`]).
#[derive(Clone, Debug)]
pub struct Checkpoint {
    buffer: u64,
    rope: Rope,
    state_id: u64,
    next_state_id: u64,
    saved_state_id: Option<u64>,
    line_ending: LineEnding,
    current: u64,
    root: u64,
    next_node: u64,
    alive: usize,
    journal_len: usize,
    /// Seq positions (`OpLog::seq_at`): run indices move when the log is compacted.
    cur_runs_end: u64,
    cur_state: u64,
    cur_before: crate::history::Sels,
    cur_after: crate::history::Sels,
    cur_kind: EditKind,
    cur_text: usize,
    cur_mru: u64,
    depth: u32,
    explicit_open: bool,
    force_break: bool,
    after_pending: bool,
    last_time: Instant,
    runs: u64,
    truncations: usize,
    hold: Option<u64>,
}

impl Checkpoint {
    /// The text at the checkpoint.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    /// Opened with [`Buffer::begin_atomic`].
    pub fn is_atomic(&self) -> bool {
        self.hold.is_some()
    }
}

/// Why [`Buffer::restore`] refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreError {
    /// The checkpoint belongs to another buffer.
    OtherBuffer,
    /// The history no longer contains the checkpoint exactly (old steps, or the text of
    /// ops recorded since it, were evicted by the undo budget).
    HistoryChanged,
}

/// Length in bytes of the common prefix of `a` and `b` (on a char boundary).
fn common_prefix(a: &str, b: &str) -> usize {
    let mut n = 0;
    for (x, y) in a.chars().zip(b.chars()) {
        if x != y {
            break;
        }
        n += x.len_utf8();
    }
    n
}

/// Length in bytes of the common suffix of `a` and `b` (on a char boundary).
fn common_suffix(a: &str, b: &str) -> usize {
    let mut n = 0;
    for (x, y) in a.chars().rev().zip(b.chars().rev()) {
        if x != y {
            break;
        }
        n += x.len_utf8();
    }
    n
}

fn slice_to_cow(s: RopeSlice<'_>) -> Cow<'_, str> {
    match s.as_str() {
        Some(t) => Cow::Borrowed(t),
        None => Cow::Owned(s.to_string()),
    }
}

fn extend_point(p: Point, text: &str) -> Point {
    match text.rfind('\n') {
        None => Point { row: p.row, col: p.col + text.len() as u32 },
        Some(i) => Point {
            row: p.row + text.bytes().filter(|&b| b == b'\n').count() as u32,
            col: (text.len() - i - 1) as u32,
        },
    }
}

fn extend_lsp(p: (u32, u32), text: &str) -> (u32, u32) {
    match text.rfind('\n') {
        None => (p.0, p.1 + utf16_len(text) as u32),
        Some(i) => (
            p.0 + text.bytes().filter(|&b| b == b'\n').count() as u32,
            utf16_len(&text[i + 1..]) as u32,
        ),
    }
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    /// Restoring a checkpoint returns text, dirty state and the
    /// undo / redo stacks exactly; the rolled-back edit is not undoable afterwards and the
    /// version still moves forward.
    #[test]
    fn restore_is_exact_text_history_and_saved_state() {
        let mut b = Buffer::from_str("fn a() {}\nfn b() {}\n");
        b.edit(&[(0..0, "// x\n")]);
        b.mark_saved(b.state_ids().0);
        b.edit(&[(0..0, "u")]);
        b.undo();
        assert_eq!(b.redo_depth(), 1);
        let (text, ids, undo, redo, v0) = (b.text(), b.state_ids(), b.undo_depth(), b.redo_depth(), b.version());
        assert!(!b.is_dirty());
        let cp = b.checkpoint();
        b.edit(&[(3..4, "RENAMED"), (13..14, "X")]);
        assert!(b.is_dirty() && b.redo_depth() == 0);
        let edits = b.restore(&cp).unwrap();
        assert_eq!(b.text(), text);
        assert_eq!(b.state_ids(), ids);
        assert!(!b.is_dirty());
        assert_eq!((b.undo_depth(), b.redo_depth()), (undo, redo));
        assert!(b.version() > v0, "observers see the restore as a change");
        assert_eq!(edits.len(), 1);
        // Undo goes to the state before the checkpoint, never back into the rolled-back edit.
        b.redo();
        assert_eq!(b.text(), format!("u{text}"));
        b.undo();
        b.undo();
        assert_eq!(b.text(), "fn a() {}\nfn b() {}\n");
        // A checkpoint taken with an empty history.
        let mut fresh = Buffer::from_str("abc");
        let cp = fresh.checkpoint();
        fresh.edit(&[(0..0, "X")]);
        fresh.restore(&cp).unwrap();
        assert_eq!((fresh.text().as_str(), fresh.undo_depth(), fresh.is_dirty()), ("abc", 0, false));
        // Another buffer's checkpoint is refused.
        let other = Buffer::from_str("x");
        assert_eq!(b.restore(&other.checkpoint()), Err(RestoreError::OtherBuffer));
        // A checkpoint of identical text: no edits, state restored.
        let cp = b.checkpoint();
        assert!(b.restore(&cp).unwrap().is_empty());
    }
}
