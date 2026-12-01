//! The guest's documents: a document of a
//! guest window loads from the host's snapshot and follows the host's ops through
//! `ferrum_collab::sync::GuestDoc`. No save, no journal, no file on the guest's disk; in
//!
//! The `Document` keeps owning its `Buffer` (views, syntax and search read it there); the
//! `GuestDoc` gets it for the duration of each call (`with_buffer`), so a snapshot that
//! rebuilds the buffer hands the new one to the document.

use crate::docs::{DocId, Document, LoadState, StoreEvent};
use ferrum_collab::sync::{GuestDoc, GuestEvent, Limits};
use ferrum_remote::{CollabChannel, Msg, RemotePath};
use std::collections::HashMap;

/// What every edit of a guest document is refused with in a read-only role.
pub const READ_ONLY: &str = "Cannot edit in a read-only collaboration session.";

pub struct CollabBackend {
    chan: CollabChannel,
    docs: HashMap<DocId, GuestDoc>,
    next_request: u64,
    pub convergence_failures: u64,
    pub resyncs: u64,
    /// The connection is gone: documents stay, read-only, nothing is sent.
    pub detached: bool,
}

/// The `GuestDoc` gets the document's buffer for the duration of `f`; whatever buffer it
/// holds afterwards (the same, or one rebuilt from a snapshot) goes back to the document.
fn with_buffer<T>(d: &mut Document, gd: &mut GuestDoc, f: impl FnOnce(&mut GuestDoc) -> T) -> T {
    if let Some(b) = gd.buffer_mut() {
        std::mem::swap(&mut d.buffer, b);
    }
    let r = f(gd);
    if let Some(b) = gd.buffer_mut() {
        std::mem::swap(&mut d.buffer, b);
    }
    r
}

/// The document a host-to-guest documents-channel message is about (`None`: a reply to a
/// request, or presence).
fn wire_doc(m: &Msg) -> Option<u32> {
    Some(match m {
        Msg::DocSnap(x) => x.doc,
        Msg::DocSnapEnd(x) => x.doc,
        Msg::DocReplicaRefused(x) => x.doc,
        Msg::DocRelay(x) => x.doc,
        Msg::DocFloor(x) => x.doc,
        Msg::DocState(x) => x.doc,
        Msg::DocCheck(x) => x.doc,
        Msg::DocReset(x) => x.doc,
        Msg::DocMoved(x) => x.doc,
        Msg::DocClosed(x) => x.doc,
        _ => return None,
    })
}

impl CollabBackend {
    pub fn new(chan: CollabChannel) -> CollabBackend {
        CollabBackend { chan, docs: HashMap::new(), next_request: 1, convergence_failures: 0, resyncs: 0, detached: false }
    }

    pub fn has(&self, id: DocId) -> bool {
        self.docs.contains_key(&id)
    }

    /// Ask the host for the document at `path` (the document exists, `Loading`).
    pub fn open(&mut self, id: DocId, path: &RemotePath) {
        let rid = self.next_request;
        self.next_request += 1;
        let (gd, m) = GuestDoc::open(rid, path.clone(), Limits::default());
        if !self.detached {
            self.chan.send(m);
        }
        self.docs.insert(id, gd);
    }

    /// The guest closed the document's last view.
    pub fn close(&mut self, id: DocId) {
        if let Some(mut gd) = self.docs.remove(&id)
            && let Some(m) = gd.close()
            && !self.detached
        {
            self.chan.send(m);
        }
    }

    /// The connection is gone: every document stays, read-only.
    pub fn detach(&mut self) {
        self.detached = true;
        for gd in self.docs.values_mut() {
            gd.detach();
        }
    }

    /// Dump-state: `[{path, phase, readOnly, generation, upto}]`.
    pub fn dump(&self, docs: &HashMap<DocId, Document>) -> serde_json::Value {
        let mut v: Vec<(DocId, serde_json::Value)> = self
            .docs
            .iter()
            .map(|(id, gd)| {
                (
                    *id,
                    serde_json::json!({
                        "doc": id,
                        "path": gd.path().display(),
                        "phase": format!("{:?}", gd.phase()),
                        "readOnly": docs.get(id).is_some_and(|d| d.read_only.is_some()),
                        "generation": gd.generation(),
                        "upto": gd.upto(),
                    }),
                )
            })
            .collect();
        v.sort_by_key(|x| x.0);
        serde_json::Value::Array(v.into_iter().map(|x| x.1).collect())
    }

    /// Take what the host sent, integrate it, end the turn (acknowledgements), and report
    /// what the workbench must know.
    pub fn poll(&mut self, docs: &mut HashMap<DocId, Document>, tab_width: u32, out: &mut Vec<StoreEvent>) {
        if self.detached {
            return;
        }
        let msgs = self.chan.drain();
        for m in msgs {
            let target = match &m {
                Msg::DocOpened(o) => self.docs.iter().find(|(_, g)| g.open_id() == o.id).map(|(id, _)| *id),
                Msg::DocOpenFailed(f) => self.docs.iter().find(|(_, g)| g.open_id() == f.id).map(|(id, _)| *id),
                other => wire_doc(other).and_then(|w| self.docs.iter().find(|(_, g)| g.doc() == Some(w)).map(|(id, _)| *id)),
            };
            let Some(id) = target else { continue };
            let (Some(d), Some(gd)) = (docs.get_mut(&id), self.docs.get_mut(&id)) else { continue };
            with_buffer(d, gd, |gd| gd.on_message(m));
        }
        let ids: Vec<DocId> = self.docs.keys().copied().collect();
        for id in ids {
            let (Some(d), Some(gd)) = (docs.get_mut(&id), self.docs.get_mut(&id)) else { continue };
            with_buffer(d, gd, GuestDoc::flush);
            for ev in gd.take_events() {
                match ev {
                    GuestEvent::Loaded => {
                        d.buffer.tab_width = tab_width;
                        d.large = d.buffer.len_bytes() > crate::docs::LARGE_FILE_BYTES;
                        d.load = LoadState::Ready;
                        d.read_only = Some(READ_ONLY.into());
                        out.push(StoreEvent::Loaded(id));
                    }
                    GuestEvent::Edited { edits, .. } => out.push(StoreEvent::CollabEdited { doc: id, edits }),
                    GuestEvent::Reset { lost, reason } => {
                        self.resyncs += 1;
                        log::info!("collab: document {id} resynchronised ({reason:?}, {lost} local change(s) lost)");
                    }
                    GuestEvent::ConvergenceFailure => self.convergence_failures += 1,
                    GuestEvent::OpenFailed { message, .. } => {
                        d.load = LoadState::Failed(message.clone());
                        d.read_only = Some(message.clone());
                        out.push(StoreEvent::LoadFailed(id, message));
                    }
                    GuestEvent::Closed { .. } => {
                        // The host closed it (its file was deleted): the buffer stays.
                        d.deleted_on_disk = true;
                        out.push(StoreEvent::RemoteDeleted(id));
                    }
                    GuestEvent::Moved(_) | GuestEvent::StateChanged => {}
                }
            }
            for m in gd.take_out() {
                self.chan.send(m);
            }
        }
    }
}

