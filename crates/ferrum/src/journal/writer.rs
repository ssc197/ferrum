//! The journal writer thread: one thread for every document, fed by a channel. It blocks
//! on the channel (no timer, no polling); each message burst is written, then every
//! touched journal is fsynced once. All file IO, CRCs and hashing of large data happen
//! here, never on the UI thread. Everything that matters to the user — a journal that
//! could not be started, locked or written, a rotation that failed, a panic — goes back to
//! the UI as an [`Event`] (and a wake), so it is shown.
//!
//! **Rotation** (a new segment replaces a live one: size, Save As / rename, Delete Recovery
//! Data): the new segment is created, its header and base snapshot written, the file and
//! its directory entry fsynced; only THEN does the old one get its `close(superseded)`
//! naming the successor, and only then is it removed (`Reason::Covered`). If the new one
//! cannot be started the old one stays live and keeps being written.

use super::faults;
use super::store::{self, CoverProof, Nothing, Reason, Target};
use crossbeam_channel::{Receiver, Sender};
use ferrum_text::Rope;
use ferrum_text::hash::hash_rope;
use ferrum_text::oplog::{Frontier, JournalHeader, JournalWriter, PathRecord, SavedRecord, Successor};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counters shared with the UI (read by dump-state and the energy tests).
#[derive(Default, Debug)]
pub struct Stats {
    pub fsyncs: AtomicU64,
    pub batches: AtomicU64,
    pub bytes: AtomicU64,
    /// Messages the thread woke up for (each `recv` that returned).
    pub wakes: AtomicU64,
    /// Batches whose bytes are durable (fsync returned).
    pub durable: AtomicU64,
    pub errors: AtomicU64,
    pub segments_started: AtomicU64,
    pub segments_deleted: AtomicU64,
    pub rotations: AtomicU64,
    pub rotation_failures: AtomicU64,
    /// Largest batch payload handed to the thread (bytes).
    pub peak_batch: AtomicU64,
    /// The removal audit (the model test): when `Some`, every removal of recovery data is
    /// recorded here with the label of the proof it went on (`Reason::label`) — so "recovery
    /// data goes only on a valid proof" is checked against what the production code
    /// actually did. `None` (always, outside that test): nothing is recorded.
    pub removals: std::sync::Mutex<Option<Vec<(String, std::path::PathBuf)>>>,
}

/// The checkpoint closing a batch.
pub struct BatchEnd {
    pub frontier: Frontier,
    pub chars: u64,
    /// The text at `frontier` (an O(1) rope clone): hashed here when cheap enough.
    pub rope: Option<Rope>,
}

/// A new segment: its directory and file name, header, base text (length and hash go into
/// the header here, off the UI thread) and whether the base is written as a SNAPSHOT.
pub struct SegStart {
    pub dir: PathBuf,
    pub name: String,
    pub header: Box<JournalHeader>,
    pub base: Option<Rope>,
    pub snapshot: bool,
}

/// Why a document is not protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cause {
    /// Its journal could not be created (folder, disk full, too many files...).
    Start,
    /// Its journal could not be locked (another program holds it, or the file system has
    /// no locks): it is not journaled here at all.
    Lock,
    /// Writing or syncing its journal failed.
    Write,
    /// The total size limit of recovery data is reached.
    Limit,
    /// The writer thread stopped unexpectedly.
    Writer,
    /// A new segment (rotation, Retry, Delete Recovery Data) could not be started.
    Rotate,
    /// Its journal file was removed / replaced by someone else while it was live.
    Unlinked,
    /// `ferrum.journal.enabled` is off (the user's setting: never told, never shown).
    Disabled,
}

