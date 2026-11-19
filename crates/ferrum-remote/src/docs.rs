//! `RemoteDocs`: document load / save / stat on the server, with the results the local
//! `DocStore` loader / saver produce (decoded text + report + disk stamp, typed save
//! failures).
//!
//! Differences from the local loader: the bytes are received on the connection's reader
//! thread (no UI-thread copying) and decoded with `ferrum_text::decode_bytes_with_report`
//! on a worker thread, so [`RemoteDocs::poll`] only hands over finished results. Saving
//! takes the rope (an O(1) clone) and streams it from a worker thread as UTF-8 with LF
//! line endings; the server rebuilds the snapshot and runs the same atomic save. The
//! lossy-encoding refusal stays client-side (`Buffer::save_snapshot_with`).

use crate::conn::{Chan, Connection, Sink, lock};
use crate::Waker;
use ferrum_remote_proto::msg::{self, EncodingW, EolW, Msg, SaveFailKind, Stamp, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::{Link, RemotePath};
use ferrum_text::{Encoding, LineEnding, LoadReport, LoadedText, Rope};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Same cap as the local document store.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Receive window of the documents channel (throughput of large loads).
pub const DOCS_WINDOW: u32 = 8 * 1024 * 1024;
const SAVE_CHUNK: usize = 256 * 1024;

/// Modification time + length, as the local `DiskStamp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskStamp {
    pub mtime: Option<SystemTime>,
    pub len: u64,
}

pub fn stamp_in(s: &Stamp) -> DiskStamp {
    let mtime = s.mtime.and_then(|(secs, nanos)| {
        let d = std::time::Duration::new(secs.unsigned_abs(), nanos.min(999_999_999));
        if secs >= 0 { SystemTime::UNIX_EPOCH.checked_add(d) } else { SystemTime::UNIX_EPOCH.checked_sub(d) }
    });
    DiskStamp { mtime, len: s.len }
}

/// Why a save failed (as the local `SaveFailure`: the first two can be retried with an
/// override).
#[derive(Clone, Debug, PartialEq)]
pub enum SaveFailure {
    ReadOnly,
    Lossy,
    Other(String),
}

#[derive(Debug)]
pub enum DocEvent {
    Loaded { id: u64, path: RemotePath, text: LoadedText, report: LoadReport, stamp: DiskStamp, readonly: bool },
    /// `message` is the text the local loader shows for the same failure.
    LoadFailed { id: u64, path: RemotePath, code: u16, message: String },
    Saved { id: u64, stamp: DiskStamp },
    SaveFailed { id: u64, failure: SaveFailure },
    Stat { id: u64, stamp: Option<DiskStamp> },
}

struct Acc {
    path: RemotePath,
    head: Option<msg::DocHead>,
    bytes: Vec<u8>,
}

