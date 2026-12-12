//! Crash-recovery journal format v3 (`oplog::journal`): adversarial tests written inverted
//! (each scenario passed while a defect was present; here it must be detected / refused),
//! plus the save-protocol crash points, truncation sweeps and structured fuzzing.
//!
//! The invariant every test checks: recovery yields exactly a state the session passed
//! through (a batch boundary) and reports what it lost, or refuses — never a wrong text.
//!
//! `FERRUM_PROPTEST_SEEDS=<n>` scales the randomized tests (default keeps the suite fast;
//! the measurement runs in the report used 1M+ mutations).

use ferrum_text::hash::hash128;
use ferrum_text::oplog::*;
use ferrum_text::*;

// ------------------------------------------------------------------ helpers

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn seeds(default: u64) -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Bitwise CRC-32 (independent of the crate's slicing tables), seeded like the journal.
fn crc_update(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    c
}

/// A complete v3 frame, built by hand (what an attacker who knows the salt could write).
fn frame(salt: u64, ty: u8, flags: u8, seq: u32, payload: &[u8]) -> Vec<u8> {
    let seed = crc_update(0xFFFF_FFFF, &salt.to_le_bytes());
    let mut out = vec![JOURNAL_MAGIC, ty, flags];
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    let hcrc = !crc_update(seed, &out);
    out.extend_from_slice(&hcrc.to_le_bytes());
    out.extend_from_slice(payload);
    let p = !crc_update(crc_update(seed, &hcrc.to_le_bytes()), payload);
    out.extend_from_slice(&p.to_le_bytes());
    out
}

/// Frame boundaries of a well-formed journal: (start, end, type, seq).
fn frames(buf: &[u8]) -> Vec<(usize, usize, u8, u32)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 15 <= buf.len() {
        assert_eq!(buf[at], JOURNAL_MAGIC);
        let len = u32::from_le_bytes(buf[at + 3..at + 7].try_into().unwrap()) as usize;
        let seq = u32::from_le_bytes(buf[at + 7..at + 11].try_into().unwrap());
        let end = at + 15 + len + 4;
        out.push((at, end, buf[at + 1], seq));
        at = end;
    }
    out
}

const T_OP: u8 = 2;
const T_CHECKPOINT: u8 = 4;

/// An editing session journaled the way the app does: one batch (ops + checkpoint) per
/// `flush`; `states` holds the text at every batch boundary (index 0: the base).
struct Sess {
    b: Buffer,
    file: Vec<u8>,
    w: JournalWriter,
    h: JournalHeader,
    states: Vec<String>,
    disk: Vec<u8>,
}

impl Sess {
    fn on_disk(disk: &[u8]) -> Sess {
        let b = Buffer::from_loaded(decode_bytes(disk.to_vec()));
        let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Disk);
        h.disk = Some(DiskIdentity::of_bytes(disk));
        h.path = "/work/a.rs".into();
        let mut file = Vec::new();
        let w = JournalWriter::create(&h, &mut file).unwrap();
        let states = vec![b.text()];
        Sess { b, file, w, h, states, disk: disk.to_vec() }
    }

    fn untitled() -> Sess {
        let b = Buffer::new();
        let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Empty);
        h.untitled = 1;
        let mut file = Vec::new();
        let w = JournalWriter::create(&h, &mut file).unwrap();
        Sess { b, file, w, h, states: vec![String::new()], disk: Vec::new() }
    }

    fn flush(&mut self) {
        let mut n = 0;
        for op in self.b.take_committed() {
            self.w.write_op(&op.unwrap(), &mut self.file).unwrap();
            n += 1;
        }
        let t = self.b.text();
        if n > 0 {
            self.w.write_checkpoint(&self.b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut self.file).unwrap();
            self.states.push(t);
        }
    }

    fn edit(&mut self, at: usize, del: usize, s: &str) {
        let at = self.b.clip_offset(at.min(self.b.len_bytes()));
        let end = self.b.clip_offset((at + del).min(self.b.len_bytes()));
        self.b.edit(&[(at..end, s)]);
        self.b.break_undo_group();
    }

    /// Record a save of the current text: returns the new disk bytes.
    fn saved(&mut self) -> Vec<u8> {
        self.flush();
        let snap = self.b.save_snapshot_with(&SaveOptions::new().with_allow_lossy(true));
        let bytes = match snap {
            Ok(s) => {
                let mut v = Vec::new();
                s.write_to(&mut v).unwrap();
                v
            }
            Err(_) => {
                let mut b2 = Buffer::from_str(&self.b.text());
                b2.set_path(Some("/x".into()));
                let mut v = Vec::new();
                b2.save_snapshot().unwrap().write_to(&mut v).unwrap();
                v
            }
        };
        let t = self.b.text();
        let rec = SavedRecord {
            frontier: self.b.committed_frontier(),
            disk: DiskIdentity::of_bytes(&bytes),
            text_chars: t.chars().count() as u64,
            text_hash: text_hash(&t),
            path: self.h.path.clone(),
        };
        self.w.write_saved(&rec, &mut self.file).unwrap();
        bytes
    }
}

fn rec_text(r: &Recovery) -> String {
    r.text.clone().unwrap_or_default()
}

/// The core invariant: an applied recovery is exactly one of the session's states.
fn assert_prefix_or_refusal(r: &Recovery, states: &[String], what: &str) {
    match r.status {
        RecoveryStatus::Exact | RecoveryStatus::Partial | RecoveryStatus::NothingToRecover => {
            if let Some(t) = &r.text {
                assert!(states.contains(t), "{what}: recovered a text the session never had ({:?}): {t:?}", r.status);
            }
        }
        RecoveryStatus::StaleOrForeign | RecoveryStatus::Unreadable => {
            if let Some(t) = &r.text {
                assert!(states.contains(t), "{what}: copy text never existed: {t:?}");
            }
        }
    }
}

