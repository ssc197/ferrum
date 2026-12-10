//! The per-document sync state machines, headless:
//! messages in, messages out, no threads, no IO, no clock.
//!
//! [`HostDoc`] is the host's side of one shared document: one subscription per guest that
//! has it open (`gen`, the guest's replica, how far ops were sent, acknowledged and
//! integrated), the floor computed from the acknowledgements, the window bound, resyncs,
//! convergence checks, the dirty state. It drives the host's `Buffer`, which the app owns
//! (the host's `Document` existed before the session), so every call that touches text
//! takes `&mut Buffer`.
//!
//! [`GuestDoc`] is a guest's side: it owns the guest's `Buffer` (built from the host's
//! snapshot, replaced on every resync).
//!
//! Turns: the app feeds received messages with `on_message` and calls `flush` once at the
//! end of every UI turn (after the turn's local edits); `flush` is where local ops are
//! taken and relays, acknowledgements, checks, states and floors are produced. Outputs
//! are collected with `take_out` and `take_events`. On the host, a [`HostOut::Snapshot`]
//! is streamed by a worker ([`Snapshot::messages`]); the app must not send that guest any
//! later message of this document before the stream's end (they share one ordered
//! channel), and presence of a turn goes after the turn's relays.
//!
//! Hostile input: every op is decoded with the bounded decoder of `ferrum_text::oplog`,
//! every refusal of the merge engine leads to a resync of that guest only, messages of an
//! older generation are ignored by both sides, and nothing here panics on what a peer
//! sends.

use crate::presence::{CharEdit, char_edits};
use ferrum_remote_proto::RemotePath;
use ferrum_remote_proto::msg::{self, EncodingW, EolW, Msg};
use ferrum_remote_proto::wire::Bytes;
use ferrum_text::oplog::{self, Frontier, GRAPH_MAX_RUNS, GRAPH_MAX_TEXT, MergeError, Op, OpId, OpKind, ReplicaId};
use ferrum_text::{Buffer, Encoding, LineEnding, Rope, TextEdit};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// A guest's participant id.
pub type GuestId = u8;

/// Largest chunk of snapshot text.


pub const SNAP_CHUNK: usize = 256 << 10;
/// Largest `DocOps` / `DocRelay` message (sum of encoded ops).


pub const MAX_OPS_MSG: usize = 8 << 20;
/// Largest text of one wire op; a larger one is split into consecutive runs.
pub const MAX_OP_TEXT: usize = 4 << 20;
/// Documents up to this size get a hash in every `DocCheck`.
pub const CHECK_HASH_MAX: usize = 1 << 20;
/// The largest snapshot a guest takes: the host refuses files over 1 GiB itself, so
/// a larger one is a hostile host's.
pub const MAX_SNAPSHOT: u64 = 1 << 30;
const TOO_LARGE_TEXT: &str = "The host announced a file larger than 1 GiB.";

/// Why a guest's document was resynchronised (`DocReset.reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ResyncReason {
    /// The merge engine refused this guest's ops (or they did not decode).
    MergeError = 1,
    /// The guest's acknowledgement held the floor back while the graph reached the window.
    Window = 2,
    /// The guest asked (`DocResync`: a convergence mismatch, a gap, a bad snapshot).
    Requested = 3,
    /// The host's buffer object was replaced.
    Replaced = 4,
    /// A read-only guest sent ops.
    ReadOnly = 5,
    /// A reconnect that could not resume.
    Rejoin = 6,
}

impl ResyncReason {
    pub fn from_u8(x: u8) -> Option<ResyncReason> {
        use ResyncReason::*;
        [MergeError, Window, Requested, Replaced, ReadOnly, Rejoin].into_iter().find(|r| *r as u8 == x)
    }
}

/// Bounds. Tests lower the window.


#[derive(Clone, Debug)]
pub struct Limits {
    /// The host resyncs the guest holding the floor back once the graph has this many runs
    /// or this much insert text (`GRAPH_MAX / 2`).
    pub window_runs: usize,
    pub window_bytes: usize,
    /// With no critical version to put a floor on (participants typing concurrently
    /// without a pause for this long), the host restarts the document's graph once it has
    /// this many runs or this much text (3/4 of `GRAPH_MAX`, before `apply_remote` refuses
    /// at `GRAPH_MAX`): every guest is resynchronised from the host's text.
    pub restart_runs: usize,
    pub restart_bytes: usize,
    pub max_ops_msg: usize,
    pub max_op_text: usize,
    pub check_hash_max: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            window_runs: GRAPH_MAX_RUNS / 2,
            window_bytes: GRAPH_MAX_TEXT / 2,
            restart_runs: GRAPH_MAX_RUNS / 4 * 3,
            restart_bytes: GRAPH_MAX_TEXT / 4 * 3,
            max_ops_msg: MAX_OPS_MSG, max_op_text: MAX_OP_TEXT, check_hash_max: CHECK_HASH_MAX }
    }
}

// ---------------------------------------------------------------- shared helpers

fn eol_w(le: LineEnding) -> EolW {
    match le {
        LineEnding::Lf => EolW::Lf,
        LineEnding::Crlf => EolW::Crlf,
    }
}

fn enc_w(e: Encoding) -> EncodingW {
    match e {
        Encoding::Utf8 => EncodingW::Utf8,
        Encoding::Utf8Bom => EncodingW::Utf8Bom,
        Encoding::Utf16Le => EncodingW::Utf16Le,
        Encoding::Utf16Be => EncodingW::Utf16Be,
    }
}

/// `hash128` as it travels: (high, low).
pub fn hash_pair(h: u128) -> (u64, u64) {
    ((h >> 64) as u64, h as u64)
}

fn id_pair(id: OpId) -> (u64, u64) {
    (id.replica.0, id.seq)
}

fn pair_id(p: (u64, u64)) -> OpId {
    OpId { replica: ReplicaId(p.0), seq: p.1 }
}

/// One past the last unit's seq.
fn seq_end(op: &Op) -> u64 {
    op.id.seq.saturating_add(op.len)
}

pub fn encode_op(op: &Op) -> Bytes {
    let mut v = Vec::with_capacity(32 + op.text().len());
    oplog::encode(op, &mut v);
    Bytes(v)
}

/// Decode one wire op that must use the whole record.
pub fn decode_op(b: &Bytes) -> Result<Op, &'static str> {
    let (op, used) = oplog::decode(&b.0).map_err(|_| "an op does not decode")?;
    if used != b.0.len() {
        return Err("trailing bytes after an op");
    }
    Ok(op)
}

/// Split an op whose text is over `max` bytes into consecutive runs of the same group, each
/// unit's parent the previous one. The forms: an insert's pieces follow


