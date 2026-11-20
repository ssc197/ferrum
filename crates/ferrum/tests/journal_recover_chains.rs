//! App-level recovery decisions
//! (`ferrum::journal::restore::recover_dir`) on journal directories in states the writer can
//! leave behind. Each `defect_*` test builds a state that once lost work:
//! here the same scenario is INVERTED: the work must be recovered (in place or as a copy)
//! or kept — never declared void or scheduled for deletion.

use ferrum::journal::restore::{Restored, rebuild, recover_dir};
use ferrum::journal::store::NothingKind;
use ferrum_text::oplog::*;
use ferrum_text::*;
use std::path::{Path, PathBuf};

struct J {
    b: Buffer,
    h: JournalHeader,
    w: JournalWriter,
    file: Vec<u8>,
}

fn disk_session(disk: &[u8], path: &str, created_ms: u64, source: BaseSource) -> J {
    let b = Buffer::from_loaded(decode_bytes(disk.to_vec()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), source);
    h.disk = Some(DiskIdentity::of_bytes(disk));
    h.path = path.into();
    h.created_ms = created_ms;
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    if source == BaseSource::Snapshot {
        w.write_snapshot(&h.base_frontier, b.rope(), &mut file).unwrap();
    }
    J { b, h, w, file }
}

impl J {
    fn type_at0(&mut self, s: &str) {
        self.b.edit(&[(0..0, s)]);
        self.b.break_undo_group();
        self.flush();
    }
    fn flush(&mut self) {
        let mut n = 0;
        for op in self.b.take_committed() {
            self.w.write_op(&op.unwrap(), &mut self.file).unwrap();
            n += 1;
        }
        if n > 0 {
            let t = self.b.text();
            self.w.write_checkpoint(&self.b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut self.file).unwrap();
        }
    }
    /// The successor a rotation would start: same document and replica, a snapshot of the
    /// current text, chained to this journal.
    fn successor(&mut self, link: LinkKind) -> (JournalHeader, Vec<u8>) {
        let mut h = JournalHeader::new(self.b.document_id(), self.b.replica(), self.b.rope(), BaseSource::Snapshot);
        h.disk = self.h.disk;
        h.path = self.h.path.clone();
        h.segment = self.h.segment + 1;
        h.predecessor = self.h.salt;
        h.link = link;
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

const PATH: &str = "/work/chains/a.txt";
const DISK: &[u8] = b"base\n";

fn loaded() -> Buffer {
    Buffer::from_loaded(decode_bytes(DISK.to_vec()))
}

fn texts(r: &Restored) -> Vec<String> {
    let mut v: Vec<String> = r.buffer.iter().map(|b| b.text()).chain(r.copies.iter().map(|c| c.text.clone())).collect();
    v.sort();
    v
}

fn empty_paths(r: &Restored) -> Vec<PathBuf> {
    r.empty.iter().map(|(t, _)| t.path.clone()).collect()
}

/// Two Ferrum processes edited the same file (two windows); both were killed. Each journal
/// is complete and durable: one is restored in place, the other offered as a copy — none is
/// scheduled for deletion. Creation times decide nothing (a clock step back changes nothing).
#[test]
fn two_sessions_on_one_file_both_are_offered() {
    for (ca, cb) in [(1_000, 2_000), (2_000, 1_000)] {
        let (_t, dir) = setup(Path::new(PATH));
        let mut a = disk_session(DISK, PATH, ca, BaseSource::Disk);
        a.type_at0("WORK-OF-WINDOW-A ");
        let mut b = disk_session(DISK, PATH, cb, BaseSource::Disk);
        b.type_at0("window b ");
        let pa = put(&dir, "000000000000000a-0000.fjl", &a.file);
        let pb = put(&dir, "000000000000000b-0000.fjl", &b.file);
        let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
        assert_eq!(r.status, RecoveryStatus::Exact);
        assert_eq!(texts(&r), vec!["WORK-OF-WINDOW-A base\n".to_string(), "window b base\n".to_string()], "both sessions' work is offered");
        assert_eq!(r.copies.len(), 1);
        assert_eq!(r.copies[0].why, ferrum::journal::restore::CopyWhy::OtherSession);
        assert!(r.empty.is_empty(), "nothing is deleted");
        let mut chains: Vec<PathBuf> = r.old_paths().into_iter().chain(r.copies[0].files.iter().map(|t| t.path.clone())).collect();
        chains.sort();
        assert_eq!(chains, vec![pa, pb], "each journal belongs to exactly one offer");
    }
}

/// Rotation, killed between the old segment's close and the successor's first byte (or a
/// power loss where the close reached the disk and the successor did not): the durable work
/// in the superseded segment is recovered from it; the empty successor holds nothing.
#[test]
fn superseded_segment_with_unwritten_successor_is_recovered() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Disk);
    a.type_at0("DURABLE UNSAVED WORK ");
    let (nh, _) = a.successor(LinkKind::Rotation);
    a.w.write_close_superseded(&Successor { salt: nh.salt, name: "x/000000000000000a-0001.fjl".into() }, &mut a.file).unwrap();
    let pa = put(&dir, "000000000000000a-0000.fjl", &a.file);
    let pb = put(&dir, "000000000000000a-0001.fjl", b""); // created (create-new), nothing written
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r.status, RecoveryStatus::Exact);
    assert_eq!(r.buffer.as_ref().unwrap().text(), "DURABLE UNSAVED WORK base\n");
    assert_eq!(r.old_paths(), vec![pa], "the superseded segment is the restore's (removed only once its new journal is durable)");
    assert_eq!(empty_paths(&r), vec![pb]);
    assert_eq!(r.empty[0].1.kind(), NothingKind::NotAJournal);
    // The same with a legacy close(superseded) that names no successor.
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Disk);
    a.type_at0("DURABLE UNSAVED WORK ");
    a.w.write_close(CloseReason::Superseded, &mut a.file).unwrap();
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    put(&dir, "000000000000000a-0001.fjl", b"");
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r.buffer.as_ref().map(|b| b.text()).as_deref(), Some("DURABLE UNSAVED WORK base\n"));
}

