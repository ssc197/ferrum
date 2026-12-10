//! The guest's documents `CollabBackend`, 6.1 to 6.7): a document of
//! a guest window loads from the host's snapshot and is edited together through
//! `ferrum_collab::sync::GuestDoc`. No journal and no file on the guest's disk; a save is
//! the host's (`DocSave`); the dirty dot is the host's word (`DocState`).
//!
//! The `Document` keeps owning its `Buffer` (views, syntax and search read it there, and
//! the guest's typing edits it there); the `GuestDoc` gets it for the duration of each
//! call (`with_buffer`), so a snapshot that rebuilds the buffer hands the new one to the
//! document. While a resynchronisation loads, the document keeps showing its last text
//! (read-only).

use crate::docs::{DocId, Document, LoadState, StoreEvent};
use ferrum_collab::sync::{GuestDoc, GuestEvent, Limits};
use ferrum_remote::{CollabChannel, Msg, RemotePath, msg_types as msg};
use ferrum_text::Buffer;
use std::collections::HashMap;

/// What every edit of a guest document is refused with in a read-only role.
pub const READ_ONLY: &str = "Cannot edit in a read-only collaboration session.";
/// While the host's snapshot of a document loads.
pub const LOADING: &str = "The host's text is loading.";

/// Documents smaller than this load without a progress notification.
const PROGRESS_MIN: u64 = 1 << 20;

/// A document's text before a resync: its length in bytes, its end point and LSP end.
type OldText = (usize, ferrum_text::Point, (u32, u32));

