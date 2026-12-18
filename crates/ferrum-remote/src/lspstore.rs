//! `RemoteLspStore`: the host's store of language servers (protocol 22, capability
//! `lsp-install`).
//!
//! The editor downloads a language server for the host's platform on the user's computer,
//! checks it there and sends it over the open connection: [`RemoteLspStore::put`] streams the
//! file on a thread of its own in pieces of one frame, waiting whenever the host has not taken
//! what was sent (the link's window), so neither side holds more than a window of it. The host
//! checks the size and the SHA-256 again before the file is used. [`RemoteLspStore::query`]
//! asks what the host has (on its login `PATH`, in its store), [`RemoteLspStore::remove`]
//! deletes the stored copies of one server. Every answer arrives through
//! [`RemoteLspStore::poll`] after the waker fired.

use crate::conn::{Chan, Connection};
use crate::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_remote_proto::msg::{self, Msg, code};
use ferrum_remote_proto::version::CAP_LSP_INSTALL;
use ferrum_remote_proto::wire::Bytes;
use std::collections::HashSet;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A language server file of the editor's component list, for the host's platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostFile {
    /// The component id (`lsp-<server>-<platform>`).
    pub id: String,
    pub file: String,
    pub size: u64,
    pub sha256: [u8; 32],
    /// A server of several files: `file` is its archive, and this is the digest of the files
    /// the host unpacks from it (capability `lsp-trees`).
    pub tree: Option<[u8; 32]>,
}

impl HostFile {
    pub(crate) fn wire(&self) -> msg::LspFileW {
        msg::LspFileW { id: self.id.clone(), file: self.file.clone(), size: self.size, sha256: Bytes(self.sha256.to_vec()), tree: self.tree.map(|t| Bytes(t.to_vec())) }
    }
}

/// What the host has of one server of its catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRow {
    pub server: String,
    /// The program of that name on the host's login `PATH`.
    pub on_path: Option<String>,
    /// The host's store holds the file the question named for the server.
    pub installed: bool,
    /// The bytes that copy takes on the host's disk (0: the host did not say).
    pub bytes: u64,
}

/// Why a transfer, a question or a removal ended without what was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreFailure {
    /// The file on this computer could not be opened, did not pass its check or could not be
    /// read: nothing of it was kept on the host.
    Local,
    /// The user cancelled the transfer.
    Cancelled,
    /// The host refused, or the connection was lost.
    Host,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreEvent {
    /// The answer to [`RemoteLspStore::query`].
    /// `go`: the host's `go` program; `gopls`: its gopls, on `PATH` or where Go installs
    /// programs (both `None` from a host that does not say).
    State { id: u64, rows: Vec<HostRow>, go: Option<String>, gopls: Option<String> },
    /// A transfer ([`RemoteLspStore::put`]) ended with the file in place, checked by the host;
    /// or a removal ([`RemoteLspStore::remove`]) is done.
    Done { id: u64 },
    Failed { id: u64, why: StoreFailure, message: String },
}

/// How a transfer's thread is told to stop.
const RUN: u8 = 0;
/// The user cancelled: tell the host and report it.
const CANCEL: u8 = 1;
/// The host has answered or the channel is gone: stop without another word.
const ENDED: u8 = 2;

/// One piece of a file: below one frame of the link with the message's own fields.
const PIECE: usize = 48 * 1024;

struct Put {
    id: u64,
    total: u64,
    sent: Arc<AtomicU64>,
    state: Arc<AtomicU8>,
}

/// Opens the file to send, already checked (size and SHA-256), at its start. Runs on the
/// transfer's thread.
pub type OpenChecked = Box<dyn FnOnce() -> Result<std::fs::File, String> + Send>;

pub struct RemoteLspStore {
    chan: Chan,
    waker: Waker,
    puts: Vec<Put>,
    /// Questions and removals waiting for their answer.
    asked: HashSet<u64>,
    /// What a transfer's thread reports itself (a file that cannot be read, a cancel it carried out).
    tx: Sender<StoreEvent>,
    rx: Receiver<StoreEvent>,
}