/// each other; a forward delete's pieces all start at its position; a backward delete's
/// first piece takes the last chars.
pub fn split_op(op: &Op, max: usize) -> Vec<Op> {
    let text = op.text();
    if text.len() <= max || max == 0 {
        return vec![op.clone()];
    }
    let mut pieces: Vec<&str> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut cut = rest.len().min(max);
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        pieces.push(&rest[..cut]);
        rest = &rest[cut..];
    }
    let backward = matches!(op.kind, OpKind::Delete { backward: true, .. });
    if backward {
        pieces.reverse();
    }
    let mut out = Vec::with_capacity(pieces.len());
    let mut parents = op.parents.clone();
    let mut seq = op.id.seq;
    let mut done = 0u64;
    for t in pieces {
        let n = t.chars().count() as u64;
        let kind = match &op.kind {
            OpKind::Insert { pos, .. } => OpKind::Insert { pos: pos + done, text: t.to_string() },
            OpKind::Delete { pos, backward: false, .. } => OpKind::Delete { pos: *pos, text: t.to_string(), backward: false },
            OpKind::Delete { pos, backward: true, .. } => OpKind::Delete { pos: pos + op.len - done - n, text: t.to_string(), backward: true },
        };
        let piece = Op { id: OpId { replica: op.id.replica, seq }, len: n, parents, author: op.author, group: op.group, kind, origin: op.origin, time_ms: op.time_ms };
        parents = Frontier::one(piece.last_id());
        seq += n;
        done += n;
        out.push(piece);
    }
    out
}

/// Apply ops one by one (so the edits of those before a refused one are not lost), with
/// their char form. Returns the edits so far and the error, if any.
fn apply_each(buf: &mut Buffer, ops: &[Op]) -> (Vec<TextEdit>, Vec<CharEdit>, Result<(), MergeError>) {
    let before: Rope = buf.rope().clone();
    let mut edits = Vec::new();
    let mut res = Ok(());
    for op in ops {
        match buf.apply_remote(std::slice::from_ref(op)) {
            Ok(e) => edits.extend(e),
            Err(e) => {
                res = Err(e);
                break;
            }
        }
    }
    let chars = if edits.is_empty() { Vec::new() } else { char_edits(&before, &edits) };
    (edits, chars, res)
}

/// The text a snapshot sends, in chunks of at most [`SNAP_CHUNK`] bytes at char boundaries.
fn chunks(rope: &Rope) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in rope.chunks() {
        let mut c = c;
        while !c.is_empty() {
            let room = SNAP_CHUNK - cur.len();
            if c.len() <= room {
                cur.push_str(c);
                break;
            }
            let mut cut = room;
            while !c.is_char_boundary(cut) {
                cut -= 1;
            }
            cur.push_str(&c[..cut]);
            out.push(std::mem::take(&mut cur));
            c = &c[cut..];
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------- host

/// A snapshot to stream to one guest: taken on the UI thread at one


/// instant, sent by a worker as `DocSnap`* + `DocSnapEnd`.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub doc: u32,
    pub generation: u32,
    pub rope: Rope,
    pub floor: Option<OpId>,
    pub floor_chars: u64,
    pub tail: Vec<Bytes>,
    pub upto: u64,
    pub eol: EolW,
    pub encoding: EncodingW,
    pub readonly: bool,
    pub dirty: bool,
}

impl Snapshot {
    /// Bytes of text (what `DocOpened.size` / `DocReset.size` announce).
    pub fn size(&self) -> u64 {
        self.rope.len_bytes() as u64
    }

    /// The messages, in order (call on a worker: it reads the whole text).
    pub fn messages(&self) -> Vec<Msg> {
        let mut v: Vec<Msg> = chunks(&self.rope).into_iter().map(|data| Msg::DocSnap(msg::DocSnap { doc: self.doc, generation: self.generation, data })).collect();
        v.push(Msg::DocSnapEnd(msg::DocSnapEnd {
            doc: self.doc,
            generation: self.generation,
            chars: self.rope.len_chars() as u64,
            hash: hash_pair(ferrum_text::hash::hash_rope(&self.rope)),
            floor: self.floor.map(id_pair),
            floor_chars: self.floor_chars,
            tail: self.tail.clone(),
            upto: self.upto,
            eol: self.eol,
            encoding: self.encoding,
            readonly: self.readonly,
            dirty: self.dirty,
        }));
        v
    }
}

/// What the host sends.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // like `Msg` itself: one value per message in flight
pub enum HostOut {
    Msg(GuestId, Msg),
    /// Stream on a worker; nothing else of this document goes to that guest before its end.
    Snapshot(GuestId, Snapshot),
}

/// What the host's app must know.
#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    /// Ops of guests changed the host's text (views, syntax, language servers, decorations
    /// and presence follow, exactly as for an edit made by a tool).
    Edited { edits: Vec<TextEdit>, chars: Vec<CharEdit> },
    Resync { guest: GuestId, reason: ResyncReason },
    /// A guest broke the protocol; the app disconnects it after 8.
    ProtocolError { guest: GuestId, why: &'static str },
    /// A snapshot was emitted for this guest: send it every other participant's last
    /// presence after it (`presence::Relay::resend_to`).
    Snapshotted { guest: GuestId },
    /// A reconnected guest resumed its document (no snapshot): send it every other
    /// participant's last presence (what was in flight was lost).
    Resumed { guest: GuestId },
    /// No guest has the document open any more; the buffer is no longer shared.
    Unshared,
}

/// Counters (dump-state, tests).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostStats {
    pub resyncs: u64,
    pub protocol_errors: u64,
    pub snapshots: u64,
    pub integrated_ops: u64,
    pub relayed_ops: u64,
    pub stale_messages: u64,
    pub resumes: u64,
    pub floors: u64,
    /// Graph restarts (no critical version within `Limits::restart_runs`).
    pub restarts: u64,
    /// The largest `DocOps` received (bytes of ops) and the largest op text in one.
    pub max_ops_msg: usize,
    pub max_op_text: usize,
    /// The largest `DocRelay` sent (bytes of ops).
    pub max_relay_msg: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubPhase {
    /// A snapshot is due at the next flush.
    NeedSnapshot,
    /// The snapshot was sent; waiting for `DocReady`.
    AwaitReady,
    Live,
}

/// One guest's subscription, as tests and dump-state see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubInfo {
    pub generation: u32,
    pub phase: SubPhase,
    pub connected: bool,
    pub replica: Option<ReplicaId>,
    pub sent: u64,
    pub acked: u64,
    pub their_seq: u64,
}

/// What a `DocState` says (dirty documents carry no index: the guest is dirty anyway).
type StateKey = (bool, u64, u64, bool);

struct Sub {
    /// The `DocOpen` request id this subscription answers.
    request: u64,
    generation: u32,
    phase: SubPhase,
    connected: bool,
    /// `DocOpened` is still to be sent (with the first snapshot).
    open_id: Option<u64>,
    canonical: RemotePath,
    reason: ResyncReason,
    replica: Option<ReplicaId>,
    sent: u64,
    acked: u64,
    their_seq: u64,
    state_serial: u64,
    state_key: Option<StateKey>,
    floor_sent: Option<Option<OpId>>,
    /// Messages received while the buffer was busy, in order.
    pending: VecDeque<Msg>,
}

pub struct HostDoc {
    doc: u32,
    limits: Limits,
    subs: BTreeMap<GuestId, Sub>,
    readonly: HashMap<GuestId, bool>,
    /// The highest generation used per guest (outlives subscriptions).
    gens: HashMap<GuestId, u32>,
    /// Every replica id seen in this document (the host's included); never reused.
    replicas: HashSet<u64>,
    out: Vec<HostOut>,
    events: Vec<HostEvent>,
    stats: HostStats,
}

impl HostDoc {
    pub fn new(doc: u32, limits: Limits) -> HostDoc {
        HostDoc { doc, limits, subs: BTreeMap::new(), readonly: HashMap::new(), gens: HashMap::new(), replicas: HashSet::new(), out: Vec::new(), events: Vec::new(), stats: HostStats::default() }
    }

