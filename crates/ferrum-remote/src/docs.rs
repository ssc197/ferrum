//! `RemoteDocs`: document load / save / stat on the server, with the results the local
//! `DocStore` loader / saver produce (decoded text + report + disk stamp, typed save
//! failures), plus LSP resource operations executed server-side.
//!
//! Loads: the bytes are received on the connection's reader thread (no UI-thread copying).
//! [`RemoteDocs::load`] decodes them with `ferrum_text::decode_bytes_with_report` on a
//! worker thread; [`RemoteDocs::load_raw`] hands over the raw bytes (the app's document
//! store decodes them with the local loader's code and recovers crash journals against
//! them). Both carry the server's canonical path and the server-side identity of the
//! bytes (length + `hash128`), which is checked against the bytes received.
//!
//! Saves take the rope (an O(1) clone) and stream it from a worker thread as UTF-8 with LF
//! line endings; the server rebuilds the snapshot and runs the same atomic save. The
//! lossy-encoding refusal stays client-side (`Buffer::save_snapshot_with`).
//! [`RemoteDocs::save_gated`] is the two-phase save: the server reports the prepared
//! bytes' identity, the worker thread calls the caller's gate (the crash journal makes its
//! saved record durable there) and only then tells the server to commit (rename). A gate
//! that says no, a timeout or a lost connection before the commit leave the file untouched.

use crate::Waker;
use crate::conn::{Chan, Connection, Sink, lock};
use crossbeam_channel::{Receiver, Sender, bounded};
use ferrum_remote_proto::msg::{self, EncodingW, EolW, Msg, ResourceOpKind, SaveFailKind, Stamp, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::{Link, RemotePath};
use ferrum_text::{Encoding, LineEnding, LoadReport, LoadedText, Rope, WrittenBytes};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Same cap as the local document store.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Receive window of the documents channel (throughput of large loads).
pub const DOCS_WINDOW: u32 = 8 * 1024 * 1024;
const SAVE_CHUNK: usize = 256 * 1024;

/// Modification time + length, as the local `DiskStamp`.
#[derive(Clone, Copy, Debug)]
pub struct DiskStamp {
    pub mtime: Option<SystemTime>,
    pub len: u64,
    /// (device, inode) where the server reports one (protocol 4).
    pub id: Option<(u64, u64)>,
}

/// Equal: the same length and time, and the same identity where BOTH know it (a stamp from a
/// search result or an older server has none: unknown never contradicts).
impl PartialEq for DiskStamp {
    fn eq(&self, o: &DiskStamp) -> bool {
        self.mtime == o.mtime && self.len == o.len && !matches!((self.id, o.id), (Some(a), Some(b)) if a != b)
    }
}
impl Eq for DiskStamp {}

pub fn stamp_in(s: &Stamp) -> DiskStamp {
    let mtime = s.mtime.and_then(|(secs, nanos)| {
        let d = std::time::Duration::new(secs.unsigned_abs(), nanos.min(999_999_999));
        if secs >= 0 { SystemTime::UNIX_EPOCH.checked_add(d) } else { SystemTime::UNIX_EPOCH.checked_sub(d) }
    });
    DiskStamp { mtime, len: s.len, id: s.id }
}

/// A stamp for the wire (what a document believes is on disk: the save's guard).
pub fn stamp_out(s: &ferrum_text::FileStamp) -> Stamp {
    let mtime = s.mtime.map(|t| match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            (-(d.as_secs() as i64) - i64::from(d.subsec_nanos() > 0), (1_000_000_000 - d.subsec_nanos()) % 1_000_000_000)
        }
    });
    Stamp { mtime, len: s.len, id: s.id }
}

/// `(h1, h2)` of the wire -> the `u128` of `ferrum_text::hash::hash128` (`h1` low).
pub fn hash_in(h: (u64, u64)) -> u128 {
    (h.0 as u128) | ((h.1 as u128) << 64)
}

/// Why a save failed (as the local `SaveFailure`: the first two can be retried with an
/// override).
#[derive(Clone, Debug, PartialEq)]
pub enum SaveFailure {
    ReadOnly,
    Lossy,
    /// The server did not answer in time (the save was cancelled on the server).
    Timeout,
    /// The connection is gone (or there was none).
    Disconnected(String),
    Other(String),
    /// The server's identity guard: the file is not the one the save was prepared for; it
    /// was not touched. `written`: found after the bytes were written to the temp file;
    /// `found`: what is at the path instead.
    Changed { written: bool, found: Option<DiskStamp> },
}