/// The successor's first 64 KiB reached the file (a large snapshot), the rest did not:
/// recovery falls back to the superseded segment (complete up to its close) and restores
/// in place — no false "the file changed on disk", nothing deleted that holds work.
#[test]
fn superseded_segment_with_torn_successor_snapshot_is_recovered() {
    for linked in [true, false] {
        let (_t, dir) = setup(Path::new(PATH));
        let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Disk);
        a.type_at0("DURABLE UNSAVED WORK ");
        a.type_at0(&"x".repeat(200_000));
        let (nh, mut f) = a.successor(if linked { LinkKind::Rotation } else { LinkKind::None });
        if !linked {
            // A successor whose header does not name its predecessor (an unlinked writer).
            let mut h = nh.clone();
            h.predecessor = 0;
            f.clear();
            let mut w = JournalWriter::create(&h, &mut f).unwrap();
            w.write_snapshot(&h.base_frontier, a.b.rope(), &mut f).unwrap();
        }
        a.w.write_close_superseded(&Successor { salt: nh.salt, name: "x/000000000000000a-0001.fjl".into() }, &mut a.file).unwrap();
        put(&dir, "000000000000000a-0000.fjl", &a.file);
        f.truncate(64 << 10);
        let pb = put(&dir, "000000000000000a-0001.fjl", &f);
        let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
        assert_eq!(r.status, RecoveryStatus::Exact, "linked {linked}");
        assert!(r.buffer.as_ref().unwrap().text().starts_with("x"), "linked {linked}");
        assert!(r.copies.is_empty() && r.kept.is_empty(), "no false 'changed on disk' / 'no copy' (linked {linked})");
        if linked {
            assert!(r.old_paths().contains(&pb), "the torn successor is part of the restored chain");
        } else {
            assert_eq!(empty_paths(&r), vec![pb], "an unlinked torn successor holds no op: nothing");
        }
    }
}

