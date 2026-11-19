//! The journal writer thread: one thread for every document, fed by a channel. It blocks
//! on the channel (no timer, no polling); each message burst is written, then every
//! touched journal is fsynced once. All file IO, CRCs and hashing of large data happen
//! here, never on the UI thread.

use super::faults;
use crossbeam_channel::{Receiver, Sender};
use ferrum_text::Rope;
use ferrum_text::hash::hash_rope;
use ferrum_text::oplog::{CloseReason, Frontier, JournalHeader, JournalWriter, SavedRecord};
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
    /// Largest batch payload handed to the thread (bytes).
    pub peak_batch: AtomicU64,
}

/// The checkpoint closing a batch.
pub struct BatchEnd {
    pub frontier: Frontier,
    pub chars: u64,
    /// The text at `frontier` (an O(1) rope clone): hashed here when cheap enough.
    pub rope: Option<Rope>,
}

pub enum Msg {
    /// Create a new journal file for `key` and write its
    /// header (and snapshot); `supersede`: journals to close + delete once it is durable.
    /// `base`: the text the journal starts from (its length and hash go into the header
    /// here, off the UI thread); `snapshot`: also write it as the SNAPSHOT record.
    Start { key: u64, dir: PathBuf, name: String, header: Box<JournalHeader>, base: Option<Rope>, snapshot: bool, supersede: Vec<PathBuf> },
    /// Op payloads (`u32le len` + payload, repeated) and the checkpoint ending the batch.
    Batch { key: u64, payloads: Vec<u8>, end: Option<BatchEnd> },
    /// A save of `key`'s document: written and synced before `ack` answers.
    Saved { key: u64, record: Box<SavedRecord>, ack: Sender<bool> },
    /// Close `key`'s journal (close record) and delete it.
    Close { key: u64, reason: CloseReason },
    /// Delete leftover journals once `key`'s journal is durable (now if `key` is None).
    Delete { after: Option<u64>, paths: Vec<PathBuf> },
    /// Everything written so far made durable; then `ack`.
    Sync { ack: Option<Sender<()>> },
    /// Delete every journal file under `root` not locked by a live session (and this
    /// session's own: they are closed first). Answers the number deleted.
    DeleteAll { root: PathBuf, ack: Sender<usize> },
    /// Sync and stop.
    Stop { ack: Sender<()> },
}

struct Open {
    file: BufWriter<File>,
    path: PathBuf,
    dir: PathBuf,
    w: JournalWriter,
    unsynced: bool,
    batches: u64,
    /// Deleted once this journal is durable.
    supersede: Vec<PathBuf>,
}

pub fn spawn(rx: Receiver<Msg>, stats: Arc<Stats>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("ferrum-journal".into()).spawn(move || run(rx, stats))
}