/// What a resource operation did (`ferrum_workspace::fsops::Applied` on the server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceApplied {
    Created(RemotePath),
    Renamed { from: RemotePath, to: RemotePath },
    Deleted(RemotePath),
    Skipped,
}

/// One LSP resource operation for [`RemoteDocs::resource_op`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteResourceOp {
    Create { path: RemotePath, overwrite: bool, ignore_if_exists: bool },
    Rename { from: RemotePath, to: RemotePath, overwrite: bool, ignore_if_exists: bool },
    Delete { path: RemotePath, recursive: bool, ignore_if_not_exists: bool },
}

#[derive(Debug)]
pub enum DocEvent {
    Loaded {
        id: u64,
        path: RemotePath,
        text: LoadedText,
        report: LoadReport,
        stamp: DiskStamp,
        readonly: bool,
        canonical: Option<RemotePath>,
        /// Length and `hash128` of the raw bytes (verified against what arrived).
        ident: Option<(u64, u128)>,
    },
    /// [`RemoteDocs::load_raw`]: the undecoded bytes.
    LoadedRaw {
        id: u64,
        path: RemotePath,
        bytes: Vec<u8>,
        stamp: DiskStamp,
        readonly: bool,
        canonical: Option<RemotePath>,
        /// Length and `hash128` of `bytes` (computed by the server, verified here).
        ident: Option<(u64, u128)>,
    },
    /// `message` is the text the local loader shows for the same failure.
    LoadFailed { id: u64, path: RemotePath, code: u16, message: String },
    Saved { id: u64, stamp: DiskStamp },
    /// `committed`: the commit had been sent when the save failed (timeout / disconnect):
    /// the server may or may not have renamed; the prepared identity says what the file
    /// would be if it did.
    SaveFailed { id: u64, failure: SaveFailure, committed: bool, prepared: Option<WrittenBytes> },
    /// `failed`: the request failed (timeout, lost connection): `stamp` says nothing.
    Stat { id: u64, stamp: Option<DiskStamp>, failed: bool },
    ResourceOpDone { id: u64, result: Result<ResourceApplied, String> },
}

impl DocEvent {
    /// The request this event answers.
    pub fn id(&self) -> u64 {
        match self {
            DocEvent::Loaded { id, .. }
            | DocEvent::LoadedRaw { id, .. }
            | DocEvent::LoadFailed { id, .. }
            | DocEvent::Saved { id, .. }
            | DocEvent::SaveFailed { id, .. }
            | DocEvent::Stat { id, .. }
            | DocEvent::ResourceOpDone { id, .. } => *id,
        }
    }
}

struct Acc {
    path: RemotePath,
    head: Option<msg::DocHead>,
    bytes: Vec<u8>,
    raw: bool,
}

/// A save in flight.
struct SaveTrack {
    /// Where the `DocSavePrepared` identity goes (the save thread waits on it).
    prepared: Option<Sender<WrittenBytes>>,
    seen: Option<WrittenBytes>,
    committed: Arc<AtomicBool>,
    /// A two-phase save: `DocSaved` is proof only after OUR commit of the prepared identity.
    gated: bool,
}

/// What a `DocSaved` reply amounts to (pure: unit-tested).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedReply {
    /// The save it answers is ours, and (two-phase) we committed the identity the server
    /// prepared — after checking it is the identity of what we sent: the file holds it.
    Proof,
    /// It answers a two-phase save we never committed (a buggy or replaying server): the
    /// save FAILED, whatever the server says (the journal is kept, the user told).
    NotCommitted,
    /// No save of ours is waiting for it (a replayed or late reply): ignored.
    Unknown,
}

/// Classify a `DocSaved` reply for a tracked save: `(gated, committed)`, or None.
pub fn saved_reply(track: Option<(bool, bool)>) -> SavedReply {
    match track {
        None => SavedReply::Unknown,
        Some((true, false)) => SavedReply::NotCommitted,
        Some(_) => SavedReply::Proof,
    }
}