/// The file cannot be reached at startup (folder not mounted, renamed parent, a branch
/// without it) — or is gone: a journal whose base is the disk file (no snapshot) cannot be
/// applied, and is KEPT (never deleted); once the file is back it restores exactly.
#[test]
fn journal_with_disk_base_and_no_file_is_kept_and_recovers_when_the_file_is_back() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Disk);
    a.type_at0("WORK ");
    let pa = put(&dir, "000000000000000a-0000.fjl", &a.file);
    let r = recover_dir(&dir, None, 1 << 30, Buffer::new).unwrap();
    assert_eq!(r.status, RecoveryStatus::StaleOrForeign);
    assert!(r.buffer.is_none() && r.copies.is_empty());
    assert_eq!(r.kept.len(), 1);
    assert_eq!(r.kept[0].why, ferrum::journal::restore::KeptWhy::BaseGone { missing: true });
    assert_eq!(r.kept[0].files, vec![pa.clone()]);
    assert!(r.empty.is_empty(), "never scheduled for deletion");
    drop(r);
    assert!(pa.exists());
    let r2 = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r2.status, RecoveryStatus::Exact);
    assert_eq!(r2.buffer.unwrap().text(), "WORK base\n");
}

/// A self-contained journal (snapshot base: files up to 16 MiB) of a file that is gone is
/// offered as a copy.
#[test]
fn missing_file_with_snapshot_journal_is_offered_as_a_copy() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Snapshot);
    a.type_at0("WORK ");
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    let r = recover_dir(&dir, None, 1 << 30, Buffer::new).unwrap();
    assert_eq!(r.copy(), Some("WORK base\n"));
    assert_eq!(r.copies[0].why, ferrum::journal::restore::CopyWhy::Missing);
}

/// A restored document's new journal (adoption, chained to the old one) that crashed before
/// its first batch was durable: the old journal is used. Once its first batch is there, the
/// new one is.
#[test]
fn adoption_successor_covers_its_predecessor_only_with_a_complete_batch() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Disk);
    a.type_at0("OLD ");
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    // The new session: a fresh buffer of the file, the recovered op replayed, nothing yet
    // durable after the header.
    let mut n = disk_session(DISK, PATH, 2_000, BaseSource::Disk);
    let mut h = n.h.clone();
    h.predecessor = a.h.salt;
    h.link = LinkKind::Adoption;
    n.file.clear();
    n.w = JournalWriter::create(&h, &mut n.file).unwrap();
    n.h = h;
    let pn = put(&dir, "000000000000000b-0000.fjl", &n.file);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r.buffer.as_ref().map(|b| b.text()).as_deref(), Some("OLD base\n"), "the predecessor's work");
    assert!(r.copies.is_empty());
    drop(r);
    n.type_at0("OLD ");
    n.type_at0("NEW ");
    std::fs::write(&pn, &n.file).unwrap();
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r.buffer.as_ref().map(|b| b.text()).as_deref(), Some("NEW OLD base\n"), "the successor's (it holds the old work)");
    assert!(r.copies.is_empty(), "one chain, not two sessions");
    assert_eq!(r.old_paths().len(), 2);
}

/// A journal moved with its document (Save As / rename: PATH record) is never restored
/// under the old name: it is offered as a copy titled after the new name.
#[test]
fn rebound_journal_is_a_copy_for_the_new_name() {
    let (_t, dir) = setup(Path::new(PATH));
    let mut a = disk_session(DISK, PATH, 1_000, BaseSource::Snapshot);
    a.type_at0("ONE ");
    a.w.write_path(&PathRecord { path: "/work/chains/new.txt".into(), raw: None }, &mut a.file).unwrap();
    a.type_at0("TWO ");
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert!(r.buffer.is_none(), "not restored in place under the old name");
    assert_eq!(r.copy(), Some("TWO ONE base\n"));
    assert_eq!(r.copies[0].why, ferrum::journal::restore::CopyWhy::Moved(PathBuf::from("/work/chains/new.txt")));
}

