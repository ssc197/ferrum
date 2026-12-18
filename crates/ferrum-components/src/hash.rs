//! Streaming SHA-256 (ring) and hex helpers.

use ring::digest::{Context, SHA256};

/// A SHA-256 computation fed in chunks, so a download is hashed as it streams.
pub struct Sha256(Context);

impl Sha256 {
    pub fn new() -> Self {
        Sha256(Context::new(&SHA256))
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(self.0.finish().as_ref());
        out
    }
}

impl ferrum_unpack::Digest for Sha256 {
    fn new() -> Self {
        Sha256::new()
    }

    fn update(&mut self, data: &[u8]) {
        Sha256::update(self, data);
    }

    fn finish(self) -> [u8; 32] {
        Sha256::finish(self)
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

/// Lower-case hex of a digest.
pub fn to_hex(h: &[u8; 32]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in h {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

/// A digest from exactly 64 hex digits (either case); anything else is `None`.
pub fn from_hex(s: &str) -> Option<[u8; 32]> {
    let b = s.as_bytes();
    if b.len() != 64 {
        return None;
    }
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, pair) in b.chunks(2).enumerate() {
        out[i] = nib(pair[0])? << 4 | nib(pair[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_of_abc_in_two_updates() {
        let mut s = Sha256::new();
        s.update(b"a");
        s.update(b"bc");
        assert_eq!(to_hex(&s.finish()), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn sha256_of_nothing() {
        assert_eq!(
            to_hex(&Sha256::new().finish()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hex_round_trips_and_refuses_bad_input() {
        let h = "0123456789abcdefABCDEF0123456789abcdef0123456789abcdef0123456789";
        let d = from_hex(h).unwrap();
        assert_eq!(to_hex(&d), h.to_ascii_lowercase());
        assert_eq!(from_hex(&h[..63]), None);
        assert_eq!(from_hex(&format!("{h}0")), None);
        assert_eq!(from_hex(&format!("g{}", &h[1..])), None);
        assert_eq!(from_hex(""), None);
        // Multi-byte characters must not slip through a length check on chars.
        assert_eq!(from_hex(&"é".repeat(32)), None);
    }
}
