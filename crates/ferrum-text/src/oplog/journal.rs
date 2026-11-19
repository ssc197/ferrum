//! Journal format v2: an append-only file of framed records for crash recovery.
//!
//! ```text
//! frame   = magic:0xF7  type:u8  len:varint  hcrc:u16le  payload[len]  pcrc:u32le
//!           hcrc = low 16 bits of CRC-32 over magic, type and len; pcrc = CRC-32 of payload
//! type 1  = header      format:varint(2) document:u128le replica:varint start_ms:varint
//!                       base_chars:varint base_hash:u64le
//! type 2  = replica     index:varint id:varint     (declares a replica-table entry)
//! type 3  = op          the op payload of `encode`, with replica TABLE INDICES instead
//!                       of ids and `time_ms` relative to the header's start_ms
//! type 4  = checkpoint  n:varint {replica_index seq}*n text_chars:varint text_hash:u64le
//! other   = skipped (later versions may add record types)
//! ```
//!
//! The frame does not depend on the format version: a reader checks the header CRC
//! before it trusts the length, so a corrupted length is detected rather than read as a
//! truncated record, and records of unknown types are skipped by length. Reading treats
//! the input as hostile (never panics, never allocates more than it has seen). After a
//! bad frame it resynchronises at the next offset where a frame with valid header AND
//! payload CRCs starts; a frame cut off at the end of the input with no valid frame after
//! it is a torn tail (the normal result of a crash), not a loss.

use std::collections::HashMap;

use super::encode::{DecodeError, MAX_TEXT_BYTES, Reader, crc32, decode_payload, encode_payload, put_varint};
use super::{DocumentId, Frontier, Op, OpId, OpOrigin, OpRef, ReplicaId};

pub const JOURNAL_MAGIC: u8 = 0xF7;
/// The journal format this module writes (in the header record).
pub const JOURNAL_FORMAT: u64 = 2;

const T_HEADER: u8 = 1;
const T_REPLICA: u8 = 2;
const T_OP: u8 = 3;
const T_CHECKPOINT: u8 = 4;

/// Largest payload a frame may declare.
const MAX_PAYLOAD: u64 = MAX_TEXT_BYTES as u64 + 4096;

/// FNV-1a 64 of `s`: a stable (cross-process, cross-version) text hash for headers and
/// checkpoints. Not cryptographic; it detects a mismatched base or a wrong replay.
pub fn text_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in s.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// The first record: whose ops these are and what they apply to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalHeader {
    pub format: u64,
    pub document: DocumentId,
    /// The editing session's replica (every op of this journal's buffer has it).
    pub replica: ReplicaId,
    /// Wall-clock ms of the session start; op times are stored relative to it.
    pub start_ms: u64,
    /// The base text the ops apply to: length in chars and [`text_hash`].
    pub base_chars: u64,
    pub base_hash: u64,
}

/// A periodic consistency point: the document at `frontier` has this length and hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckpointRecord {
    pub frontier: Frontier,
    pub text_chars: u64,
    pub text_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalItem {
    Op(Op),
    Checkpoint(CheckpointRecord),
}

/// Bytes the reader could not use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalLoss {
    /// Byte range skipped.
    pub range: std::ops::Range<usize>,
    pub reason: DecodeError,
}

/// What [`read_journal`] recovered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    pub header: Option<JournalHeader>,
    /// Ops and checkpoints in file order.
    pub items: Vec<JournalItem>,
    /// Corrupt or undecodable regions in the middle of the file.
    pub losses: Vec<JournalLoss>,
    /// Offset of an incomplete last frame (a write cut short by a crash), if any.
    pub torn_tail: Option<usize>,
    /// Frames of unknown types that were skipped.
    pub skipped: usize,
}

impl Recovered {
    pub fn ops(&self) -> impl Iterator<Item = &Op> {
        self.items.iter().filter_map(|i| match i {
            JournalItem::Op(op) => Some(op),
            _ => None,
        })
    }
}

fn frame(out: &mut Vec<u8>, ty: u8, payload: &[u8]) {
    let start = out.len();
    out.push(JOURNAL_MAGIC);
    out.push(ty);
    put_varint(out, payload.len() as u64);
    let h = crc32(&out[start..]) as u16;
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc32(payload).to_le_bytes());
}

/// Writes a journal into byte buffers (the caller owns the IO). Replicas are declared in
/// the table on first use.
#[derive(Debug)]
pub struct JournalWriter {
    start_ms: u64,
    table: HashMap<ReplicaId, u64>,
    scratch: Vec<u8>,
}