    pub fn doc(&self) -> u32 {
        self.doc
    }

    pub fn stats(&self) -> &HostStats {
        &self.stats
    }

    pub fn take_out(&mut self) -> Vec<HostOut> {
        std::mem::take(&mut self.out)
    }

    pub fn take_events(&mut self) -> Vec<HostEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn guests(&self) -> Vec<GuestId> {
        self.subs.keys().copied().collect()
    }

    pub fn sub_info(&self, guest: GuestId) -> Option<SubInfo> {
        self.subs.get(&guest).map(|s| SubInfo {
            generation: s.generation,
            phase: s.phase,
            connected: s.connected,
            replica: s.replica,
            sent: s.sent,
            acked: s.acked,
            their_seq: s.their_seq,
        })
    }

    /// A guest opened the document (`DocOpen`, already mapped and checked by the jail).
    /// The snapshot goes out at the next [`HostDoc::flush`]. Opening again replaces the
    /// guest's subscription (a new generation).
    pub fn open(&mut self, guest: GuestId, id: u64, canonical: RemotePath, readonly: bool) {
        self.readonly.insert(guest, readonly);
        if self.subs.get(&guest).is_some_and(|s| s.connected && s.request == id && id != 0) {
            return; // the same request again
        }
        let generation = self.bump(guest, 0);
        self.subs.insert(guest, Sub {
            request: id,
            generation,
            phase: SubPhase::NeedSnapshot,
            connected: true,
            open_id: Some(id),
            canonical,
            reason: ResyncReason::Requested,
            replica: None,
            sent: 0,
            acked: 0,
            their_seq: 0,
            state_serial: 0,
            state_key: None,
            floor_sent: None,
            pending: VecDeque::new(),
        });
    }

    /// The guest's role changed (enforced here: ops of a read-only guest are never applied).
    pub fn set_readonly(&mut self, guest: GuestId, readonly: bool) {
        self.readonly.insert(guest, readonly);
        if let Some(s) = self.subs.get_mut(&guest) {
            s.state_key = None;
        }
    }

    fn is_readonly(&self, guest: GuestId) -> bool {
        self.readonly.get(&guest).copied().unwrap_or(true)
    }

    /// The guest's connection is gone. Its subscription stays (its acknowledgement keeps
    /// holding the floor, under the window bound) until it resumes or
    /// [`HostDoc::close`] drops it (it left, or the resume window passed).
    pub fn detach(&mut self, guest: GuestId) {
        if let Some(s) = self.subs.get_mut(&guest) {
            s.connected = false;
            s.pending.clear();
        }
    }

    /// The guest closed the document or left. With no guest left the buffer stops being
    /// shared.
    pub fn close(&mut self, buf: &mut Buffer, guest: GuestId) {
        if self.subs.remove(&guest).is_some() && self.subs.is_empty() && buf.is_shared() {
            buf.collab_end();
            self.events.push(HostEvent::Unshared);
        }
    }

    /// The host's `Buffer` object was replaced: every guest is resynchronised from
    /// the new one.
    pub fn buffer_replaced(&mut self, buf: &mut Buffer) {
        let _ = buf; // the new buffer is shared at the next flush
        let guests: Vec<GuestId> = self.subs.keys().copied().collect();
        for g in guests {
            self.resync(g, ResyncReason::Replaced);
        }
    }

    /// A new generation for this guest's subscription to this document, above `at_least`
    /// and above every one used before, also by an earlier subscription (a guest that
    /// closes and reopens the document must never see an old subscription's message as
    /// one of the new one).
    fn bump(&mut self, guest: GuestId, at_least: u32) -> u32 {
        let e = self.gens.entry(guest).or_insert(0);
        *e = (*e).max(at_least).saturating_add(1);
        *e
    }

    fn protocol_error(&mut self, guest: GuestId, why: &'static str) {
        self.stats.protocol_errors += 1;
        self.events.push(HostEvent::ProtocolError { guest, why });
        log::warn!("collaboration: guest {guest}, document {}: {why}", self.doc);
    }

    /// Replace the guest's state with a fresh snapshot at the next flush.
    pub fn resync(&mut self, guest: GuestId, reason: ResyncReason) {
        let Some(g0) = self.subs.get(&guest).map(|s| s.generation) else { return };
        let generation = self.bump(guest, g0);
        let s = self.subs.get_mut(&guest).expect("present");
        s.generation = generation;
        s.phase = SubPhase::NeedSnapshot;
        s.reason = reason;
        s.replica = None;
        s.pending.clear();
        self.stats.resyncs += 1;
        self.events.push(HostEvent::Resync { guest, reason });
    }

    /// A message from a guest on the documents channel (except `DocOpen`, `DocSave` and
    /// `PresenceMine`, which the session handles).
    pub fn on_message(&mut self, buf: &mut Buffer, guest: GuestId, m: Msg) {
        if let Msg::DocResume(r) = &m
            && r.doc == self.doc
            && self.subs.get(&guest).is_none_or(|s| !s.connected)
        {
            return self.resume(buf, guest, r.clone());
        }
        let Some(s) = self.subs.get_mut(&guest) else {
            self.stats.stale_messages += 1;
            return;
        };
        if !s.connected {
            return;
        }
        if buf.collab_busy() || !s.pending.is_empty() {
            s.pending.push_back(m);
            return;
        }
        self.handle(buf, guest, m);
    }

    fn handle(&mut self, buf: &mut Buffer, guest: GuestId, m: Msg) {
        let doc = self.doc;
        let Some(s) = self.subs.get_mut(&guest) else { return };
        match m {
            Msg::DocReady(r) if r.doc == doc => {
                if r.generation != s.generation || s.phase != SubPhase::AwaitReady {
                    self.stats.stale_messages += 1;
                } else if r.replica == 0 || self.replicas.contains(&r.replica) {
                    let generation = s.generation;
                    self.out.push(HostOut::Msg(guest, Msg::DocReplicaRefused(msg::DocReplicaRefused { doc, generation })));
                } else {
                    self.replicas.insert(r.replica);
                    s.replica = Some(ReplicaId(r.replica));
                    s.phase = SubPhase::Live;
                }
            }
            Msg::DocOps(o) if o.doc == doc => {
                if o.generation != s.generation {
                    self.stats.stale_messages += 1;
                } else if s.phase != SubPhase::Live {
                    // Its ops would be dropped silently: start it over instead.
                    self.protocol_error(guest, "ops before DocReady");
                    self.resync(guest, ResyncReason::Requested);
                } else {
                    self.integrate(buf, guest, o.ops, o.ack);
                }
            }
            Msg::DocAck(a) if a.doc == doc => {
                if a.generation == s.generation && s.phase == SubPhase::Live {
                    s.acked = s.acked.max(a.upto.min(s.sent));
                } else {
                    self.stats.stale_messages += 1;
                }
            }
            Msg::DocResync(r) if r.doc == doc => {
                if r.generation == s.generation && s.phase != SubPhase::NeedSnapshot {
                    self.resync(guest, ResyncReason::Requested);
                } else {
                    self.stats.stale_messages += 1;
                }
            }
            Msg::DocClose(c) if c.doc == doc => {
                if s.request == c.request || s.request == 0 {
                    self.close(buf, guest);
                } else {
                    self.stats.stale_messages += 1;
                }
            }
            Msg::DocResume(r) if r.doc == doc => {
                // A resume on a live connection: start over.
                let g = r.generation;
                if let Some(s) = self.subs.get_mut(&guest) {
                    s.generation = s.generation.max(g);
                }
                self.resync(guest, ResyncReason::Rejoin);
            }
            _ => self.protocol_error(guest, "unexpected message on the documents channel"),
        }
    }