pub struct CollabBackend {
    chan: CollabChannel,
    docs: HashMap<DocId, GuestDoc>,
    next_request: u64,
    pub convergence_failures: u64,
    pub resyncs: u64,
    /// The connection is gone: documents stay, read-only, nothing is sent.
    pub detached: bool,
    /// Saves asked of the host: request id -> document.
    saves: HashMap<u64, DocId>,
    /// Documents being resynchronised: the text they had (bytes, end point, LSP end), the
    /// local changes lost, whether they had undo history.
    reloading: HashMap<DocId, (OldText, usize, bool)>,
    /// The last progress percentage shown per loading document, and how many progress
    /// updates were shown (dump-state `progressShown`).
    progress: HashMap<DocId, u8>,
    progress_shown: HashMap<DocId, u64>,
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
        CollabBackend {
            chan,
            docs: HashMap::new(),
            next_request: 1,
            convergence_failures: 0,
            resyncs: 0,
            detached: false,
            saves: HashMap::new(),
            reloading: HashMap::new(),
            progress: HashMap::new(),
            progress_shown: HashMap::new(),
        }
    }

    pub fn has(&self, id: DocId) -> bool {
        self.docs.contains_key(&id)
    }

    /// The host's id of document `id` (once the host opened it for this guest).
    pub fn wire_of(&self, id: DocId) -> Option<u32> {
        self.docs.get(&id).and_then(GuestDoc::doc)
    }

    /// The local document of the host's document `wire`.
    pub fn doc_of_wire(&self, wire: u32) -> Option<DocId> {
        self.docs.iter().find(|(_, g)| g.doc() == Some(wire)).map(|(id, _)| *id)
    }

    /// The virtual path of document `id`.
    pub fn path_of(&self, id: DocId) -> Option<RemotePath> {
        self.docs.get(&id).map(|g| g.path().clone())
    }

    /// Send this guest's presence (on the documents channel, after the turn's


    /// ops). False: not connected.
    pub fn send_presence(&mut self, presence: msg::PresenceW) -> bool {
        if self.detached {
            return false;
        }
        self.chan.send(Msg::PresenceMine(msg::PresenceMine { presence }));
        true
    }

    fn request_id(&mut self) -> u64 {
        let rid = self.next_request;
        self.next_request += 1;
        rid
    }

    /// Ask the host for the document at `path` (the document exists, `Loading`).
    pub fn open(&mut self, id: DocId, path: &RemotePath) {
        let rid = self.request_id();
        let (gd, m) = GuestDoc::open(rid, path.clone(), Limits::default());
        if !self.detached {
            self.chan.send(m);
        }
        self.docs.insert(id, gd);
    }

    /// The guest closed the document's last view.
    pub fn close(&mut self, id: DocId) {
        self.saves.retain(|_, d| *d != id);
        self.reloading.remove(&id);
        if let Some(mut gd) = self.docs.remove(&id)
            && let Some(m) = gd.close()
            && !self.detached
        {
            self.chan.send(m);
        }
    }

    /// The connection is gone: every document stays, read-only.
    pub fn detach(&mut self, docs: &mut HashMap<DocId, Document>) {
        self.detached = true;
        for (id, gd) in self.docs.iter_mut() {
            gd.detach();
            if let Some(d) = docs.get_mut(id) {
                d.read_only = Some(READ_ONLY.into());
            }
        }
    }

    /// A rejoin: the new connection's documents channel. `resumed`: the

    /// host took the resume token (the same participant): every document sends `DocResume`
    /// with the ops the host has not confirmed and continues where it was (or, when it
    /// cannot, is resynchronised by the host). Otherwise the host admitted a new
    /// participant: every document is opened again and reloads from a snapshot, showing its
    /// last text meanwhile.
    pub fn reattach(&mut self, chan: CollabChannel, resumed: bool, docs: &mut HashMap<DocId, Document>) {
        self.chan = chan;
        self.detached = false;
        self.saves.clear();
        let mut ids: Vec<DocId> = self.docs.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            if resumed {
                let (Some(d), Some(gd)) = (docs.get_mut(&id), self.docs.get_mut(&id)) else { continue };
                with_buffer(d, gd, GuestDoc::resume);
                for m in gd.take_out() {
                    self.chan.send(m);
                }
                continue;
            }
            let Some(path) = self.docs.get(&id).map(|g| g.path().clone()) else { continue };
            let rid = self.request_id();
            let (gd, m) = GuestDoc::open(rid, path, Limits::default());
            if let Some(d) = docs.get_mut(&id)
                && d.is_ready()
            {
                let b = &d.buffer;
                let len = b.len_bytes();
                self.reloading.insert(id, ((len, b.offset_to_point(len), b.offset_to_lsp(len)), 0, b.undo_depth() > 0));
                d.read_only = Some(LOADING.into());
            }
            self.docs.insert(id, gd);
            self.chan.send(m);
        }
    }

    /// Can this guest edit the document now (live, and its role is read-write)?
    pub fn editable(&self, id: DocId) -> bool {
        !self.detached && self.docs.get(&id).is_some_and(|gd| gd.is_live() && !gd.readonly())
    }

    /// Ctrl+S on a guest's document: the host saves it. False: nothing was asked
    /// (read-only, not live).
    pub fn save(&mut self, id: DocId) -> bool {
        if !self.editable(id) {
            return false;
        }
        let Some(wire) = self.docs.get(&id).and_then(GuestDoc::doc) else { return false };
        let rid = self.request_id();
        self.saves.insert(rid, id);
        self.chan.send(Msg::DocSave(msg::DocSave { id: rid, doc: wire }));
        true
    }

    /// Ask the host for a fresh snapshot of `id` (tests; a mismatch does it by itself).
    pub fn resync(&mut self, id: DocId, docs: &mut HashMap<DocId, Document>) {
        if let (Some(d), Some(gd)) = (docs.get_mut(&id), self.docs.get_mut(&id)) {
            with_buffer(d, gd, GuestDoc::resync);
            for m in gd.take_out() {
                self.chan.send(m);
            }
        }
    }

    /// Dump-state: `[{doc, path, phase, readOnly, dirty, generation, upto, resets,
    /// progressShown}]`.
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
                        "dirty": docs.get(id).is_some_and(|d| d.collab_dirty),
                        "generation": gd.generation(),
                        "upto": gd.upto(),
                        "resets": gd.stats().resets,
                        "lostChanges": gd.stats().lost_changes,
                        "checksCompared": gd.stats().checks_compared,
                        "progressShown": self.progress_shown.get(id).copied().unwrap_or(0),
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
        // Presence is reported after the edits of this poll (it refers to the text with
        // them: the views and the carets follow the edits first).
        let mut presence = Vec::new();
        for m in msgs {
            if let Msg::PresenceOf(p) = m {
                presence.push(p);
                continue;
            }
            if let Msg::DocSaveDone(r) = &m {
                if let Some(id) = self.saves.remove(&r.id)
                    && !r.ok
                {
                    let title = docs.get(&id).map(|d| d.title()).unwrap_or_default();
                    let text = if r.message.starts_with("The host") {
                        ferrum_collab::presence::sanitize_name(&r.message, 300)
                    } else {
                        format!("The host could not save '{title}': {}", ferrum_collab::presence::sanitize_name(&r.message, 300))
                    };
                    out.push(StoreEvent::CollabMessage { doc: id, text });
                }
                continue;
            }
            let target = match &m {
                Msg::DocOpened(o) => self.docs.iter().find(|(_, g)| g.open_id() == o.id).map(|(id, _)| *id),
                Msg::DocOpenFailed(f) => self.docs.iter().find(|(_, g)| g.open_id() == f.id).map(|(id, _)| *id),
                other => wire_doc(other).and_then(|w| self.docs.iter().find(|(_, g)| g.doc() == Some(w)).map(|(id, _)| *id)),
            };
            let Some(id) = target else { continue };
            let (Some(d), Some(gd)) = (docs.get_mut(&id), self.docs.get_mut(&id)) else { continue };
            // A reset drops the live buffer: the document keeps showing this text meanwhile.
            // (Outside `with_buffer` the `GuestDoc` holds the document's previous buffer: it
            // has one exactly while the document has live text.)
            let before = (d.is_ready() && gd.buffer().is_some()).then(|| (d.buffer.rope().clone(), d.buffer.undo_depth() > 0));
            with_buffer(d, gd, |gd| gd.on_message(m));
            if gd.buffer().is_none()
                && gd.phase() == ferrum_collab::sync::GuestPhase::Loading
                && let Some((rope, had_undo)) = before
            {
                let len = rope.len_bytes();
                let mut keep = Buffer::from_rope(rope);
                keep.tab_width = tab_width;
                let old = (len, keep.offset_to_point(len), keep.offset_to_lsp(len));
                d.buffer = keep;
                self.reloading.insert(id, (old, 0, had_undo));
            }
        }
        let ids: Vec<DocId> = self.docs.keys().copied().collect();
        for id in ids {
            self.turn(id, docs, tab_width, out);
        }
        self.progress_events(docs, out);
        for p in presence {
            let doc = p.presence.doc.and_then(|w| self.doc_of_wire(w)).unwrap_or(0);
            out.push(StoreEvent::CollabPresence { doc, participant: p.participant, presence: p.presence });
        }
    }

    /// The end of a UI turn: every document sends this turn's local ops (one `DocOps`) or
    /// its acknowledgement.
    pub fn flush(&mut self, docs: &mut HashMap<DocId, Document>, out: &mut Vec<StoreEvent>) {
        if self.detached {
            return;
        }
        let ids: Vec<DocId> = self.docs.keys().copied().collect();
        for id in ids {
            let tab_width = docs.get(&id).map_or(4, |d| d.buffer.tab_width);
            self.turn(id, docs, tab_width, out);
        }
    }

    /// One document's end of turn: integrate what waited, send, then report its events and
    /// set its role and dirty dot.
    fn turn(&mut self, id: DocId, docs: &mut HashMap<DocId, Document>, tab_width: u32, out: &mut Vec<StoreEvent>) {
        let (Some(d), Some(gd)) = (docs.get_mut(&id), self.docs.get_mut(&id)) else { return };
        let dirty = with_buffer(d, gd, |gd| {
            gd.flush();
            gd.dirty()
        });
        for ev in gd.take_events() {
            match ev {
                GuestEvent::Loaded => {
                    d.buffer.tab_width = tab_width;
                    d.large = d.buffer.len_bytes() > crate::docs::LARGE_FILE_BYTES;
                    d.load = LoadState::Ready;
                    match self.reloading.remove(&id) {
                        Some((old, lost, undo_reset)) => out.push(StoreEvent::CollabReloaded { doc: id, old, lost, undo_reset }),
                        None => out.push(StoreEvent::Loaded(id)),
                    }
                }
                GuestEvent::Edited { edits, .. } => out.push(StoreEvent::CollabEdited { doc: id, edits }),
                GuestEvent::Reset { lost, reason } => {
                    self.resyncs += 1;
                    if let Some(r) = self.reloading.get_mut(&id) {
                        r.1 += lost;
                    }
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
        if d.is_ready() {
            let editable = gd.is_live() && !gd.readonly();
            d.read_only = if editable {
                None
            } else if self.reloading.contains_key(&id) {
                Some(LOADING.into())
            } else {
                Some(READ_ONLY.into())
            };
            d.collab_dirty = dirty;
        }
        for m in gd.take_out() {
            self.chan.send(m);
        }
    }

    /// "Loading 'x' from the host… 40 %" for large documents: a change of the
    /// percentage is reported once.
    fn progress_events(&mut self, docs: &HashMap<DocId, Document>, out: &mut Vec<StoreEvent>) {
        for (id, gd) in &self.docs {
            match gd.load_progress() {
                Some((got, size)) if size >= PROGRESS_MIN && docs.contains_key(id) => {
                    let pct = (got.saturating_mul(100) / size.max(1)).min(100) as u8;
                    if self.progress.get(id) != Some(&pct) {
                        self.progress.insert(*id, pct);
                        *self.progress_shown.entry(*id).or_insert(0) += 1;
                        out.push(StoreEvent::CollabProgress { doc: *id, percent: Some(pct) });
                    }
                }
                _ => {
                    if self.progress.remove(id).is_some() {
                        out.push(StoreEvent::CollabProgress { doc: *id, percent: None });
                    }
                }
            }
        }
    }
}