fn ins(at: usize, s: &'static str) -> impl Fn(&mut Sess) {
    move |x: &mut Sess| x.edit(at, 0, s)
}

fn session(base: &str, steps: &[&dyn Fn(&mut Sess)]) -> Sess {
    let mut s = Sess::on_disk(base.as_bytes());
    for st in steps {
        st(&mut s);
        s.flush();
    }
    s
}

fn op_frames(file: &[u8]) -> Vec<(usize, usize, u8, u32)> {
    frames(file).into_iter().filter(|f| f.2 == T_OP).collect()
}

// ------------------------------------------------------------------ adversarial, inverted

/// A lost MIDDLE op was detected only by replay (the reader said "clean"). Now
/// the record sequence makes the reader report it, and recovery keeps the prefix.
#[test]
fn lost_middle_op_is_reported_by_the_reader() {
    let s = session("0123456789\n", &[&ins(0, "a"), &ins(1, "b"), &ins(2, "c"), &ins(3, "d")]);
    let ops = op_frames(&s.file);
    assert_eq!(ops.len(), 4);
    let (a, e, _, seq) = ops[1];
    let mut cut = s.file[..a].to_vec();
    cut.extend_from_slice(&s.file[e..]);
    let scan = read_journal(&cut);
    let loss = scan.report.first_loss.clone().expect("loss reported");
    assert_eq!(loss.kind, LossKind::MissingRecord { expected: seq, found: seq + 1 });
    assert!(scan.report.lost_records > 0, "the intact frames after the hole are counted");
    let r = recover(&cut[..], Some(&s.disk));
    assert_eq!(r.status, RecoveryStatus::Partial);
    assert_eq!(rec_text(&r), s.states[1], "recovered up to the hole");
    assert_prefix_or_refusal(&r, &s.states, "middle");
}

/// Dropping the first op
/// after the header was invisible. Now: a missing record AND replay refuses a first op
/// that does not start at the base frontier.
#[test]
fn lost_first_op_is_a_hole_not_a_clean_file() {
    let s = session("fn main() {}\n", &[&ins(0, "// header comment\n"), &ins(0, "use std::io;\n")]);
    let first = op_frames(&s.file)[0];
    let mut cut = s.file[..first.0].to_vec();
    cut.extend_from_slice(&s.file[first.1..]);
    let scan = read_journal(&cut);
    assert!(matches!(scan.report.first_loss.as_ref().map(|l| &l.kind), Some(LossKind::MissingRecord { .. })), "{:?}", scan.report);
    // Even ops gathered by other means do not replay with a hole.
    let mut ops = s.b.ops().unwrap();
    ops.remove(0);
    assert!(matches!(replay("fn main() {}\n", &ops), Err(ReplayError::NotLinear { index: 0 })));
    let r = recover(&cut[..], Some(&s.disk));
    assert_ne!(rec_text(&r), s.b.text());
    assert!(r.lost.is_some() && !r.lost.as_ref().unwrap().is_torn_tail());
    assert_prefix_or_refusal(&r, &s.states, "first");
}

/// A cleanly closed
/// journal says so; losing records on a frame boundary is never a clean close, and a
/// batch cut on a frame boundary is an incomplete batch (its ops are not applied).
#[test]
fn lost_tail_on_frame_boundary_is_not_a_clean_close() {
    let mut s = session("x\n", &[&ins(0, "a"), &ins(1, "b"), &ins(2, "c")]);
    s.w.write_close(CloseReason::Clean, &mut s.file).unwrap();
    let fr = frames(&s.file);
    assert_eq!(read_journal(&s.file).report.clean_close, Some(CloseReason::Clean));
    for k in 1..fr.len() {
        let cut = &s.file[..fr[k].0];
        let scan = read_journal(cut);
        assert_eq!(scan.report.clean_close, None, "cut before frame {k}");
        let r = recover(cut, Some(&s.disk));
        assert_prefix_or_refusal(&r, &s.states, "boundary");
        if fr[k - 1].2 == T_OP {
            assert!(matches!(r.lost.as_ref().map(|l| &l.kind), Some(LossKind::IncompleteBatch { ops: 1 })), "cut {k}: {:?}", r.lost);
        }
    }
    let r = recover(&s.file[..], Some(&s.disk));
    assert_eq!(r.status, RecoveryStatus::NothingToRecover, "a clean close restores nothing");
}

/// Review D8 (`defect_duplicated_record_is_neither_reported_nor_deduplicated`).
#[test]
fn duplicated_record_is_reported_and_never_applied_twice() {
    let s = session("x\n", &[&ins(0, "a"), &ins(1, "b"), &ins(2, "c")]);
    let (a, e, _, seq) = op_frames(&s.file)[1];
    let mut dup = s.file[..e].to_vec();
    dup.extend_from_slice(&s.file[a..e]);
    dup.extend_from_slice(&s.file[e..]);
    let scan = read_journal(&dup);
    assert_eq!(scan.report.first_loss.as_ref().map(|l| &l.kind), Some(&LossKind::DuplicateRecord { expected: seq + 1, found: seq }));
    assert_eq!(scan.ops().count(), 2, "the duplicate is not returned");
    let r = recover(&dup[..], Some(&s.disk));
    assert_eq!(r.status, RecoveryStatus::Partial);
    assert_prefix_or_refusal(&r, &s.states, "dup");
}

