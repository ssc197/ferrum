//! The invite link:
//!
//! ```text
//! ferrum://collab/join?v=1&s=<session>&k=<secret>&p=<port>&a=<addr>[&a=<addr>...][&ssh=<dest>]&n=<name>
//! ```
//!
//! [`Invite::parse`] validates every field before anything connects, and refuses everything
//! else: the link may be surrounded by whitespace or one pair of angle brackets (how chat
//! programs paste it), unknown fields are ignored, a known field given twice is refused. A
//! link of a higher version is [`InviteError::NeedsNewer`]. The secret is never shown: the
//! `Debug` of an [`Invite`] prints `Secret(<redacted>)`, and an error names the field that
//! failed, never its value.

use crate::keys::{Secret, SessionId};
use ferrum_platform::net::{MAX_INVITE_ADDRESSES, invite_rank};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The link version this build writes and reads.
pub const LINK_VERSION: u32 = 1;
const PREFIX: &str = "ferrum://collab/join?";
/// Longest folder name (chars).
pub const MAX_NAME_CHARS: usize = 64;
/// Longest DNS name.
const MAX_DNS: usize = 253;

/// One address of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostAddr {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    /// `[A-Za-z0-9.-]`, at most 253 chars, labels of 1 to 63 chars not starting or ending
    /// with `-`, the last label not numeric.
    Dns(String),
}

impl HostAddr {
    /// How the link spells it (IPv6 in brackets).
    pub fn to_link_form(&self) -> String {
        match self {
            HostAddr::V4(a) => a.to_string(),
            HostAddr::V6(a) => format!("[{a}]"),
            HostAddr::Dns(d) => d.clone(),
        }
    }

    fn parse(s: &str) -> Result<HostAddr, InviteError> {
        let bad = InviteError::Invalid("a");
        if let Some(inner) = s.strip_prefix('[') {
            let inner = inner.strip_suffix(']').ok_or(bad.clone())?;
            let ip: Ipv6Addr = inner.parse().map_err(|_| bad.clone())?;
            invite_rank(IpAddr::V6(ip)).ok_or(bad)?;
            return Ok(HostAddr::V6(ip));
        }
        if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
            let ip: Ipv4Addr = s.parse().map_err(|_| bad.clone())?;
            invite_rank(IpAddr::V4(ip)).ok_or(bad)?;
            return Ok(HostAddr::V4(ip));
        }
        if valid_dns(s) { Ok(HostAddr::Dns(s.to_string())) } else { Err(bad) }
    }
}

fn valid_dns(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_DNS {
        return false;
    }
    let labels: Vec<&str> = s.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    };
    labels.iter().all(label_ok) && !labels.last().is_some_and(|l| l.bytes().all(|c| c.is_ascii_digit()))
}

/// A parsed invite link. `Debug` never shows the secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub session: SessionId,
    pub secret: Secret,
    pub port: u16,
    /// Most preferred first; at most 8.
    pub addrs: Vec<HostAddr>,
    /// Join through `ssh` to this destination (a `copyLinkSsh` link).
    pub ssh: Option<String>,
    /// The shared folder's name (shown in the join progress only).
    pub name: String,
}

/// Why a link was refused.
#[derive(Clone, PartialEq, Eq)]
pub enum InviteError {
    /// Not a valid link; the field that failed (never its value).
    Invalid(&'static str),
    /// A link of a higher version.
    NeedsNewer,
}

impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InviteError::Invalid(_) => f.write_str("This is not a collaboration session link."),
            InviteError::NeedsNewer => f.write_str("This link needs a newer Ferrum."),
        }
    }
}

impl fmt::Debug for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InviteError::Invalid(field) => write!(f, "Invalid(field {field:?})"),
            InviteError::NeedsNewer => f.write_str("NeedsNewer"),
        }
    }
}

impl std::error::Error for InviteError {}

impl Invite {
    /// The link (what `copyLink` puts on the clipboard).
    pub fn to_link(&self) -> String {
        let mut s = format!("{PREFIX}v={LINK_VERSION}&s={}&k={}&p={}", base32_encode(&self.session.0), base64url_encode(self.secret.expose()), self.port);
        for a in &self.addrs {
            s.push_str("&a=");
            s.push_str(&pct_encode(&a.to_link_form()));
        }
        if let Some(d) = &self.ssh {
            s.push_str("&ssh=");
            s.push_str(&pct_encode(d));
        }
        s.push_str("&n=");
        s.push_str(&pct_encode(&self.name));
        s
    }