impl JournalWriter {
    /// Start a journal: appends the header record (and the session replica's table
    /// entry) to `out`.
    pub fn new(header: &JournalHeader, out: &mut Vec<u8>) -> JournalWriter {
        let mut p = Vec::with_capacity(48);
        put_varint(&mut p, JOURNAL_FORMAT);
        p.extend_from_slice(&header.document.0.to_le_bytes());
        put_varint(&mut p, header.replica.0);
        put_varint(&mut p, header.start_ms);
        put_varint(&mut p, header.base_chars);
        p.extend_from_slice(&header.base_hash.to_le_bytes());
        frame(out, T_HEADER, &p);
        let mut w = JournalWriter { start_ms: header.start_ms, table: HashMap::new(), scratch: Vec::new() };
        w.index(header.replica, out);
        w
    }

    fn index(&mut self, r: ReplicaId, out: &mut Vec<u8>) -> u64 {
        if let Some(&i) = self.table.get(&r) {
            return i;
        }
        let i = self.table.len() as u64;
        self.table.insert(r, i);
        let mut p = Vec::with_capacity(12);
        put_varint(&mut p, i);
        put_varint(&mut p, r.0);
        frame(out, T_REPLICA, &p);
        i
    }

    fn replicas_of<'a>(op: &'a OpRef<'_>) -> impl Iterator<Item = ReplicaId> + 'a {
        let target = match op.origin {
            OpOrigin::Edit => None,
            OpOrigin::Undo(r) | OpOrigin::Redo(r) | OpOrigin::Revert(r) | OpOrigin::Rollback(r) => Some(r.start.replica),
        };
        let remote = match op.author {
            super::Author::Remote(r) => Some(r),
            _ => None,
        };
        std::iter::once(op.id.replica)
            .chain(op.parents.as_slice().iter().map(|p| p.replica))
            .chain(std::iter::once(op.group.replica))
            .chain(target)
            .chain(remote)
    }

    /// Append one op (declaring replicas it names that are not in the table yet).
    pub fn write_op(&mut self, op: &OpRef<'_>, out: &mut Vec<u8>) {
        let reps: Vec<ReplicaId> = Self::replicas_of(op).collect();
        for r in reps {
            self.index(r, out);
        }
        let mut p = std::mem::take(&mut self.scratch);
        p.clear();
        let table = &self.table;
        encode_payload(op, &mut p, &mut |r| table[&r], self.start_ms);
        frame(out, T_OP, &p);
        self.scratch = p;
    }

    /// Append a checkpoint: the document at `frontier` has `text_chars` chars and hash
    /// [`text_hash`] `text_hash`.
    pub fn write_checkpoint(&mut self, cp: &CheckpointRecord, out: &mut Vec<u8>) {
        for id in cp.frontier.as_slice() {
            self.index(id.replica, out);
        }
        let mut p = Vec::with_capacity(32);
        put_varint(&mut p, cp.frontier.len() as u64);
        for id in cp.frontier.as_slice() {
            put_varint(&mut p, self.table[&id.replica]);
            put_varint(&mut p, id.seq);
        }
        put_varint(&mut p, cp.text_chars);
        p.extend_from_slice(&cp.text_hash.to_le_bytes());
        frame(out, T_CHECKPOINT, &p);
    }
}

enum FrameErr {
    /// The input ends inside this frame.
    Truncated,
    Bad(DecodeError),
}

/// Parse the frame at `at`: (type, payload range, end).
fn parse_frame(buf: &[u8], at: usize) -> Result<(u8, std::ops::Range<usize>, usize), FrameErr> {
    let mut r = Reader { buf, at };
    let m = r.u8().map_err(|_| FrameErr::Truncated)?;
    if m != JOURNAL_MAGIC {
        return Err(FrameErr::Bad(DecodeError::BadTag("magic", m)));
    }
    let ty = r.u8().map_err(|_| FrameErr::Truncated)?;
    let len = match r.varint() {
        Ok(v) => v,
        Err(DecodeError::Truncated) => return Err(FrameErr::Truncated),
        Err(e) => return Err(FrameErr::Bad(e)),
    };
    let hdr_end = r.at;
    let h = r.bytes(2).map_err(|_| FrameErr::Truncated)?;
    if u16::from_le_bytes([h[0], h[1]]) != crc32(&buf[at..hdr_end]) as u16 {
        return Err(FrameErr::Bad(DecodeError::BadChecksum));
    }
    if len > MAX_PAYLOAD {
        return Err(FrameErr::Bad(DecodeError::TooLarge));
    }
    let start = r.at;
    let end = start.checked_add(len as usize).ok_or(FrameErr::Bad(DecodeError::TooLarge))?;
    if end.checked_add(4).is_none_or(|e| e > buf.len()) {
        return Err(FrameErr::Truncated);
    }
    let want = u32::from_le_bytes([buf[end], buf[end + 1], buf[end + 2], buf[end + 3]]);
    if crc32(&buf[start..end]) != want {
        return Err(FrameErr::Bad(DecodeError::BadChecksum));
    }
    Ok((ty, start..end, end + 4))
}