/// Frames of an earlier session's journal of the same file after the new journal's bytes.
#[test]
fn foreign_journal_records_are_rejected() {
    let base = "hello\n";
    let old = session(base, &[&ins(0, "A"), &ins(1, "B"), &ins(2, "OLD-SESSION-EDIT")]);
    let new = session(base, &[&ins(0, "A"), &ins(1, "B")]);
    let old_ops = op_frames(&old.file);
    let mut spliced = new.file.clone();
    spliced.extend_from_slice(&old.file[old_ops[2].0..]);
    let scan = read_journal(&spliced);
    assert!(scan.report.first_loss.is_some(), "the foreign frames are a loss");
    assert_eq!(scan.ops().count(), 2);
    let r = recover(&spliced[..], Some(base.as_bytes()));
    assert_eq!(rec_text(&r), new.b.text(), "the new session's text, never the old one's");
    assert_ne!(rec_text(&r), old.b.text());
    // A whole foreign journal (its own valid header) appended: named as such.
    let mut cat = new.file.clone();
    cat.extend_from_slice(&old.file);
    let scan = read_journal(&cat);
    assert_eq!(scan.report.first_loss.as_ref().map(|l| &l.kind), Some(&LossKind::ForeignRecord));
    assert_eq!(scan.header.as_ref().unwrap().salt, new.h.salt, "the first header stays");
    assert_eq!(rec_text(&recover(&cat[..], Some(base.as_bytes()))), new.b.text());
}

/// A second
/// header is refused; a replica declared twice is refused.
#[test]
fn mid_file_header_and_replica_redeclaration_are_refused() {
    let a = session("x\n", &[&ins(0, "a")]);
    let b = session("other document\n", &[&ins(0, "b")]);
    let mut cat = a.file.clone();
    cat.extend_from_slice(&b.file);
    let scan = read_journal(&cat);
    assert_eq!(scan.header.unwrap().base_hash, text_hash("x\n"), "header not replaced");
    assert!(scan.report.first_loss.is_some());
    // A replica re-declared by a later op: encode an op that declares the process replica
    // again (by hand, with the right salt and seq).
    let mut s = Sess::on_disk(b"x\n");
    s.edit(0, 0, "q");
    s.flush();
    let mut p = Vec::new();
    p.push(1); // one new replica ...
    p.extend_from_slice(&s.h.process_replica.0.to_le_bytes()); // ... already in the table
    p.extend_from_slice(&[0x0a, 1, 0, 0, 1, 1, 0, 0, 0, 0, 1, b'z']);
    let seq = frames(&s.file).last().unwrap().3 + 1;
    let mut f = s.file.clone();
    f.extend_from_slice(&frame(s.h.salt, T_OP, 0, seq, &p));
    let scan = read_journal(&f);
    assert!(matches!(scan.report.first_loss.as_ref().map(|l| &l.kind), Some(LossKind::Invalid(_))), "{:?}", scan.report);
}

/// Review D2 / D8 (`defect_op_of_foreign_replica_is_accepted`): the replica is implicit
/// (the header's); the writer refuses any other.
#[test]
fn op_of_foreign_replica_is_refused() {
    let s = Sess::on_disk(b"x\n");
    let mut w = JournalWriter::create(&s.h, &mut Vec::new()).unwrap();
    let op = Op {
        id: OpId { replica: ReplicaId(999), seq: 0 },
        len: 1,
        parents: Frontier::empty(),
        author: Author::Human,
        group: GroupId::fresh(),
        kind: OpKind::Insert { pos: 0, text: "z".into() },
        origin: OpOrigin::Edit,
        time_ms: 1,
    };
    assert!(matches!(w.write_op(&op.as_ref(), &mut Vec::new()), Err(JournalError::ForeignReplica(ReplicaId(999)))));
    let mut enc = OpEncoder::new(&s.h);
    assert!(enc.encode(&op.as_ref(), &mut Vec::new()).is_err());
}

/// A zero-filled tail is the end of a
/// crashed session, not mid-file damage.
#[test]
fn zero_filled_tail_is_a_torn_tail() {
    let mut s = session("x\n", &[&ins(0, "a"), &ins(1, "b")]);
    let n = s.file.len();
    s.file.extend(std::iter::repeat_n(0u8, 4096));
    let scan = read_journal(&s.file);
    assert_eq!(scan.ops().count(), 2);
    let l = scan.report.first_loss.clone().unwrap();
    assert_eq!((l.offset, l.kind), (n as u64, LossKind::TornTail { zero_filled: true }));
    let r = recover(&s.file[..], Some(&s.disk));
    assert_eq!((r.status, rec_text(&r)), (RecoveryStatus::Exact, s.b.text()));
}

