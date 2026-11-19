//! Recovery of leftover journals (runs on the loader thread for files and on the journal
//! thread for untitled documents; never on the UI thread). Journal files are hostile
//! input: opened without following links, regular files only, read streaming and bounded,
//! and recovery only ever produces TEXT (nothing is executed, no setting or command is
//! taken from a journal).

use ferrum_text::oplog::{EditContext, GroupId, JournalHeader, JournalReader, LossKind, OpKind, RecoverOptions, Recovery, RecoveryStatus, recover_with};
use ferrum_text::{Buffer, Rope};
use std::path::{Path, PathBuf};

/// The journal files of one document directory that no live session holds, with their
/// headers, newest first (files whose header cannot be read come last, header `None`).
pub fn segments(dir: &Path) -> Vec<(PathBuf, Option<JournalHeader>)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten().take(1000) {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "fjl") {
            continue;
        }
        let Ok(f) = ferrum_platform::private::open_private_read(&p) else { continue };
        if f.try_lock_shared().is_err() {
            continue; // a live session (this process or another) is writing it
        }
        let h = JournalReader::new(std::io::BufReader::new(&f), 1 << 20).header().cloned();
        out.push((p, h));
    }
    out.sort_by_key(|(_, h)| std::cmp::Reverse(h.as_ref().map(|h| (h.created_ms, h.segment))));
    out
}

/// What recovering one document's leftovers produced.
pub struct Restored {
    pub status: RecoveryStatus,
    /// The rebuilt document (Exact / Partial): the base text plus every recovered op,
    /// applied with its recorded author and group (attribution survives); dirty.
    pub buffer: Option<Buffer>,
    /// The text `buffer` was rebuilt on (the file on disk, or "" for untitled): the base of
    /// the document's new journal, and what "Discard" goes back to.
    pub start_rope: Option<Rope>,
    /// A copy of the text that may not be applied (the file changed on disk since).
    pub copy: Option<String>,
    pub header: Option<JournalHeader>,
    pub recovery: Option<Recovery>,
    /// Records / ops that could not be used (after damage).
    pub lost_records: u64,
    /// Journal files to delete once the restored state is durable (or the user decided).
    pub old_files: Vec<PathBuf>,
    /// Files kept (written by a newer version).
    pub kept: Vec<PathBuf>,
}

/// Recover the newest usable journal in `dir` against `disk` (the file's bytes now, None
/// for untitled documents / missing files). `base` builds the buffer the ops are replayed
/// on (the freshly loaded file, or an empty untitled buffer). None: nothing in `dir`.
pub fn recover_dir(dir: &Path, disk: Option<&[u8]>, max_bytes: u64, base: impl FnOnce() -> Buffer) -> Option<Restored> {
    let segs = segments(dir);
    if segs.is_empty() {
        return None;
    }
    let mut out = Restored { status: RecoveryStatus::NothingToRecover, buffer: None, start_rope: None, copy: None, header: None, recovery: None, lost_records: 0, old_files: Vec::new(), kept: Vec::new() };
    let mut base = Some(base);
    let dir_name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for (p, h) in &segs {
        // A journal must live in the directory its own header names (a file copied or
        // planted into another document's directory is foreign: never used, removed).
        let home = h.as_ref().map(|h| if h.untitled != 0 || h.path.is_empty() { super::dir_key_untitled(h.document) } else { super::dir_key_for_path(Path::new(&h.path)) });
        if home.is_some_and(|k| k != dir_name) {
            out.old_files.push(p.clone());
            continue;
        }
        let Ok(f) = ferrum_platform::private::open_private_read(p) else { continue };
        let r = recover_with(std::io::BufReader::with_capacity(256 << 10, f), disk, RecoverOptions { max_bytes });
        let future = matches!(r.lost.as_ref().map(|l| &l.kind), Some(LossKind::UnknownFutureVersion { .. }));
        if future {
            out.kept.push(p.clone());
            continue;
        }
        out.old_files.push(p.clone());
        if out.recovery.is_some() || out.copy.is_some() {
            continue; // older than the one used: superseded
        }
        match r.status {
            RecoveryStatus::Exact | RecoveryStatus::Partial => {
                let b = base.take().map(|f| f()).unwrap_or_default();
                out.start_rope = Some(b.rope().clone());
                out.buffer = Some(rebuild(b, &r));
                out.status = r.status;
                out.lost_records = r.report.lost_records + r.ops_not_applied;
                out.header = r.header.clone();
                out.recovery = Some(r);
            }
            RecoveryStatus::StaleOrForeign if r.text.is_some() => {
                out.status = r.status;
                out.copy = r.text.clone();
                out.header = r.header.clone();
            }
            RecoveryStatus::StaleOrForeign if out.status == RecoveryStatus::NothingToRecover => {
                out.status = r.status;
                out.header = r.header.clone();
            }
            _ => {}
        }
    }
    Some(out)
}