pub enum Msg {
    /// The first segment of `key`'s document (create-new, owner-only, locked).
    Start { key: u64, seg: Box<SegStart> },
    /// Replace `key`'s live segment with a new self-contained one (see the module docs).
    /// `rebind`: the document moved to another path; written to the old segment first, so
    /// a crash before the switch never restores it under the old name.
    Rotate { key: u64, seg: Box<SegStart>, rebind: Option<PathRecord> },
    /// Op payloads (`u32le len` + payload, repeated), encoded for the segment with this salt
    /// (during a rotation the UI encodes for both: the writer uses the one that is live),
    /// and the checkpoint ending batch number `batch`.
    Batch { key: u64, parts: Vec<(u64, Vec<u8>)>, end: Option<BatchEnd>, batch: u64 },
    /// A save of `key`'s document: written and synced before `ack` answers. `snapshot`: the
    /// saved text, written first (an in-place save destroys the old file as it writes).
    Saved { key: u64, record: Box<SavedRecord>, snapshot: Option<Rope>, ack: Sender<bool> },
    /// Close `key`'s journal (close record) and remove it for `reason`.
    Close { key: u64, reason: Reason },
    /// Stop writing `key`'s journal and close its file WITHOUT removing it (no proof that it
    /// may go: a dirty document closed without "Don't Save", a reload nobody chose): synced,
    /// unlocked, left on disk as a leftover. Leftovers it had adopted stay too.
    Release { key: u64 },
    /// Leftover journal files a restored document's journal now holds: removed once `key`'s
    /// batch `through` is durable (`Reason::Covered`); with the close reason if `key` is
    /// closed first; never if `key`'s journal fails.
    Adopt { key: u64, through: u64, files: Vec<Target> },
    /// Remove these files now (the user decided / they hold nothing).
    Remove { files: Vec<Target>, reason: Reason },
    /// Remove these leftovers unless another process holds them; answers with `Event::Removed`.
    RemoveUnlocked { files: Vec<PathBuf>, reason: Reason, tag: u64 },
    /// Remove these files this window holds (locked by us); answers with `Event::Removed`.
    RemoveHeld { files: Vec<Target>, reason: Reason, tag: u64 },
    /// Everything written so far made durable; then `ack`.
    Sync { ack: Option<Sender<()>> },
    /// Delete every journal file under `root` that no live session holds (this session's
    /// live ones are rotated by the UI instead). Answers with `Event::Removed`.
    DeleteUnlocked { root: PathBuf, tag: u64 },
    /// Sync and stop.
    Stop { ack: Sender<()> },
}

/// What the writer tells the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The segment with this salt is durable (header + base fsynced, its folder too), under
    /// `path` (a name taken meanwhile gets another one).
    Started { key: u64, salt: u64, path: PathBuf },
    /// It could not be started: the document is not protected.
    StartFailed { key: u64, salt: u64, cause: Cause, detail: String },
    /// Writing `key`'s live journal failed: no more is written (what is durable stays).
    WriteFailed { key: u64, detail: String },
    /// The rotation to `salt` is done (the old segment is closed and removed); its file.
    Rotated { key: u64, salt: u64, path: PathBuf },
    /// The rotation to `salt` failed: the old segment stays live.
    RotationFailed { key: u64, salt: u64, detail: String },
    /// A removal the UI asked for finished: files removed, files skipped (in use), the files
    /// that could not be removed (an error: they are still there — exactly these are what a
    /// Retry of a Delete Recovery Data may act on).
    Removed { tag: u64, removed: usize, in_use: usize, failed: Vec<PathBuf> },
    /// A rotation's old segment (successor `salt`) was removed (`gone`) or not (`detail`).
    Superseded { key: u64, salt: u64, gone: bool, detail: String },
    /// The file of `key`'s live segment is not the one it created (removed or replaced by
    /// someone else): nothing written to it is recovery data any more.
    Unlinked { key: u64, salt: u64, detail: String },
    /// A folder of ours that others can read (never changed by us).
    Exposed { path: PathBuf },
    /// The writer thread panicked.
    Panicked { detail: String },
}

type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

struct Open {
    file: BufWriter<File>,
    path: PathBuf,
    dir: PathBuf,
    w: JournalWriter,
    salt: u64,
    unsynced: bool,
    /// Checkpoints written (hash cadence).
    checkpoints: u64,
    /// The last batch written / the last one durable.
    last_batch: u64,
    durable_batch: u64,
    /// Writing failed: nothing more is written to it (its durable part stays on disk).
    failed: bool,
}

pub fn spawn(rx: Receiver<Msg>, stats: Arc<Stats>, events: EventSink) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("ferrum-journal".into()).spawn(move || {
        let ev = events.clone();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(rx, stats, events)));
        if let Err(p) = r {
            let detail = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
            ev(Event::Panicked { detail });
        }
    })
}

