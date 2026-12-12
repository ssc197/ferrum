//! Randomized DAMAGE scenario: otherwise complete journals — random batches of
//! inserts and deletes, sometimes a later snapshot record — get one kind of damage: random
//! bit flips, a zeroed 4 KiB block, or a read error (EIO) at a random offset. For every case
//! the app's decision code (`restore::recover_dir`) must:
//! * never produce wrong text: what is restored in place, and every copy that claims to be a
//!   version of the document, is a state the session had at a batch boundary;
//! * never declare removable (empty / covered) a journal that still contains a CRC-valid
//!   durable batch (a batch whose bytes the damage did not touch), and never on a read error;
//! * say "damaged" (a Partial restore, a damaged copy, the salvaged records, or a journal
//!   kept as damaged) — except for a zeroed block reaching the end of the file, which is
//!   exactly what a crash leaves (a zero-filled tail) and recovers the intact prefix.
//!
//! `DAMAGE_CASES` (default 360) cases; deterministic seeds. No binary, no sleeps.

use ferrum::journal::restore::{CopyWhy, KeptWhy, Restored, recover_dir};
use ferrum_text::oplog::*;
use ferrum_text::*;
use std::path::{Path, PathBuf};

const PATH: &str = "/work/damage/a.txt";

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

/// A complete journal and what the session's text was after each batch.
struct Gen {
    disk: Vec<u8>,
    file: Vec<u8>,
    /// (start, end) byte range of each batch (its ops and its checkpoint).
    batches: Vec<(usize, usize)>,
    /// The text after each batch (index 0: the base).
    states: Vec<String>,
}

fn generate(rng: &mut Rng) -> Gen {
    let base: String = (0..rng.below(40)).map(|i| format!("line {i} of the file on disk\n")).collect();
    let disk = base.clone().into_bytes();
    let source = if rng.below(2) == 0 { BaseSource::Disk } else { BaseSource::Snapshot };
    let mut b = Buffer::from_loaded(decode_bytes(disk.clone()));
    let mut h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), source);
    h.disk = Some(DiskIdentity::of_bytes(&disk));
    h.path = PATH.into();
    let mut file = Vec::new();
    let mut w = JournalWriter::create(&h, &mut file).unwrap();
    if source == BaseSource::Snapshot {
        w.write_snapshot(&h.base_frontier, b.rope(), &mut file).unwrap();
    }
    let mut states = vec![b.text()];
    let mut batches = Vec::new();
    for k in 0..(3 + rng.below(10)) {
        let start = file.len();
        for _ in 0..(1 + rng.below(4)) {
            let n = b.rope().len_chars();
            if n > 0 && rng.below(3) == 0 {
                let at = rng.below(n as u64) as usize;
                let len = (1 + rng.below(30) as usize).min(n - at);
                let (s, e) = (b.rope().char_to_byte(at), b.rope().char_to_byte(at + len));
                b.edit(&[(s..e, "")]);
            } else {
                let at = b.rope().char_to_byte(rng.below(n as u64 + 1) as usize);
                let big = rng.below(4) == 0;
                let t = format!("B{k}:{}", "x".repeat(rng.below(if big { 3000 } else { 80 }) as usize));
                b.edit(&[(at..at, t.as_str())]);
            }
            b.break_undo_group();
        }
        for op in b.take_committed() {
            w.write_op(&op.unwrap(), &mut file).unwrap();
        }
        let t = b.text();
        w.write_checkpoint(&b.committed_frontier(), t.chars().count() as u64, Some(text_hash(&t)), &mut file).unwrap();
        // Sometimes a later snapshot (as an in-place save writes one), inside the batch.
        if rng.below(5) == 0 {
            w.write_snapshot(&b.committed_frontier(), b.rope(), &mut file).unwrap();
        }
        batches.push((start, file.len()));
        states.push(t);
    }
    Gen { disk, file, batches, states }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Damage {
    Flip { at: usize, bits: u8 },
    Zero4k { block: usize },
    ReadError { at: usize },
}