/// Even an attacker
/// who knows the salt and the next sequence number embeds a complete, valid frame in a
/// pasted text; a crash cuts the paste record right after it. The reader never resyncs
/// inside a frame whose header validated: the cut record is a torn tail, nothing forged.
#[test]
fn crafted_text_cannot_forge_an_op_after_a_torn_write() {
    let mut s = Sess::on_disk(b"x\n");
    s.edit(0, 0, "hi ");
    s.flush();
    let next_seq = frames(&s.file).last().unwrap().3 + 1;
    // The paste record will be seq `next_seq`; forge `next_seq + 1` (and + 2 for good
    // measure) continuing the parent chain.
    let last = s.b.committed_frontier().as_slice()[0].seq;
    let mut forged_payload = vec![0u8]; // no new replicas
    for v in [last + 1, 5] {
        forged_payload.push(v as u8);
    }
    forged_payload.extend_from_slice(&[1, 0, last as u8, 0, 0, 1, 0, 0, 0, 0, 5]);
    forged_payload.extend_from_slice(b"PWNED");
    let forged = frame(s.h.salt, T_OP, 0, next_seq + 1, &forged_payload);
    let text: String = forged.iter().map(|&b| char::from_u32(b as u32 & 0x7f).unwrap_or('.')).collect::<String>() + &".".repeat(503);
    let at = s.b.len_bytes();
    s.b.edit(&[(at..at, text.as_str())]);
    s.flush();
    let fr = frames(&s.file);
    let paste = fr.iter().find(|f| f.2 == T_OP && f.1 - f.0 > 500).copied().unwrap();
    for cut in paste.0 + 16..paste.1 {
        let r = recover(&s.file[..cut], Some(&s.disk));
        let scan = read_journal(&s.file[..cut]);
        assert!(scan.report.first_loss.as_ref().is_some_and(Loss::is_torn_tail), "cut {cut}: {:?}", scan.report);
        assert!(scan.ops().all(|o| !o.text().contains("PWNED")), "cut {cut}: forged op yielded");
        assert_prefix_or_refusal(&r, &s.states, "forge");
        assert!(!rec_text(&r).contains("PWNED") || s.states.iter().any(|t| t.contains("PWNED") && *t == rec_text(&r)));
    }
    // The raw forged frame appended after a cut journal (no salt knowledge needed for this
    // one: it is exact) is still not taken: its seq is not the next one.
    let mut f = s.file[..paste.0].to_vec();
    f.extend_from_slice(&forged);
    let scan = read_journal(&f);
    assert!(matches!(scan.report.first_loss.as_ref().map(|l| &l.kind), Some(LossKind::MissingRecord { .. })));
}

/// Later versions may append
/// fields to known records (ignored), add record types (skipped), and only a header that
/// demands a newer reader makes the journal unreadable — and says so.
#[test]
fn evolution_trailing_fields_unknown_types_and_future_versions() {
    let mut s = Sess::on_disk(b"x\n");
    s.edit(0, 0, "abc");
    let op = s.b.take_committed().next().unwrap().unwrap().to_op();
    let mut enc = OpEncoder::new(&s.h);
    let mut p = Vec::new();
    enc.encode(&op.as_ref(), &mut p).unwrap();
    p.extend_from_slice(&[0x01, 0x2A, 0xFF]); // fields of a later version
    let mut f = s.file.clone();
    f.extend_from_slice(&frame(s.h.salt, T_OP, 0x01, 1, &p)); // record version 1
    f.extend_from_slice(&frame(s.h.salt, 42, 0, 2, b"a future record type"));
    let scan = read_journal(&f);
    assert_eq!(scan.ops().cloned().collect::<Vec<_>>(), vec![op]);
    assert_eq!(scan.report.skipped_unknown, 1);
    assert_eq!(scan.report.first_loss, None);
    // min_reader 4: refused as a newer format (not "corrupt", not partially read).
    let mut h = s.h.clone();
    h.min_reader = 4;
    h.format = 4;
    let mut g = Vec::new();
    JournalWriter::create(&h, &mut g).unwrap();
    g.extend_from_slice(&f[frames(&f)[1].0..]);
    let r = recover(&g[..], Some(b"x\n"));
    assert_eq!(r.status, RecoveryStatus::Unreadable);
    assert_eq!(r.lost.map(|l| l.kind), Some(LossKind::UnknownFutureVersion { min_reader: 4 }));
    // format 9 that still accepts reader 3: readable.
    let mut h = s.h.clone();
    h.format = 9;
    let mut g = Vec::new();
    JournalWriter::create(&h, &mut g).unwrap();
    assert_eq!(read_journal(&g).header.unwrap().format, 9);
}

/// The base identity is the
/// raw bytes; LF / CRLF / BOM / mixed versions of one text are different files.
#[test]
fn base_identity_is_over_disk_bytes() {
    let variants: [&[u8]; 4] = [b"a\nb\n", b"a\r\nb\r\n", b"\xEF\xBB\xBFa\nb\n", b"a\r\nb\n"];
    let ids: Vec<DiskIdentity> = variants.iter().map(|v| DiskIdentity::of_bytes(v)).collect();
    for i in 0..4 {
        for j in i + 1..4 {
            assert_ne!(ids[i].hash, ids[j].hash);
        }
    }
    assert_eq!((ids[1].line_ending, ids[2].encoding, ids[2].bom, ids[3].mixed_line_endings), (LineEnding::Crlf, Encoding::Utf8Bom, true, true));
    assert!(DiskIdentity::of_bytes(b"a\xFFb\n").lossy);
    assert_ne!(DiskIdentity::of_bytes(b"a\xFFb\n").hash, DiskIdentity::of_bytes(b"a\xFEb\n").hash, "lossy files differ too");
    // A journal of the CRLF file does not apply to the LF file (same decoded text).
    let mut s = Sess::on_disk(variants[1]);
    s.edit(0, 0, "X");
    s.flush();
    assert_eq!(recover(&s.file[..], Some(variants[1])).status, RecoveryStatus::Exact);
    for other in [variants[0], variants[2], variants[3]] {
        let r = recover(&s.file[..], Some(other));
        assert_eq!(r.status, RecoveryStatus::StaleOrForeign, "{other:?}");
        assert!(r.text.is_none(), "no snapshot: no copy");
    }
}

// ------------------------------------------------------------------ recovery API

