//! Recovery decisions, written inverted (`ferrum::journal::restore::recover_dir`
//! on journal directories a writer, a disk or an adversary can leave behind): damage is
//! never "nothing to recover", confusing topology is never deleted or covered.

use ferrum::journal::restore::{CopyWhy, KeptWhy, recover_dir};
use ferrum_text::oplog::*;
use ferrum_text::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

const PATH: &str = "/work/damage/a.txt";
const DISK: &[u8] = b"base\n";

struct J {
    b: Buffer,
    h: JournalHeader,
    w: JournalWriter,
    file: Vec<u8>,
}

fn session(source: BaseSource) -> J {
    session_pred(source, 0)
}

fn session_pred(source: BaseSource, pred: u64) -> J {
    let b = Buffer::from_loaded(decode_bytes(DISK.to_vec()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), source);
    h.predecessor = pred;
    h.disk = Some(DiskIdentity::of_bytes(DISK));
    h.path = PATH.into();
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    if source == BaseSource::Snapshot {
        w.write_snapshot(&h.base_frontier, b.rope(), &mut file).unwrap();
    }
    J { b, h, w, file }
}

impl J {
    fn batch(&mut self, s: &str) -> (usize, usize) {
        let start = self.file.len();
        self.b.edit(&[(0..0, s)]);
        self.b.break_undo_group();
        for op in self.b.take_committed() {
            self.w.write_op(&op.unwrap(), &mut self.file).unwrap();
        }
        let t = self.b.text();
        self.w.write_checkpoint(&self.b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut self.file).unwrap();
        (start, self.file.len())
    }
    fn successor(&self) -> (JournalHeader, Vec<u8>) {
        let mut h = JournalHeader::new(self.b.document_id(), self.b.replica(), self.b.rope(), BaseSource::Snapshot);
        h.disk = self.h.disk;
        h.path = self.h.path.clone();
        h.segment = self.h.segment + 1;
        h.predecessor = self.h.salt;
        h.link = LinkKind::Rotation;
        h.base_frontier = self.b.committed_frontier();
        let mut f = Vec::new();
        let mut w = JournalWriter::create(&h, &mut f).unwrap();
        w.write_snapshot(&h.base_frontier, self.b.rope(), &mut f).unwrap();
        (h, f)
    }
}

fn setup(path: &Path) -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join(ferrum::journal::dir_key_for_path(path));
    std::fs::create_dir_all(&dir).unwrap();
    (t, dir)
}

