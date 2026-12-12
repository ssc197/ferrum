//! Random values of every wire type, for round-trip property tests and the decoder fuzzer
//! (`tests/`). A tiny deterministic PRNG keeps this dependency-free and reproducible.

use crate::path::RemotePath;
use crate::wire::{Bytes, Opaque};

/// xorshift64* generator.
pub struct Gen {
    state: u64,
    /// Upper bound for generated collection lengths.
    pub size: usize,
}

impl Gen {
    pub fn new(seed: u64) -> Gen {
        Gen { state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, size: 6 }
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { (self.next_u64() % n as u64) as usize }
    }
    pub fn bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }
    pub fn length(&mut self) -> usize {
        self.below(self.size + 1)
    }
}

pub trait Arb: Sized {
    fn arb(g: &mut Gen) -> Self;
}

macro_rules! arb_int {
    ($($t:ty),*) => {$(
        impl Arb for $t {
            fn arb(g: &mut Gen) -> Self {
                // Bias towards edge values.
                match g.below(4) {
                    0 => 0 as $t,
                    1 => <$t>::MAX,
                    2 => <$t>::MIN,
                    _ => g.next_u64() as $t,
                }
            }
        }
    )*};
}
arb_int!(u8, u16, u32, u64, i8, i16, i32, i64);

impl Arb for bool {
    fn arb(g: &mut Gen) -> Self {
        g.bool()
    }
}

impl Arb for String {
    fn arb(g: &mut Gen) -> Self {
        const POOL: &[&str] = &["a", "Z", "/", " ", "é", "日本", "\u{0}", "\n", "😀", "%", "\\", "x.rs"];
        (0..g.length()).map(|_| POOL[g.below(POOL.len())]).collect()
    }
}

impl Arb for Bytes {
    fn arb(g: &mut Gen) -> Self {
        Bytes((0..g.length() * 3).map(|_| g.next_u64() as u8).collect())
    }
}

impl Arb for Opaque {
    fn arb(g: &mut Gen) -> Self {
        Opaque(Bytes::arb(g).0)
    }
}

impl Arb for RemotePath {
    fn arb(g: &mut Gen) -> Self {
        let mut b = vec![b'/'];
        for i in 0..g.length() {
            if i > 0 {
                b.push(b'/');
            }
            for _ in 0..1 + g.below(5) {
                let c = (g.next_u64() as u8).max(1);
                b.push(if c == b'/' { b'_' } else { c });
            }
        }
        RemotePath::from_bytes(b).unwrap_or_default()
    }
}

impl<T: Arb> Arb for Vec<T> {
    fn arb(g: &mut Gen) -> Self {
        (0..g.length()).map(|_| T::arb(g)).collect()
    }
}

impl<T: Arb> Arb for Option<T> {
    fn arb(g: &mut Gen) -> Self {
        g.bool().then(|| T::arb(g))
    }
}

impl<A: Arb, B: Arb> Arb for (A, B) {
    fn arb(g: &mut Gen) -> Self {
        (A::arb(g), B::arb(g))
    }
}

impl<A: Arb, B: Arb, C: Arb> Arb for (A, B, C) {
    fn arb(g: &mut Gen) -> Self {
        (A::arb(g), B::arb(g), C::arb(g))
    }
}

impl<A: Arb, B: Arb, C: Arb, D: Arb> Arb for (A, B, C, D) {
    fn arb(g: &mut Gen) -> Self {
        (A::arb(g), B::arb(g), C::arb(g), D::arb(g))
    }
}