impl Damage {
    /// The byte range it touches.
    fn range(&self, len: usize) -> (usize, usize) {
        match *self {
            Damage::Flip { at, .. } => (at, at + 1),
            Damage::Zero4k { block } => (block * 4096, ((block + 1) * 4096).min(len)),
            Damage::ReadError { at } => (at, len),
        }
    }
}

fn removable(r: &Restored) -> Vec<PathBuf> {
    r.empty.iter().map(|x| x.0.path.clone()).chain(r.covered.iter().map(|x| x.0.path.clone())).collect()
}

fn says_damaged(r: &Restored) -> bool {
    r.status == RecoveryStatus::Partial
        || r.copies.iter().any(|c| c.damaged || matches!(c.why, CopyWhy::Salvaged { .. }))
        || r.kept.iter().any(|k| k.why == KeptWhy::Damaged)
}

#[derive(Default, Debug)]
struct Tally {
    cases: u64,
    by_kind: [u64; 3],
    partial: u64,
    salvaged: u64,
    kept_damaged: u64,
    torn_like: u64,
    removed_ok: u64,
    /// Cases where several copies share the original.
    shared: u64,
}

fn one(seed: u64, t: &mut Tally) -> Result<(), String> {
    let mut rng = Rng(seed | 1);
    let g = generate(&mut rng);
    let len = g.file.len();
    let damage = match rng.below(3) {
        0 => Damage::Flip { at: rng.below(len as u64) as usize, bits: 1 << rng.below(8) },
        1 => Damage::Zero4k { block: rng.below(len.div_ceil(4096) as u64) as usize },
        _ => Damage::ReadError { at: rng.below(len as u64) as usize },
    };
    let mut bytes = g.file.clone();
    match damage {
        Damage::Flip { at, bits } => bytes[at] ^= bits,
        Damage::Zero4k { block } => {
            let (s, e) = damage.range(len);
            bytes[s..e].iter_mut().for_each(|b| *b = 0);
            let _ = block;
        }
        Damage::ReadError { .. } => {}
    }
    if bytes == g.file && !matches!(damage, Damage::ReadError { .. }) {
        return Ok(()); // zeroing zeros: no damage
    }
    t.cases += 1;
    t.by_kind[match damage {
        Damage::Flip { .. } => 0,
        Damage::Zero4k { .. } => 1,
        Damage::ReadError { .. } => 2,
    }] += 1;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(ferrum::journal::dir_key_for_path(Path::new(PATH)));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("000000000000000a-0000.fjl");
    std::fs::write(&p, &bytes).unwrap();
    if let Damage::ReadError { at } = damage {
        ferrum::journal::restore::inject_read_error_at(Some(at as u64));
    }
    let disk = g.disk.clone();
    let r = recover_dir(&dir, Some(&g.disk), 1 << 30, move || Buffer::from_loaded(decode_bytes(disk)));
    ferrum::journal::restore::inject_read_error_at(None);
    let r = r.ok_or("no result")?;
    let ctx = || format!("seed {seed:#x} {damage:?} len {len} batches {:?}", g.batches);
    // 1. Never wrong text.
    if let Some(b) = &r.buffer {
        let txt = b.text();
        if !g.states.contains(&txt) {
            return Err(format!("WRONG in-place text {:?}: {}", txt.chars().take(60).collect::<String>(), ctx()));
        }
    }
    for c in &r.copies {
        let fragments = matches!(c.why, CopyWhy::Salvaged { whole: false, .. });
        if !fragments && !g.states.contains(&c.text) {
            return Err(format!("WRONG copy text ({:?}) {:?}: {}", c.why, c.text.chars().take(60).collect::<String>(), ctx()));
        }
    }
    // 2. Never removable while a CRC-valid durable batch survives (never on a read error).
    let (ds, de) = damage.range(len);
    let intact_batch = g.batches.iter().any(|&(s, e)| e <= ds || s >= de);
    if removable(&r).contains(&p) {
        if matches!(damage, Damage::ReadError { .. }) || intact_batch {
            return Err(format!("REMOVABLE with intact durable batches: {}", ctx()));
        }
        t.removed_ok += 1;
    }
    // 3. Says damaged (a zeroed block through the end of the file is a crash's torn tail).
    let torn_like = matches!(damage, Damage::Zero4k { .. }) && de == len;
    if torn_like {
        t.torn_like += 1;
    } else if !says_damaged(&r) {
        return Err(format!("NOT SHOWN AS DAMAGED (status {:?}, copies {:?}, kept {:?}): {}", r.status, r.copies.iter().map(|c| &c.why).collect::<Vec<_>>(), r.kept.iter().map(|k| &k.why).collect::<Vec<_>>(), ctx()));
    }
    // 4. The best available version is offered first: the first whole-version copy
    // is the latest state any copy shows, and whole versions come before fragments.
    let idx_of = |s: &str| g.states.iter().rposition(|x| x == s);
    let wholes: Vec<usize> = r.copies.iter().filter(|c| !matches!(c.why, CopyWhy::Salvaged { whole: false, .. })).filter_map(|c| idx_of(&c.text)).collect();
    if let (Some(first), Some(best)) = (wholes.first(), wholes.iter().max())
        && first != best
    {
        return Err(format!("BEST NOT FIRST: copies show states {wholes:?}: {}", ctx()));
    }
    if let Some(f) = r.copies.iter().position(|c| matches!(c.why, CopyWhy::Salvaged { whole: false, .. }))
        && r.copies.iter().skip(f).any(|c| matches!(c.why, CopyWhy::Salvaged { whole: true, .. }))
    {
        return Err(format!("FRAGMENTS BEFORE A WHOLE VERSION: {}", ctx()));
    }
    // 5. The original stays while ANY copy derived from it is undecided: with
    // two or more copies (all derived from this one journal) every one of them holds it, as
    // one shared original — never a single copy alone, never nobody.
    let holds = |c: &ferrum::journal::restore::CopyOffer| c.files.iter().any(|t| t.path == p) || c.origin.is_some_and(|o| r.originals[o].iter().any(|t| t.path == p));
    if r.copies.len() >= 2 {
        let o = r.copies[0].origin;
        if o.is_none() || !r.copies.iter().all(|c| c.origin == o && c.files.is_empty()) || !r.copies.iter().all(holds) {
            return Err(format!("ORIGINAL NOT HELD BY EVERY COPY ({} copies, origins {:?}): {}", r.copies.len(), r.copies.iter().map(|c| c.origin).collect::<Vec<_>>(), ctx()));
        }
        t.shared += 1;
    } else if let Some(c) = r.copies.first()
        && !holds(c)
        && !r.held_original.iter().chain(r.old_files.iter()).any(|x| x.path == p)
        && !r.kept.iter().any(|k| k.files.contains(&p))
    {
        return Err(format!("ORIGINAL HELD BY NOBODY: {}", ctx()));
    }
    t.partial += u64::from(r.status == RecoveryStatus::Partial);
    t.salvaged += u64::from(r.copies.iter().any(|c| matches!(c.why, CopyWhy::Salvaged { .. })));
    t.kept_damaged += u64::from(r.kept.iter().any(|k| k.why == KeptWhy::Damaged));
    Ok(())
}

#[test]
fn damage_matrix() {
    let n: u64 = std::env::var("DAMAGE_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(360);
    let mut t = Tally::default();
    let mut bad = Vec::new();
    for i in 0..n {
        if let Err(e) = one(0xDA_0000 ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15), &mut t) {
            bad.push(e);
        }
    }
    eprintln!("damage matrix: {t:?}");
    assert!(bad.is_empty(), "{} of {} cases failed:\n{}", bad.len(), t.cases, bad.join("\n"));
    assert!(t.cases >= n * 9 / 10);
}