    /// Integrate a guest's ops (`DocOps`, or the ops of a `DocResume`), then record its
    /// acknowledgement.
    fn integrate(&mut self, buf: &mut Buffer, guest: GuestId, ops: Vec<Bytes>, ack: u64) {
        if self.is_readonly(guest) {
            if !ops.is_empty() {
                self.resync(guest, ResyncReason::ReadOnly);
                return;
            }
        } else {
            let total: usize = ops.iter().map(|b| b.0.len()).sum();
            self.stats.max_ops_msg = self.stats.max_ops_msg.max(total);
            if total > self.limits.max_ops_msg {
                self.protocol_error(guest, "a DocOps message over 8 MiB");
                self.resync(guest, ResyncReason::MergeError);
                return;
            }
            let replica = self.subs.get(&guest).and_then(|s| s.replica);
            let mut decoded = Vec::with_capacity(ops.len());
            for b in &ops {
                let op = match decode_op(b) {
                    Ok(op) => op,
                    Err(why) => {
                        self.protocol_error(guest, why);
                        self.resync(guest, ResyncReason::MergeError);
                        return;
                    }
                };
                self.stats.max_op_text = self.stats.max_op_text.max(op.text().len());
                if op.text().len() > self.limits.max_op_text {
                    self.protocol_error(guest, "an op's text over 4 MiB");
                    self.resync(guest, ResyncReason::MergeError);
                    return;
                }
                if Some(op.id.replica) != replica {
                    self.protocol_error(guest, "an op of another replica");
                    self.resync(guest, ResyncReason::MergeError);
                    return;
                }
                decoded.push(op);
            }
            let (edits, chars, res) = apply_each(buf, &decoded);
            if !edits.is_empty() {
                self.events.push(HostEvent::Edited { edits, chars });
            }
            if let Err(e) = res {
                log::warn!("collaboration: guest {guest}, document {}: {e}", self.doc);
                self.resync(guest, ResyncReason::MergeError);
                return;
            }
            self.stats.integrated_ops += decoded.len() as u64;
            if let (Some(s), Some(end)) = (self.subs.get_mut(&guest), decoded.iter().map(seq_end).max()) {
                s.their_seq = s.their_seq.max(end);
            }
        }
        if let Some(s) = self.subs.get_mut(&guest) {
            s.acked = s.acked.max(ack.min(s.sent));
        }
    }

    /// A reconnected guest's `DocResume`: continue where it was, or


    /// resync.
    fn resume(&mut self, buf: &mut Buffer, guest: GuestId, r: msg::DocResume) {
        self.stats.resumes += 1;
        let first = buf.collab_stats().first_index;
        let Some(s) = self.subs.get_mut(&guest) else {
            // No subscription (it was dropped): a fresh one, in a generation the guest has
            // not seen.
            let ro = self.is_readonly(guest);
            self.open(guest, 0, RemotePath::default(), ro);
            let generation = self.bump(guest, r.generation);
            let s = self.subs.get_mut(&guest).expect("just inserted");
            s.open_id = None;
            s.generation = generation;
            s.reason = ResyncReason::Rejoin;
            self.stats.resyncs += 1;
            self.events.push(HostEvent::Resync { guest, reason: ResyncReason::Rejoin });
            return;
        };
        s.connected = true;
        s.state_key = None;
        s.floor_sent = None;
        let ok = r.generation == s.generation
            && s.phase == SubPhase::Live
            && r.replica != 0
            && s.replica == Some(ReplicaId(r.replica))
            && r.upto <= s.sent
            && r.upto >= first
            && buf.is_shared();
        if !ok {
            s.generation = s.generation.max(r.generation);
            self.resync(guest, ResyncReason::Rejoin);
            return;
        }
        s.sent = r.upto;
        if buf.collab_busy() {
            s.pending.push_back(Msg::DocOps(msg::DocOps { doc: r.doc, generation: r.generation, ops: r.ops, ack: r.upto }));
        } else {
            self.integrate(buf, guest, r.ops, r.upto);
        }
        if self.subs.get(&guest).is_some_and(|s| s.phase == SubPhase::Live) {
            self.events.push(HostEvent::Resumed { guest });
        }
    }

    /// The end of a UI turn: integrate what waited, send snapshots, relays, checks, states
    /// and floors. Does nothing while the buffer is busy (an atomic hold or a transaction:
    /// its text is not the graph's state); the next turn does it.
    pub fn flush(&mut self, buf: &mut Buffer) {
        if self.subs.is_empty() || buf.collab_busy() {
            return;
        }
        if !buf.is_shared() && buf.collab_begin().is_err() {
            return;
        }
        self.replicas.insert(buf.replica().0);
        // Messages that waited for the buffer, in order.
        let waiting: Vec<GuestId> = self.subs.iter().filter(|(_, s)| !s.pending.is_empty()).map(|(g, _)| *g).collect();
        for g in waiting {
            while let Some(m) = self.subs.get_mut(&g).and_then(|s| s.pending.pop_front()) {
                self.handle(buf, g, m);
            }
        }
        if !buf.is_shared() {
            return; // the last guest closed it
        }
        let n = buf.collab_index();
        self.window(buf, n);
        let n = buf.collab_index(); // a restart starts the indices again
        self.snapshots(buf, n);
        self.relays(buf, n);
        self.states(buf, n);
        self.floor(buf, n);
    }

    /// The smallest acknowledgement (the stable index `S` of 5.7); `n` with no guest.
    fn stable(&self, n: u64, except: Option<GuestId>) -> u64 {
        self.subs.iter().filter(|(g, s)| Some(**g) != except && s.phase != SubPhase::NeedSnapshot).map(|(_, s)| s.acked).min().unwrap_or(n)
    }

    /// The window bound: once the graph reaches half of `GRAPH_MAX`, the guests whose
    /// acknowledgement is the smallest, holds the floor back, and is older than half the
    /// window (so not merely in flight) are resynchronised; their acknowledgement then
    /// counts from their new snapshot. Over the text bound alone (a few huge runs) the age
    /// is not required.
    fn window(&mut self, buf: &mut Buffer, n: u64) {
        let st = buf.collab_stats();
        if st.graph_runs >= self.limits.restart_runs || st.graph_text_bytes >= self.limits.restart_bytes {
            log::warn!("collaboration: document {}: no stable version in {} runs; resynchronising every guest", self.doc, st.graph_runs);
            let guests: Vec<GuestId> = self.subs.keys().copied().collect();
            for g in guests {
                self.resync(g, ResyncReason::Window);
            }
            buf.collab_end();
            if buf.collab_begin().is_ok() {
                self.stats.restarts += 1;
            }
            return;
        }
        let runs_over = st.graph_runs >= self.limits.window_runs;
        let bytes_over = st.graph_text_bytes >= self.limits.window_bytes;
        if !runs_over && !bytes_over {
            return;
        }
        let s = self.stable(n, None);
        if buf.collab_floor_candidate(s) == buf.collab_floor_candidate(n) {
            return; // nothing would let the floor advance
        }
        let horizon = n.saturating_sub(self.limits.window_runs as u64 / 2);
        let lagging: Vec<GuestId> =
            self.subs.iter().filter(|(_, x)| x.phase != SubPhase::NeedSnapshot && x.acked == s && (x.acked < horizon || bytes_over)).map(|(g, _)| *g).collect();
        for g in lagging {
            self.resync(g, ResyncReason::Window);
        }
    }

