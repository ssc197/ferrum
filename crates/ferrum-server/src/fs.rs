//! Document load / save / stat and LSP resource operations (the `OpenFs` channel).
//!
//! Load: the same checks the local loader makes (`safe_read`: regular files only, opened
//! non-blocking, symlinks followed, size cap re-checked while reading; binary refused),
//! streamed in 256 KiB chunks on a thread of its own with `send_blocking`, so the server
//! never holds more than one window of a 200 MB file and a slow client slows the read.
//! `DocHead` carries the canonical path (one path <=> one document on the client),
//! `DocEnd` the raw length and `hash128` of every byte sent (a journal's base identity).
//!
//! Save: the client sends the LF-normalized UTF-8 text plus encoding and line ending; the
//! server rebuilds a `SaveSnapshot` and calls the existing atomic save (temp file, fsync,
//! rename, read-only refusal, in-place write for hard links, owner / mode preserved).
//! **Two-phase** (`two_phase`): once the temp file is written and synced the server sends
//! `DocSavePrepared { len, hash }` and blocks the save thread until `DocSaveFinish`:
//! `commit` renames (and fsyncs the directory) and answers `DocSaved`; abort, `Cancel`, channel
//! close, server shutdown (also when the client's pipe closes) or no answer within
//! [`FINISH_WAIT`] remove the temp file and leave the target untouched. A temp file left by
//! a server that was KILLED between the two steps is removed by the next save of the same
//! file (its process id no longer exists: [`sweep_stale_temps`]).