struct DocsShared {
    loads: HashMap<u64, Acc>,
    saves: HashMap<u64, SaveTrack>,
    resource_ops: std::collections::HashSet<u64>,
    stats: std::collections::HashSet<u64>,
    ready: Vec<DocEvent>,
    dead: Option<String>,
    waker: Waker,
}

struct DocsSink {
    s: Arc<Mutex<DocsShared>>,
    conn: Connection,
}

fn load_message(code: u16, server: &str, size: Option<u64>) -> String {
    match code {
        code::TOO_LARGE => match size {
            Some(len) => format!("The file is too large to open ({} MB).", len / (1024 * 1024)),
            None => "The file is too large to open.".into(),
        },
        code::BINARY => server.to_string(),
        code::TIMEOUT => "The file cannot be opened: the WSL server did not answer in time.".into(),
        code::DISCONNECTED => format!("The file cannot be opened: the connection to WSL was lost ({server})."),
        _ => format!("The file cannot be opened: {server}."),
    }
}

fn save_failure(code: u16, message: String) -> SaveFailure {
    match code {
        code::TIMEOUT => SaveFailure::Timeout,
        code::DISCONNECTED => SaveFailure::Disconnected(message),
        _ => SaveFailure::Other(message),
    }
}

impl DocsShared {
    fn fail_save(&mut self, id: u64, failure: SaveFailure) -> bool {
        match self.saves.remove(&id) {
            Some(t) => {
                // Dropping the sender wakes a save thread waiting for the prepared identity.
                let committed = t.committed.load(Ordering::SeqCst);
                self.ready.push(DocEvent::SaveFailed { id, failure, committed, prepared: t.seen });
                true
            }
            None => false,
        }
    }
}