/// The save protocol's crash points (the app: drain ops → `saved` durable → rename →
/// later rotation): recovery picks the right base at each.
#[test]
fn recover_picks_the_right_base_at_each_save_crash_point() {
    let d0 = b"one\ntwo\n".to_vec();
    let mut s = Sess::on_disk(&d0);
    s.edit(0, 0, "A");
    s.flush();
    let before_saved = s.file.clone();
    let typed_state = s.b.text();
    let d1 = s.saved();
    let after_saved = s.file.clone();
    // 1. crash before the saved record: disk unchanged.
    let r = recover(&before_saved[..], Some(&d0));
    assert_eq!((r.status, rec_text(&r), r.base), (RecoveryStatus::Exact, typed_state.clone(), Some(RecoveryBase::Header)));
    // 2. saved record durable, rename never happened: disk still d0 -> header base.
    let r = recover(&after_saved[..], Some(&d0));
    assert_eq!((r.status, rec_text(&r), r.base), (RecoveryStatus::Exact, typed_state.clone(), Some(RecoveryBase::Header)));
    // 3. after the rename (disk = d1), before rotation: the saved base, nothing after it.
    let r = recover(&after_saved[..], Some(&d1));
    assert_eq!((r.status, r.base), (RecoveryStatus::NothingToRecover, Some(RecoveryBase::Saved { record: frames(&after_saved).last().unwrap().3 })));
    // 4. typing after the save: replayed on the saved file.
    s.edit(1, 0, "B");
    s.flush();
    let r = recover(&s.file[..], Some(&d1));
    assert_eq!((r.status, rec_text(&r)), (RecoveryStatus::Exact, s.b.text()));
    assert!(matches!(r.base, Some(RecoveryBase::Saved { .. })));
    assert_eq!(r.ops.len(), 1, "only the op after the save");
    // ... and with the rename lost (disk still d0): the header base and every op.
    let r = recover(&s.file[..], Some(&d0));
    assert_eq!((r.status, rec_text(&r), r.base), (RecoveryStatus::Exact, s.b.text(), Some(RecoveryBase::Header)));
    // 5. the file changed on disk since: never applied.
    let r = recover(&s.file[..], Some(b"someone else's text\n"));
    assert_eq!(r.status, RecoveryStatus::StaleOrForeign);
    let r = recover(&s.file[..], None);
    assert_eq!(r.status, RecoveryStatus::StaleOrForeign, "file deleted");
}