use crate::conv::{eol_in, encoding_in, stamp_of};
use crate::host::{Cx, Service};
use crossbeam_channel::{Sender, bounded};
use ferrum_remote_proto::msg::{self, EncodingW, Msg, ResourceOpKind, SaveFailKind, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::{Link, RemotePath};
use ferrum_workspace::safe_read::{ReadError, ReadPolicy, Symlinks, check_regular};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Same cap as the local document store.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;
const MAX_PENDING_SAVES: usize = 8;
/// Longest a prepared two-phase save waits for the client's decision.
pub const FINISH_WAIT: Duration = Duration::from_secs(120);

struct PendingSave {
    path: RemotePath,
    encoding: EncodingW,
    eol: msg::EolW,
    overwrite_readonly: bool,
    create_parents: bool,
    two_phase: bool,
    total: u64,
    buf: Vec<u8>,
    /// The identity guard of the save (protocol 4): `Some((believed, overwrite, only))`.
    guard: Option<(Option<ferrum_text::FileStamp>, bool, Option<Option<ferrum_text::FileStamp>>)>,
}

/// Save threads in flight (shutdown waits for them, bounded, so an aborted two-phase save
/// has removed its temp file before the process exits).
#[derive(Default)]
struct InFlight {
    n: Mutex<usize>,
    cv: Condvar,
}

#[derive(Default)]
pub struct Fs {
    cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    saves: HashMap<u64, PendingSave>,
    /// Two-phase saves waiting for `DocSaveFinish` (and the ones still writing their temp
    /// file: the decision waits in the channel).
    finish: Arc<Mutex<HashMap<u64, Sender<bool>>>>,
    in_flight: Arc<InFlight>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_error(e: &ReadError) -> (u16, String) {
    match e {
        ReadError::NotFound => (code::NOT_FOUND, e.to_string()),
        ReadError::TooLarge { .. } => (code::TOO_LARGE, e.to_string()),
        ReadError::NotRegular(_) => (code::NOT_REGULAR, e.to_string()),
        ReadError::SymlinkRefused | ReadError::OutsideRoots(_) => (code::REFUSED, e.to_string()),
        _ => (code::IO, e.to_string()),
    }
}

pub fn detect_encoding(head: &[u8]) -> EncodingW {
    if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        EncodingW::Utf8Bom
    } else if head.starts_with(&[0xFF, 0xFE]) {
        EncodingW::Utf16Le
    } else if head.starts_with(&[0xFE, 0xFF]) {
        EncodingW::Utf16Be
    } else {
        EncodingW::Utf8
    }
}

/// The local loader's binary rule: a NUL in the first 8000 bytes, unless UTF-16 BOM.
pub fn looks_binary(head: &[u8]) -> bool {
    let head = &head[..head.len().min(8000)];
    let utf16 = head.starts_with(&[0xff, 0xfe]) || head.starts_with(&[0xfe, 0xff]);
    !utf16 && head.contains(&0)
}

/// `hash128` as the `(h1, h2)` pair of the wire (`h1` = the low 64 bits).
pub fn hash_pair(h: u128) -> (u64, u64) {
    (h as u64, (h >> 64) as u64)
}

fn load(link: Link, chan: u32, id: u64, path: RemotePath, max: u64, cancel: Arc<AtomicBool>) {
    let err = |c: u16, m: String| {
        link.send(chan, &Msg::Error(msg::Error { id, code: c, message: m }));
    };
    let p = path.to_native();
    let max = max.clamp(1, MAX_FILE_BYTES);
    let policy = ReadPolicy { max_bytes: max, symlinks: Symlinks::Follow };
    if let Err(e) = check_regular(&p, &policy) {
        let (c, m) = read_error(&e);
        return err(c, m);
    }
    let mut f = match ferrum_platform::fsx::open_read(&p, false) {
        Ok(f) => f,
        Err(e) => return err(if e.kind() == std::io::ErrorKind::NotFound { code::NOT_FOUND } else { code::IO }, e.to_string()),
    };
    let md = match f.metadata() {
        Ok(m) => m,
        Err(e) => return err(code::IO, e.to_string()),
    };
    if !md.is_file() || !ferrum_platform::fsid::is_disk_file(&f).unwrap_or(false) {
        return err(code::NOT_REGULAR, "not a regular file".into());
    }
    if md.len() > max {
        return err(code::TOO_LARGE, format!("file is too large ({} bytes, limit {max})", md.len()));
    }
    let mut buf = vec![0u8; CHUNK];
    let mut first = Vec::new();
    // First chunk (binary / BOM decision needs up to 8000 bytes).
    while first.len() < 8000 {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => first.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return err(code::IO, e.to_string()),
        }
    }
    if looks_binary(&first) {
        return err(
            code::BINARY,
            "The file is not displayed in the text editor because it is either binary or uses an unsupported text encoding.".into(),
        );
    }
    let readonly = crate::env::readonly(&p, &md);
    let canonical = std::fs::canonicalize(&p).ok().map(|c| RemotePath::from_native(&c));
    if !link.send_blocking(
        chan,
        &Msg::DocHead(msg::DocHead { id, stamp: stamp_of(&md), size: md.len(), encoding: detect_encoding(&first), readonly, canonical }),
    ) {
        return;
    }
    let mut hasher = ferrum_text::hash::Hasher128::new();
    hasher.update(&first);
    let mut total = first.len() as u64;
    if !first.is_empty() && !link.send_blocking(chan, &Msg::DocData(msg::DocData { id, bytes: Bytes(first) })) {
        return;
    }
    loop {
        if cancel.load(Ordering::SeqCst) {
            return err(code::CANCELLED, "cancelled".into());
        }
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return err(code::IO, e.to_string()),
        };
        total += n as u64;
        if total > max {
            return err(code::TOO_LARGE, format!("file grew past the limit of {max} bytes while reading"));
        }
        hasher.update(&buf[..n]);
        if !link.send_blocking(chan, &Msg::DocData(msg::DocData { id, bytes: Bytes(buf[..n].to_vec()) })) {
            return;
        }
    }
    link.send(chan, &Msg::DocEnd(msg::DocEnd { id, len: total, hash: Some(hash_pair(hasher.finish())) }));
}

/// Remove temp files of earlier saves of `target` whose saving process no longer exists
/// (a server or editor killed between writing the temp file and renaming it). Regular files
/// only, never through a link; a live process's temp file is never touched.
pub fn sweep_stale_temps(target: &Path) -> usize {
    let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else { return 0 };
    let prefix = ferrum_text::save_temp_prefix(&name.to_string_lossy());
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut n = 0;
    for e in rd.flatten().take(100_000) {
        let fname = e.file_name();
        let Some(rest) = fname.to_str().and_then(|s| s.strip_prefix(prefix.as_str())) else { continue };
        let Some(pid) = rest.split('-').next().and_then(|p| p.parse::<u32>().ok()) else { continue };
        if pid == std::process::id() || Path::new(&format!("/proc/{pid}")).exists() {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_file()) && std::fs::remove_file(e.path()).is_ok() {
            log::info!("removed the leftover save temp file {}", e.path().display());
            n += 1;
        }
    }
    n
}