impl Sink for DocsSink {
    fn deliver(&self, link: &Link, chan: u32, m: Msg, size: u32) {
        // Consumed at once: document bytes go straight into the document's buffer.
        if size > 0 {
            link.consumed(chan, size);
        }
        let mut s = lock(&self.s);
        let mut wake = true;
        match m {
            Msg::DocHead(h) => {
                if let Some(a) = s.loads.get_mut(&h.id) {
                    if h.size > MAX_FILE_BYTES {
                        let path = a.path.clone();
                        s.loads.remove(&h.id);
                        s.ready.push(DocEvent::LoadFailed { id: h.id, path, code: code::TOO_LARGE, message: load_message(code::TOO_LARGE, "", Some(h.size)) });
                    } else {
                        // Progress re-arms the deadline: it bounds silence, not size.
                        self.conn.add_deadline(h.id, chan, self.conn.request_timeout());
                        a.bytes.reserve(h.size as usize);
                        a.head = Some(h);
                        wake = false;
                    }
                } else {
                    wake = false;
                }
            }
            Msg::DocData(d) => {
                wake = false;
                let over = match s.loads.get_mut(&d.id) {
                    Some(a) => {
                        a.bytes.extend_from_slice(&d.bytes.0);
                        self.conn.add_deadline(d.id, chan, self.conn.request_timeout());
                        a.bytes.len() as u64 > MAX_FILE_BYTES
                    }
                    None => false,
                };
                if over && let Some(a) = s.loads.remove(&d.id) {
                    self.conn.clear_deadline(d.id);
                    s.ready.push(DocEvent::LoadFailed { id: d.id, path: a.path, code: code::TOO_LARGE, message: load_message(code::TOO_LARGE, "", None) });
                    wake = true;
                }
            }
            Msg::DocEnd(e) => {
                self.conn.clear_deadline(e.id);
                wake = false;
                if let Some(a) = s.loads.remove(&e.id) {
                    let shared = self.s.clone();
                    let id = e.id;
                    let server_ident = e.hash.map(|h| (e.len, hash_in(h)));
                    // Hash (and decode) off the reader thread (a 200 MB file takes a while).
                    let _ = std::thread::Builder::new().name("ferrum-remote-decode".into()).spawn(move || {
                        let Some(head) = a.head else { return };
                        let mine = (a.bytes.len() as u64, ferrum_text::hash::hash128(&a.bytes));
                        let ev = if server_ident.is_some_and(|si| si != mine) {
                            DocEvent::LoadFailed {
                                id,
                                path: a.path,
                                code: code::IO,
                                message: "The file cannot be opened: the bytes received differ from the file on the WSL server (transfer damaged).".into(),
                            }
                        } else if a.raw {
                            DocEvent::LoadedRaw {
                                id,
                                path: a.path,
                                bytes: a.bytes,
                                stamp: stamp_in(&head.stamp),
                                readonly: head.readonly,
                                canonical: head.canonical,
                                ident: server_ident,
                            }
                        } else {
                            let (text, report) = ferrum_text::decode_bytes_with_report(a.bytes);
                            DocEvent::Loaded { id, path: a.path, text, report, stamp: stamp_in(&head.stamp), readonly: head.readonly, canonical: head.canonical, ident: server_ident }
                        };
                        let mut s = lock(&shared);
                        s.ready.push(ev);
                        let w = s.waker.clone();
                        drop(s);
                        w();
                    });
                }
            }
            Msg::Error(e) => {
                self.conn.clear_deadline(e.id);
                if let Some(a) = s.loads.remove(&e.id) {
                    s.ready.push(DocEvent::LoadFailed { id: e.id, path: a.path, code: e.code, message: load_message(e.code, &e.message, None) });
                } else if s.resource_ops.remove(&e.id) {
                    s.ready.push(DocEvent::ResourceOpDone { id: e.id, result: Err(e.message) });
                } else if s.stats.remove(&e.id) {
                    s.ready.push(DocEvent::Stat { id: e.id, stamp: None, failed: true });
                } else if !s.fail_save(e.id, save_failure(e.code, e.message.clone())) {
                    wake = false;
                }
            }
            Msg::DocSavePrepared(p) => {
                wake = false;
                let w = WrittenBytes { len: p.len, hash: hash_in(p.hash), in_place: p.in_place };
                if let Some(t) = s.saves.get_mut(&p.id) {
                    t.seen = Some(w);
                    // The commit phase has its own deadline.
                    self.conn.add_deadline(p.id, chan, self.conn.request_timeout());
                    if let Some(tx) = t.prepared.take() {
                        let _ = tx.send(w);
                    }
                }
            }
            Msg::DocSaved(d) => {
                self.conn.clear_deadline(d.id);
                let t = s.saves.remove(&d.id);
                match saved_reply(t.as_ref().map(|t| (t.gated, t.committed.load(Ordering::SeqCst)))) {
                    SavedReply::Proof => s.ready.push(DocEvent::Saved { id: d.id, stamp: stamp_in(&d.stamp) }),
                    SavedReply::NotCommitted => {
                        log::warn!("remote: the server answered 'saved' for a save that was never committed");
                        s.ready.push(DocEvent::SaveFailed { id: d.id, failure: SaveFailure::Other("the WSL server reported a save that was never committed".into()), committed: false, prepared: None });
                    }
                    SavedReply::Unknown => wake = false,
                }
            }
            Msg::DocSaveFailed(f) => {
                self.conn.clear_deadline(f.id);
                let failure = match f.kind {
                    SaveFailKind::ReadOnly => SaveFailure::ReadOnly,
                    SaveFailKind::Lossy => SaveFailure::Lossy,
                    SaveFailKind::Other => SaveFailure::Other(f.message),
                    SaveFailKind::Changed => SaveFailure::Changed { written: f.written, found: f.found.as_ref().map(stamp_in) },
                };
                // The server answered: whatever it did is final (an abort left the file).
                match s.saves.remove(&f.id) {
                    Some(_) => s.ready.push(DocEvent::SaveFailed { id: f.id, failure, committed: false, prepared: None }),
                    None => wake = false,
                }
            }
            Msg::StatReply(r) => {
                self.conn.clear_deadline(r.id);
                s.stats.remove(&r.id);
                s.ready.push(DocEvent::Stat { id: r.id, stamp: r.stamp.as_ref().map(stamp_in), failed: false });
            }
            Msg::ResourceOpDone(d) => {
                self.conn.clear_deadline(d.id);
                s.resource_ops.remove(&d.id);
                let result = match d.error {
                    Some(e) => Err(e),
                    None => Ok(match (d.applied, d.path, d.dest) {
                        (0, Some(p), _) => ResourceApplied::Created(p),
                        (1, Some(from), Some(to)) => ResourceApplied::Renamed { from, to },
                        (2, Some(p), _) => ResourceApplied::Deleted(p),
                        _ => ResourceApplied::Skipped,
                    }),
                };
                s.ready.push(DocEvent::ResourceOpDone { id: d.id, result });
            }
            Msg::ChannelError(e) => s.dead = Some(e.message),
            _ => wake = false,
        }
        let w = s.waker.clone();
        drop(s);
        if wake {
            w();
        }
    }

