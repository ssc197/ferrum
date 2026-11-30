//! The session's identifiers and secret. Both live in the
//! host's memory only and travel in the invite link. The secret is never logged: its
//! `Debug` is redacted and nothing in this crate formats its bytes.

use std::fmt;

/// 128-bit random session identifier. Not secret (it is sent in clear in the preamble).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub [u8; 16]);

impl SessionId {
    pub fn generate() -> SessionId {
        SessionId(random())
    }
}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SessionId(")?;
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        write!(f, ")")
    }
}

/// 256-bit secret of a session: the capability to ask to join. `Debug` prints
/// `Secret(<redacted>)`; the bytes are wiped when the value is dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret([u8; 32]);

impl Secret {
    pub fn generate() -> Secret {
        Secret(random())
    }

    pub fn from_bytes(b: [u8; 32]) -> Secret {
        Secret(b)
    }

    /// The raw bytes, for the invite link and the psk derivation only.
    pub fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// Overwrite with zeros in a way the optimiser keeps.
pub(crate) fn wipe(b: &mut [u8]) {
    for x in b.iter_mut() {
        // SAFETY: `x` is a valid, aligned `&mut u8`.
        unsafe { std::ptr::write_volatile(x, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// `N` bytes from the operating system's random generator. Panics only if the OS has no
/// random source at all, which leaves nothing safe to do.
pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("the operating system's random generator failed");
    b
}

/// Equality that takes the same time wherever the first difference is (tokens, secrets).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    std::hint::black_box(d) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_the_secret() {
        let s = Secret::from_bytes([0xab; 32]);
        assert_eq!(format!("{s:?}"), "Secret(<redacted>)");
        assert_eq!(format!("{:?}", SessionId([1; 16])), "SessionId(01010101010101010101010101010101)");
    }

    #[test]
    fn random_values_differ() {
        assert_ne!(Secret::generate(), Secret::generate());
        assert_ne!(SessionId::generate(), SessionId::generate());
    }

    #[test]
    fn constant_time_equality() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