struct InFlightGuard(Arc<InFlight>);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut n = lock(&self.0.n);
        *n = n.saturating_sub(1);
        self.0.cv.notify_all();
    }
}

fn save(link: Link, chan: u32, id: u64, s: PendingSave, decision: Option<crossbeam_channel::Receiver<bool>>) {
    let fail = |kind: SaveFailKind, message: String| {
        link.send(chan, &Msg::DocSaveFailed(msg::DocSaveFailed { id, kind, message, written: false, found: None }));
    };
    let text = match String::from_utf8(s.buf) {
        Ok(t) => t,
        Err(_) => return fail(SaveFailKind::Other, "the text sent for saving is not valid UTF-8".into()),
    };
    let path = s.path.to_native();
    if s.create_parents
        && let Some(parent) = path.parent()
        && !parent.exists()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    sweep_stale_temps(&ferrum_text_target(&path));
    let snap = ferrum_text::SaveSnapshot {
        rope: ferrum_text::Rope::from_str(&text),
        line_ending: eol_in(s.eol),
        encoding: encoding_in(s.encoding),
        path: path.clone(),
        state_id: 0,
    };
    drop(text);
    let mut opts = ferrum_text::SaveOptions::new().with_overwrite_readonly(s.overwrite_readonly);
    // The same identity guard as a local save — the file is compared with
    // what the client's document believes before anything is written and again right
    // before the rename into place (a new file never replaces one that appeared; an
    // existing one is replaced only while it is still that file, unchanged). On a mismatch
    // nothing is touched and nothing is left behind (the temp file is removed; the text is
    // the client document's own, in its recovery data).
    if let Some((believed, overwrite, only)) = s.guard {
        opts = opts.with_guard_of(believed, overwrite, only);
    }
    let fs = ferrum_platform::vfs::OsFs;
    let result = match &decision {
        // Two-phase: report the prepared bytes, then wait for the client's decision.
        Some(rx) => snap.write_on(
            &fs,
            &opts,
            Some(&|w: &ferrum_text::WrittenBytes| {
                if !link.send(chan, &Msg::DocSavePrepared(msg::DocSavePrepared { id, len: w.len, hash: hash_pair(w.hash), in_place: w.in_place })) {
                    return false;
                }
                matches!(rx.recv_timeout(FINISH_WAIT), Ok(true))
            }),
        ),
        None => snap.write_on(&fs, &opts, None),
    };
    match result {
        // The stamp the client's document will believe: the one of the handle this save
        // WROTE through (never a stat of the path afterwards).
        Ok(stamp) => {
            link.send(chan, &Msg::DocSaved(msg::DocSaved { id, stamp: crate::conv::stamp_of_file(&stamp) }));
        }
        Err(e) => match e.downcast_ref::<ferrum_text::SaveError>() {
            Some(ferrum_text::SaveError::Changed { written, found, .. }) => {
                link.send(chan, &Msg::DocSaveFailed(msg::DocSaveFailed { id, kind: SaveFailKind::Changed, message: format!("{e:#}"), written: *written, found: found.as_ref().map(crate::conv::stamp_of_file) }));
            }
            Some(ferrum_text::SaveError::ReadOnly { .. }) => fail(SaveFailKind::ReadOnly, format!("{e:#}")),
            Some(ferrum_text::SaveError::LossyEncoding { .. }) => fail(SaveFailKind::Lossy, format!("{e:#}")),
            Some(ferrum_text::SaveError::Aborted { .. }) => fail(SaveFailKind::Other, "the save was aborted; the file was not changed".into()),
            _ => fail(SaveFailKind::Other, format!("{e:#}")),
        },
    }
}