/// A journal that starts with a snapshot (rotation, or a small file's copy) rebuilds a
/// copy even when the disk changed; never applies it.
#[test]
fn snapshot_base_gives_a_copy_when_the_disk_changed() {
    let d0 = b"base text\n".to_vec();
    let b = Buffer::from_loaded(decode_bytes(d0.clone()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Snapshot);
    h.disk = Some(DiskIdentity::of_bytes(&d0));
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    w.write_snapshot(&Frontier::empty(), b.rope(), &mut file).unwrap();
    let mut s = Sess { b, file, w, h, states: vec!["base text\n".into()], disk: d0.clone() };
    s.edit(0, 0, "edited ");
    s.flush();
    let r = recover(&s.file[..], Some(&d0));
    assert_eq!((r.status, rec_text(&r)), (RecoveryStatus::Exact, "edited base text\n".to_string()));
    let r = recover(&s.file[..], Some(b"changed on disk\n"));
    assert_eq!((r.status, rec_text(&r)), (RecoveryStatus::StaleOrForeign, "edited base text\n".to_string()));
}

#[test]
fn untitled_journals_recover_without_a_disk_file() {
    let mut s = Sess::untitled();
    s.edit(0, 0, "notes\n");
    s.flush();
    s.edit(6, 0, "more\n");
    s.flush();
    let r = recover(&s.file[..], None);
    assert_eq!((r.status, rec_text(&r), r.base), (RecoveryStatus::Exact, "notes\nmore\n".to_string(), Some(RecoveryBase::Empty)));
    // Ops keep their authors and groups (attribution survives recovery).
    assert!(r.ops.iter().all(|o| o.author == Author::Human));
}

#[test]
fn checkpoint_mismatch_stops_at_the_last_verified_point() {
    let mut s = Sess::on_disk(b"abc\n");
    s.edit(0, 0, "1");
    s.flush();
    s.edit(0, 0, "2");
    // A lying checkpoint (wrong hash) after a correct batch.
    for op in s.b.take_committed() {
        s.w.write_op(&op.unwrap(), &mut s.file).unwrap();
    }
    let t = s.b.text();
    s.w.write_checkpoint(&s.b.committed_frontier(), t.chars().count() as u64, Some(12345), &mut s.file).unwrap();
    let r = recover(&s.file[..], Some(b"abc\n"));
    assert_eq!(r.status, RecoveryStatus::Partial);
    assert_eq!(rec_text(&r), "1abc\n");
    assert!(matches!(r.lost.map(|l| l.kind), Some(LossKind::CheckpointMismatch { .. })));
}

// ------------------------------------------------------------------ sweeps and fuzzing

/// A realistic session: typing, multi-cursor, agent edits, undo / redo, selective revert,
/// atomic restore, a save, CRLF disk file.
fn realistic(seed: u64, steps: usize) -> Sess {
    let mut rng = Rng(seed | 1);
    let mut s = Sess::on_disk(b"alpha\r\nbeta\r\ngamma\r\n");
    let cfg = commands::EditConfig::default();
    let agent = GroupId::fresh();
    for i in 0..steps {
        match rng.below(10) {
            0 => {
                let mut sel = SelectionSet::from_vec(vec![Selection::cursor(s.b.clip_offset(1)), Selection::cursor(s.b.clip_offset(s.b.len_bytes() / 2))], 0);
                for ch in ["x", "y"] {
                    commands::insert_text(&mut s.b, &mut sel, ch, &cfg);
                }
            }
            1 => {
                let at = s.b.clip_offset(rng.below(s.b.len_bytes() + 1));
                s.b.with_context(EditContext::new(Author::Agent(AgentId(1)), agent), |b| b.edit(&[(at..at, "AGENT;")]));
            }
            2 => {
                s.b.undo();
            }
            3 => {
                s.b.redo();
            }
            4 => {
                let _ = s.b.revert_group(agent);
            }
            5 => {
                let cp = s.b.begin_atomic();
                s.b.edit(&[(0..0, "held")]);
                s.b.restore(&cp).unwrap();
            }
            6 if i % 7 == 0 => {
                let _ = s.saved();
            }
            7 => {
                let at = rng.below(s.b.len_bytes() + 1);
                let n = rng.below(4);
                s.edit(at, n, "");
            }
            _ => {
                let at = rng.below(s.b.len_bytes() + 1);
                s.edit(at, 0, ["é", "日本", "😀", "\n", "word "][rng.below(5)]);
            }
        }
        s.b.break_undo_group();
        if rng.below(3) == 0 {
            s.flush();
        }
    }
    s.flush();
    s
}

#[test]
fn every_truncation_of_a_realistic_session_recovers_an_exact_earlier_state() {
    let s = realistic(0x5EED_7777, 60);
    let full = recover(&s.file[..], Some(&s.disk));
    assert_eq!((full.status, rec_text(&full)), (RecoveryStatus::Exact, s.b.text()));
    let mut last = 0usize;
    for cut in 0..=s.file.len() {
        let r = recover(&s.file[..cut], Some(&s.disk));
        assert_prefix_or_refusal(&r, &s.states, &format!("cut {cut}"));
        if let Some(l) = &r.lost {
            assert!(l.is_torn_tail() || cut < 64, "cut {cut}: a truncation is a torn tail, got {l:?}");
        }
        // Monotone: a longer journal never recovers an earlier state.
        if let Some(t) = &r.text {
            let i = s.states[last..].iter().position(|x| x == t).map(|i| i + last);
            assert!(i.is_some(), "cut {cut}: went back before state {last}");
            last = i.unwrap_or(last);
        }
    }
}

/// Structured adversarial mutations of realistic journals: flips, garbage, insertions,
/// deletions, duplicated / reordered / dropped frames, foreign frames, zero tails, every
/// combination with truncation. Recovery is a prefix of the true history or a refusal.
#[test]
fn structured_mutations_never_produce_a_wrong_text() {
    let mut rng = Rng(0xF022_0001);
    let other = realistic(0x0BAD_5EED, 30);
    let rounds = seeds(40);
    let mut stats = [0usize; 5];
    for round in 0..rounds {
        let s = realistic(0x1000 + round, 25 + rng.below(25));
        let fr = frames(&s.file);
        for _ in 0..50 {
            let mut f = s.file.clone();
            for _ in 0..1 + rng.below(3) {
                if f.is_empty() {
                    break;
                }
                let i = rng.below(f.len());
                match rng.below(11) {
                    0 => f[i] ^= 1 << rng.below(8),
                    1 => f[i] = rng.next() as u8,
                    2 => f.insert(i, rng.next() as u8),
                    3 => {
                        f.remove(i);
                    }
                    4 => f.truncate(i),
                    5 => {
                        // duplicate a frame
                        let (a, e, _, _) = fr[rng.below(fr.len())];
                        if e <= f.len() {
                            let dup = f[a..e].to_vec();
                            f.splice(e..e, dup);
                        }
                    }
                    6 => {
                        // drop a frame
                        let (a, e, _, _) = fr[rng.below(fr.len())];
                        if e <= f.len() {
                            f.drain(a..e);
                        }
                    }
                    7 => {
                        // swap two adjacent frames
                        let k = rng.below(fr.len().saturating_sub(1).max(1));
                        if k + 1 < fr.len() && fr[k + 1].1 <= f.len() {
                            let (a, m, e) = (fr[k].0, fr[k].1, fr[k + 1].1);
                            let mut sw = f[m..e].to_vec();
                            sw.extend_from_slice(&f[a..m]);
                            f.splice(a..e, sw);
                        }
                    }
                    8 => {
                        // foreign frames (another session's journal) at a frame boundary
                        let ofr = frames(&other.file);
                        let (a, _, _, _) = ofr[1 + rng.below(ofr.len() - 1)];
                        let at = fr[rng.below(fr.len())].1.min(f.len());
                        let tail = other.file[a..].to_vec();
                        f.splice(at..at, tail);
                    }
                    9 => {
                        let at = rng.below(f.len() + 1);
                        f.truncate(at);
                        f.extend(std::iter::repeat_n(0u8, rng.below(5000)));
                    }
                    _ => {
                        let n = rng.below(64);
                        let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                        f.splice(i..i, junk);
                    }
                }
            }
            let r = recover(&f[..], Some(&s.disk));
            stats[match r.status {
                RecoveryStatus::Exact => 0,
                RecoveryStatus::Partial => 1,
                RecoveryStatus::NothingToRecover => 2,
                RecoveryStatus::StaleOrForeign => 3,
                RecoveryStatus::Unreadable => 4,
            }] += 1;
            assert_prefix_or_refusal(&r, &s.states, &format!("round {round}"));
            if r.status == RecoveryStatus::Exact {
                assert!(r.lost.as_ref().is_none_or(Loss::is_torn_tail));
            }
        }
    }
    println!("mutations: exact {} partial {} nothing {} stale {} unreadable {}", stats[0], stats[1], stats[2], stats[3], stats[4]);
}

/// Random bytes and random mutations of every record type: never a panic, never an
/// invalid op.
#[test]
fn hostile_bytes_never_panic() {
    let mut rng = Rng(0xDEAD_0042);
    let s = realistic(0x77, 30);
    for _ in 0..seeds(200) * 20 {
        let n = rng.below(300);
        let junk: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        let _ = recover(&junk[..], Some(&s.disk));
        // A valid header followed by junk.
        let mut f = s.file[..frames(&s.file)[0].1].to_vec();
        f.extend_from_slice(&junk);
        let scan = read_journal(&f);
        assert!(scan.ops().all(|o| o.validate().is_ok()));
        assert!(scan.report.first_loss.is_some() || junk.is_empty());
    }
}

/// 65 MiB of pasted text is chunked into two frames (MAX_FRAME_PAYLOAD is 64 MiB), read
/// back whole, and a cut between the frames is a torn tail.
#[test]
fn a_paste_larger_than_a_frame_is_chunked() {
    let mut s = Sess::untitled();
    let big = "0123456789abcdef\n".repeat((65 << 20) / 17);
    s.b.edit(&[(0..0, big.as_str())]);
    s.flush();
    let fr = frames(&s.file);
    let conts = fr.iter().filter(|f| f.2 == 3).count();
    assert_eq!(conts, 1, "one continuation frame");
    let r = recover(&s.file[..], None);
    assert_eq!(r.status, RecoveryStatus::Exact);
    assert_eq!(r.text.as_deref().map(str::len), Some(big.len()));
    let cont = fr.iter().find(|f| f.2 == 3).unwrap();
    let r = recover(&s.file[..cont.0 + 100], None);
    assert_eq!((r.status, r.text.as_deref()), (RecoveryStatus::NothingToRecover, Some("")));
    assert!(r.lost.unwrap().is_torn_tail());
}

#[test]
fn reader_streams_and_honours_its_byte_limit() {
    let s = realistic(0x99, 40);
    // A reader that hands out one byte per call: same result.
    struct Trickle<'a>(&'a [u8]);
    impl std::io::Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.0[0];
            self.0 = &self.0[1..];
            Ok(1)
        }
    }
    let a = recover(Trickle(&s.file), Some(&s.disk));
    let b = recover(&s.file[..], Some(&s.disk));
    assert_eq!((a.status, a.text), (b.status, b.text));
    let half = s.file.len() as u64 / 2;
    let r = recover_with(&s.file[..], Some(&s.disk), RecoverOptions { max_bytes: half });
    assert!(r.report.bytes <= half);
    assert!(matches!(r.lost.as_ref().map(|l| &l.kind), Some(LossKind::TooLarge) | Some(LossKind::IncompleteBatch { .. })), "{:?}", r.lost);
    assert_prefix_or_refusal(&r, &s.states, "limit");
}