    fn snapshots(&mut self, buf: &mut Buffer, n: u64) {
        let due: Vec<GuestId> = self.subs.iter().filter(|(_, s)| s.connected && s.phase == SubPhase::NeedSnapshot).map(|(g, _)| *g).collect();
        if due.is_empty() {
            return;
        }
        let (floor, floor_chars, tail) = buf.collab_tail();
        let tail: Vec<Bytes> = tail.iter().map(encode_op).collect();
        let dirty = buf.is_dirty();
        for g in due {
            let readonly = self.is_readonly(g);
            let s = self.subs.get_mut(&g).expect("due");
            let snap = Snapshot {
                doc: self.doc,
                generation: s.generation,
                rope: buf.rope().clone(),
                floor,
                floor_chars,
                tail: tail.clone(),
                upto: n,
                eol: eol_w(buf.line_ending()),
                encoding: enc_w(buf.encoding()),
                readonly,
                dirty,
            };
            let size = snap.size();
            let head = match s.open_id.take() {
                Some(id) => Msg::DocOpened(msg::DocOpened { id, doc: self.doc, generation: s.generation, canonical: s.canonical.clone(), size }),
                None => Msg::DocReset(msg::DocReset { doc: self.doc, generation: s.generation, reason: s.reason as u8, size }),
            };
            s.phase = SubPhase::AwaitReady;
            s.sent = n;
            s.acked = n;
            s.their_seq = 0;
            s.replica = None;
            s.state_key = Some(state_key(dirty, n, 0, readonly));
            s.floor_sent = Some(floor);
            self.out.push(HostOut::Msg(g, head));
            self.out.push(HostOut::Snapshot(g, snap));
            self.stats.snapshots += 1;
            self.events.push(HostEvent::Snapshotted { guest: g });
        }
    }

    fn relays(&mut self, buf: &mut Buffer, n: u64) {
        let floor = buf.collab_stats().floor.map(id_pair);
        let mut check: Option<(u64, Option<(u64, u64)>)> = None;
        let guests: Vec<GuestId> = self.subs.iter().filter(|(_, s)| s.connected && s.phase != SubPhase::NeedSnapshot && s.sent < n).map(|(g, _)| *g).collect();
        for g in guests {
            let s = self.subs.get(&g).expect("listed");
            let ops = match buf.collab_ops_since(s.sent) {
                Ok(ops) => ops,
                Err(e) => {
                    log::error!("collaboration: document {}: relay from {}: {e}", self.doc, s.sent);
                    self.resync(g, ResyncReason::MergeError);
                    continue;
                }
            };
            let (doc, generation, mine, your_seq) = (self.doc, s.generation, s.replica, s.their_seq);
            // Pack: whole messages of at most `max_ops_msg` bytes; an op over `max_op_text`
            // is split (its pieces may span messages: `upto` then stays at its index).
            let mut from = s.sent;
            let mut batch: Vec<Bytes> = Vec::new();
            let mut bytes = 0usize;
            let mut sent_msgs = Vec::new();
            for (i, op) in ops.iter().enumerate() {
                let index = s.sent + i as u64;
                if Some(op.id.replica) != mine {
                    for piece in split_op(op, self.limits.max_op_text) {
                        let e = encode_op(&piece);
                        if bytes + e.0.len() > self.limits.max_ops_msg && !batch.is_empty() {
                            sent_msgs.push((from, index, std::mem::take(&mut batch), bytes));
                            from = index;
                            bytes = 0;
                        }
                        bytes += e.0.len();
                        batch.push(e);
                    }
                }
            }
            sent_msgs.push((from, n, batch, bytes));
            for (from, upto, ops, bytes) in sent_msgs {
                self.stats.max_relay_msg = self.stats.max_relay_msg.max(bytes);
                self.stats.relayed_ops += ops.len() as u64;
                self.out.push(HostOut::Msg(g, Msg::DocRelay(msg::DocRelay { doc, generation, from, ops, upto, your_seq, floor })));
            }
            let (chars, hash) = *check.get_or_insert_with(|| {
                let r = buf.rope();
                let hash = (r.len_bytes() <= self.limits.check_hash_max).then(|| hash_pair(ferrum_text::hash::hash_rope(r)));
                (r.len_chars() as u64, hash)
            });
            self.out.push(HostOut::Msg(g, Msg::DocCheck(msg::DocCheck { doc, generation, upto: n, your_seq, chars, hash })));
            let s = self.subs.get_mut(&g).expect("listed");
            s.sent = n;
            s.floor_sent = Some(floor.map(pair_id));
        }
    }

    fn states(&mut self, buf: &mut Buffer, n: u64) {
        let dirty = buf.is_dirty();
        let (eol, encoding) = (eol_w(buf.line_ending()), enc_w(buf.encoding()));
        let ro: HashMap<GuestId, bool> = self.subs.keys().map(|g| (*g, self.is_readonly(*g))).collect();
        for (g, s) in self.subs.iter_mut().filter(|(_, s)| s.connected && s.phase != SubPhase::NeedSnapshot) {
            let readonly = ro[g];
            let key = state_key(dirty, n, s.their_seq, readonly);
            if s.state_key == Some(key) {
                continue;
            }
            s.state_key = Some(key);
            s.state_serial += 1;
            self.out.push(HostOut::Msg(
                *g,
                Msg::DocState(msg::DocState { doc: self.doc, generation: s.generation, serial: s.state_serial, dirty, at_index: n, your_seq: s.their_seq, readonly, eol, encoding }),
            ));
        }
    }

    /// Advance the floor and tell every guest that does not know it yet.
    fn floor(&mut self, buf: &mut Buffer, n: u64) {
        let s = self.stable(n, None);
        let cur = buf.collab_stats().floor;
        if let Some(f) = buf.collab_floor_candidate(s)
            && Some(f) != cur
        {
            match buf.collab_set_floor(f) {
                Ok(()) => self.stats.floors += 1,
                Err(e) => log::error!("collaboration: document {}: floor: {e}", self.doc),
            }
        }
        let Some(floor) = buf.collab_stats().floor else { return };
        for (g, s) in self.subs.iter_mut().filter(|(_, s)| s.connected && s.phase != SubPhase::NeedSnapshot) {
            if s.floor_sent != Some(Some(floor)) {
                s.floor_sent = Some(Some(floor));
                self.out.push(HostOut::Msg(*g, Msg::DocFloor(msg::DocFloor { doc: self.doc, generation: s.generation, floor: id_pair(floor) })));
            }
        }
    }
}

fn state_key(dirty: bool, n: u64, their_seq: u64, readonly: bool) -> StateKey {
    if dirty { (true, 0, 0, readonly) } else { (false, n, their_seq, readonly) }
}

// ---------------------------------------------------------------- guest