fn run(rx: Receiver<Msg>, stats: Arc<Stats>) {
    let mut open: HashMap<u64, Open> = HashMap::new();
    let mut after: Vec<(Option<u64>, Vec<PathBuf>)> = Vec::new();
    while let Ok(first) = rx.recv() {
        stats.wakes.fetch_add(1, Ordering::Relaxed);
        let mut msg = Some(first);
        let mut acks: Vec<Sender<()>> = Vec::new();
        let mut stop: Option<Sender<()>> = None;
        // One burst: everything already queued, then one fsync per touched journal.
        while let Some(m) = msg.take() {
            match m {
                Msg::Start { key, dir, name, mut header, base, snapshot, supersede } => {
                    if let Some(old) = open.remove(&key) {
                        close(old, CloseReason::Superseded, &stats, false);
                    }
                    if let Some(r) = &base {
                        header.base_chars = r.len_chars() as u64;
                        header.base_hash = hash_rope(r);
                    }
                    match start(&dir, &name, &header, base.as_ref().filter(|_| snapshot)) {
                        Ok((file, path, w)) => {
                            stats.segments_started.fetch_add(1, Ordering::Relaxed);
                            stats.bytes.fetch_add(w.bytes_written(), Ordering::Relaxed);
                            open.insert(key, Open { file, path, dir, w, unsynced: true, batches: 0, supersede });
                        }
                        Err(e) => {
                            stats.errors.fetch_add(1, Ordering::Relaxed);
                            log::warn!("journal: cannot start {}: {e}", dir.join(&name).display());
                        }
                    }
                }
                Msg::Batch { key, payloads, end } => {
                    stats.peak_batch.fetch_max(payloads.len() as u64, Ordering::Relaxed);
                    if let Some(o) = open.get_mut(&key) {
                        let before = o.w.bytes_written();
                        let r = write_batch(o, &payloads, end);
                        stats.bytes.fetch_add(o.w.bytes_written() - before, Ordering::Relaxed);
                        match r {
                            Ok(()) => {
                                o.unsynced = true;
                                stats.batches.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => {
                                stats.errors.fetch_add(1, Ordering::Relaxed);
                                log::warn!("journal: write failed for {}: {e}", o.path.display());
                            }
                        }
                    }
                }
                Msg::Saved { key, record, ack } => {
                    let ok = match open.get_mut(&key) {
                        Some(o) => {
                            let before = o.w.bytes_written();
                            let r = o.w.write_saved(&record, &mut o.file).and_then(|_| sync(o, &stats));
                            stats.bytes.fetch_add(o.w.bytes_written() - before, Ordering::Relaxed);
                            if let Err(e) = &r {
                                stats.errors.fetch_add(1, Ordering::Relaxed);
                                log::warn!("journal: saved record for {}: {e}", o.path.display());
                            }
                            r.is_ok()
                        }
                        None => false,
                    };
                    let _ = ack.send(ok);
                }
                Msg::Close { key, reason } => {
                    if let Some(o) = open.remove(&key) {
                        close(o, reason, &stats, true);
                    }
                }
                Msg::Delete { after: k, paths } => after.push((k, paths)),
                Msg::Sync { ack } => acks.extend(ack),
                Msg::DeleteAll { root, ack } => {
                    for (_, o) in open.drain() {
                        close(o, CloseReason::Discarded, &stats, true);
                    }
                    let _ = ack.send(delete_all(&root, &stats));
                }
                Msg::Stop { ack } => stop = Some(ack),
            }
            if stop.is_none() {
                msg = rx.try_recv().ok();
            }
        }
        for o in open.values_mut() {
            if o.unsynced
                && let Err(e) = sync(o, &stats)
            {
                stats.errors.fetch_add(1, Ordering::Relaxed);
                log::warn!("journal: fsync of {} failed: {e}", o.path.display());
            }
        }
        // Superseded journals go only after their successor is durable.
        for o in open.values_mut() {
            if !o.unsynced && !o.supersede.is_empty() {
                remove_files(std::mem::take(&mut o.supersede), &stats);
            }
        }
        after.retain_mut(|(k, paths)| {
            // Once the successor is durable (or it was closed: the user decided).
            let ready = k.is_none_or(|k| open.get(&k).is_none_or(|o| !o.unsynced && o.batches > 0));
            if ready {
                remove_files(std::mem::take(paths), &stats);
            }
            !ready
        });
        for a in acks {
            let _ = a.send(());
        }
        if let Some(a) = stop {
            let _ = a.send(());
            return;
        }
    }
}

fn start(dir: &Path, name: &str, header: &JournalHeader, snapshot: Option<&Rope>) -> std::io::Result<(BufWriter<File>, PathBuf, JournalWriter)> {
    // <state> (Ferrum's own state folder), <state>/journals, <state>/journals/<key>: each
    // Above <state>: the user's folders.
    let root = dir.parent();
    let state = root.and_then(Path::parent);
    if let Some(s) = state {
        if let Some(above) = s.parent() {
            std::fs::create_dir_all(above)?;
        }
        ferrum_platform::private::ensure_private_dir(s)?;
    }
    if let Some(r) = root {
        ferrum_platform::private::ensure_private_dir(r)?;
    }
    ferrum_platform::private::ensure_private_dir(dir)?;
    let path = dir.join(name);
    let file = ferrum_platform::private::create_new_private(&path)?;
    // A live journal is locked: another Ferrum scanning for leftovers skips it.
    if let Err(e) = file.try_lock() {
        log::debug!("journal: lock {}: {e}", path.display());
    }
    let mut file = BufWriter::with_capacity(64 << 10, file);
    let mut w = JournalWriter::create(header, &mut file)?;
    if let Some(r) = snapshot {
        w.write_snapshot(&header.base_frontier, r, &mut file)?;
    }
    ferrum_platform::private::sync_dir(dir);
    Ok((file, path, w))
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
        let hash = end.rope.as_ref().filter(|r| r.len_bytes() <= (1 << 20) || o.batches.is_multiple_of(32)).map(hash_rope);
        o.w.write_checkpoint(&end.frontier, end.chars, hash, &mut out)?;
        o.batches += 1;
    }
    Ok(())
}

fn sync(o: &mut Open, stats: &Stats) -> std::io::Result<()> {
    o.file.flush()?;
    if faults::armed("journal.beforeFsync") {
        faults::crash("journal.beforeFsync");
    }
    o.file.get_ref().sync_data()?;
    stats.fsyncs.fetch_add(1, Ordering::Relaxed);
    if o.unsynced {
        stats.durable.fetch_add(1, Ordering::Relaxed);
    }
    o.unsynced = false;
    Ok(())
}

fn close(mut o: Open, reason: CloseReason, stats: &Stats, delete: bool) {
    let before = o.w.bytes_written();
    let _ = o.w.write_close(reason, &mut o.file);
    let _ = o.file.flush();
    stats.bytes.fetch_add(o.w.bytes_written() - before, Ordering::Relaxed);
    let path = o.path.clone();
    let dir = o.dir.clone();
    drop(o);
    if delete {
        remove_files(vec![path], stats);
        // An empty document directory goes too.
        let _ = std::fs::remove_dir(&dir);
    }
}

fn remove_files(paths: Vec<PathBuf>, stats: &Stats) {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for p in paths {
        match std::fs::remove_file(&p) {
            Ok(()) => {
                stats.segments_deleted.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("journal: cannot delete {}: {e}", p.display()),
        }
        if let Some(d) = p.parent()
            && !dirs.iter().any(|x| x == d)
        {
            dirs.push(d.to_path_buf());
        }
    }
    for d in dirs {
        ferrum_platform::private::sync_dir(&d);
        let _ = std::fs::remove_dir(&d);
    }
}

/// Every journal file below `root` that no live session holds (bounded: 10k entries).
fn delete_all(root: &Path, stats: &Stats) -> usize {
    let mut n = 0;
    let Ok(dirs) = std::fs::read_dir(root) else { return 0 };
    for d in dirs.flatten().take(10_000) {
        let Ok(ft) = d.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(d.path()) else { continue };
        let mut gone = Vec::new();
        for f in files.flatten().take(10_000) {
            let p = f.path();
            if p.extension().is_none_or(|e| e != "fjl") {
                continue;
            }
            match ferrum_platform::private::open_private_read(&p) {
                Ok(file) if file.try_lock().is_ok() => {
                    drop(file);
                    gone.push(p);
                }
                _ => {}
            }
        }
        n += gone.len();
        remove_files(gone, stats);
    }
    n
}