/// The salt binds frames to their journal: the same session written twice produces
/// different bytes, and the CRCs of one never validate in the other.
#[test]
fn salts_differ_per_journal() {
    let a = session("x\n", &[&ins(0, "a")]);
    let b = session("x\n", &[&ins(0, "a")]);
    assert_ne!(a.h.salt, b.h.salt);
    let ops_a = op_frames(&a.file);
    let mut f = b.file[..op_frames(&b.file)[0].0].to_vec();
    f.extend_from_slice(&a.file[ops_a[0].0..]);
    let scan = read_journal(&f);
    assert_eq!(scan.ops().count(), 0);
    assert!(scan.report.first_loss.is_some());
    let _ = hash128(b"");
}

/// Format overhead: bytes on disk per typed char for a typing session flushed once per
/// second (about 5 keys per batch).
#[test]
fn typing_costs_few_bytes_per_keystroke() {
    let mut s = Sess::on_disk(&"fn main() {}\n".repeat(100).into_bytes());
    let cfg = commands::EditConfig::default();
    let mut sel = SelectionSet::cursor(5);
    let keys = 5000;
    for k in 0..keys {
        commands::insert_text(&mut s.b, &mut sel, if k % 6 == 5 { " " } else { "x" }, &cfg);
        if k % 5 == 4 {
            s.flush();
        }
    }
    s.flush();
    let per_key = (s.file.len() - frames(&s.file)[0].1) as f64 / keys as f64;
    println!("journal: {per_key:.1} bytes per keystroke (5 keys per batch)");
    assert!(per_key < 40.0, "{per_key}");
    assert_eq!(rec_text(&recover(&s.file[..], Some(&s.disk))), s.b.text());
    let _ = T_CHECKPOINT;
}

// ------------------------------------------------------------------ chains, snapshots, rollback

