//! Merge benchmarks, asserted with room (the targets are
//! the doc's; the asserted bounds leave room for a loaded machine and the test profile,
//! like the long-line bounds): the best of several runs is compared.
//!
//! * 10 000 concurrent single-char ops from another replica integrated into a 1 MiB
//!   document that has 10 000 concurrent local single-char ops: target 100 ms.
//! * A 4 MiB paste concurrent with a local edit: target 20 ms.
//! * The fast path (an op on the current version) against a local edit of the same size:
//!   target within 10 %.
//!
//! `FERRUM_BENCH_STRICT=1` asserts the targets themselves (release builds).

use std::time::{Duration, Instant};

use ferrum_text::Buffer;
use ferrum_text::oplog::Op;

fn strict() -> bool {
    std::env::var("FERRUM_BENCH_STRICT").is_ok()
}

fn doc_1mib() -> String {
    let line = "the quick brown fox jumps over the lazy dog 0123456789 abcdefghijklmnop\n";
    line.repeat((1 << 20) / line.len() + 1)
}

/// Host and guest over `base`, each with `n` single-char ops typed at its own place, one
/// op each (sealed per turn), not exchanged yet. Returns (host, guest's ops).
fn concurrent_typing(base: &str, n: usize) -> (Buffer, Vec<Op>) {
    let mut h = Buffer::from_str(base);
    h.collab_begin().unwrap();
    let mut g = Buffer::from_str(base);
    g.collab_begin_from(None, base.chars().count() as u64, &[]).unwrap();
    let (a, b) = (1000, base.len() - 1000);
    for k in 0..n {
        h.edit(&[(a + k..a + k, "h")]);
        h.collab_index();
    }
    let mut ops = Vec::with_capacity(n);
    for k in 0..n {
        g.edit(&[(b + k..b + k, "g")]);
        ops.extend(g.collab_take_local());
    }
    assert_eq!(ops.len(), n);
    (h, ops)
}

fn best<R>(runs: usize, mut f: impl FnMut() -> (Duration, R)) -> (Duration, R) {
    let mut out = f();
    for _ in 1..runs {
        let r = f();
        if r.0 < out.0 {
            out = r;
        }
    }
    out
}

#[test]
fn ten_thousand_concurrent_ops_into_a_1mib_document() {
    let base = doc_1mib();
    let (t, (text, stats)) = best(3, || {
        let (mut h, ops) = concurrent_typing(&base, 10_000);
        let t0 = Instant::now();
        h.apply_remote(&ops).unwrap();
        let t = t0.elapsed();
        (t, (h.text(), h.collab_stats()))
    });
    assert_eq!(text.matches('g').count() - base.matches('g').count(), 10_000);
    eprintln!("10 000 concurrent ops into 1 MiB: {:.1} ms (walker records {})", t.as_secs_f64() * 1e3, stats.walker_records);
    let bound = if strict() { 100 } else { 200 };
    assert!(t < Duration::from_millis(bound), "{t:?} (bound {bound} ms)");
}

#[test]
fn a_4mib_concurrent_paste() {
    let base = doc_1mib();
    let paste = "pasted line of text 0123456789 abcdefghijklmnopqrstuvwxyz ABCDEFGHIJ\n".repeat((4 << 20) / 70);
    let (t, len) = best(3, || {
        let mut h = Buffer::from_str(&base);
        h.collab_begin().unwrap();
        let mut g = Buffer::from_str(&base);
        g.collab_begin_from(None, base.chars().count() as u64, &[]).unwrap();
        h.edit(&[(10..10, "local")]);
        h.collab_index();
        g.edit(&[(5000..5000, paste.as_str())]);
        let ops = g.collab_take_local();
        let t0 = Instant::now();
        h.apply_remote(&ops).unwrap();
        (t0.elapsed(), h.len_bytes())
    });
    assert_eq!(len, base.len() + 5 + paste.len());
    eprintln!("4 MiB concurrent paste: {:.1} ms", t.as_secs_f64() * 1e3);
    let bound = if strict() { 20 } else { 40 };
    assert!(t < Duration::from_millis(bound), "{t:?} (bound {bound} ms)");
}

#[test]
fn the_fast_path_costs_about_a_local_edit() {
    let base = doc_1mib();
    let n = 5000;
    // The ops a guest types (each on the version before it: the host's fast path).
    let mut g = Buffer::from_str(&base);
    g.collab_begin_from(None, base.chars().count() as u64, &[]).unwrap();
    let mut ops = Vec::with_capacity(n);
    for k in 0..n {
        let at = 500 + (k * 37) % 100_000;
        g.edit(&[(at..at, "x")]);
        ops.extend(g.collab_take_local());
    }
    let (remote, _) = best(5, || {
        let mut h = Buffer::from_str(&base);
        h.collab_begin().unwrap();
        let t0 = Instant::now();
        for op in &ops {
            h.apply_remote(std::slice::from_ref(op)).unwrap();
        }
        (t0.elapsed(), h.collab_stats().walker_records)
    });
    let (local, _) = best(5, || {
        let mut h = Buffer::from_str(&base);
        let t0 = Instant::now();
        for k in 0..n {
            let at = 500 + (k * 37) % 100_000;
            h.edit(&[(at..at, "x")]);
        }
        (t0.elapsed(), ())
    });
    let ratio = remote.as_secs_f64() / local.as_secs_f64();
    eprintln!(
        "fast path: {:.2} us per op, local edit: {:.2} us per op, ratio {ratio:.2}",
        remote.as_secs_f64() * 1e6 / n as f64,
        local.as_secs_f64() * 1e6 / n as f64
    );
    let bound = if strict() { 1.10 } else { 1.5 };
    assert!(ratio < bound, "fast path / local edit = {ratio:.2} (bound {bound})");
}