    fn disconnect(&self, reason: &str) {
        let mut s = lock(&self.s);
        s.dead = Some(reason.to_string());
        let loads: Vec<(u64, Acc)> = s.loads.drain().collect();
        for (id, a) in loads {
            s.ready.push(DocEvent::LoadFailed { id, path: a.path, code: code::DISCONNECTED, message: load_message(code::DISCONNECTED, reason, None) });
        }
        let saves: Vec<u64> = s.saves.keys().copied().collect();
        for id in saves {
            s.fail_save(id, SaveFailure::Disconnected(reason.to_string()));
        }
        for id in std::mem::take(&mut s.resource_ops) {
            s.ready.push(DocEvent::ResourceOpDone { id, result: Err(format!("the connection to WSL was lost ({reason})")) });
        }
        for id in std::mem::take(&mut s.stats) {
            s.ready.push(DocEvent::Stat { id, stamp: None, failed: true });
        }
        let w = s.waker.clone();
        drop(s);
        w();
    }
}

pub struct RemoteDocs {
    chan: Chan,
    s: Arc<Mutex<DocsShared>>,
}

pub fn encoding_out(e: Encoding) -> EncodingW {
    match e {
        Encoding::Utf8 => EncodingW::Utf8,
        Encoding::Utf8Bom => EncodingW::Utf8Bom,
        Encoding::Utf16Le => EncodingW::Utf16Le,
        Encoding::Utf16Be => EncodingW::Utf16Be,
    }
}

/// The gate of a two-phase save: called on the save thread with the identity of the bytes
/// the server prepared; `true` commits.
pub type SaveGate = Box<dyn FnOnce(&WrittenBytes) -> bool + Send>;

impl RemoteDocs {
    pub fn new(conn: &Connection, waker: Waker) -> RemoteDocs {
        let s = Arc::new(Mutex::new(DocsShared {
            loads: HashMap::new(),
            saves: HashMap::new(),
            resource_ops: Default::default(),
            stats: Default::default(),
            ready: Vec::new(),
            dead: None,
            waker: waker.clone(),
        }));
        let sink = Arc::new(DocsSink { s: s.clone(), conn: conn.clone() });
        let q = Chan::new_queue(waker);
        let chan = Chan::open_with(conn, Msg::OpenFs(msg::OpenFs {}), q, sink, Some(DOCS_WINDOW));
        RemoteDocs { chan, s }
    }

    fn start_load(&self, path: &RemotePath, raw: bool) -> u64 {
        let id = self.chan.conn.next_id();
        lock(&self.s).loads.insert(id, Acc { path: path.clone(), head: None, bytes: Vec::new(), raw });
        if !self.chan.request(id, msg::DocLoad { id, path: path.clone(), max_bytes: MAX_FILE_BYTES }) {
            let mut s = lock(&self.s);
            s.loads.remove(&id);
            s.ready.push(DocEvent::LoadFailed { id, path: path.clone(), code: code::DISCONNECTED, message: load_message(code::DISCONNECTED, "not connected", None) });
            let w = s.waker.clone();
            drop(s);
            w();
        }
        id
    }

    /// Start loading `path` (result: [`DocEvent::Loaded`] / [`DocEvent::LoadFailed`]).
    pub fn load(&self, path: &RemotePath) -> u64 {
        self.start_load(path, false)
    }

    /// Start loading `path` undecoded (result: [`DocEvent::LoadedRaw`] /
    /// [`DocEvent::LoadFailed`]).
    pub fn load_raw(&self, path: &RemotePath) -> u64 {
        self.start_load(path, true)
    }

    /// Cancel a load or a save in progress.
    pub fn cancel(&self, id: u64) {
        lock(&self.s).loads.remove(&id);
        self.chan.done(id);
        self.chan.send(msg::Cancel { id });
    }