/// A journal closed as superseded is complete up to its close: it recovers (its successor,
/// when intact, holds the same work — choosing is the caller's chain walk), and its close
/// record names the successor.
#[test]
fn superseded_journal_is_recoverable_and_names_its_successor() {
    let mut s = Sess::on_disk(b"base\n");
    s.edit(0, 0, "WORK ");
    s.flush();
    s.w.write_close_superseded(&Successor { salt: 77, name: "k/next.fjl".into() }, &mut s.file).unwrap();
    let r = recover(&s.file[..], Some(b"base\n"));
    assert_eq!(r.status, RecoveryStatus::Exact, "superseded is not 'nothing to recover'");
    assert_eq!(rec_text(&r), "WORK base\n");
    assert_eq!(r.closed(), Some(CloseReason::Superseded));
    assert_eq!(r.successor(), Some(&Successor { salt: 77, name: "k/next.fjl".into() }));
    // A legacy close(superseded) without a successor: the same.
    let mut s = Sess::on_disk(b"base\n");
    s.edit(0, 0, "WORK ");
    s.flush();
    s.w.write_close(CloseReason::Superseded, &mut s.file).unwrap();
    assert_eq!(recover(&s.file[..], Some(b"base\n")).status, RecoveryStatus::Exact);
    // Clean / Discarded still restore nothing.
    for c in [CloseReason::Clean, CloseReason::Discarded] {
        let mut s = Sess::on_disk(b"base\n");
        s.edit(0, 0, "WORK ");
        s.flush();
        s.w.write_close(c, &mut s.file).unwrap();
        assert_eq!(recover(&s.file[..], Some(b"base\n")).status, RecoveryStatus::NothingToRecover, "{c:?}");
    }
}

/// The appended header fields (predecessor, link, raw path) round-trip.
#[test]
fn header_chain_fields_and_raw_path_round_trip() {
    let b = Buffer::from_str("x");
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Disk);
    h.disk = Some(DiskIdentity::of_bytes(b"x"));
    h.path = "/w/caf\u{fffd}.txt".into();
    h.predecessor = 0xDEAD_BEEF;
    h.link = LinkKind::Rebind;
    h.path_raw = Some(RawPath { kind: 1, bytes: b"/w/caf\xe9.txt".to_vec() });
    let mut f = Vec::new();
    JournalWriter::create(&h, &mut f).unwrap();
    let got = read_journal(&f).header.unwrap();
    assert_eq!(got, h);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(got.path_raw.unwrap().to_path().as_os_str().as_bytes(), b"/w/caf\xe9.txt", "non-UTF-8 bytes survive");
    }
}

/// A PATH record (Save As / rename while the journal continues) is the journal's path from
/// then on; recovery says the document was rebound.
#[test]
fn path_record_marks_the_journal_as_rebound() {
    let mut s = Sess::on_disk(b"base\n");
    s.edit(0, 0, "A");
    s.flush();
    s.w.write_path(&PathRecord { path: "/w/new.txt".into(), raw: None }, &mut s.file).unwrap();
    s.edit(0, 0, "B");
    s.flush();
    let r = recover(&s.file[..], Some(b"base\n"));
    assert!(r.rebound);
    assert_eq!(r.path, "/w/new.txt");
    assert_eq!(rec_text(&r), "BAbase\n", "the text itself is still recovered");
}

/// The base of a disk-based journal (a large file) is destroyed by an in-place save that
/// was cut off: the snapshot written before the in-place write is a self-contained base,
/// so the work is still offered as a copy (never applied: the disk is not a known base).
#[test]
fn later_snapshot_is_a_copy_base_when_the_disk_base_is_gone() {
    let mut s = Sess::on_disk(b"base\n");
    s.edit(0, 0, "ONE ");
    s.flush();
    // Before the in-place save: the saved text as a snapshot, then the saved record.
    let fr = s.b.committed_frontier();
    let rope = s.b.rope().clone();
    s.w.write_snapshot(&fr, &rope, &mut s.file).unwrap();
    let _ = s.saved();
    // The in-place write was cut off: the disk holds neither version.
    let torn = b"ON";
    let r = recover(&s.file[..], Some(torn));
    assert_eq!(r.status, RecoveryStatus::StaleOrForeign);
    assert_eq!(r.text.as_deref(), Some("ONE base\n"));
    assert!(matches!(r.base, Some(RecoveryBase::LaterSnapshot { .. })));
    // Typing after the snapshot is replayed on top.
    s.edit(0, 0, "TWO ");
    s.flush();
    let r = recover(&s.file[..], Some(torn));
    assert_eq!(r.text.as_deref(), Some("TWO ONE base\n"));
    // Without the snapshot: no copy (and the caller keeps the journal).
    let mut s2 = Sess::on_disk(b"base\n");
    s2.edit(0, 0, "ONE ");
    s2.flush();
    let r = recover(&s2.file[..], Some(torn));
    assert_eq!((r.status, r.text), (RecoveryStatus::StaleOrForeign, None));
}

/// A CRC-valid op that does not apply, in the middle of a batch: recovery rolls back to
/// the last checkpoint, never a state between the ops of one batch.
#[test]
fn replay_mismatch_rolls_back_to_the_last_checkpoint() {
    let mut s = Sess::on_disk(b"abc\n");
    s.edit(0, 0, "1");
    s.flush();
    s.edit(0, 0, "2");
    s.edit(0, 0, "3");
    let ops: Vec<Op> = s.b.take_committed().map(|o| o.unwrap().to_op()).collect();
    assert_eq!(ops.len(), 2);
    s.w.write_op(&ops[0].as_ref(), &mut s.file).unwrap();
    let mut bad = ops[1].clone();
    if let OpKind::Insert { pos, .. } = &mut bad.kind {
        *pos = 9999; // beyond the text: cannot apply
    }
    s.w.write_op(&bad.as_ref(), &mut s.file).unwrap();
    let t = s.b.text();
    s.w.write_checkpoint(&s.b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut s.file).unwrap();
    let r = recover(&s.file[..], Some(b"abc\n"));
    assert_eq!(r.status, RecoveryStatus::Partial);
    assert_eq!(rec_text(&r), "1abc\n", "not '21abc' (half of a batch)");
    assert!(matches!(r.lost.map(|l| l.kind), Some(LossKind::ReplayMismatch { .. })));
    assert_eq!(r.ops.len(), 1);
}