fn put(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

fn loaded() -> Buffer {
    Buffer::from_loaded(decode_bytes(DISK.to_vec()))
}

fn removable(r: &ferrum::journal::restore::Restored) -> Vec<PathBuf> {
    r.empty.iter().map(|x| x.0.path.clone()).chain(r.covered.iter().map(|x| x.0.path.clone())).collect()
}

///  One bit
/// flipped in the FIRST batch of a journal holding two more intact batches: never "nothing to
/// recover"; the damaged journal is kept (held as the damaged original), the restore says
/// damaged, and the intact later records are offered as a copy.
#[test]
fn damaged_first_batch_is_kept_shown_damaged_and_its_later_records_offered() {
    for source in [BaseSource::Disk, BaseSource::Snapshot] {
        let (_t, dir) = setup(Path::new(PATH));
        let mut a = session(source);
        let (s, e) = a.batch("first ");
        a.batch("SECOND BATCH OF WORK ");
        a.batch("THIRD BATCH OF WORK ");
        a.file[(s + e) / 2] ^= 0x40;
        let p = put(&dir, "000000000000000a-0000.fjl", &a.file);
        let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
        assert!(!removable(&r).contains(&p), "{source:?}: never declared void");
        assert_eq!(r.status, RecoveryStatus::Partial, "{source:?}: shown as damaged");
        assert_eq!(r.buffer.as_ref().map(|b| b.text()).as_deref(), Some("base\n"), "the longest valid prefix");
        // (the damaged original still shows text the restore does not: it is
        // held by the copy of that text, so a Keep / Discard of the restore alone never
        // deletes it.)
        assert!(r.held_original.is_empty(), "held by the salvaged copy instead");
        assert!(r.old_files.is_empty() && r.tail_salt == 0, "not covered by the new journal");
        assert_ne!(r.damaged_origin, 0);
        let salvaged: Vec<&ferrum::journal::restore::CopyOffer> = r.copies.iter().filter(|c| matches!(c.why, CopyWhy::Salvaged { .. })).collect();
        assert_eq!(salvaged.len(), 1, "{source:?}: the intact later records are offered");
        assert!(salvaged[0].text.contains("SECOND BATCH OF WORK") && salvaged[0].text.contains("THIRD BATCH OF WORK"), "{:?}", salvaged[0].text);
        // (every copy derived from it holds it, shared: `origin`.)
        let held: Vec<std::path::PathBuf> = salvaged[0].origin.map(|i| r.originals[i].iter().map(|t| t.path.clone()).collect()).unwrap_or_default();
        assert_eq!(held, vec![p.clone()], "the copy holds the damaged original until the user decides about it");
    }
}

///  A
/// bit flipped in the header (here in its salt): not "not a journal"; kept, said so.
#[test]
fn damaged_header_journal_is_kept() {
    for at in [20usize, 40, 60] {
        let (_t, dir) = setup(Path::new(PATH));
        let mut a = session(BaseSource::Snapshot);
        a.batch("WORK ");
        a.file[at] ^= 0x01;
        let p = put(&dir, "000000000000000a-0000.fjl", &a.file);
        let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
        assert!(!removable(&r).contains(&p), "byte {at}: never 'not a journal'");
        let kept = r.kept.iter().any(|k| k.why == KeptWhy::Damaged && k.files == vec![p.clone()]);
        let copy = r.copies.iter().any(|c| matches!(c.why, CopyWhy::Salvaged { .. }) && c.text.contains("WORK"));
        assert!(kept || copy, "byte {at}: kept or its records offered: kept {:?} copies {:?}", r.kept.iter().map(|k| &k.why).collect::<Vec<_>>(), r.copies.iter().map(|c| &c.why).collect::<Vec<_>>());
    }
    // Only an empty / all-zero file is "not a journal".
    let (_t, dir) = setup(Path::new(PATH));
    let z = put(&dir, "000000000000000a-0000.fjl", &[0u8; 5000]);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(removable(&r), vec![z]);
    // Garbage (not zeros): kept.
    let (_t, dir) = setup(Path::new(PATH));
    let g = put(&dir, "000000000000000a-0000.fjl", b"this is not a journal at all");
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert!(removable(&r).is_empty() && r.kept.iter().any(|k| k.files == vec![g.clone()]));
}

/// A read error (EIO) anywhere in a journal: never "nothing" / "not a journal", never deleted.
#[test]
fn read_errors_never_delete() {
    let mut a = session(BaseSource::Snapshot);
    a.batch("one ");
    a.batch("two ");
    let n = a.file.len() as u64;
    for at in [0, 5, 20, 60, n / 2, n - 3] {
        let (_t, dir) = setup(Path::new(PATH));
        let p = put(&dir, "000000000000000a-0000.fjl", &a.file);
        ferrum::journal::restore::inject_read_error_at(Some(at));
        let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
        ferrum::journal::restore::inject_read_error_at(None);
        assert!(!removable(&r).contains(&p), "EIO at {at}: never deleted");
        let damaged = r.status == RecoveryStatus::Partial || r.kept.iter().any(|k| k.why == KeptWhy::Damaged) || r.copies.iter().any(|c| c.damaged);
        assert!(damaged, "EIO at {at}: shown as damaged ({:?})", r.status);
        if let Some(b) = &r.buffer {
            assert!(["base\n", "one base\n", "two one base\n"].contains(&b.text().as_str()), "a state the session had: {:?}", b.text());
        }
    }
}

/// inverted) Two successors claiming one predecessor: not a simple chain. Nothing is
/// restored in place, nothing removed or covered; every journal is offered by itself,
/// newest work first.
#[test]
fn two_successors_are_offered_individually_newest_first() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut p = session(BaseSource::Disk);
    p.batch("A ");
    let (_h1, s_old) = p.successor();
    p.batch("NEWEST WORK ");
    let (_h2, s_new) = p.successor();
    put(&dir, "000000000000000a-0000.fjl", &p.file);
    put(&dir, "000000000000000a-0001.fjl", &s_new);
    put(&dir, "000000000000000a-0002.fjl", &s_old);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert!(r.buffer.is_none(), "nothing restored in place");
    assert!(r.old_files.is_empty() && removable(&r).is_empty(), "nothing removed");
    assert_eq!(r.copies.len(), 3, "each journal offered by itself");
    assert!(r.copies.iter().all(|c| c.why == CopyWhy::Ambiguous));
    assert!(r.copies.iter().any(|c| c.text == "NEWEST WORK A base\n"), "{:?}", r.copies.iter().map(|c| &c.text).collect::<Vec<_>>());
    assert_eq!(r.copies[0].text, "NEWEST WORK A base\n", "newest work first");
}