fn run(rx: Receiver<Msg>, stats: Arc<Stats>, events: EventSink) {
    let mut open: HashMap<u64, Open> = HashMap::new();
    let mut adopt: Vec<(u64, u64, Vec<Target>)> = Vec::new();
    let mut exposed_told = false;
    let mut expose = |rep: &store::DirReport| {
        if let Some(p) = &rep.exposed
            && !exposed_told
        {
            exposed_told = true;
            events(Event::Exposed { path: p.clone() });
        }
    };
    while let Ok(first) = rx.recv() {
        stats.wakes.fetch_add(1, Ordering::Relaxed);
        let mut msg = Some(first);
        let mut acks: Vec<Sender<()>> = Vec::new();
        let mut stop: Option<Sender<()>> = None;
        // One burst: everything already queued, then one fsync per touched journal.
        while let Some(m) = msg.take() {
            match m {
                Msg::Start { key, seg } => {
                    let salt = seg.header.salt;
                    match start(*seg, &stats) {
                        Ok((o, rep)) => {
                            expose(&rep);
                            let path = o.path.clone();
                            open.insert(key, o);
                            events(Event::Started { key, salt, path });
                        }
                        Err((cause, e)) => {
                            stats.errors.fetch_add(1, Ordering::Relaxed);
                            log::warn!("journal: cannot start a journal: {e}");
                            events(Event::StartFailed { key, salt, cause, detail: e.to_string() });
                        }
                    }
                }
                Msg::Rotate { key, seg, rebind } => {
                    let salt = seg.header.salt;
                    let mut old = open.remove(&key);
                    if let (Some(o), Some(p)) = (old.as_mut(), &rebind) {
                        // The move is recorded (durably) before anything else.
                        if !o.failed && o.w.write_path(p, &mut o.file).and_then(|_| sync(o, &stats)).is_err() {
                            o.failed = true;
                        }
                    }
                    match start(*seg, &stats) {
                        Ok((new, rep)) => {
                            expose(&rep);
                            stats.rotations.fetch_add(1, Ordering::Relaxed);
                            if let Some(mut o) = old {
                                // The successor is durable: the old one is closed as superseded
                                // (naming it) and goes — the successor holds its whole text.
                                let dir_key = new.dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                let file_name = new.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                let next = Successor { salt: new.salt, name: format!("{dir_key}/{file_name}") };
                                if !o.failed {
                                    let _ = o.w.write_close_superseded(&next, &mut o.file);
                                    let _ = o.file.flush();
                                }
                                faults::hit("journal.rotateBeforeRemove");
                                let Open { file, path, .. } = o;
                                let file = file.into_inner().ok();
                                // (Its start fsynced the header and the base snapshot: batch 0.)
                                let res = match CoverProof::durable_successor(&new.path, new.durable_batch, 0) {
                                    Some(p) => store::remove(vec![Target { path, handle: file }], &Reason::Covered(p), &stats).first().map_or(store::Removal::Missing, |x| x.1),
                                    None => store::Removal::Failed,
                                };
                                let gone = matches!(res, store::Removal::Gone | store::Removal::Missing);
                                events(Event::Superseded { key, salt, gone, detail: if gone { String::new() } else { format!("the old recovery file could not be deleted ({res:?})") } });
                            }
                            let path = new.path.clone();
                            open.insert(key, new);
                            events(Event::Rotated { key, salt, path });
                        }
                        Err((cause, e)) => {
                            stats.rotation_failures.fetch_add(1, Ordering::Relaxed);
                            log::warn!("journal: rotation failed: {e}");
                            match old {
                                Some(o) => {
                                    open.insert(key, o);
                                    events(Event::RotationFailed { key, salt, detail: e.to_string() });
                                }
                                None => events(Event::StartFailed { key, salt, cause, detail: e.to_string() }),
                            }
                        }
                    }
                }
                Msg::Batch { key, parts, end, batch } => {
                    let size: usize = parts.iter().map(|p| p.1.len()).max().unwrap_or(0);
                    stats.peak_batch.fetch_max(size as u64, Ordering::Relaxed);
                    if let Some(o) = open.get_mut(&key)
                        && !o.failed
                        && let Some((_, payloads)) = parts.iter().find(|p| p.0 == o.salt)
                    {
                        let before = o.w.bytes_written();
                        let r = write_batch(o, payloads, end);
                        stats.bytes.fetch_add(o.w.bytes_written() - before, Ordering::Relaxed);
                        match r {
                            Ok(()) => {
                                o.unsynced = true;
                                o.last_batch = batch;
                                stats.batches.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => fail(o, key, &e, &stats, &*events),
                        }
                    }
                }
                Msg::Saved { key, record, snapshot, ack } => {
                    let ok = match open.get_mut(&key) {
                        Some(o) if !o.failed => {
                            let before = o.w.bytes_written();
                            let mut r = Ok(());
                            if let Some(rope) = &snapshot {
                                r = o.w.write_snapshot(&record.frontier, rope, &mut o.file);
                            }
                            let r = r.and_then(|_| o.w.write_saved(&record, &mut o.file)).and_then(|_| sync(o, &stats));
                            stats.bytes.fetch_add(o.w.bytes_written() - before, Ordering::Relaxed);
                            if let Err(e) = &r {
                                fail(o, key, e, &stats, &*events);
                            }
                            r.is_ok()
                        }
                        _ => false,
                    };
                    let _ = ack.send(ok);
                }
                Msg::Close { key, reason } => {
                    if let Some(o) = open.remove(&key) {
                        retire(o, &reason, &stats);
                    }
                    // Leftovers it had adopted go with it, for the same reason (the user
                    // discarded / saved the restored document).
                    adopt.retain_mut(|(k, _, files)| {
                        if *k == key {
                            store::remove(std::mem::take(files), &reason, &stats);
                            false
                        } else {
                            true
                        }
                    });
                }
                Msg::Release { key } => {
                    if let Some(mut o) = open.remove(&key) {
                        if o.unsynced && !o.failed && sync(&mut o, &stats).is_err() {
                            stats.errors.fetch_add(1, Ordering::Relaxed);
                        }
                        drop(o); // unlocked and closed; the file stays
                    }
                    adopt.retain(|(k, _, _)| *k != key); // their handles close; the files stay
                }
                Msg::Adopt { key, through, files } => adopt.push((key, through, files)),
                Msg::Remove { files, reason } => {
                    store::remove(files, &reason, &stats);
                }
                Msg::RemoveUnlocked { files, reason, tag } => {
                    let (removed, in_use, failed) = remove_unlocked_failed(files, &reason, &stats);
                    events(Event::Removed { tag, removed, in_use, failed });
                }
                Msg::RemoveHeld { files, reason, tag } => {
                    let r = store::remove(files, &reason, &stats);
                    let removed = r.iter().filter(|x| x.1 == store::Removal::Gone).count();
                    let in_use = r.iter().filter(|x| x.1 == store::Removal::InUse).count();
                    let failed = failed_of(r);
                    events(Event::Removed { tag, removed, in_use, failed });
                }
                Msg::Sync { ack } => acks.extend(ack),
                Msg::DeleteUnlocked { root, tag } => {
                    // Leftovers this window adopted and still holds (locked by us): deleted
                    // here, never counted as "in use by another window".
                    let reason = Reason::User(store::UserProof::pressed(store::Choice::DeleteRecoveryData));
                    let own: Vec<Target> = adopt.drain(..).flat_map(|(_, _, f)| f).collect();
                    let r = store::remove(own, &reason, &stats);
                    let r0 = r.iter().filter(|x| x.1 == store::Removal::Gone).count();
                    let u0 = r.iter().filter(|x| x.1 == store::Removal::InUse).count();
                    let mut failed = failed_of(r);
                    let mine: Vec<PathBuf> = open.values().map(|o| o.path.clone()).collect();
                    let (removed, in_use, f1) = delete_unlocked_failed(&root, &mine, &stats);
                    let in_use = in_use + u0;
                    failed.extend(f1);
                    events(Event::Removed { tag, removed: removed + r0, in_use, failed });
                }
                Msg::Stop { ack } => stop = Some(ack),
            }
            if stop.is_none() {
                msg = rx.try_recv().ok();
            }
        }
        for (key, o) in open.iter_mut() {
            if o.unsynced && !o.failed {
                if let Err(e) = sync(o, &stats) {
                    fail(o, *key, &e, &stats, &*events);
                } else if !still_named(o.file.get_ref(), &o.path) {
                    // Removed / replaced by someone else: what it holds is no recovery data.
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                    o.failed = true;
                    events(Event::Unlinked { key: *key, salt: o.salt, detail: o.path.display().to_string() });
                }
            }
        }
        // Adopted leftovers go once the journal holding their work is durable.
        adopt.retain_mut(|(k, through, files)| {
            let proof = open.get(k).filter(|o| !o.failed).and_then(|o| CoverProof::durable_successor(&o.path, o.durable_batch, *through));
            let ready = proof.is_some();
            if let Some(p) = proof {
                store::remove(std::mem::take(files), &Reason::Covered(p), &stats);
            }
            !ready
        });
        for a in acks {
            let _ = a.send(());
        }
        if let Some(a) = stop {
            // Acknowledged only AFTER every journal file is closed and its lock released:
            // whoever waited for the stop may open (recover, delete) them at once.
            drop(std::mem::take(&mut open));
            adopt.clear();
            let _ = a.send(());
            return;
        }
    }
}

fn fail(o: &mut Open, key: u64, e: &std::io::Error, stats: &Stats, events: &(dyn Fn(Event) + Send + Sync)) {
    stats.errors.fetch_add(1, Ordering::Relaxed);
    log::warn!("journal: writing {} failed: {e}", o.path.display());
    o.failed = true;
    events(Event::WriteFailed { key, detail: e.to_string() });
}

/// Create a segment: directories (each new one 0700, its parent fsynced), the file
/// (create-new, never through a link), its lock (a failed lock means: not journaled
/// here), header and base, all fsynced together with the directory entry.
fn start(seg: SegStart, stats: &Stats) -> Result<(Open, store::DirReport), (Cause, std::io::Error)> {
    let SegStart { dir, name, mut header, base, snapshot } = seg;
    if let Some(r) = &base {
        header.base_chars = r.len_chars() as u64;
        header.base_hash = hash_rope(r);
    }
    // <state>/journals/<key>: <state> is Ferrum's own from here down.
    let state = dir.parent().and_then(Path::parent).unwrap_or(&dir).to_path_buf();
    if faults::armed("journal.startError") {
        return Err((Cause::Start, std::io::Error::other("simulated failure")));
    }
    let mut rep = store::make_dirs(&dir, &state).map_err(|e| (Cause::Start, e))?;
    #[cfg(test)]
    tests::after_make_dirs(&dir);
    // Another window's scan may remove the key folder while it is still empty (between
    // `make_dirs` and the create below): a create that finds no folder creates it again —
    // bounded, immediately (no timer).
    let mut folder_retries = 3;
    // The segment is created as `<name>.fjl.part` (scans never look at it), locked,
    // written and fsynced, checked to still be the file at that name, and only then renamed
    // to `<name>.fjl`: no other window ever sees a journal before it is one, so the
    // create -> lock window cannot make another scan class it "not a journal".
    let mut path = dir.join(&name);
    let mut part = part_path(&path);
    let mut file = None;
    let mut k = 0;
    while k < 8 {
        if k > 0 {
            path = dir.join(format!("{}-{k}.fjl", name.trim_end_matches(".fjl")));
            part = part_path(&path);
        }
        if std::fs::symlink_metadata(&path).is_ok() {
            k += 1;
            continue; // the name is taken
        }
        match ferrum_platform::private::create_new_private(&part) {
            Ok(f) => {
                file = Some(f);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => k += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && folder_retries > 0 => {
                folder_retries -= 1;
                let again = store::make_dirs(&dir, &state).map_err(|e| (Cause::Start, e))?;
                rep.created.extend(again.created);
                rep.exposed = rep.exposed.or(again.exposed);
            }
            Err(e) => return Err((Cause::Start, e)),
        }
    }
    let Some(file) = file else { return Err((Cause::Start, std::io::Error::other("no free journal file name"))) };
    // A live journal is locked: other Ferrum windows skip it. Without the lock it is not
    // used at all (Windows: an unlocked journal could be recovered or deleted by another
    // window while this one writes it).
    if let Err(e) = file.try_lock().map_err(std::io::Error::from) {
        remove_part_without_text(&part, Some(file), stats);
        return Err((Cause::Lock, e));
    }
    // Locked: is it still the file at that name (nobody removed / replaced it meanwhile)?
    if !still_named(&file, &part) {
        return Err((Cause::Unlinked, std::io::Error::other("the new recovery file was removed while it was being created")));
    }
    let created = (|| {
        let mut file = BufWriter::with_capacity(64 << 10, file);
        let mut w = JournalWriter::create(&header, &mut file)?;
        if snapshot && let Some(r) = &base {
            w.write_snapshot(&header.base_frontier, r, &mut file)?;
        }
        file.flush()?;
        if faults::armed("journal.startBeforeFsync") {
            faults::crash("journal.startBeforeFsync");
        }
        file.get_ref().sync_data()?;
        stats.fsyncs.fetch_add(1, Ordering::Relaxed);
        Ok::<_, std::io::Error>((file, w))
    })();
    // Durable: it becomes a journal (renamed under its final name, still locked). The rename
    // never replaces a file: a name taken meanwhile gets the next free one.
    let created = created.and_then(|(file, w)| {
        if !still_named(file.get_ref(), &part) {
            return Err(std::io::Error::other("the new recovery file was removed while it was being written"));
        }
        let stem = path.file_name().map(|n| n.to_string_lossy().trim_end_matches(".fjl").to_string()).unwrap_or_default();
        let mut k = 0;
        loop {
            match ferrum_platform::fsx::rename_noreplace(&part, &path) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && k < 8 => {
                    k += 1;
                    path = dir.join(format!("{stem}-n{k}.fjl"));
                }
                Err(e) => return Err(e),
            }
        }
        if !still_named(file.get_ref(), &path) {
            return Err(std::io::Error::other("the new recovery file was replaced while it was being renamed"));
        }
        faults::sync_mark(&path, file.get_ref());
        Ok((file, w))
    });
    match created {
        Ok((file, w)) => {
            store::sync_dir(&dir);
            stats.segments_started.fetch_add(1, Ordering::Relaxed);
            stats.bytes.fetch_add(w.bytes_written(), Ordering::Relaxed);
            Ok((Open { file, path, dir, w, salt: header.salt, unsynced: false, checkpoints: 0, last_batch: 0, durable_batch: 0, failed: false }, rep))
        }
        Err(e) => {
            // Never acknowledged. Removed only when it holds no text (a part with a complete
            // snapshot is recovery data: offered after a crash, like a journal).
            remove_part_without_text(&part, None, stats);
            Err((Cause::Start, e))
        }
    }
}

/// Remove a `.fjl.part` only with the evidence that it holds no text
/// ([`Nothing::part_without_text`]); otherwise it stays (recovery data).
pub(super) fn remove_part_without_text(part: &Path, handle: Option<File>, stats: &Stats) -> bool {
    let Ok(mut f) = ferrum_platform::private::open_private_read(part) else { return false };
    let Some(n) = Nothing::part_without_text(&mut f, super::READ_CAP) else { return false };
    drop(f);
    store::remove(vec![Target { path: part.to_path_buf(), handle }], &Reason::Nothing(n), stats);
    true
}

/// `<name>.fjl` -> `<name>.fjl.part` (a segment being started).
pub fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_os_string();
    s.push(".");
    s.push(PART_EXT);
    PathBuf::from(s)
}

