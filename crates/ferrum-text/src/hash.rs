//! Stable 128-bit content hash for file / text identity (crash journal base identity,
//! saved records, checkpoints).
//!
//! The function is **MurmurHash3 x64_128** with seed 0 (Austin Appleby's public-domain
//! reference algorithm), written out here (about 80 lines) because it must never change:
//! journals written by one build are read by later ones, so a dependency whose output may
//! change between versions (`ahash`, `std`'s `DefaultHasher`) cannot be used. Why this one:
//! 128 bits (an accidental collision between two different files is ~2^-64 even across
//! billions of saves), several GB/s on one core (an 80 MB file hashes in tens of
//! milliseconds on a worker thread), streaming (ropes are hashed chunk by chunk without
//! joining them), and published test vectors. It is an integrity / identity check against
//! accidents (a different file, a torn write, a decoder change), **not** a security
//! boundary: anyone who can write the journal can also write a matching hash.
//!
//! The digest is `h1 || h2` as a `u128` (`h1` in the low 64 bits) and is written
//! little-endian (`h1` first), so its bytes are those of the reference implementation's
//! 16-byte output.

const C1: u64 = 0x87c3_7b91_1142_53d5;
const C2: u64 = 0x4cf5_ad43_2745_937f;

#[inline]
fn fmix(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

/// Streaming MurmurHash3 x64_128 (seed 0). Feed bytes with [`Hasher128::update`] in any
/// split; [`Hasher128::finish`] gives the same value as [`hash128`] of the concatenation.
#[derive(Clone, Debug)]
pub struct Hasher128 {
    h1: u64,
    h2: u64,
    tail: [u8; 16],
    tail_len: usize,
    total: u64,
}

impl Default for Hasher128 {
    fn default() -> Self {
        Hasher128::new()
    }
}

impl Hasher128 {
    pub fn new() -> Hasher128 {
        Hasher128 { h1: 0, h2: 0, tail: [0; 16], tail_len: 0, total: 0 }
    }

    #[inline]
    fn block(&mut self, b: &[u8]) {
        let mut k1 = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        let mut k2 = u64::from_le_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]);
        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        self.h1 ^= k1;
        self.h1 = self.h1.rotate_left(27).wrapping_add(self.h2).wrapping_mul(5).wrapping_add(0x52dc_e729);
        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        self.h2 ^= k2;
        self.h2 = self.h2.rotate_left(31).wrapping_add(self.h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.tail_len > 0 {
            let take = (16 - self.tail_len).min(data.len());
            self.tail[self.tail_len..self.tail_len + take].copy_from_slice(&data[..take]);
            self.tail_len += take;
            data = &data[take..];
            if self.tail_len < 16 {
                return;
            }
            let t = self.tail;
            self.block(&t);
            self.tail_len = 0;
        }
        let mut chunks = data.chunks_exact(16);
        for b in &mut chunks {
            self.block(b);
        }
        let rest = chunks.remainder();
        self.tail[..rest.len()].copy_from_slice(rest);
        self.tail_len = rest.len();
    }

    /// Bytes fed so far.
    pub fn len(&self) -> u64 {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    pub fn finish(&self) -> u128 {
        let (mut h1, mut h2) = (self.h1, self.h2);
        let t = &self.tail[..self.tail_len];
        let mut k1: u64 = 0;
        let mut k2: u64 = 0;
        for (i, &b) in t.iter().enumerate().skip(8) {
            k2 |= (b as u64) << (8 * (i - 8));
        }
        if t.len() > 8 {
            k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
            h2 ^= k2;
        }
        for (i, &b) in t.iter().enumerate().take(8) {
            k1 |= (b as u64) << (8 * i);
        }
        if !t.is_empty() {
            k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
            h1 ^= k1;
        }
        h1 ^= self.total;
        h2 ^= self.total;
        h1 = h1.wrapping_add(h2);
        h2 = h2.wrapping_add(h1);
        h1 = fmix(h1);
        h2 = fmix(h2);
        h1 = h1.wrapping_add(h2);
        h2 = h2.wrapping_add(h1);
        (h1 as u128) | ((h2 as u128) << 64)
    }
}

impl std::io::Write for Hasher128 {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// MurmurHash3 x64_128 (seed 0) of `data`.
pub fn hash128(data: &[u8]) -> u128 {
    let mut h = Hasher128::new();
    h.update(data);
    h.finish()
}

/// [`hash128`] of a rope's UTF-8 text (chunk by chunk, no copy).
pub fn hash_rope(rope: &ropey::Rope) -> u128 {
    let mut h = Hasher128::new();
    for c in rope.chunks() {
        h.update(c.as_bytes());
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(h1, h2)` as the reference implementation's two 64-bit output words.
    fn words(h: u128) -> (u64, u64) {
        (h as u64, (h >> 64) as u64)
    }

    /// Published vectors of the reference implementation (seed 0).
    #[test]
    fn reference_vectors() {
        assert_eq!(hash128(b""), 0);
        assert_eq!(words(hash128(b"hello")), (0xcbd8_a7b3_41bd_9b02, 0x5b1e_906a_48ae_1d19));
        // Usually quoted as the 16 output bytes: 6c1b07bc7bbc4be347939ac4a93c437a.
        let bytes: String = hash128(b"The quick brown fox jumps over the lazy dog").to_le_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(bytes, "6c1b07bc7bbc4be347939ac4a93c437a");
    }

    #[test]
    fn streaming_equals_one_shot_for_every_split() {
        let data: Vec<u8> = (0..300u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        for n in [0, 1, 7, 15, 16, 17, 31, 32, 33, 100, 300] {
            let whole = hash128(&data[..n]);
            for split in 0..=n {
                let mut h = Hasher128::new();
                h.update(&data[..split]);
                h.update(&data[split..n]);
                assert_eq!(h.finish(), whole, "n {n} split {split}");
                assert_eq!(h.len(), n as u64);
            }
            // byte by byte
            let mut h = Hasher128::new();
            for b in &data[..n] {
                h.update(std::slice::from_ref(b));
            }
            assert_eq!(h.finish(), whole);
        }
        let rope = ropey::Rope::from_str(&"abc\ndef ".repeat(5000));
        assert_eq!(hash_rope(&rope), hash128(rope.to_string().as_bytes()));
    }
}