/// A cycle (two journals naming each other as predecessor): no root, not a chain: kept.
#[test]
fn cycles_are_kept() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = session_pred(BaseSource::Disk, 0xBEEF);
    a.batch("CYCLE A ");
    let mut h = a.h.clone();
    h.salt = 0xBEEF;
    h.predecessor = a.h.salt;
    h.link = LinkKind::Rotation;
    h.segment = 1;
    let mut f = Vec::new();
    JournalWriter::create(&h, &mut f).unwrap();
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    put(&dir, "000000000000000a-0001.fjl", &f);
    let t0 = Instant::now();
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert!(t0.elapsed().as_secs() < 5);
    assert!(removable(&r).is_empty() && r.buffer.is_none());
    assert!(r.copies.iter().any(|c| c.text == "CYCLE A base\n"));
}

///  Two
/// superseded journals in two folders naming each other: neither covers the other.
#[test]
fn mutual_cross_folder_successors_cover_nothing() {
    let t = tempfile::tempdir().unwrap();
    let (pa, pb) = ("/work/damage/a.txt", "/work/damage/b.txt");
    let (ka, kb) = (ferrum::journal::dir_key_for_path(Path::new(pa)), ferrum::journal::dir_key_for_path(Path::new(pb)));
    let (da, db) = (t.path().join(&ka), t.path().join(&kb));
    std::fs::create_dir_all(&da).unwrap();
    std::fs::create_dir_all(&db).unwrap();
    for linked in [false, true] {
        let mut a = session(BaseSource::Snapshot);
        a.batch("WORK OF A ");
        let b = session(BaseSource::Snapshot);
        let mut bh = b.h.clone();
        bh.path = pb.into();
        if linked {
            // Both claim to be the other's rebind successor too.
            bh.predecessor = a.h.salt;
            bh.link = LinkKind::Rebind;
        }
        let mut bf = Vec::new();
        let mut bw = JournalWriter::create(&bh, &mut bf).unwrap();
        bw.write_snapshot(&bh.base_frontier, b.b.rope(), &mut bf).unwrap();
        let (na, nb) = ("000000000000000a-0000.fjl", "000000000000000b-0000.fjl");
        a.w.write_close_superseded(&Successor { salt: bh.salt, name: format!("{kb}/{nb}") }, &mut a.file).unwrap();
        bw.write_close_superseded(&Successor { salt: a.h.salt, name: format!("{ka}/{na}") }, &mut bf).unwrap();
        put(&da, na, &a.file);
        put(&db, nb, &bf);
        let ra = recover_dir(&da, Some(DISK), 1 << 30, loaded).unwrap();
        let rb = recover_dir(&db, Some(DISK), 1 << 30, loaded).unwrap();
        assert!(ra.covered.is_empty() && rb.covered.is_empty(), "linked={linked}: a cycle covers nothing");
        assert!(ra.buffer.as_ref().is_some_and(|b| b.text().contains("WORK OF A")) || ra.copies.iter().any(|c| c.text.contains("WORK OF A")), "A's work is offered");
    }
}