impl RemoteLspStore {
    /// `None`: the connected server keeps no language servers (it does not list the
    /// capability); nothing is opened.
    pub fn open(conn: &Connection, waker: Waker) -> Option<RemoteLspStore> {
        if !conn.server_has(CAP_LSP_INSTALL) {
            return None;
        }
        let chan = Chan::open(conn, Msg::OpenLspStore(msg::OpenLspStore {}), waker.clone(), None);
        let (tx, rx) = unbounded();
        Some(RemoteLspStore { chan, waker, puts: Vec::new(), asked: HashSet::new(), tx, rx })
    }

    /// Ask what the host has: one row per server of its catalogue; `files` are the editor's
    /// files for the host's platform. Answered [`StoreEvent::State`].
    pub fn query(&mut self, files: &[HostFile]) -> u64 {
        let id = self.chan.conn.next_id();
        self.asked.insert(id);
        self.chan.request(id, msg::LspStoreQuery { id, files: files.iter().map(HostFile::wire).collect() });
        id
    }

    /// Remove the host's stored copies of the server `file_id` names. Answered
    /// [`StoreEvent::Done`].
    pub fn remove(&mut self, file_id: &str) -> u64 {
        let id = self.chan.conn.next_id();
        self.asked.insert(id);
        self.chan.request(id, msg::LspStoreRemove { id, file_id: file_id.to_string() });
        id
    }