/// The file a save of `path` writes (symlinks of the last component followed, as the save
/// itself does): its temp files live next to it.
fn ferrum_text_target(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => match std::fs::read_link(&p) {
                Ok(l) if l.is_absolute() => p = l,
                Ok(l) => p = p.parent().unwrap_or(Path::new("/")).join(l),
                Err(_) => return p,
            },
            _ => return p,
        }
    }
    p
}

fn resource_op(q: &msg::ResourceOpReq) -> msg::ResourceOpDone {
    use ferrum_workspace::fsops::{Applied, ResourceOp, apply};
    let path = q.path.to_native();
    let roots: Vec<PathBuf> = q.roots.iter().map(RemotePath::to_native).collect();
    let mut done = msg::ResourceOpDone { id: q.id, applied: 3, path: None, dest: None, error: None };
    let op = match (q.kind, &q.dest) {
        (ResourceOpKind::Create, _) => ResourceOp::Create { path, overwrite: q.overwrite, ignore_if_exists: q.ignore_if_exists },
        (ResourceOpKind::Rename, Some(d)) => ResourceOp::Rename { from: path, to: d.to_native(), overwrite: q.overwrite, ignore_if_exists: q.ignore_if_exists },
        (ResourceOpKind::Rename, None) => {
            done.error = Some("a rename needs a destination".into());
            return done;
        }
        (ResourceOpKind::Delete, _) => ResourceOp::Delete { path, recursive: q.recursive, ignore_if_not_exists: q.ignore_if_not_exists },
    };
    if roots.is_empty() {
        done.error = Some("no workspace root to contain the operation".into());
        return done;
    }
    match apply(&op, &roots) {
        Ok(Applied::Created(p)) => {
            done.applied = 0;
            done.path = Some(RemotePath::from_native(&p));
        }
        Ok(Applied::Renamed { from, to }) => {
            done.applied = 1;
            done.path = Some(RemotePath::from_native(&from));
            done.dest = Some(RemotePath::from_native(&to));
        }
        Ok(Applied::Deleted(p)) => {
            done.applied = 2;
            done.path = Some(RemotePath::from_native(&p));
        }
        Ok(Applied::Skipped) => done.applied = 3,
        Err(e) => done.error = Some(e),
    }
    done
}

impl Fs {
    fn abort_all(&self) {
        for (_, tx) in lock(&self.finish).drain() {
            let _ = tx.try_send(false);
        }
    }
}