/// Is `f` (still) the file named `p`? Unix: same device and inode (the name not followed
/// through a link). Windows: same volume serial number and file id
/// (`ferrum_platform::fsid`, `GetFileInformationByHandleEx(FileIdInfo)`; unverified
/// natively).
#[cfg(unix)]
pub(crate) fn still_named(f: &File, p: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(a), Ok(b)) = (f.metadata(), std::fs::symlink_metadata(p)) else { return false };
    same_file_identity(Some((a.dev(), a.ino())), Some((b.dev(), b.ino())))
}

#[cfg(not(unix))]
pub(crate) fn still_named(f: &File, p: &Path) -> bool {
    use ferrum_platform::fsid;
    let (Ok(a), Ok(b)) = (fsid::file_id(f), fsid::path_id(p)) else { return false };
    same_file_identity(Some((a.dev, a.ino)), Some((b.dev, b.ino)))
}

/// Pure: identities (device, inode) compare equal; unknown identities (a platform without
/// them) count as the same file once both names resolved.
pub fn same_file_identity(a: Option<(u64, u64)>, b: Option<(u64, u64)>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Writes until the fault budget (tests: a crash in the middle of a batch).
struct Faulty<'a> {
    inner: &'a mut BufWriter<File>,
    budget: Option<usize>,
}