    /// Send `file` to the host. `open` gives the checked file on the transfer's thread; a file
    /// it refuses is never sent. Ends with [`StoreEvent::Done`] or [`StoreEvent::Failed`].
    pub fn put(&mut self, file: HostFile, open: OpenChecked) -> u64 {
        let id = self.chan.conn.next_id();
        let put = Put { id, total: file.size, sent: Arc::new(AtomicU64::new(0)), state: Arc::new(AtomicU8::new(RUN)) };
        let (sent, state) = (put.sent.clone(), put.state.clone());
        self.puts.push(put);
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        let fail = {
            let (tx, waker) = (tx.clone(), waker.clone());
            move |why: StoreFailure, message: String| {
                let _ = tx.send(StoreEvent::Failed { id, why, message });
                waker();
            }
        };
        let Some(link) = self.chan.link() else {
            fail(StoreFailure::Host, "not connected".into());
            return id;
        };
        let chan = self.chan.id;
        let fail2 = fail.clone();
        let spawned = std::thread::Builder::new().name("ferrum-lsp-send".into()).spawn(move || {
            let mut source = match open() {
                Ok(f) => f,
                Err(why) => return fail(StoreFailure::Local, why),
            };
            // Wait while the host has not taken what was sent; look at the stop flag meanwhile.
            let send = |m: Msg| -> bool {
                loop {
                    if state.load(Ordering::SeqCst) != RUN {
                        return false;
                    }
                    match link.send_blocking_until(chan, &m, Instant::now() + Duration::from_millis(200)) {
                        Some(ok) => return ok,
                        None => continue,
                    }
                }
            };
            let stopped = |sent_cancel: bool| match state.load(Ordering::SeqCst) {
                CANCEL => {
                    if sent_cancel {
                        link.send(chan, &Msg::LspStoreCancel(msg::LspStoreCancel { id }));
                    }
                    fail(StoreFailure::Cancelled, "cancelled".into());
                }
                ENDED => {}
                _ => fail(StoreFailure::Host, "the connection was lost".into()),
            };
            if !send(Msg::LspStorePut(msg::LspStorePut { id, file: file.wire() })) {
                return stopped(false);
            }
            let mut left = file.size;
            let mut percent = 0;
            while left > 0 {
                let mut piece = vec![0u8; PIECE.min(left as usize)];
                let n = match source.read(&mut piece) {
                    Ok(0) => {
                        link.send(chan, &Msg::LspStoreCancel(msg::LspStoreCancel { id }));
                        return fail(StoreFailure::Local, "the file is shorter than its size in the component list".into());
                    }
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        link.send(chan, &Msg::LspStoreCancel(msg::LspStoreCancel { id }));
                        return fail(StoreFailure::Local, e.to_string());
                    }
                };
                piece.truncate(n);
                if !send(Msg::LspStoreData(msg::LspStoreData { id, data: Bytes(piece) })) {
                    return stopped(true);
                }
                left -= n as u64;
                let done = sent.fetch_add(n as u64, Ordering::SeqCst) + n as u64;
                // One wake per percent: the status item counts up without a timer.
                let now = (done.min(file.size) * 100).checked_div(file.size).unwrap_or(100);
                if now != percent {
                    percent = now;
                    waker();
                }
            }
            if !send(Msg::LspStoreCommit(msg::LspStoreCommit { id })) {
                stopped(true);
            }
        });
        if let Err(e) = spawned {
            fail2(StoreFailure::Local, format!("no thread for the transfer: {e}"));
        }
        id
    }

    /// Cancel a transfer: what the host received is deleted there. Its end is reported as
    /// [`StoreFailure::Cancelled`].
    pub fn cancel(&self, id: u64) {
        if let Some(p) = self.puts.iter().find(|p| p.id == id) {
            let _ = p.state.compare_exchange(RUN, CANCEL, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    /// `(bytes handed to the connection, bytes of the file)` of a running transfer.
    pub fn progress(&self, id: u64) -> Option<(u64, u64)> {
        self.puts.iter().find(|p| p.id == id).map(|p| (p.sent.load(Ordering::SeqCst).min(p.total), p.total))
    }

    /// Is anything waiting for the host: a transfer, a question, a removal?
    pub fn busy(&self) -> bool {
        !self.puts.is_empty() || !self.asked.is_empty()
    }

    pub fn dead(&self) -> Option<String> {
        self.chan.dead()
    }

    /// The end of transfer `id`, once: its thread stops and later words about it are dropped.
    fn end_put(&mut self, id: u64) -> bool {
        match self.puts.iter().position(|p| p.id == id) {
            Some(i) => {
                self.puts.remove(i).state.store(ENDED, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    pub fn poll(&mut self) -> Vec<StoreEvent> {
        let mut out = Vec::new();
        // What a thread said of its own transfer.
        for e in self.rx.try_iter().collect::<Vec<_>>() {
            if let StoreEvent::Failed { id, .. } = &e
                && self.end_put(*id)
            {
                out.push(e);
            }
        }
        for m in self.chan.drain() {
            match m {
                Msg::LspStoreState(s) if self.asked.remove(&s.id) => {
                    self.chan.done(s.id);
                    let rows = s.rows.into_iter().map(|r| HostRow { server: r.server, on_path: r.on_path, installed: r.installed, bytes: r.bytes }).collect();
                    out.push(StoreEvent::State { id: s.id, rows, go: s.go, gopls: s.gopls });
                }
                Msg::LspStoreDone(d) => {
                    if self.asked.remove(&d.id) {
                        self.chan.done(d.id);
                        out.push(StoreEvent::Done { id: d.id });
                    } else if self.end_put(d.id) {
                        out.push(StoreEvent::Done { id: d.id });
                    }
                }
                Msg::Error(e) => {
                    if self.asked.remove(&e.id) {
                        self.chan.done(e.id);
                        out.push(StoreEvent::Failed { id: e.id, why: StoreFailure::Host, message: e.message });
                    } else if self.end_put(e.id) {
                        let why = if e.code == code::CANCELLED { StoreFailure::Cancelled } else { StoreFailure::Host };
                        out.push(StoreEvent::Failed { id: e.id, why, message: e.message });
                    }
                }
                _ => {}
            }
        }
        if let Some(reason) = self.chan.dead() {
            let ids: Vec<u64> = self.puts.iter().map(|p| p.id).chain(self.asked.drain()).collect();
            for id in ids {
                self.end_put(id);
                out.push(StoreEvent::Failed { id, why: StoreFailure::Host, message: reason.clone() });
            }
        }
        out
    }
}

impl Drop for RemoteLspStore {
    /// The channel closes with this value (the host deletes what an unfinished transfer left);
    /// the threads stop at their next piece.
    fn drop(&mut self) {
        for p in &self.puts {
            p.state.store(ENDED, Ordering::SeqCst);
        }
    }
}
