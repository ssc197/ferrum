//! The recovery key of a Windows Hello vault (`key_kind` 3): 128 random bits, shown once
//! when Windows Hello is turned on, that open the vault when Windows Hello cannot (a PIN
//! reset, a new computer, a cleared TPM).
//!
//! Shown as 28 characters of base32 (A-Z, 2-7) in seven groups of four: 26 for the 16 bytes
//! and 2 for a check (the first 10 bits of SHA-256 of the bytes), so a mistyped character is
//! caught before any key work. Read back ignoring case, spaces and dashes. It cannot be guessed,
//! so it is turned into a key with HKDF, not Argon2 (`vault_file`).
//!
//! It lives only in wiped buffers; `Debug` prints no character of it.

use std::fmt;

use zeroize::{Zeroize, Zeroizing};

const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
/// Characters of the data (16 bytes, 128 bits, in 5-bit characters).
const DATA_CHARS: usize = 26;
const CHECK_CHARS: usize = 2;
pub const CHARS: usize = DATA_CHARS + CHECK_CHARS;
pub const GROUP: usize = 4;

#[derive(Clone)]
pub struct RecoveryKey(Zeroizing<[u8; 16]>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryKeyError {
    /// Not 28 characters of the alphabet once spaces and dashes are taken out.
    Malformed,
    /// The check characters do not match: a typo.
    Typo,
}

impl fmt::Display for RecoveryKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecoveryKeyError::Malformed => write!(f, "A recovery key is {CHARS} letters and digits (2 to 7) in groups of {GROUP}."),
            RecoveryKeyError::Typo => f.write_str("That recovery key has a typo."),
        }
    }
}

impl std::error::Error for RecoveryKeyError {}

impl fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RecoveryKey(..)")
    }
}

fn check_bits(data: &[u8; 16]) -> u16 {
    let d = ring::digest::digest(&ring::digest::SHA256, data);
    let b = d.as_ref();
    (u16::from(b[0]) << 2) | (u16::from(b[1]) >> 6)
}

impl RecoveryKey {
    /// A new random key (the OS random source).
    pub fn generate() -> Result<RecoveryKey, String> {
        let mut b = Zeroizing::new([0u8; 16]);
        getrandom::fill(&mut b[..]).map_err(|e| format!("no random numbers: {e}"))?;
        Ok(RecoveryKey(b))
    }