impl Write for Faulty<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(b) = self.budget {
            let n = b.min(buf.len());
            self.inner.write_all(&buf[..n])?;
            if n < buf.len() {
                let _ = self.inner.flush();
                let _ = self.inner.get_ref().sync_data();
                faults::crash("journal.midBatch");
            }
            self.budget = Some(b - n);
            return Ok(n);
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn write_batch(o: &mut Open, payloads: &[u8], end: Option<BatchEnd>) -> std::io::Result<()> {
    if faults::armed("journal.writeError") {
        return Err(std::io::Error::other("simulated write error"));
    }
    let budget = faults::armed("journal.midBatch").then_some(payloads.len() / 2 + 20);
    let mut out = Faulty { inner: &mut o.file, budget };
    let mut at = 0usize;
    while at + 4 <= payloads.len() {
        let n = u32::from_le_bytes([payloads[at], payloads[at + 1], payloads[at + 2], payloads[at + 3]]) as usize;
        let p = &payloads[at + 4..(at + 4 + n).min(payloads.len())];
        o.w.write_op_payload(p, &mut out)?;
        at += 4 + n;
    }
    // Hash the text when it is cheap (small documents) or every 32nd batch.
    if let Some(end) = end {
        let hash = end.rope.as_ref().filter(|r| r.len_bytes() <= (1 << 20) || o.checkpoints.is_multiple_of(32)).map(hash_rope);
        o.w.write_checkpoint(&end.frontier, end.chars, hash, &mut out)?;
        o.checkpoints += 1;
    }
    Ok(())
}

fn sync(o: &mut Open, stats: &Stats) -> std::io::Result<()> {
    o.file.flush()?;
    if faults::armed("journal.beforeFsync") {
        faults::crash("journal.beforeFsync");
    }
    o.file.get_ref().sync_data()?;
    faults::sync_mark(&o.path, o.file.get_ref());
    stats.fsyncs.fetch_add(1, Ordering::Relaxed);
    if o.unsynced {
        stats.durable.fetch_add(1, Ordering::Relaxed);
    }
    o.unsynced = false;
    o.durable_batch = o.last_batch;
    Ok(())
}

/// Close a live journal for `reason` (its close record says which) and remove it.
fn retire(mut o: Open, reason: &Reason, stats: &Stats) {
    if !o.failed {
        let before = o.w.bytes_written();
        let _ = o.w.write_close(reason.close_reason(), &mut o.file);
        let _ = o.file.flush();
        stats.bytes.fetch_add(o.w.bytes_written() - before, Ordering::Relaxed);
    }
    let Open { file, path, .. } = o;
    store::remove(vec![Target { path, handle: file.into_inner().ok() }], reason, stats);
}

/// Lock each file (skipping what another process holds) and remove the rest.
pub fn remove_unlocked(files: Vec<PathBuf>, reason: &Reason, stats: &Stats) -> (usize, usize) {
    let (removed, in_use, _) = remove_unlocked_counted(files, reason, stats);
    (removed, in_use)
}

/// The paths of the removals that failed.
pub fn failed_of(r: Vec<(PathBuf, store::Removal)>) -> Vec<PathBuf> {
    r.into_iter().filter(|x| x.1 == store::Removal::Failed).map(|x| x.0).collect()
}

/// [`remove_unlocked`], also counting the files that could not be removed (an error, not
/// "in use": they are still there and the user is told).
pub fn remove_unlocked_counted(files: Vec<PathBuf>, reason: &Reason, stats: &Stats) -> (usize, usize, usize) {
    let (r, u, f) = remove_unlocked_failed(files, reason, stats);
    (r, u, f.len())
}

/// [`remove_unlocked_counted`] with the paths of the files that could not be removed.
pub fn remove_unlocked_failed(files: Vec<PathBuf>, reason: &Reason, stats: &Stats) -> (usize, usize, Vec<PathBuf>) {
    let mut targets = Vec::new();
    let mut in_use = 0;
    for p in files {
        match ferrum_platform::private::open_private_read(&p) {
            Ok(f) if f.try_lock().is_ok() => targets.push(Target { path: p, handle: Some(f) }),
            Ok(_) => in_use += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => in_use += 1,
        }
    }
    let r = store::remove(targets, reason, stats);
    let removed = r.iter().filter(|r| r.1 == store::Removal::Gone).count();
    // (Windows: another window opened it between our lock check and the delete.)
    let in_use = in_use + r.iter().filter(|r| r.1 == store::Removal::InUse).count();
    (removed, in_use, failed_of(r))
}

/// Every journal file below `root` that no live session holds (bounded: 20k folders);
/// `mine`: this session's live journals (skipped: rotated by the UI instead).
pub fn delete_unlocked(root: &Path, mine: &[PathBuf], stats: &Stats) -> (usize, usize) {
    let (removed, in_use, _) = delete_unlocked_counted(root, mine, stats);
    (removed, in_use)
}

/// [`delete_unlocked`] with the count of files that could not be removed. Segments being
/// started (`*.fjl.part`) that no live session holds go too (they may hold a snapshot).
pub fn delete_unlocked_counted(root: &Path, mine: &[PathBuf], stats: &Stats) -> (usize, usize, usize) {
    let (r, u, f) = delete_unlocked_failed(root, mine, stats);
    (r, u, f.len())
}

/// [`delete_unlocked_counted`] with the paths of the files that could not be removed.
pub fn delete_unlocked_failed(root: &Path, mine: &[PathBuf], stats: &Stats) -> (usize, usize, Vec<PathBuf>) {
    let (mut removed, mut in_use, mut failed) = (0, 0, Vec::new());
    let Ok(dirs) = std::fs::read_dir(root) else { return (0, 0, Vec::new()) };
    for d in dirs.flatten().take(20_000) {
        let Ok(ft) = d.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        let ps: Vec<PathBuf> = files.flatten().take(10_000).map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "fjl" || e == PART_EXT) && !mine.contains(p)).collect();
        let empty = ps.is_empty();
        let (r, u, f) = remove_unlocked_failed(ps, &Reason::User(store::UserProof::pressed(store::Choice::DeleteRecoveryData)), stats);
        removed += r;
        in_use += u;
        failed.extend(f);
        if empty {
            store::remove_dir_if_empty_and_old(&d.path());
        }
    }
    (removed, in_use, failed)
}

