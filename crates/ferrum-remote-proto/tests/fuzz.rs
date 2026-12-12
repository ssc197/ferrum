//! Decoder fuzzing: millions of mutated messages and frame streams must never panic and
//! never make the decoder allocate much more than its input.
//!
//! `FERRUM_FUZZ_ITERS` overrides the iteration count (default 2 000 000 messages).

use ferrum_remote_proto::arb::Gen;
use ferrum_remote_proto::frame::{FrameDecoder, Reassembler};
use ferrum_remote_proto::msg::{self, ALL_TYPES, Msg};
use ferrum_remote_proto::term;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Tracking;
thread_local! {
    // Only the fuzzing thread's allocations count (tests run in parallel threads).
    static ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
struct Armed;
impl Armed {
    fn load(&self, _: Ordering) -> bool {
        ON.try_with(|c| c.get()).unwrap_or(false)
    }
    fn store(&self, v: bool, _: Ordering) {
        ON.with(|c| c.set(v));
    }
}
static ARMED: Armed = Armed;
static LARGEST: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Tracking {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            LARGEST.fetch_max(l.size(), Ordering::Relaxed);
            let now = LIVE.fetch_add(l.size(), Ordering::Relaxed) + l.size();
            PEAK.fetch_max(now, Ordering::Relaxed);
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if ARMED.load(Ordering::Relaxed) {
            LIVE.fetch_sub(l.size().min(LIVE.load(Ordering::Relaxed)), Ordering::Relaxed);
        }
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        if ARMED.load(Ordering::Relaxed) {
            LARGEST.fetch_max(new, Ordering::Relaxed);
            let now = LIVE.fetch_add(new, Ordering::Relaxed) + new;
            PEAK.fetch_max(now, Ordering::Relaxed);
            LIVE.fetch_sub(l.size().min(LIVE.load(Ordering::Relaxed)), Ordering::Relaxed);
        }
        unsafe { System.realloc(p, l, new) }
    }
}

#[global_allocator]
static GLOBAL: Tracking = Tracking;

fn mutate(g: &mut Gen, b: &mut Vec<u8>) {
    let n = 1 + g.below(4);
    for _ in 0..n {
        if b.is_empty() {
            b.push(g.next_u64() as u8);
            continue;
        }
        let i = g.below(b.len());
        match g.below(7) {
            0 => b[i] ^= 1 << g.below(8),
            1 => b[i] = g.next_u64() as u8,
            2 => b.truncate(i),
            3 => b.insert(i, g.next_u64() as u8),
            // Plant a huge length / count.
            4 if i + 4 <= b.len() => b[i..i + 4].copy_from_slice(&[0xff, 0xff, 0xff, 0x7f]),
            5 if i + 4 <= b.len() => b[i..i + 4].copy_from_slice(&(g.next_u64() as u32 % 100_000).to_le_bytes()),
            _ => {
                let j = g.below(b.len());
                b.swap(i, j);
            }
        }
    }
}

#[test]
fn mutated_messages_never_panic_or_overallocate() {
    let iters: usize = std::env::var("FERRUM_FUZZ_ITERS").ok().and_then(|v| v.parse().ok()).unwrap_or(2_000_000);
    // Seeds: a few encodings of every message type.
    let mut seeds = Vec::new();
    for (k, &ty) in ALL_TYPES.iter().enumerate() {
        for s in 0..4u64 {
            let mut g = Gen::new(k as u64 * 31 + s);
            g.size = 3 + s as usize;
            seeds.push(msg::arb_of_type(ty, &mut g).unwrap().encode());
        }
    }
    let mut g = Gen::new(0xF0F0);
    let mut decoded_ok = 0usize;
    let mut buf = Vec::with_capacity(1 << 16);
    let mut worst = 0usize;
    for _ in 0..iters {
        buf.clear();
        buf.extend_from_slice(&seeds[g.below(seeds.len())]);
        mutate(&mut g, &mut buf);
        LARGEST.store(0, Ordering::Relaxed);
        ARMED.store(true, Ordering::Relaxed);
        let m = Msg::decode(&buf);
        ARMED.store(false, Ordering::Relaxed);
        // Bounded: never more than a constant factor of the input (vector growth on
        // records of up to a few hundred bytes each), whatever lengths the input claims.
        let big = LARGEST.load(Ordering::Relaxed);
        worst = worst.max(big);
        assert!(big <= 64 * 1024 + buf.len() * 64, "allocated {big} bytes decoding {} bytes", buf.len());
        if !matches!(m, Msg::Invalid { .. } | Msg::Unknown { .. }) {
            decoded_ok += 1;
            // Whatever decodes must re-encode and decode to itself.
            assert_eq!(Msg::decode(&m.encode()), m);
        }
    }
    eprintln!("{iters} mutated messages: {decoded_ok} still decoded; largest single allocation {worst} bytes");
}

#[test]
fn random_frame_streams_never_panic() {
    let mut g = Gen::new(77);
    for round in 0..20_000 {
        let mut d = FrameDecoder::default();
        let mut r = Reassembler::default();
        let mut stream = Vec::new();
        for _ in 0..g.below(6) {
            let m = msg::arb_of_type(ALL_TYPES[g.below(ALL_TYPES.len())], &mut g).unwrap();
            for f in ferrum_remote_proto::frame::fragment(g.below(8) as u32, &m.encode()) {
                stream.extend_from_slice(&f);
            }
        }
        if round % 2 == 0 {
            mutate(&mut g, &mut stream);
        }
        let mut off = 0;
        while off < stream.len() {
            let n = (1 + g.below(300)).min(stream.len() - off);
            d.push(&stream[off..off + n]);
            off += n;
            loop {
                match d.next_frame() {
                    Ok(Some(f)) => {
                        if let Ok(Some(msg)) = r.push(f.header.chan, f.header.flags, &f.payload) {
                            let _ = Msg::decode(&msg);
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        off = stream.len();
                        break;
                    }
                }
            }
        }
    }
}

#[test]
fn random_terminal_rows_never_panic() {
    let mut g = Gen::new(5);
    for _ in 0..200_000 {
        let mut b: Vec<u8> = (0..g.below(80)).map(|_| g.next_u64() as u8).collect();
        if g.bool() {
            b.insert(0, 0);
            b.insert(0, g.below(4) as u8);
        }
        let mut n = 0;
        let _ = term::decode_row(&b, 1 + g.below(300), |_, _| n += 1);
    }
    let _ = PEAK.load(Ordering::Relaxed);
}