    /// Save `rope` (LF text) to `path` with the given encoding and line ending (result:
    /// [`DocEvent::Saved`] with the new stamp / [`DocEvent::SaveFailed`]). Streams from a
    /// worker thread; returns at once.
    pub fn save(&self, path: &RemotePath, rope: &Rope, line_ending: LineEnding, encoding: Encoding, opts: ferrum_text::SaveOptions, create_parents: bool) -> u64 {
        self.start_save(path, rope, line_ending, encoding, opts, create_parents, None)
    }

    /// Two-phase save (see the module docs): `gate` runs on the save thread once the
    /// server has written and synced the temp file; the file is renamed only if it returns
    /// true. Needs the `save-two-phase` capability.
    #[allow(clippy::too_many_arguments)]
    pub fn save_gated(
        &self,
        path: &RemotePath,
        rope: &Rope,
        line_ending: LineEnding,
        encoding: Encoding,
        opts: ferrum_text::SaveOptions,
        create_parents: bool,
        gate: SaveGate,
    ) -> u64 {
        self.start_save(path, rope, line_ending, encoding, opts, create_parents, Some(gate))
    }

    #[allow(clippy::too_many_arguments)]
    fn start_save(
        &self,
        path: &RemotePath,
        rope: &Rope,
        line_ending: LineEnding,
        encoding: Encoding,
        opts: ferrum_text::SaveOptions,
        create_parents: bool,
        gate: Option<SaveGate>,
    ) -> u64 {
        let id = self.chan.conn.next_id();
        let begin = msg::DocSaveBegin {
            id,
            path: path.clone(),
            encoding: encoding_out(encoding),
            eol: if line_ending == LineEnding::Crlf { EolW::Crlf } else { EolW::Lf },
            overwrite_readonly: opts.overwrite_readonly,
            allow_lossy: opts.allow_lossy,
            create_parents,
            total_len: rope.len_bytes() as u64,
            two_phase: gate.is_some(),
            // The identity guard travels with the save (`SaveOptions::with_guard_of`).
            guard: matches!(opts.guard, ferrum_text::Guard::Check { .. }),
            believed: match opts.guard {
                ferrum_text::Guard::Check { believed, .. } => believed.as_ref().map(stamp_out),
                ferrum_text::Guard::None => None,
            },
            overwrite: matches!(opts.guard, ferrum_text::Guard::Check { overwrite: true, .. }),
            only: matches!(opts.guard, ferrum_text::Guard::Check { only: Some(_), .. }),
            only_stamp: match opts.guard {
                ferrum_text::Guard::Check { only: Some(Some(s)), .. } => Some(stamp_out(&s)),
                _ => None,
            },
        };
        let committed = Arc::new(AtomicBool::new(false));
        let (ptx, prx): (Option<Sender<WrittenBytes>>, Option<Receiver<WrittenBytes>>) = match gate {
            Some(_) => {
                let (a, b) = bounded(1);
                (Some(a), Some(b))
            }
            None => (None, None),
        };
        let link = match self.chan.conn.link().filter(|_| self.dead().is_none()) {
            Some(l) => l,
            None => {
                let mut s = lock(&self.s);
                let why = s.dead.clone().unwrap_or_else(|| "not connected".into());
                s.ready.push(DocEvent::SaveFailed { id, failure: SaveFailure::Disconnected(why), committed: false, prepared: None });
                let w = s.waker.clone();
                drop(s);
                w();
                return id;
            }
        };
        let gated = gate.is_some();
        lock(&self.s).saves.insert(id, SaveTrack { prepared: ptx, seen: None, committed: committed.clone(), gated });
        let (rope, chan, conn) = (rope.clone(), self.chan.id, self.chan.conn.clone());
        conn.add_deadline(id, chan, conn.request_timeout() * 2);
        let spawned = std::thread::Builder::new().name("ferrum-remote-save".into()).spawn(move || {
            link.send(chan, &Msg::DocSaveBegin(begin));
            let mut buf: Vec<u8> = Vec::with_capacity(SAVE_CHUNK + 4096);
            for c in rope.chunks() {
                buf.extend_from_slice(c.as_bytes());
                if buf.len() >= SAVE_CHUNK && !link.send_blocking(chan, &Msg::DocSaveData(msg::DocSaveData { id, text: Bytes(std::mem::take(&mut buf)) })) {
                    return;
                }
            }
            if !buf.is_empty() && !link.send_blocking(chan, &Msg::DocSaveData(msg::DocSaveData { id, text: Bytes(buf) })) {
                return;
            }
            link.send(chan, &Msg::DocSaveCommit(msg::DocSaveCommit { id }));
            let (Some(gate), Some(rx)) = (gate, prx) else { return };
            // Wait for the prepared identity (a timeout / disconnect drops the sender).
            let Ok(w) = rx.recv() else { return };
            let commit = gate(&w);
            if commit {
                committed.store(true, Ordering::SeqCst);
            }
            link.send(chan, &Msg::DocSaveFinish(msg::DocSaveFinish { id, commit }));
        });
        if let Err(e) = spawned {
            let mut s = lock(&self.s);
            s.fail_save(id, SaveFailure::Other(e.to_string()));
        }
        id
    }