/// The extension of a segment being started (`<name>.fjl.part`): renamed to `<name>.fjl`
/// once its header and base are durable and it is locked (scanners never see a
/// journal before it is one).
pub const PART_EXT: &str = "part";

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Test hook: what another window's scan does to the key folder right after this
        /// window created it (it removes it while it is still empty).
        static AFTER_DIRS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn after_make_dirs(dir: &Path) {
        AFTER_DIRS.with(|n| {
            if n.get() > 0 {
                n.set(n.get() - 1);
                let _ = std::fs::remove_dir(dir);
            }
        });
    }

    fn seg_start(root: &Path) -> SegStart {
        let b = ferrum_text::Buffer::new();
        let header = ferrum_text::oplog::JournalHeader::new(b.document_id(), b.replica(), b.rope(), ferrum_text::oplog::BaseSource::Empty);
        SegStart { dir: root.join("journals").join("0123"), name: "0000000000000001-0000.fjl".into(), header: Box::new(header), base: None, snapshot: false }
    }

    /// Another window's startup scan removes this window's key folder while
    /// it is empty, between creating it and creating the segment in it: the start creates
    /// the folder again (bounded, immediately) instead of failing with ENOENT.
    #[test]
    fn a_start_survives_its_folder_being_removed_by_another_scan() {
        let t = tempfile::tempdir().unwrap();
        let stats = Stats::default();
        AFTER_DIRS.with(|n| n.set(1));
        let r = start(seg_start(t.path()), &stats);
        AFTER_DIRS.with(|n| n.set(0));
        let (o, _) = r.map_err(|(c, e)| format!("{c:?}: {e}")).expect("started");
        assert!(o.path.exists(), "the segment is in place");
    }

    #[test]
    fn file_identity_is_compared_exactly_and_unknown_means_the_name_resolved() {
        assert!(same_file_identity(Some((1, 7)), Some((1, 7))));
        assert!(!same_file_identity(Some((1, 7)), Some((1, 8))), "another inode: replaced");
        assert!(!same_file_identity(Some((1, 7)), Some((2, 7))), "another device");
        assert!(same_file_identity(None, None), "Windows: no inode; the name resolved");
        assert_eq!(part_path(Path::new("/s/journals/k/0000000000000001-0000.fjl")), PathBuf::from("/s/journals/k/0000000000000001-0000.fjl.part"));
        assert!(part_path(Path::new("a.fjl")).extension().is_some_and(|e| e == PART_EXT));
    }

    #[cfg(unix)]
    #[test]
    fn a_segment_starts_as_part_and_detects_being_unlinked() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x.fjl");
        std::fs::write(&p, b"j").unwrap();
        let f = File::open(&p).unwrap();
        assert!(still_named(&f, &p));
        std::fs::remove_file(&p).unwrap();
        assert!(!still_named(&f, &p), "removed under us");
        std::fs::write(&p, b"other").unwrap();
        assert!(!still_named(&f, &p), "replaced by another file of that name");
    }
}