/// A successor name from a close record is hostile input: never followed outside the
/// journals root.
#[test]
fn successor_names_never_escape_the_journals_root() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = session(BaseSource::Snapshot);
    a.batch("MINE ");
    a.w.write_close_superseded(&Successor { salt: 77, name: "../../etc/x.fjl".into() }, &mut a.file).unwrap();
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert!(r.covered.is_empty());
    assert_eq!(r.buffer.map(|b| b.text()).as_deref(), Some("MINE base\n"));
}

/// Windows: a successor another window holds locked reads as a lock violation: live (pure).
#[test]
fn locked_successor_is_live_not_damaged() {
    assert!(ferrum::journal::restore::read_failure_is_live(Some(33), true));
    assert!(!ferrum::journal::restore::read_failure_is_live(Some(5), true));
    assert!(!ferrum::journal::restore::read_failure_is_live(Some(33), false));
}

/// A restore from damaged data re-journaled (the new journal names the damaged origin),
/// then a second crash before the user decided: the damage is still shown (Partial), the
/// original is still held, and its lost count still reported.
#[test]
fn damaged_origin_survives_a_second_crash() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = session(BaseSource::Snapshot);
    let (s, e) = a.batch("first ");
    a.batch("second ");
    a.file[(s + e) / 2] ^= 0x40;
    let orig = put(&dir, "000000000000000a-0000.fjl", &a.file);
    // The adoption journal of the next session: its header names the damaged origin, its
    // first batch re-journals the (prefix) recovery; no predecessor link.
    let b = Buffer::from_loaded(decode_bytes(DISK.to_vec()));
    let mut h = JournalHeader::new(a.b.document_id(), b.replica(), b.rope(), BaseSource::Snapshot);
    h.disk = Some(DiskIdentity::of_bytes(DISK));
    h.path = PATH.into();
    h.damaged_origin = a.h.salt;
    let mut f = Vec::new();
    let mut w = JournalWriter::create(&h, &mut f).unwrap();
    w.write_snapshot(&h.base_frontier, b.rope(), &mut f).unwrap();
    let mut j = J { b, h, w, file: f };
    j.batch("TYPED AFTER RESTORE ");
    put(&dir, "1000000000000000-0000.fjl", &j.file);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r.status, RecoveryStatus::Partial, "still damaged after a second crash");
    assert_eq!(r.buffer.as_ref().map(|b| b.text()).as_deref(), Some("TYPED AFTER RESTORE base\n"));
    assert_eq!(r.damaged_origin, a.h.salt);
    // (held by the restore, or — when it still shows text the restore does not —
    // by every copy of that text.)
    let held: Vec<std::path::PathBuf> = r.held_original.iter().chain(r.originals.iter().flatten()).map(|t| t.path.clone()).collect();
    assert_eq!(held, vec![orig.clone()], "the original is still held");
    assert!(r.lost_records > 0);
    assert!(!removable(&r).contains(&orig));
    assert!(!r.copies.iter().any(|c| c.why == CopyWhy::OtherSession), "the original is not offered as another session");
}

/// Bounded work: a 1000-segment chain whose links are all rotations without a usable
/// snapshot (every segment must be read).
#[test]
fn long_chain_is_bounded() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut prev = session(BaseSource::Disk);
    prev.batch("x");
    put(&dir, "000000000000000a-0000.fjl", &prev.file);
    let mut salt = prev.h.salt;
    for i in 1..1000u32 {
        let mut h = prev.h.clone();
        h.salt = 0x1000 + i as u64;
        h.predecessor = salt;
        h.link = LinkKind::Rotation;
        h.segment = i;
        h.base_source = BaseSource::Disk;
        let mut f = Vec::new();
        let _w = JournalWriter::create(&h, &mut f).unwrap();
        put(&dir, &format!("000000000000000a-{i:04}.fjl"), &f);
        salt = h.salt;
    }
    let t0 = Instant::now();
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert!(t0.elapsed().as_secs() < 20);
    assert_eq!(r.buffer.map(|b| b.text()).as_deref(), Some("xbase\n"));
}