/// What a guest's app must know.
#[derive(Clone, Debug, PartialEq)]
pub enum GuestEvent {
    /// The buffer was (re)built from a snapshot: the views reload it.
    Loaded,
    /// Remote ops changed the text.
    Edited { edits: Vec<TextEdit>, chars: Vec<CharEdit> },
    /// The host replaced this document's state. `lost`: local changes the host had
    /// not integrated ("<n> of your recent changes were not applied").
    Reset { lost: usize, reason: Option<ResyncReason> },
    /// The host's text and this one differ at the same state: a bug; a resync was
    /// asked for.
    ConvergenceFailure,
    OpenFailed { kind: u16, message: String },
    Closed { reason: u8 },
    Moved(RemotePath),
    /// Dirty, read-only, line ending or encoding changed.
    StateChanged,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GuestStats {
    pub convergence_failures: u64,
    /// Checks whose state matched and were compared.
    pub checks_compared: u64,
    pub resync_requests: u64,
    pub resets: u64,
    pub lost_changes: u64,
    pub duplicates_ignored: u64,
    pub gaps: u64,
    pub bad_snapshots: u64,
    pub floor_refusals: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestPhase {
    /// `DocOpen` sent, waiting for `DocOpened`.
    Opening,
    /// Receiving a snapshot.
    Loading,
    Live,
    /// `DocResync` (or a resume without state) sent; waiting for `DocReset`.
    AwaitReset,
    /// The connection is gone; see [`GuestDoc::resume`].
    Detached,
    Closed,
}

/// Most bytes of snapshot messages kept ahead of their announcement (the host's own
/// document limit).
pub const MAX_EARLY_BYTES: usize = 1 << 30;

/// Most local runs sent and not confirmed before the guest gives up and resyncs.
pub const MAX_UNCONFIRMED: usize = GRAPH_MAX_RUNS;

pub struct GuestDoc {
    open_id: u64,
    path: RemotePath,
    doc: Option<u32>,
    generation: u32,
    phase: GuestPhase,
    /// For a detached document: it was live.
    was_live: bool,
    size: u64,
    text: String,
    buf: Option<Buffer>,
    upto: u64,
    /// One past the highest seq of the local ops sent.
    sent_end: u64,
    /// One past the highest seq of this guest's ops the host has integrated.
    your_seq: u64,
    unconfirmed: Vec<Op>,
    unsent: Vec<Op>,
    need_ack: bool,
    host_dirty: bool,
    at_index: u64,
    state_your_seq: u64,
    state_serial: u64,
    readonly: bool,
    eol: EolW,
    encoding: EncodingW,
    pending: VecDeque<Msg>,
    /// Snapshot messages that came before the message announcing their generation.
    early: Vec<Msg>,
    early_bytes: usize,
    limits: Limits,
    out: Vec<Msg>,
    events: Vec<GuestEvent>,
    stats: GuestStats,
}

impl GuestDoc {
    /// Open the document at a virtual path: the `DocOpen` request to send.
    pub fn open(id: u64, path: RemotePath, limits: Limits) -> (GuestDoc, Msg) {
        let m = Msg::DocOpen(msg::DocOpen { id, path: path.clone() });
        let g = GuestDoc {
            open_id: id,
            path,
            doc: None,
            generation: 0,
            phase: GuestPhase::Opening,
            was_live: false,
            size: 0,
            text: String::new(),
            buf: None,
            upto: 0,
            sent_end: 0,
            your_seq: 0,
            unconfirmed: Vec::new(),
            unsent: Vec::new(),
            need_ack: false,
            host_dirty: true,
            at_index: 0,
            state_your_seq: 0,
            state_serial: 0,
            readonly: false,
            eol: EolW::Lf,
            encoding: EncodingW::Utf8,
            pending: VecDeque::new(),
            early: Vec::new(),
            early_bytes: 0,
            limits,
            out: Vec::new(),
            events: Vec::new(),
            stats: GuestStats::default(),
        };
        (g, m)
    }

    pub fn doc(&self) -> Option<u32> {
        self.doc
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// The `DocOpen` request id (what `DocOpened` / `DocOpenFailed` answer).
    pub fn open_id(&self) -> u64 {
        self.open_id
    }

    pub fn phase(&self) -> GuestPhase {
        self.phase
    }

    pub fn path(&self) -> &RemotePath {
        &self.path
    }

    pub fn is_live(&self) -> bool {
        self.phase == GuestPhase::Live
    }

    pub fn buffer(&self) -> Option<&Buffer> {
        self.buf.as_ref()
    }

    /// The buffer, to edit (the app refuses edits of a read-only guest; the host enforces).
    pub fn buffer_mut(&mut self) -> Option<&mut Buffer> {
        self.buf.as_mut()
    }

    pub fn readonly(&self) -> bool {
        self.readonly
    }

    pub fn eol(&self) -> EolW {
        self.eol
    }

    pub fn encoding(&self) -> EncodingW {
        self.encoding
    }

    /// The host storage index integrated up to.
    pub fn upto(&self) -> u64 {
        self.upto
    }

    pub fn stats(&self) -> &GuestStats {
        &self.stats
    }

    pub fn take_out(&mut self) -> Vec<Msg> {
        std::mem::take(&mut self.out)
    }

    pub fn take_events(&mut self) -> Vec<GuestEvent> {
        std::mem::take(&mut self.events)
    }

    /// The tab's dirty dot: clean iff the host says clean, this guest has integrated
    /// exactly up to the index of that statement, and it has no local op the host had not
    /// integrated then.
    pub fn dirty(&mut self) -> bool {
        self.take_local();
        self.host_dirty || self.upto != self.at_index || self.sent_end > self.state_your_seq || !self.unsent.is_empty()
    }

    /// Close the document: the `DocClose` to send (none if the host never named it).
    pub fn close(&mut self) -> Option<Msg> {
        self.phase = GuestPhase::Closed;
        self.buf = None;
        self.doc.map(|doc| Msg::DocClose(msg::DocClose { doc, request: self.open_id }))
    }

    fn take_local(&mut self) {
        if self.phase == GuestPhase::Live
            && let Some(b) = self.buf.as_mut()
        {
            self.unsent.extend(b.collab_take_local());
        }
    }

    /// Ask the host for a fresh snapshot (the app's "resynchronise" and tests; a mismatch or
    /// a gap does it by itself).
    pub fn resync(&mut self) {
        if self.phase == GuestPhase::Live {
            self.request_resync();
        }
    }

    /// While a snapshot streams in: (bytes received, bytes announced).
    pub fn load_progress(&self) -> Option<(u64, u64)> {
        (self.phase == GuestPhase::Loading).then_some((self.text.len() as u64, self.size))
    }

    fn request_resync(&mut self) {
        if matches!(self.phase, GuestPhase::AwaitReset | GuestPhase::Closed | GuestPhase::Detached) {
            return;
        }
        self.pending.clear();
        self.stats.resync_requests += 1;
        if let Some(doc) = self.doc {
            self.out.push(Msg::DocResync(msg::DocResync { doc, generation: self.generation }));
        }
        self.phase = GuestPhase::AwaitReset;
    }

    /// A message from the host on the documents channel (except `PresenceOf`, which the
    /// presence model takes).
    pub fn on_message(&mut self, m: Msg) {
        if matches!(self.phase, GuestPhase::Detached | GuestPhase::Closed) {
            return;
        }
        match m {
            Msg::DocOpened(o) => {
                if o.id == self.open_id && self.phase == GuestPhase::Opening && o.size > MAX_SNAPSHOT {
                    // More than any host loads: never held.
                    self.phase = GuestPhase::Closed;
                    self.events.push(GuestEvent::OpenFailed { kind: msg::code::TOO_LARGE, message: TOO_LARGE_TEXT.into() });
                } else if o.id == self.open_id && self.phase == GuestPhase::Opening {
                    self.doc = Some(o.doc);
                    self.generation = o.generation;
                    self.size = o.size;
                    self.text.clear();
                    self.phase = GuestPhase::Loading;
                    self.replay_early();
                } else if o.id == self.open_id && self.doc == Some(o.doc) && o.generation > self.generation {
                    // The host answered the same request again (it replaced the
                    // subscription): what follows is a new snapshot.
                    self.handle(Msg::DocReset(msg::DocReset { doc: o.doc, generation: o.generation, reason: ResyncReason::Requested as u8, size: o.size }));
                }
            }
            Msg::DocOpenFailed(f) => {
                if f.id == self.open_id && self.phase == GuestPhase::Opening {
                    self.phase = GuestPhase::Closed;
                    self.events.push(GuestEvent::OpenFailed { kind: f.kind, message: f.message });
                }
            }
            m => {
                // A snapshot's messages ahead of the message that announces it (only a
                // network that reorders within a channel does that): kept until then.
                let snap = matches!(m, Msg::DocSnap(_) | Msg::DocSnapEnd(_));
                if (snap && (self.phase == GuestPhase::Opening || msg_gen(&m).is_some_and(|g| g > self.generation)))
                    || (matches!(m, Msg::DocReset(_)) && self.phase == GuestPhase::Opening)
                {
                    let n = match &m {
                        Msg::DocSnap(c) => c.data.len(),
                        _ => 1024,
                    };
                    if self.early_bytes + n <= MAX_EARLY_BYTES {
                        self.early_bytes += n;
                        self.early.push(m);
                    }
                    return;
                }
                let Some(doc) = self.doc else { return };
                if msg_doc(&m) != Some(doc) {
                    return;
                }
                if self.phase == GuestPhase::Live && (!self.pending.is_empty() || self.buf.as_ref().is_some_and(Buffer::collab_busy)) {
                    self.pending.push_back(m);
                    return;
                }
                self.handle(m);
            }
        }
    }

    /// Hand the kept snapshot messages of the generation just announced to `handle`; drop
    /// older ones.
    fn replay_early(&mut self) {
        let (doc, generation) = (self.doc, self.generation);
        let early = std::mem::take(&mut self.early);
        self.early_bytes = 0;
        for m in early {
            let g = msg_gen(&m).unwrap_or(0);
            if msg_doc(&m) == doc && g == generation {
                self.handle(m);
            } else if g > generation {
                self.early_bytes += 1024;
                self.early.push(m);
            }
        }
        // A reset that overtook the open: it comes next.
        let next = self.early.iter().position(|m| matches!(m, Msg::DocReset(r) if Some(r.doc) == doc && r.generation > self.generation));
        if let Some(i) = next {
            let m = self.early.remove(i);
            self.handle(m);
        }
    }

    fn handle(&mut self, m: Msg) {
        // While loading, nothing but the snapshot comes in its generation: anything else
        // means the snapshot was overtaken (a reordering network); start over.
        if self.phase == GuestPhase::Loading
            && matches!(m, Msg::DocRelay(_) | Msg::DocCheck(_) | Msg::DocFloor(_) | Msg::DocReplicaRefused(_))
            && msg_gen(&m) == Some(self.generation)
        {
            self.stats.gaps += 1;
            self.request_resync();
            return;
        }
        match m {
            Msg::DocSnap(c) if c.generation == self.generation && self.phase == GuestPhase::Loading => {
                if self.text.len() + c.data.len() > self.size as usize {
                    self.stats.bad_snapshots += 1;
                    self.request_resync();
                } else {
                    self.text.push_str(&c.data);
                }
            }
            Msg::DocSnapEnd(e) if e.generation == self.generation && self.phase == GuestPhase::Loading => self.load(e),
            Msg::DocReplicaRefused(r) if r.generation == self.generation && self.phase == GuestPhase::Live => self.request_resync(),
            Msg::DocRelay(r) if r.generation == self.generation && self.phase == GuestPhase::Live => self.relay(r),
            Msg::DocFloor(f) if f.generation == self.generation && self.phase == GuestPhase::Live => self.set_floor(f.floor),
            Msg::DocCheck(c) if c.generation == self.generation && self.phase == GuestPhase::Live => self.check(c),
            Msg::DocState(s) if s.generation == self.generation && s.serial > self.state_serial => {
                self.state_serial = s.serial;
                self.host_dirty = s.dirty;
                self.at_index = s.at_index;
                self.state_your_seq = s.your_seq;
                self.readonly = s.readonly;
                self.eol = s.eol;
                self.encoding = s.encoding;
                self.events.push(GuestEvent::StateChanged);
            }
            Msg::DocReset(r) if r.size > MAX_SNAPSHOT => {
                self.phase = GuestPhase::Closed;
                self.buf = None;
                self.events.push(GuestEvent::Closed { reason: 0 });
            }
            Msg::DocReset(r) if r.generation > self.generation || (r.generation != self.generation && self.phase == GuestPhase::AwaitReset) => {
                self.take_local();
                let lost = self.unconfirmed.len() + self.unsent.len();
                self.stats.resets += 1;
                self.stats.lost_changes += lost as u64;
                self.generation = r.generation;
                self.size = r.size;
                self.text.clear();
                self.buf = None;
                self.unconfirmed.clear();
                self.unsent.clear();
                self.pending.clear();
                self.phase = GuestPhase::Loading;
                self.events.push(GuestEvent::Reset { lost, reason: ResyncReason::from_u8(r.reason) });
                self.replay_early();
            }
            Msg::DocClosed(c) => {
                self.phase = GuestPhase::Closed;
                self.buf = None;
                self.events.push(GuestEvent::Closed { reason: c.reason });
            }
            Msg::DocMoved(mv) => {
                self.path = mv.path.clone();
                self.events.push(GuestEvent::Moved(mv.path));
            }
            _ => self.stats.duplicates_ignored += 1,
        }
    }

    fn load(&mut self, e: msg::DocSnapEnd) {
        let text = std::mem::take(&mut self.text);
        let ok_text = text.chars().count() as u64 == e.chars && hash_pair(ferrum_text::hash::hash128(text.as_bytes())) == e.hash && !text.contains('\r');
        let tail: Result<Vec<Op>, _> = e.tail.iter().map(decode_op).collect();
        let built = match (ok_text, tail) {
            (true, Ok(tail)) => {
                let mut b = Buffer::from_str(&text);
                b.collab_begin_from(e.floor.map(pair_id), e.floor_chars, &tail).ok().map(|()| b)
            }
            _ => None,
        };
        let Some(b) = built else {
            self.stats.bad_snapshots += 1;
            self.request_resync();
            return;
        };
        let replica = b.replica().0;
        self.buf = Some(b);
        self.upto = e.upto;
        self.sent_end = 0;
        self.your_seq = 0;
        self.unconfirmed.clear();
        self.unsent.clear();
        self.need_ack = false;
        self.host_dirty = e.dirty;
        self.at_index = e.upto;
        self.state_your_seq = 0;
        self.readonly = e.readonly;
        self.eol = e.eol;
        self.encoding = e.encoding;
        self.phase = GuestPhase::Live;
        self.out.push(Msg::DocReady(msg::DocReady { doc: e.doc, generation: self.generation, replica }));
        self.events.push(GuestEvent::Loaded);
    }

    fn relay(&mut self, r: msg::DocRelay) {
        if r.from < self.upto {
            self.stats.duplicates_ignored += 1;
            return;
        }
        if r.from > self.upto || r.upto < r.from {
            self.stats.gaps += 1;
            self.request_resync();
            return;
        }
        let ops: Result<Vec<Op>, _> = r.ops.iter().map(decode_op).collect();
        let Ok(ops) = ops else {
            self.request_resync();
            return;
        };
        let Some(b) = self.buf.as_mut() else { return };
        let (edits, chars, res) = apply_each(b, &ops);
        if !edits.is_empty() {
            self.events.push(GuestEvent::Edited { edits, chars });
        }
        if let Err(e) = res {
            log::warn!("collaboration: document {:?}: {e}", self.doc);
            self.request_resync();
            return;
        }
        self.upto = r.upto;
        self.your_seq = self.your_seq.max(r.your_seq);
        let ys = self.your_seq;
        self.unconfirmed.retain(|op| seq_end(op) > ys);
        if let Some(f) = r.floor {
            self.set_floor(f);
        }
        self.need_ack = true;
    }

    fn set_floor(&mut self, f: (u64, u64)) {
        let id = pair_id(f);
        let Some(b) = self.buf.as_mut() else { return };
        if b.collab_stats().floor != Some(id) && b.collab_set_floor(id).is_err() {
            // Memory only: a floor this guest cannot verify is not applied.
            self.stats.floor_refusals += 1;
        }
    }

    fn check(&mut self, c: msg::DocCheck) {
        if c.upto > self.upto {
            // The check follows its relay on the same channel: ops were missed.
            self.stats.gaps += 1;
            self.request_resync();
            return;
        }
        if c.upto < self.upto {
            return;
        }
        self.take_local();
        if !self.unsent.is_empty() || self.sent_end > c.your_seq {
            return;
        }
        let Some(b) = self.buf.as_ref() else { return };
        self.stats.checks_compared += 1;
        let r = b.rope();
        let same = r.len_chars() as u64 == c.chars && c.hash.is_none_or(|h| h == hash_pair(ferrum_text::hash::hash_rope(r)));
        if !same {
            self.stats.convergence_failures += 1;
            log::error!("collaboration: document {:?} differs from the host's at index {} (stats {:?})", self.doc, c.upto, b.collab_stats());
            self.events.push(GuestEvent::ConvergenceFailure);
            self.request_resync();
        }
    }

    /// The end of a UI turn: integrate what waited, then send this turn's local ops with
    /// the acknowledgement (one `DocOps`), or a `DocAck` when something was integrated and
    /// nothing is to be sent.
    pub fn flush(&mut self) {
        if self.phase != GuestPhase::Live || self.buf.as_ref().is_none_or(Buffer::collab_busy) {
            return;
        }
        while self.phase == GuestPhase::Live
            && let Some(m) = self.pending.pop_front()
        {
            self.handle(m);
        }
        if self.phase != GuestPhase::Live {
            return;
        }
        let Some(doc) = self.doc else { return };
        self.take_local();
        if !self.unsent.is_empty() {
            let ops: Vec<Op> = std::mem::take(&mut self.unsent);
            for batch in pack(&ops, &self.limits) {
                self.out.push(Msg::DocOps(msg::DocOps { doc, generation: self.generation, ops: batch, ack: self.upto }));
            }
            self.sent_end = self.sent_end.max(ops.iter().map(seq_end).max().unwrap_or(0));
            self.unconfirmed.extend(ops);
            self.need_ack = false;
            if self.unconfirmed.len() > MAX_UNCONFIRMED {
                self.request_resync();
            }
        } else if self.need_ack {
            self.need_ack = false;
            self.out.push(Msg::DocAck(msg::DocAck { doc, generation: self.generation, upto: self.upto }));
        }
    }

    /// The connection is gone: nothing is sent or received until [`GuestDoc::resume`].
    /// Local editing may continue; its ops travel with the resume.
    pub fn detach(&mut self) {
        if matches!(self.phase, GuestPhase::Detached | GuestPhase::Closed) {
            return;
        }
        self.was_live = self.phase == GuestPhase::Live;
        self.phase = GuestPhase::Detached;
        self.pending.clear();
    }

    /// Reconnected: `DocResume` with every local op the host has not confirmed,
    /// or, without a live state, a request for a fresh snapshot.
    pub fn resume(&mut self) {
        if self.phase != GuestPhase::Detached {
            return;
        }
        let Some(doc) = self.doc else {
            // Never opened: ask again.
            self.phase = GuestPhase::Opening;
            self.out.push(Msg::DocOpen(msg::DocOpen { id: self.open_id, path: self.path.clone() }));
            return;
        };
        if self.was_live && self.buf.as_ref().is_some_and(|b| !b.collab_busy()) {
            self.phase = GuestPhase::Live;
            self.take_local();
            let unsent = std::mem::take(&mut self.unsent);
            self.sent_end = self.sent_end.max(unsent.iter().map(seq_end).max().unwrap_or(0));
            self.unconfirmed.extend(unsent);
            let mut ops = Vec::new();
            for op in &self.unconfirmed {
                ops.extend(split_op(op, self.limits.max_op_text).iter().map(encode_op));
            }
            let total: usize = ops.iter().map(|b| b.0.len()).sum();
            if total <= self.limits.max_ops_msg {
                let replica = self.buf.as_ref().map_or(0, |b| b.replica().0);
                self.out.push(Msg::DocResume(msg::DocResume { doc, generation: self.generation, replica, upto: self.upto, ops }));
                self.need_ack = false;
                return;
            }
        }
        self.phase = GuestPhase::AwaitReset;
        self.out.push(Msg::DocResume(msg::DocResume { doc, generation: self.generation, replica: 0, upto: 0, ops: Vec::new() }));
    }
}

/// Encoded ops (split at `max_op_text`) packed into messages of at most `max_ops_msg` bytes.
fn pack(ops: &[Op], limits: &Limits) -> Vec<Vec<Bytes>> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let mut bytes = 0;
    for op in ops {
        for piece in split_op(op, limits.max_op_text) {
            let e = encode_op(&piece);
            if bytes + e.0.len() > limits.max_ops_msg && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                bytes = 0;
            }
            bytes += e.0.len();
            cur.push(e);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The generation a documents-channel message belongs to.
fn msg_gen(m: &Msg) -> Option<u32> {
    Some(match m {
        Msg::DocSnap(x) => x.generation,
        Msg::DocSnapEnd(x) => x.generation,
        Msg::DocReplicaRefused(x) => x.generation,
        Msg::DocRelay(x) => x.generation,
        Msg::DocFloor(x) => x.generation,
        Msg::DocState(x) => x.generation,
        Msg::DocCheck(x) => x.generation,
        Msg::DocReset(x) => x.generation,
        _ => return None,
    })
}

/// The document a documents-channel message is about.
fn msg_doc(m: &Msg) -> Option<u32> {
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