impl Service for Fs {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::DocLoad(q) => {
                let cancel = Arc::new(AtomicBool::new(false));
                lock(&self.cancels).insert(q.id, cancel.clone());
                let (link, chan, cancels) = (cx.link.clone(), cx.chan, self.cancels.clone());
                let spawned = std::thread::Builder::new().name("ferrum-doc-load".into()).spawn(move || {
                    load(link, chan, q.id, q.path, q.max_bytes, cancel);
                    lock(&cancels).remove(&q.id);
                });
                if let Err(e) = spawned {
                    cx.error(q.id, code::BUSY, e.to_string());
                }
            }
            Msg::Cancel(c) => {
                if let Some(f) = lock(&self.cancels).get(&c.id) {
                    f.store(true, Ordering::SeqCst);
                }
                self.saves.remove(&c.id);
                // A prepared two-phase save the client gave up on: abort (temp removed).
                if let Some(tx) = lock(&self.finish).remove(&c.id) {
                    let _ = tx.try_send(false);
                }
            }
            Msg::DocSaveBegin(b) => {
                if self.saves.len() >= MAX_PENDING_SAVES {
                    return cx.error(b.id, code::BUSY, "too many saves in progress");
                }
                if b.total_len > MAX_FILE_BYTES {
                    return cx.error(b.id, code::TOO_LARGE, "document too large to save");
                }
                self.saves.insert(
                    b.id,
                    PendingSave {
                        path: b.path,
                        encoding: b.encoding,
                        eol: b.eol,
                        overwrite_readonly: b.overwrite_readonly,
                        create_parents: b.create_parents,
                        two_phase: b.two_phase,
                        guard: b.guard.then(|| (b.believed.as_ref().map(crate::conv::file_stamp_in), b.overwrite, b.only.then(|| b.only_stamp.as_ref().map(crate::conv::file_stamp_in)))),
                        total: b.total_len,
                        buf: Vec::with_capacity((b.total_len as usize).min(64 * 1024 * 1024)),
                    },
                );
            }
            Msg::DocSaveData(d) => {
                let over = match self.saves.get_mut(&d.id) {
                    Some(s) => {
                        s.buf.extend_from_slice(&d.text.0);
                        s.buf.len() as u64 > s.total
                    }
                    None => false,
                };
                if over {
                    self.saves.remove(&d.id);
                    cx.error(d.id, code::INVALID, "more data than announced");
                }
            }
            Msg::DocSaveCommit(c) => {
                let Some(s) = self.saves.remove(&c.id) else {
                    return cx.error(c.id, code::INVALID, "no such save");
                };
                let decision = if s.two_phase {
                    let (tx, rx) = bounded(1);
                    lock(&self.finish).insert(c.id, tx);
                    Some(rx)
                } else {
                    None
                };
                *lock(&self.in_flight.n) += 1;
                let guard = InFlightGuard(self.in_flight.clone());
                let (link, chan, finish) = (cx.link.clone(), cx.chan, self.finish.clone());
                let r = std::thread::Builder::new().name("ferrum-doc-save".into()).spawn(move || {
                    let _guard = guard;
                    save(link, chan, c.id, s, decision);
                    lock(&finish).remove(&c.id);
                });
                if let Err(e) = r {
                    lock(&self.finish).remove(&c.id);
                    cx.error(c.id, code::BUSY, e.to_string());
                }
            }
            Msg::DocSaveFinish(f) => {
                if let Some(tx) = lock(&self.finish).remove(&f.id) {
                    let _ = tx.try_send(f.commit);
                }
            }
            Msg::Stat(s) => {
                let stamp = std::fs::metadata(s.path.to_native()).ok().map(|m| stamp_of(&m));
                cx.send(msg::StatReply { id: s.id, stamp });
            }
            Msg::ResourceOpReq(q) => {
                let (link, chan) = (cx.link.clone(), cx.chan);
                let id = q.id;
                if let Err(e) = std::thread::Builder::new().name("ferrum-resource-op".into()).spawn(move || {
                    link.send(chan, &Msg::ResourceOpDone(resource_op(&q)));
                }) {
                    cx.error(id, code::BUSY, e.to_string());
                }
            }
            other => {
                if let Some(id) = other.request_id() {
                    cx.error(id, code::UNSUPPORTED, format!("{} is not a document request", other.name()));
                }
            }
        }
    }

    fn on_wake(&mut self, _cx: &Cx) {}

    fn shutdown(&mut self, _cx: &Cx) {
        for f in lock(&self.cancels).values() {
            f.store(true, Ordering::SeqCst);
        }
        // Prepared two-phase saves are aborted (their temp files removed) before the process
        // goes: the client never got to commit them.
        self.abort_all();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut n = lock(&self.in_flight.n);
        while *n > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                log::warn!("{} save(s) still running at shutdown", *n);
                break;
            }
            n = self.in_flight.cv.wait_timeout(n, left).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
            // A save that registered its decision channel after `abort_all` ran.
            drop(n);
            self.abort_all();
            n = lock(&self.in_flight.n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_temps_of_dead_processes_are_swept() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.txt");
        std::fs::write(&target, "x").unwrap();
        let prefix = ferrum_text::save_temp_prefix("a.txt");
        // A pid that cannot exist (beyond pid_max) and our own (alive: kept).
        let dead = dir.path().join(format!("{prefix}4999999-0-1"));
        let mine = dir.path().join(format!("{prefix}{}-0-1", std::process::id()));
        let other = dir.path().join(".b.txt.ferrum-save-4999999-0-1");
        for p in [&dead, &mine, &other] {
            std::fs::write(p, "t").unwrap();
        }
        assert_eq!(sweep_stale_temps(&target), 1);
        assert!(!dead.exists() && mine.exists() && other.exists() && target.exists());
    }

    #[test]
    fn hash_pair_is_low_word_first() {
        assert_eq!(hash_pair((7u128 << 64) | 9), (9, 7));
    }
}