    /// Parse and validate a pasted link.
    pub fn parse(input: &str) -> Result<Invite, InviteError> {
        let not = InviteError::Invalid;
        let t = input.trim();
        let t = match t.strip_prefix('<') {
            Some(inner) => inner.strip_suffix('>').ok_or(not("link"))?,
            None => t,
        };
        // A link is visible ASCII only (non-ASCII is percent-encoded): no space, control
        // character or quote inside it.
        if !t.bytes().all(|c| c.is_ascii_graphic() && !matches!(c, b'<' | b'>' | b'"')) {
            return Err(not("link"));
        }
        let query = t.strip_prefix(PREFIX).ok_or(not("link"))?;
        let mut v = None;
        let mut s = None;
        let mut k = None;
        let mut p = None;
        let mut ssh = None;
        let mut n = None;
        let mut addrs = Vec::new();
        for item in query.split('&') {
            let Some((key, val)) = item.split_once('=') else { continue };
            let once = |slot: &mut Option<String>, field: &'static str| -> Result<(), InviteError> {
                if slot.replace(val.to_string()).is_some() { Err(not(field)) } else { Ok(()) }
            };
            match key {
                "v" => once(&mut v, "v")?,
                "s" => once(&mut s, "s")?,
                "k" => once(&mut k, "k")?,
                "p" => once(&mut p, "p")?,
                "ssh" => once(&mut ssh, "ssh")?,
                "n" => once(&mut n, "n")?,
                "a" => {
                    if addrs.len() == MAX_INVITE_ADDRESSES {
                        return Err(not("a"));
                    }
                    addrs.push(HostAddr::parse(&pct_decode(val).ok_or(not("a"))?)?);
                }
                _ => {}
            }
        }
        let version = decimal(v.as_deref().ok_or(not("v"))?).ok_or(not("v"))?;
        if version == 0 {
            return Err(not("v"));
        }
        if version > u64::from(LINK_VERSION) {
            return Err(InviteError::NeedsNewer);
        }
        let session: [u8; 16] = base32_decode(s.as_deref().ok_or(not("s"))?).ok_or(not("s"))?;
        let secret: [u8; 32] = base64url_decode(k.as_deref().ok_or(not("k"))?).ok_or(not("k"))?;
        let port = decimal(p.as_deref().ok_or(not("p"))?).filter(|&x| (1..=65535).contains(&x)).ok_or(not("p"))? as u16;
        let ssh = match ssh {
            Some(d) => {
                let d = pct_decode(&d).ok_or(not("ssh"))?;
                if !ferrum_remote::launcher::valid_ssh_destination(&d) {
                    return Err(not("ssh"));
                }
                Some(d)
            }
            None => None,
        };
        let name = match n {
            Some(x) => pct_decode(&x).ok_or(not("n"))?,
            None => String::new(),
        };
        if name.chars().count() > MAX_NAME_CHARS || name.chars().any(char::is_control) {
            return Err(not("n"));
        }
        if addrs.is_empty() && ssh.is_none() {
            return Err(not("a"));
        }
        Ok(Invite { session: SessionId(session), secret: Secret::from_bytes(secret), port, addrs, ssh, name })
    }
}

/// A decimal number without sign or leading zero.
fn decimal(s: &str) -> Option<u64> {
    if s.is_empty() || s.len() > 19 || !s.bytes().all(|c| c.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    s.parse().ok()
}

const B32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base32_encode(b: &[u8]) -> String {
    radix_encode(b, 5, B32)
}

fn base64url_encode(b: &[u8]) -> String {
    radix_encode(b, 6, B64)
}

fn base32_decode<const N: usize>(s: &str) -> Option<[u8; N]> {
    radix_decode(s, 5, B32)
}

fn base64url_decode<const N: usize>(s: &str) -> Option<[u8; N]> {
    radix_decode(s, 6, B64)
}

/// RFC 4648 without padding: `bits` bits per char, most significant first.
fn radix_encode(b: &[u8], bits: u32, alphabet: &[u8]) -> String {
    let mut out = String::new();
    let (mut acc, mut n) = (0u32, 0u32);
    for &x in b {
        acc = (acc << 8) | u32::from(x);
        n += 8;
        while n >= bits {
            n -= bits;
            out.push(alphabet[((acc >> n) & ((1 << bits) - 1)) as usize] as char);
        }
    }
    if n > 0 {
        out.push(alphabet[((acc << (bits - n)) & ((1 << bits) - 1)) as usize] as char);
    }
    out
}

/// The inverse of [`radix_encode`] for exactly `N` bytes: the length must be the canonical
/// one and the unused low bits of the last char zero (one spelling per value).
fn radix_decode<const N: usize>(s: &str, bits: u32, alphabet: &[u8]) -> Option<[u8; N]> {
    let want = (N * 8).div_ceil(bits as usize);
    if s.len() != want {
        return None;
    }
    let mut out = [0u8; N];
    let (mut acc, mut n, mut i) = (0u32, 0u32, 0usize);
    for c in s.bytes() {
        let v = alphabet.iter().position(|&a| a == c)? as u32;
        acc = ((acc << bits) | v) & 0xffff;
        n += bits;
        if n >= 8 {
            n -= 8;
            *out.get_mut(i)? = (acc >> n) as u8;
            i += 1;
        }
    }
    (i == N && acc & ((1 << n) - 1) == 0).then_some(out)
}

/// Percent-encode everything but the unreserved characters of RFC 3986.
fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-decode to UTF-8 (`+` is a plus); `None` for a broken escape or invalid UTF-8.
fn pct_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = b.get(i + 1..i + 3)?;
            let h = std::str::from_utf8(hex).ok()?;
            if !h.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors() {
        // RFC 4648 section 10, lower case and without padding.
        assert_eq!(base32_encode(b"foobar"), "mzxw6ytboi");
        assert_eq!(base64url_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
        assert_eq!(base32_decode::<6>("mzxw6ytboi"), Some(*b"foobar"));
        assert_eq!(base64url_decode::<2>("-_8"), Some([0xfb, 0xff]));
        assert_eq!(base64url_decode::<2>("-_9"), None, "non-zero unused bits");
    }

    #[test]
    fn percent() {
        assert_eq!(pct_encode("a b/é"), "a%20b%2F%C3%A9");
        assert_eq!(pct_decode("a%20b%2F%C3%A9").as_deref(), Some("a b/é"));
        assert_eq!(pct_decode("%"), None);
        assert_eq!(pct_decode("%e9"), None);
        assert_eq!(pct_decode("a+b").as_deref(), Some("a+b"));
    }
}
