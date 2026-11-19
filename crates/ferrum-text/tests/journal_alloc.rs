//! Journal reader memory bounds, measured with a counting allocator (its own test binary:
//! one test, so nothing else allocates concurrently).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ferrum_text::oplog::*;
use ferrum_text::*;

struct Peak;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let n = NOW.fetch_add(l.size(), Ordering::Relaxed) + l.size();
        PEAK.fetch_max(n, Ordering::Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Ordering::Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static A: Peak = Peak;

fn peak_during<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = NOW.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let r = f();
    (r, PEAK.load(Ordering::Relaxed).saturating_sub(base))
}

/// A stream that produces a long journal on the fly (never held in memory).
struct Gen {
    chunks: Vec<Vec<u8>>,
    i: usize,
    at: usize,
}

impl std::io::Read for Gen {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.i < self.chunks.len() && self.at == self.chunks[self.i].len() {
            self.i += 1;
            self.at = 0;
        }
        let Some(c) = self.chunks.get(self.i) else { return Ok(0) };
        let n = (c.len() - self.at).min(buf.len());
        buf[..n].copy_from_slice(&c[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[test]
fn reader_memory_is_bounded_by_the_largest_record_not_the_file() {
    // 1. A tiny file whose second frame claims 64 MiB: the reader allocates what it read.
    let b = Buffer::from_str("x\n");
    let h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Empty);
    let mut f = Vec::new();
    JournalWriter::create(&h, &mut f).unwrap();
    let salt = h.salt;
    let seed = {
        let mut c = 0xFFFF_FFFFu32;
        for &x in &salt.to_le_bytes() {
            c ^= x as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        c
    };
    let mut head = vec![JOURNAL_MAGIC, 2, 0];
    head.extend_from_slice(&((64u32 << 20) - 1).to_le_bytes());
    head.extend_from_slice(&1u32.to_le_bytes());
    let mut c = seed;
    for &x in &head {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    head.extend_from_slice(&(!c).to_le_bytes());
    f.extend_from_slice(&head);
    f.extend_from_slice(b"only a few bytes follow");
    let (r, peak) = peak_during(|| recover(&f[..], None));
    assert!(r.lost.unwrap().is_torn_tail());
    println!("hostile 64 MiB claim: peak {} KiB", peak / 1024);
    assert!(peak < 4 << 20, "peak {peak}");

    // 2. A 200k-op, ~20 MB journal streamed: the reader's own memory stays small (the ops it
    //    keeps for replay are what recovery needs; the scan itself holds one frame).
    let mut b = Buffer::from_str("");
    let h = JournalHeader::new(b.document_id(), b.replica(), b.rope(), BaseSource::Empty);
    let mut chunks = Vec::new();
    let mut cur = Vec::new();
    let mut w = JournalWriter::create(&h, &mut cur).unwrap();
    let text = "x".repeat(90);
    for i in 0..200_000usize {
        let at = b.len_bytes();
        b.edit(&[(at..at, text.as_str())]);
        b.break_undo_group();
        for op in b.take_committed() {
            w.write_op(&op.unwrap(), &mut cur).unwrap();
        }
        if i % 100 == 99 {
            w.write_checkpoint(&b.committed_frontier(), b.rope().len_chars() as u64, None, &mut cur).unwrap();
            chunks.push(std::mem::take(&mut cur));
        }
        if i == 1000 {
            // From here on, read with the scanner only (no op retention): drop the buffer's log.
            b.clear_history();
        }
    }
    chunks.push(cur);
    let total: usize = chunks.iter().map(Vec::len).sum();
    let mut src = Gen { chunks, i: 0, at: 0 };
    let ((), peak) = peak_during(|| {
        let mut rd = JournalReader::new(&mut src, u64::MAX);
        let mut n = 0u64;
        while let Some(it) = rd.next_item() {
            if matches!(it, JournalItem::Op(_)) {
                n += 1;
            }
        }
        assert_eq!(n, 200_000);
        assert_eq!(rd.report().first_loss, None);
    });
    println!("streamed {} MB journal: reader peak {} KiB", total >> 20, peak / 1024);
    assert!(peak < 8 << 20, "peak {peak} for a {total}-byte journal");
}