/// The next offset after `from` where a complete, CRC-valid frame starts.
fn resync(buf: &[u8], from: usize) -> Option<usize> {
    (from..buf.len()).filter(|&i| buf[i] == JOURNAL_MAGIC).find(|&i| parse_frame(buf, i).is_ok())
}

fn decode_header(p: &[u8]) -> Result<JournalHeader, DecodeError> {
    let mut r = Reader { buf: p, at: 0 };
    let format = r.varint()?;
    let d = r.bytes(16)?;
    let document = DocumentId(u128::from_le_bytes(d.try_into().unwrap()));
    let replica = ReplicaId(r.varint()?);
    let start_ms = r.varint()?;
    let base_chars = r.varint()?;
    let h = r.bytes(8)?;
    let base_hash = u64::from_le_bytes(h.try_into().unwrap());
    if r.remaining() != 0 {
        return Err(DecodeError::LengthMismatch);
    }
    Ok(JournalHeader { format, document, replica, start_ms, base_chars, base_hash })
}

/// Read a journal, recovering everything that is intact.
pub fn read_journal(buf: &[u8]) -> Recovered {
    let mut out = Recovered::default();
    let mut table: HashMap<u64, ReplicaId> = HashMap::new();
    let mut start_ms = 0u64;
    let mut at = 0usize;
    while at < buf.len() {
        match parse_frame(buf, at) {
            Ok((ty, pr, end)) => {
                let p = &buf[pr];
                let item: Result<(), DecodeError> = (|| {
                    match ty {
                        T_HEADER => {
                            let h = decode_header(p)?;
                            if h.format != JOURNAL_FORMAT {
                                return Err(DecodeError::UnsupportedVersion(h.format.min(255) as u8));
                            }
                            start_ms = h.start_ms;
                            out.header = Some(h);
                        }
                        T_REPLICA => {
                            let mut r = Reader { buf: p, at: 0 };
                            let (i, id) = (r.varint()?, ReplicaId(r.varint()?));
                            if r.remaining() != 0 {
                                return Err(DecodeError::LengthMismatch);
                            }
                            table.insert(i, id);
                        }
                        T_OP => {
                            if out.header.is_none() {
                                // Times are relative to the header, and without it the
                                // document is unknown: never return such ops.
                                return Err(DecodeError::Invalid("op before a valid header"));
                            }
                            let op = decode_payload(p, &|i| table.get(&i).copied(), start_ms)?;
                            op.validate().map_err(DecodeError::Invalid)?;
                            out.items.push(JournalItem::Op(op));
                        }
                        T_CHECKPOINT => {
                            let mut r = Reader { buf: p, at: 0 };
                            let n = r.varint()?;
                            if n as usize > r.remaining() / 2 {
                                return Err(DecodeError::LengthMismatch);
                            }
                            let mut ids = Vec::with_capacity(n as usize);
                            for _ in 0..n {
                                let replica = *table.get(&r.varint()?).ok_or(DecodeError::Invalid("unknown replica"))?;
                                ids.push(OpId { replica, seq: r.varint()? });
                            }
                            let text_chars = r.varint()?;
                            let h = r.bytes(8)?;
                            if r.remaining() != 0 {
                                return Err(DecodeError::LengthMismatch);
                            }
                            out.items.push(JournalItem::Checkpoint(CheckpointRecord {
                                frontier: Frontier::from_ids(ids),
                                text_chars,
                                text_hash: u64::from_le_bytes(h.try_into().unwrap()),
                            }));
                        }
                        _ => out.skipped += 1,
                    }
                    Ok(())
                })();
                if let Err(reason) = item {
                    out.losses.push(JournalLoss { range: at..end, reason });
                }
                at = end;
            }
            Err(e) => match resync(buf, at + 1) {
                Some(next) => {
                    let reason = match e {
                        FrameErr::Truncated => DecodeError::Truncated,
                        FrameErr::Bad(r) => r,
                    };
                    out.losses.push(JournalLoss { range: at..next, reason });
                    at = next;
                }
                None => {
                    match e {
                        FrameErr::Truncated => out.torn_tail = Some(at),
                        FrameErr::Bad(reason) => out.losses.push(JournalLoss { range: at..buf.len(), reason }),
                    }
                    break;
                }
            },
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oplog::{AgentId, Author, GroupId, OpKind, OpRange, ToolKind};

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    fn seeds(default: u64) -> u64 {
        std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    fn header() -> JournalHeader {
        JournalHeader {
            format: JOURNAL_FORMAT,
            document: DocumentId(0x1234_5678_9abc_def0_1122_3344_5566_7788),
            replica: ReplicaId(0xdead_beef_0bad_f00d),
            start_ms: 1_795_000_000_000,
            base_chars: 11,
            base_hash: text_hash("hello world"),
        }
    }

    /// A plausible session: one replica, increasing seqs, parents = previous op.
    fn session(rng: &mut Rng, n: usize) -> Vec<Op> {
        let h = header();
        let others = [ReplicaId(7), ReplicaId(u64::MAX - 3)];
        let mut seq = 0u64;
        let mut ops: Vec<Op> = Vec::new();
        for _ in 0..n {
            let len = 1 + rng.below(4);
            let text: String = (0..len).map(|_| (b'a' + rng.below(26) as u8) as char).collect();
            let parents = ops.last().map_or(Frontier::empty(), |p: &Op| Frontier::one(p.last_id()));
            let author = match rng.below(4) {
                0 => Author::Human,
                1 => Author::Agent(AgentId(rng.below(5))),
                2 => Author::Tool(ToolKind::ALL[rng.below(10) as usize]),
                _ => Author::Remote(others[rng.below(2) as usize]),
            };
            let origin = match rng.below(3) {
                0 if seq > 0 => OpOrigin::Undo(OpRange { start: OpId { replica: h.replica, seq: rng.below(seq) }, len }),
                _ => OpOrigin::Edit,
            };
            let pos = rng.below(1000);
            let kind = if rng.below(2) == 0 { OpKind::Insert { pos, text } } else { OpKind::Delete { pos, text, backward: rng.below(2) == 0 } };
            ops.push(Op {
                id: OpId { replica: h.replica, seq },
                len,
                parents,
                author,
                group: GroupId { replica: others[rng.below(2) as usize], counter: rng.below(100) },
                kind,
                origin,
                time_ms: h.start_ms + rng.below(1 << 30),
            });
            seq += len + rng.below(2); // gaps are legal
        }
        ops
    }

    fn write(ops: &[Op], every: usize) -> (Vec<u8>, Vec<JournalItem>) {
        let mut buf = Vec::new();
        let mut w = JournalWriter::new(&header(), &mut buf);
        let mut items = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            w.write_op(&op.as_ref(), &mut buf);
            items.push(JournalItem::Op(op.clone()));
            if every > 0 && i % every == every - 1 {
                let cp = CheckpointRecord { frontier: Frontier::one(op.last_id()), text_chars: i as u64, text_hash: i as u64 * 31 };
                w.write_checkpoint(&cp, &mut buf);
                items.push(JournalItem::Checkpoint(cp));
            }
        }
        (buf, items)
    }

    #[test]
    fn round_trip_with_checkpoints() {
        let mut rng = Rng(0x5EED_1234_ABCD_0001);
        let ops = session(&mut rng, 300);
        let (buf, items) = write(&ops, 50);
        let rec = read_journal(&buf);
        assert_eq!(rec.header, Some(header()));
        assert_eq!(rec.items, items);
        assert!(rec.losses.is_empty() && rec.torn_tail.is_none() && rec.skipped == 0);
        // The replica table pays off: well below v1's per-op overhead.
        let text: usize = ops.iter().map(|o| o.text().len()).sum();
        let v1: usize = ops
            .iter()
            .map(|o| {
                let mut b = Vec::new();
                crate::oplog::encode(o, &mut b);
                b.len()
            })
            .sum();
        let per_op = (buf.len() - text) as f64 / ops.len() as f64;
        let per_op_v1 = (v1 - text) as f64 / ops.len() as f64;
        println!("journal v2 overhead {per_op:.1} B/op (v1 records: {per_op_v1:.1} B/op)");
        assert!(per_op < per_op_v1 * 0.7, "{per_op:.1} B/op vs v1 {per_op_v1:.1}");
    }

    #[test]
    fn every_truncation_is_a_torn_tail_and_keeps_the_prefix() {
        let mut rng = Rng(0x5EED_1234_ABCD_0002);
        let ops = session(&mut rng, 40);
        let (buf, items) = write(&ops, 10);
        // End offset of every frame, and of every item frame.
        let (mut ends, mut all_ends) = (Vec::new(), Vec::new());
        let mut at = 0;
        while at < buf.len() {
            let (ty, _, end) = parse_frame(&buf, at).ok().unwrap();
            if ty == T_OP || ty == T_CHECKPOINT {
                ends.push(end);
            }
            all_ends.push(end);
            at = end;
        }
        assert_eq!(ends.len(), items.len());
        for cut in 0..=buf.len() {
            let rec = read_journal(&buf[..cut]);
            assert!(rec.losses.is_empty(), "cut {cut}: {:?}", rec.losses);
            // Exactly the complete frames are recovered.
            let complete = ends.iter().filter(|&&e| e <= cut).count();
            assert_eq!(rec.items, items[..complete], "cut {cut}");
            // A cut between frames is a clean end; inside one, a torn tail.
            assert_eq!(cut == 0 || all_ends.contains(&cut), rec.torn_tail.is_none(), "cut {cut}");
        }
    }

    /// A corrupted length used to be trusted before any CRC check, so a length
    /// pointing past EOF read as "truncated" and a reader dropped everything after it.
    #[test]
    fn corrupt_length_in_the_middle_loses_only_that_record() {
        let mut rng = Rng(0x5EED_1234_ABCD_0003);
        let ops = session(&mut rng, 30);
        let mut buf = Vec::new();
        let mut w = JournalWriter::new(&header(), &mut buf);
        let mut starts = Vec::new();
        for op in &ops {
            // only the op frames (replica declarations come before their first use)
            let before = buf.len();
            w.write_op(&op.as_ref(), &mut buf);
            let mut s = before;
            while buf[s + 1] != T_OP {
                let (_, _, e) = parse_frame(&buf, s).ok().unwrap();
                s = e;
            }
            starts.push(s);
        }
        let victim = 15;
        let mut bad = buf.clone();
        bad[starts[victim] + 2] = 0xFF; // length varint: now huge / past EOF
        let rec = read_journal(&bad);
        let got: Vec<&Op> = rec.ops().collect();
        assert_eq!(got.len(), ops.len() - 1, "losses {:?}", rec.losses);
        assert!(!got.contains(&&ops[victim]));
        assert_eq!(rec.losses.len(), 1);
        assert!(rec.torn_tail.is_none());
    }

    #[test]
    fn unknown_record_types_are_skipped() {
        let mut rng = Rng(0x5EED_1234_ABCD_0004);
        let ops = session(&mut rng, 5);
        let mut buf = Vec::new();
        let mut w = JournalWriter::new(&header(), &mut buf);
        w.write_op(&ops[0].as_ref(), &mut buf);
        frame(&mut buf, 99, b"a future record type");
        for op in &ops[1..] {
            w.write_op(&op.as_ref(), &mut buf);
        }
        let rec = read_journal(&buf);
        assert_eq!(rec.ops().count(), 5);
        assert_eq!(rec.skipped, 1);
        assert!(rec.losses.is_empty());
    }

    #[test]
    fn hostile_journals_never_panic_and_recover_intact_ops() {
        let mut rng = Rng(0x5EED_1234_ABCD_0005);
        for _ in 0..seeds(200) {
            let n = 1 + rng.below(25) as usize;
            let ops = session(&mut rng, n);
            let (buf, _) = write(&ops, 7);
            let mut bad = buf.clone();
            for _ in 0..1 + rng.below(6) {
                let i = rng.below(bad.len() as u64) as usize;
                match rng.below(4) {
                    0 => bad[i] = rng.next() as u8,
                    1 => bad[i] ^= 1 << rng.below(8),
                    2 => bad.insert(i, rng.next() as u8),
                    _ => {
                        bad.remove(i);
                    }
                }
            }
            if rng.below(3) == 0 {
                let cut = rng.below(bad.len() as u64 + 1) as usize;
                bad.truncate(cut);
            }
            let rec = read_journal(&bad);
            // Every recovered op is one that was written (CRCs make forgery unlikely), and
            // they come in order.
            let mut k = 0;
            for op in rec.ops() {
                assert_eq!(op.validate(), Ok(()));
                let pos = ops[k..].iter().position(|o| o == op).unwrap_or_else(|| panic!("forged op {op:?}"));
                k += pos + 1;
            }
            // Random bytes too.
            let junk: Vec<u8> = (0..rng.below(200)).map(|_| rng.next() as u8).collect();
            let _ = read_journal(&junk);
        }
    }
}