struct DocsShared {
    loads: HashMap<u64, Acc>,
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
                    }
                }
                wake = false;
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
                if let Some(a) = s.loads.remove(&e.id) {
                    let shared = self.s.clone();
                    let id = e.id;
                    // Decode off the reader thread (a 200 MB file takes a while).
                    let _ = std::thread::Builder::new().name("ferrum-remote-decode".into()).spawn(move || {
                        let Some(head) = a.head else { return };
                        let (text, report) = ferrum_text::decode_bytes_with_report(a.bytes);
                        let ev = DocEvent::Loaded { id, path: a.path, text, report, stamp: stamp_in(&head.stamp), readonly: head.readonly };
                        let mut s = lock(&shared);
                        s.ready.push(ev);
                        let w = s.waker.clone();
                        drop(s);
                        w();
                    });
                }
                wake = false;
            }
            Msg::Error(e) => {
                self.conn.clear_deadline(e.id);
                if let Some(a) = s.loads.remove(&e.id) {
                    s.ready.push(DocEvent::LoadFailed { id: e.id, path: a.path, code: e.code, message: load_message(e.code, &e.message, None) });
                } else {
                    // A save (or stat) that failed before it started.
                    s.ready.push(DocEvent::SaveFailed { id: e.id, failure: SaveFailure::Other(e.message) });
                }
            }
            Msg::DocSaved(d) => {
                self.conn.clear_deadline(d.id);
                s.ready.push(DocEvent::Saved { id: d.id, stamp: stamp_in(&d.stamp) });
            }
            Msg::DocSaveFailed(f) => {
                self.conn.clear_deadline(f.id);
                let failure = match f.kind {
                    SaveFailKind::ReadOnly => SaveFailure::ReadOnly,
                    SaveFailKind::Lossy => SaveFailure::Lossy,
                    SaveFailKind::Other => SaveFailure::Other(f.message),
                };
                s.ready.push(DocEvent::SaveFailed { id: f.id, failure });
            }
            Msg::StatReply(r) => {
                self.conn.clear_deadline(r.id);
                s.ready.push(DocEvent::Stat { id: r.id, stamp: r.stamp.as_ref().map(stamp_in) });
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

impl RemoteDocs {
    pub fn new(conn: &Connection, waker: Waker) -> RemoteDocs {
        let s = Arc::new(Mutex::new(DocsShared { loads: HashMap::new(), ready: Vec::new(), dead: None, waker: waker.clone() }));
        let sink = Arc::new(DocsSink { s: s.clone(), conn: conn.clone() });
        let q = Chan::new_queue(waker);
        let chan = Chan::open_with(conn, Msg::OpenFs(msg::OpenFs {}), q, sink, Some(DOCS_WINDOW));
        RemoteDocs { chan, s }
    }

    /// Start loading `path` (result: [`DocEvent::Loaded`] / [`DocEvent::LoadFailed`]).
    pub fn load(&self, path: &RemotePath) -> u64 {
        let id = self.chan.conn.next_id();
        lock(&self.s).loads.insert(id, Acc { path: path.clone(), head: None, bytes: Vec::new() });
        if !self.chan.request(id, msg::DocLoad { id, path: path.clone(), max_bytes: MAX_FILE_BYTES }) {
            let mut s = lock(&self.s);
            s.loads.remove(&id);
            s.ready.push(DocEvent::LoadFailed { id, path: path.clone(), code: code::DISCONNECTED, message: load_message(code::DISCONNECTED, "not connected", None) });
        }
        id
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
    pub fn save(
        &self,
        path: &RemotePath,
        rope: &Rope,
        line_ending: LineEnding,
        encoding: Encoding,
        opts: ferrum_text::SaveOptions,
        create_parents: bool,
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
        };
        let Some(link) = self.chan.conn.link() else {
            lock(&self.s).ready.push(DocEvent::SaveFailed { id, failure: SaveFailure::Other("not connected".into()) });
            return id;
        };
        let (rope, chan, conn) = (rope.clone(), self.chan.id, self.chan.conn.clone());
        conn.add_deadline(id, chan, conn.request_timeout().max(std::time::Duration::from_secs(60)));
        let _ = std::thread::Builder::new().name("ferrum-remote-save".into()).spawn(move || {
            link.send(chan, &Msg::DocSaveBegin(begin));
            let mut buf: Vec<u8> = Vec::with_capacity(SAVE_CHUNK + 4096);
            for c in rope.chunks() {
                buf.extend_from_slice(c.as_bytes());
                if buf.len() >= SAVE_CHUNK && !link.send_blocking(chan, &Msg::DocSaveData(msg::DocSaveData { id, text: Bytes(std::mem::take(&mut buf)) })) {
                    return;
                }
            }
            if !buf.is_empty() {
                link.send_blocking(chan, &Msg::DocSaveData(msg::DocSaveData { id, text: Bytes(buf) }));
            }
            link.send(chan, &Msg::DocSaveCommit(msg::DocSaveCommit { id }));
        });
        id
    }

    /// Current stamp of `path` (result: [`DocEvent::Stat`]).
    pub fn stat(&self, path: &RemotePath) -> u64 {
        let id = self.chan.conn.next_id();
        self.chan.request(id, msg::Stat { id, path: path.clone() });
        id
    }

    pub fn poll(&mut self) -> Vec<DocEvent> {
        std::mem::take(&mut lock(&self.s).ready)
    }

    pub fn dead(&self) -> Option<String> {
        lock(&self.s).dead.clone().or_else(|| self.chan.dead())
    }

    pub fn has_pending(&self) -> bool {
        !lock(&self.s).loads.is_empty()
    }
}