    /// Current stamp of `path` (result: [`DocEvent::Stat`]; `None` when missing, or with
    /// `failed` when the request failed).
    pub fn stat(&self, path: &RemotePath) -> u64 {
        let id = self.chan.conn.next_id();
        lock(&self.s).stats.insert(id);
        if !self.chan.request(id, msg::Stat { id, path: path.clone() }) {
            let mut s = lock(&self.s);
            s.stats.remove(&id);
            s.ready.push(DocEvent::Stat { id, stamp: None, failed: true });
        }
        id
    }

    /// Run one LSP resource operation on the server, contained in `roots` (result:
    /// [`DocEvent::ResourceOpDone`]). Needs the `resource-ops` capability.
    pub fn resource_op(&self, op: &RemoteResourceOp, roots: &[RemotePath]) -> u64 {
        let id = self.chan.conn.next_id();
        let (kind, path, dest, overwrite, iie, recursive, iine) = match op.clone() {
            RemoteResourceOp::Create { path, overwrite, ignore_if_exists } => (ResourceOpKind::Create, path, None, overwrite, ignore_if_exists, false, false),
            RemoteResourceOp::Rename { from, to, overwrite, ignore_if_exists } => (ResourceOpKind::Rename, from, Some(to), overwrite, ignore_if_exists, false, false),
            RemoteResourceOp::Delete { path, recursive, ignore_if_not_exists } => (ResourceOpKind::Delete, path, None, false, false, recursive, ignore_if_not_exists),
        };
        lock(&self.s).resource_ops.insert(id);
        let req = msg::ResourceOpReq { id, kind, path, dest, overwrite, ignore_if_exists: iie, recursive, ignore_if_not_exists: iine, roots: roots.to_vec() };
        if !self.chan.request(id, req) {
            let mut s = lock(&self.s);
            s.resource_ops.remove(&id);
            s.ready.push(DocEvent::ResourceOpDone { id, result: Err("not connected".into()) });
        }
        id
    }

    pub fn poll(&mut self) -> Vec<DocEvent> {
        std::mem::take(&mut lock(&self.s).ready)
    }

    pub fn dead(&self) -> Option<String> {
        lock(&self.s).dead.clone().or_else(|| self.chan.dead())
    }

    pub fn has_pending(&self) -> bool {
        let s = lock(&self.s);
        !s.loads.is_empty() || !s.saves.is_empty() || !s.resource_ops.is_empty() || !s.stats.is_empty()
    }
}

#[cfg(test)]
mod saved_reply_tests {
    use super::*;

    /// `DocSaved` is proof only for a save of ours that we committed (two-phase) —
    /// a reply for a save never committed is a failed save; a replayed one is ignored.
    #[test]
    fn doc_saved_is_proof_only_after_our_commit() {
        assert_eq!(saved_reply(Some((true, true))), SavedReply::Proof);
        assert_eq!(saved_reply(Some((true, false))), SavedReply::NotCommitted);
        assert_eq!(saved_reply(Some((false, false))), SavedReply::Proof, "a one-phase save has no commit step");
        assert_eq!(saved_reply(None), SavedReply::Unknown, "replayed / late");
    }
}