    pub(crate) fn bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// The 28 characters, no separators.
    fn chars(&self) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::with_capacity(CHARS));
        // 128 bits, then 2 zero bits to fill the 26th character.
        let mut acc: u32 = 0;
        let mut n = 0u32;
        for &byte in self.0.iter() {
            acc = (acc << 8) | u32::from(byte);
            n += 8;
            while n >= 5 {
                n -= 5;
                out.push(ALPHABET[((acc >> n) & 31) as usize] as char);
            }
        }
        if n > 0 {
            out.push(ALPHABET[((acc << (5 - n)) & 31) as usize] as char);
        }
        acc.zeroize();
        let c = check_bits(&self.0);
        out.push(ALPHABET[usize::from(c >> 5)] as char);
        out.push(ALPHABET[usize::from(c & 31)] as char);
        debug_assert_eq!(out.len(), CHARS);
        out
    }

    /// Shown to the user: seven groups of four, joined by dashes.
    pub fn display(&self) -> Zeroizing<String> {
        let c = self.chars();
        let mut out = Zeroizing::new(String::with_capacity(CHARS + CHARS / GROUP));
        for (i, ch) in c.chars().enumerate() {
            if i > 0 && i % GROUP == 0 {
                out.push('-');
            }
            out.push(ch);
        }
        out
    }

    /// The last group of [`RecoveryKey::display`] (what the user types to confirm they saved it).
    pub fn last_group(&self) -> Zeroizing<String> {
        let c = self.chars();
        Zeroizing::new(c[CHARS - GROUP..].to_string())
    }

    /// Read a key the user typed or pasted.
    pub fn parse(text: &str) -> Result<RecoveryKey, RecoveryKeyError> {
        let mut vals: Zeroizing<Vec<u8>> = Zeroizing::new(Vec::with_capacity(CHARS));
        for ch in text.chars() {
            if ch == '-' || ch.is_whitespace() {
                continue;
            }
            let up = ch.to_ascii_uppercase() as u32;
            let Some(i) = ALPHABET.iter().position(|&a| u32::from(a) == up) else { return Err(RecoveryKeyError::Malformed) };
            vals.push(i as u8);
        }
        if vals.len() != CHARS {
            return Err(RecoveryKeyError::Malformed);
        }
        let mut data = Zeroizing::new([0u8; 16]);
        let mut acc: u32 = 0;
        let mut n = 0u32;
        let mut o = 0;
        for &v in &vals[..DATA_CHARS] {
            acc = (acc << 5) | u32::from(v);
            n += 5;
            if n >= 8 {
                n -= 8;
                if o < 16 {
                    data[o] = (acc >> n) as u8;
                    o += 1;
                }
            }
        }
        // The 2 bits that fill the 26th character must be zero.
        let fill = acc & ((1 << n) - 1);
        acc.zeroize();
        if o != 16 || fill != 0 {
            return Err(RecoveryKeyError::Malformed);
        }
        let check = (u16::from(vals[DATA_CHARS]) << 5) | u16::from(vals[DATA_CHARS + 1]);
        if check != check_bits(&data) {
            return Err(RecoveryKeyError::Typo);
        }
        Ok(RecoveryKey(data))
    }

    /// Does `typed` (case, spaces and dashes ignored) equal the last group?
    pub fn confirms(&self, typed: &str) -> bool {
        let t: String = typed.chars().filter(|c| !c.is_whitespace() && *c != '-').map(|c| c.to_ascii_uppercase()).collect();
        let last = self.last_group();
        let ok = t.len() == GROUP && t.bytes().zip(last.bytes()).fold(0u8, |d, (a, b)| d | (a ^ b)) == 0;
        let mut t = t;
        t.zeroize();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_parses_back_to_the_same_key() {
        for _ in 0..200 {
            let k = RecoveryKey::generate().unwrap();
            let shown = k.display();
            assert_eq!(shown.len(), CHARS + CHARS / GROUP - 1);
            assert_eq!(shown.split('-').count(), CHARS / GROUP);
            let back = RecoveryKey::parse(&shown).unwrap();
            assert_eq!(back.bytes(), k.bytes());
            // Lower case, spaces instead of dashes.
            let loose = shown.to_lowercase().replace('-', " ");
            assert_eq!(RecoveryKey::parse(&loose).unwrap().bytes(), k.bytes());
        }
    }

    #[test]
    fn one_changed_character_is_refused() {
        let k = RecoveryKey::generate().unwrap();
        let shown: Vec<char> = k.display().chars().collect();
        let mut refused = 0;
        for i in 0..shown.len() {
            if shown[i] == '-' {
                continue;
            }
            let mut s = shown.clone();
            s[i] = if s[i] == 'A' { 'B' } else { 'A' };
            let t: String = s.into_iter().collect();
            if RecoveryKey::parse(&t).is_err() {
                refused += 1;
            }
        }
        // 10 check bits miss about 1 in 1024; all 28 positions changed here are caught in practice,
        // but allow one miss so the test cannot flake.
        assert!(refused >= CHARS - 1, "only {refused} of {CHARS} typos caught");
    }

    #[test]
    fn malformed_text_is_refused() {
        assert_eq!(RecoveryKey::parse("").unwrap_err(), RecoveryKeyError::Malformed);
        assert_eq!(RecoveryKey::parse("ABCD-1111").unwrap_err(), RecoveryKeyError::Malformed);
        let k = RecoveryKey::generate().unwrap();
        let mut s = k.display().to_string();
        s.push('A');
        assert_eq!(RecoveryKey::parse(&s).unwrap_err(), RecoveryKeyError::Malformed);
    }

    #[test]
    fn the_last_group_confirms() {
        let k = RecoveryKey::generate().unwrap();
        let last = k.last_group().to_string();
        assert!(k.confirms(&last));
        assert!(k.confirms(&format!(" {} ", last.to_lowercase())));
        let mut wrong: Vec<char> = last.chars().collect();
        wrong[0] = if wrong[0] == 'A' { 'B' } else { 'A' };
        assert!(!k.confirms(&wrong.into_iter().collect::<String>()));
        assert!(!k.confirms(""));
        assert!(format!("{k:?}") == "RecoveryKey(..)");
    }
}