/// Replay a recovery onto `b` (whose text should be the recovery's base): each op with
/// its recorded author and group, one undo step per group.
pub fn rebuild(mut b: Buffer, r: &Recovery) -> Buffer {
    if let Some(h) = &r.header {
        b.set_document_id(h.document);
    }
    if let Some(base) = &r.base_text
        && b.text() != *base
    {
        // The journal's base is a snapshot that differs from the file (rotation): one
        // replacement first.
        let n = b.len_bytes();
        b.with_context(EditContext::new(ferrum_text::oplog::Author::Human, GroupId::fresh()), |b| b.edit(&[(0..n, base.as_str())]));
        b.break_undo_group();
    }
    // Text that an undo / redo / revert / rollback put back gets the attribution it had (as
    // in the live buffer): the inserting op's for a redo of an insert, the removed text's
    // for an undo of a delete. Base text put back cannot be "Base" again: one group for it.
    use ferrum_text::oplog::{AttrSource, Author, OpId, OpOrigin};
    use std::collections::HashMap;
    let base_group = GroupId::fresh();
    let mut inserted: HashMap<OpId, (Author, GroupId)> = HashMap::new();
    let mut removed: HashMap<OpId, Vec<(usize, Author, GroupId)>> = HashMap::new();
    let mut group = None;
    for op in &r.ops {
        if group != Some(op.group) {
            b.break_undo_group();
            group = Some(op.group);
        }
        match &op.kind {
            OpKind::Insert { pos, text } => {
                let pieces: Vec<(usize, Author, GroupId)> = match op.origin {
                    OpOrigin::Redo(t) => inserted.get(&t.start).map(|&(a, g)| vec![(op.len as usize, a, g)]),
                    OpOrigin::Undo(t) | OpOrigin::Revert(t) | OpOrigin::Rollback(t) => removed.get(&t.start).cloned(),
                    OpOrigin::Edit => None,
                }
                .filter(|p| p.iter().map(|x| x.0).sum::<usize>() == op.len as usize)
                .unwrap_or_else(|| vec![(op.len as usize, op.author, op.group)]);
                let mut at_char = (*pos as usize).min(b.rope().len_chars());
                let mut rest = text.as_str();
                for (n, author, g) in &pieces {
                    let split = rest.char_indices().nth(*n).map_or(rest.len(), |(i, _)| i);
                    let (piece, tail) = rest.split_at(split);
                    let at = b.rope().char_to_byte(at_char.min(b.rope().len_chars()));
                    b.with_context(EditContext::new(*author, *g), |b| b.edit(&[(at..at, piece)]));
                    at_char += n;
                    rest = tail;
                }
                inserted.insert(op.id, pieces.first().map_or((op.author, op.group), |p| (p.1, p.2)));
            }
            OpKind::Delete { pos, .. } => {
                let rope: &Rope = b.rope();
                let s = (*pos as usize).min(rope.len_chars());
                let e = (s + op.len as usize).min(rope.len_chars());
                let (sb, eb) = (rope.char_to_byte(s), rope.char_to_byte(e));
                let runs: Vec<(usize, Author, GroupId)> = b
                    .attribution_runs(sb..eb)
                    .map(|(range, a)| {
                        let n = b.slice(range).chars().count();
                        match a {
                            AttrSource::Op { author, group, .. } => (n, author, group),
                            AttrSource::Base => (n, Author::Human, base_group),
                        }
                    })
                    .collect();
                removed.insert(op.id, runs);
                b.with_context(EditContext::new(op.author, op.group), |b| b.edit(&[(sb..eb, "")]));
            }
        }
    }
    b.break_undo_group();
    b
}