/// A non-UTF-8 file name: the header keeps the raw bytes, the directory key is computed from
/// them, recovery finds the journal at home (not "foreign").
#[cfg(unix)]
#[test]
fn non_utf8_paths_round_trip() {
    use std::os::unix::ffi::OsStrExt;
    let raw: &[u8] = b"/work/chains/caf\xe9.txt";
    let p = Path::new(std::ffi::OsStr::from_bytes(raw));
    let (_t, dir) = setup(p);
    let mut a = disk_session(DISK, &p.to_string_lossy(), 1_000, BaseSource::Disk);
    a.h.path_raw = Some(RawPath::of(p));
    let mut f = Vec::new();
    a.w = JournalWriter::create(&a.h, &mut f).unwrap();
    a.file = f;
    a.type_at0("WORK ");
    put(&dir, "000000000000000a-0000.fjl", &a.file);
    let r = recover_dir(&dir, Some(DISK), 1 << 30, loaded).unwrap();
    assert_eq!(r.buffer.map(|b| b.text()).as_deref(), Some("WORK base\n"));
    assert_eq!(ferrum::journal::restore::header_path(r.header.as_ref().unwrap()).as_os_str().as_bytes(), raw);
}

/// `rebuild` (what the user gets) must equal `Recovery::text` (what was verified) for
/// random sessions with deletes, undo and redo.
#[test]
fn rebuild_matches_verified_text_random_sessions() {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    let words = ["a", "é", "日本", "\n", "xyz ", "🦀", "\t"];
    for round in 0..300 {
        let disk = format!("line one\nzwei ü\n{round}\n");
        let mut s = disk_session(disk.as_bytes(), PATH, 1, BaseSource::Disk);
        for _ in 0..(5 + rnd(40)) {
            let len = s.b.len_bytes();
            match rnd(6) {
                0 | 1 => {
                    let at = s.b.clip_offset(rnd(len + 1));
                    s.b.edit(&[(at..at, words[rnd(words.len())])]);
                }
                2 => {
                    let a = s.b.clip_offset(rnd(len + 1));
                    let e = s.b.clip_offset((a + rnd(6)).min(len));
                    s.b.edit(&[(a..e, "")]);
                }
                3 => {
                    let _ = s.b.undo();
                }
                4 => {
                    let _ = s.b.redo();
                }
                _ => {
                    let a = s.b.clip_offset(rnd(len + 1));
                    let e = s.b.clip_offset((a + rnd(4)).min(len));
                    s.b.edit(&[(a..e, words[rnd(words.len())])]);
                }
            }
            s.b.break_undo_group();
            if rnd(3) == 0 {
                s.flush();
            }
        }
        s.flush();
        let r = recover(&s.file[..], Some(disk.as_bytes()));
        if r.status == RecoveryStatus::NothingToRecover {
            continue;
        }
        assert_eq!(r.status, RecoveryStatus::Exact, "round {round}");
        assert_eq!(r.text.as_deref(), Some(s.b.text().as_str()));
        let b = rebuild(Buffer::from_loaded(decode_bytes(disk.as_bytes().to_vec())), &r);
        assert_eq!(b.text(), s.b.text(), "round {round}: rebuilt text differs from the verified text");
    }
}

/// MurmurHash3 x64_128 vectors (lengths 0..=70 of a fixed byte pattern) for an independent
/// check against the reference algorithm (`FERRUM_TEST_MMH3_OUT=<file>` writes them).
#[test]
fn murmur_print_vectors() {
    let data: Vec<u8> = (0..70u32).map(|i| ((i * 151 + 7) % 256) as u8).collect();
    let mut out = String::new();
    for n in 0..=70 {
        out.push_str(&format!("{n} {:032x}\n", ferrum_text::hash::hash128(&data[..n])));
    }
    if let Ok(p) = std::env::var("FERRUM_TEST_MMH3_OUT") {
        std::fs::write(p, out).unwrap();
    }
}
