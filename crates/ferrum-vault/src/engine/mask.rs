//! Masking: one Aho-Corasick automaton over every listed form of
//! every secret value of the vault.
//!
//! Forms of a value `s` (and, for the `basic` scheme, of the pair `u:p`, which the caller
//! passes as one more item):
//!
//! * plain;
//! * base64, standard and URL-safe alphabets, with and without padding, and at the three
//!   byte alignments (the characters of the encoding of `s` preceded by 0, 1 or 2 other bytes
//!   that depend on `s` alone), so `s` inside a larger encoded text is found;
//! * percent-encoded (every byte but letters, digits and `-._~`), upper and lower hex, and
//!   the form-encoded variant with `+` for a space; and the forms of encoders that leave
//!   more bytes as they are (`PERCENT_KEEPS`: `/`; `!'()*`; `!$&'()*+,;=:@`;
//!   `!'()*;,/?:@&=+$#`);
//! * JSON-escaped, when it differs from plain: `\"` and `\\`, optionally `\/`, non-ASCII as
//!   is or as `\uXXXX` (lower or upper hex), optionally the HTML-safe escapes of `<`, `>`, `&`
//!   (as Go's encoder writes them);
//! * hex, lower and upper.
//!
//! For `basic` the engine also passes the credential it sends, `base64(user:password)`
//! ([`sent_items`]): one encoding step of the header value on the wire is then found, which is
//! two steps from the keys.
//!
//! Every form is matched ignoring ASCII case (so hex and percent forms in any mix of case).
//! Matches are found leftmost-longest and replaced with `[masked:<label>]`. A part of a
//! value, a hash, or an unlisted encoding (base32, double encoding of a key other than the
//! sent Basic value, a value split across fields) is not found: the threat model states it.

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use zeroize::Zeroizing;

/// A value shorter than this is never a secret (it would mask ordinary text; the model refuses it
/// at entry).
pub const MIN_SECRET_LEN: usize = 8;

/// One secret value and the label its matches are replaced with (`[masked:<label>]`):
/// `<reference>#<field>` for a connection field, `mcp:<name>` for an MCP token.
pub struct MaskItem {
    pub label: String,
    pub value: Zeroizing<Vec<u8>>,
}

impl MaskItem {
    pub fn new(label: impl Into<String>, value: &[u8]) -> MaskItem {
        MaskItem { label: label.into(), value: Zeroizing::new(value.to_vec()) }
    }
}

impl std::fmt::Debug for MaskItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MaskItem({}, {} bytes)", self.label, self.value.len())
    }
}

fn hex(b: &[u8], upper: bool) -> Vec<u8> {
    const L: &[u8; 16] = b"0123456789abcdef";
    const U: &[u8; 16] = b"0123456789ABCDEF";
    let t = if upper { U } else { L };
    let mut o = Vec::with_capacity(b.len() * 2);
    for &x in b {
        o.push(t[(x >> 4) as usize]);
        o.push(t[(x & 15) as usize]);
    }
    o
}

/// The sets of bytes some percent-encoders leave as they are besides letters, digits and
/// `-._~`: Python's `quote` (`/`), JavaScript's `encodeURIComponent`
/// (`!'()*`), a path segment's (`!$&'()*+,;=:@`, RFC 3986 `pchar`) and `encodeURI`'s.
const PERCENT_KEEPS: [&[u8]; 4] = [b"/", b"!'()*", b"!$&'()*+,;=:@", b"!'()*;,/?:@&=+$#"];

fn percent(b: &[u8], upper: bool, plus: bool) -> Vec<u8> {
    percent_keeping(b, upper, plus, b"")
}

fn percent_keeping(b: &[u8], upper: bool, plus: bool, keep: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(b.len() * 3);
    for &x in b {
        if x.is_ascii_alphanumeric() || b"-._~".contains(&x) || keep.contains(&x) {
            o.push(x);
        } else if plus && x == b' ' {
            o.push(b'+');
        } else {
            o.push(b'%');
            o.extend_from_slice(&hex(&[x], upper));
        }
    }
    o
}

#[derive(Clone, Copy, PartialEq)]
enum NonAscii {
    Raw,
    Lower,
    Upper,
}

fn json_escape(s: &str, slash: bool, non_ascii: NonAscii, html: bool) -> Vec<u8> {
    let upper = non_ascii == NonAscii::Upper;
    let mut o = String::with_capacity(s.len() + 8);
    let u = |o: &mut String, unit: u16| {
        if upper {
            o.push_str(&format!("\\u{unit:04X}"));
        } else {
            o.push_str(&format!("\\u{unit:04x}"));
        }
    };
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '/' if slash => o.push_str("\\/"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => u(&mut o, c as u16),
            '<' | '>' | '&' if html => u(&mut o, c as u16),
            '\u{2028}' | '\u{2029}' if html => u(&mut o, c as u16),
            c if !c.is_ascii() && non_ascii != NonAscii::Raw => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    u(&mut o, *unit);
                }
            }
            c => o.push(c),
        }
    }
    o.into_bytes()
}

/// The base64 characters of `s` preceded by `k` other bytes that depend on `s` alone.
fn b64_core(engine: &impl base64::Engine, s: &[u8], k: usize) -> Vec<u8> {
    let mut v = Zeroizing::new(vec![0u8; k]);
    v.extend_from_slice(s);
    let enc = Zeroizing::new(engine.encode(&*v));
    let start = (8 * k).div_ceil(6);
    let end = 8 * (k + s.len()) / 6;
    enc.as_bytes()[start..end].to_vec()
}

/// Every form of `value` the masker looks for, without duplicates.
pub fn forms(value: &[u8]) -> Vec<Vec<u8>> {
    let mut f: Vec<Vec<u8>> = vec![value.to_vec()];
    f.push(STANDARD.encode(value).into_bytes());
    f.push(URL_SAFE.encode(value).into_bytes());
    for k in 0..3 {
        f.push(b64_core(&STANDARD_NO_PAD, value, k));
        f.push(b64_core(&URL_SAFE_NO_PAD, value, k));
    }
    // The unpadded full encodings are the k = 0 cores plus the last partial character.
    f.push(STANDARD_NO_PAD.encode(value).into_bytes());
    f.push(URL_SAFE_NO_PAD.encode(value).into_bytes());
    for upper in [true, false] {
        for plus in [false, true] {
            f.push(percent(value, upper, plus));
        }
        f.push(hex(value, upper));
    }
    // (the automaton ignores ASCII case, so one case of these covers every mix)
    for keep in PERCENT_KEEPS {
        f.push(percent_keeping(value, true, false, keep));
    }
    if let Ok(s) = std::str::from_utf8(value) {
        for slash in [false, true] {
            for na in [NonAscii::Raw, NonAscii::Lower, NonAscii::Upper] {
                for html in [false, true] {
                    f.push(json_escape(s, slash, na, html));
                }
            }
        }
    }
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(f.len());
    for x in f {
        if !x.is_empty() && !out.contains(&x) {
            out.push(x);
        }
    }
    out
}

/// The item of one credential header value as the engine sends it (`Basic <base64(pair)>`):
/// the credential after its scheme word (the text after the first space), or the whole value
/// when it has none. Masked in every form [`forms`] lists, it covers one encoding step of the
/// WHOLE value too: base64 (each alignment), hex, percent and JSON escapes of a longer text
/// hold those of every part of it, so the forms of the part are found inside the forms of the
/// whole, and the scheme word stays readable (`Basic [masked:…]`). The engine passes the Basic
/// value: the only one that is not a vault value with text before it (`Bearer <token>`,
/// `<prefix><value>` hold the token or value itself, whose own forms are found the same way).
/// A credential under [`MIN_SECRET_LEN`] bytes is dropped by [`Masker::new`] as any other.
pub fn sent_items(label: &str, value: &[u8]) -> Vec<MaskItem> {
    let cred = match value.iter().position(|b| *b == b' ') {
        Some(i) => value[i + 1..].trim_ascii_start(),
        None => value,
    };
    if cred.is_empty() {
        return Vec::new();
    }
    vec![MaskItem::new(label, cred)]
}

/// The masker. `Debug` prints counts only.
pub struct Masker {
    ac: Option<AhoCorasick>,
    /// Pattern index -> index into `labels`.
    pattern_label: Vec<u32>,
    labels: Vec<String>,
}

impl Masker {
    pub fn new(items: Vec<MaskItem>) -> Masker {
        let mut patterns: Vec<Zeroizing<Vec<u8>>> = Vec::new();
        let mut pattern_label = Vec::new();
        let mut labels = Vec::new();
        for it in &items {
            if it.value.len() < MIN_SECRET_LEN {
                continue;
            }
            let li = labels.len() as u32;
            labels.push(it.label.clone());
            for form in forms(&it.value) {
                patterns.push(Zeroizing::new(form));
                pattern_label.push(li);
            }
        }
        let ac = if patterns.is_empty() {
            None
        } else {
            // ASCII case is ignored: hex and percent forms are found whatever
            // the case of each hex digit (`%2f%2F`, `aB09`); for the other forms a match
            // differing only in case is masked too (it fails safe: no ordinary text is the
            // 8+ byte value or its encoding up to case). Still one linear pass.
            let built = AhoCorasickBuilder::new()
                .ascii_case_insensitive(true)
                .match_kind(MatchKind::LeftmostLongest)
                .build(patterns.iter().map(|p| p.as_slice()));
            match built {
                Ok(ac) => Some(ac),
                Err(e) => {
                    // Only a size limit can fail here; refuse everything rather than mask
                    // nothing.
                    log::error!("vault: the masker could not be built: {e}");
                    return Masker { ac: None, pattern_label: vec![u32::MAX], labels };
                }
            }
        };
        Masker { ac, pattern_label, labels }
    }

    pub fn empty() -> Masker {
        Masker::new(Vec::new())
    }

    /// True when the automaton could not be built for a non-empty vault: every use fails.
    pub fn is_broken(&self) -> bool {
        self.ac.is_none() && self.pattern_label.first() == Some(&u32::MAX)
    }

    /// The number of patterns (all forms of all values).
    pub fn patterns(&self) -> usize {
        self.ac.as_ref().map_or(0, |a| a.patterns_len())
    }

    /// The number of secret values (of at least [`MIN_SECRET_LEN`] bytes).
    pub fn values(&self) -> usize {
        self.labels.len()
    }

    /// `data` with every match replaced by `[masked:<label>]`, and the number of matches.
    pub fn mask(&self, data: &[u8]) -> (Vec<u8>, usize) {
        let Some(ac) = &self.ac else {
            if self.is_broken() {
                return (b"[masked]".to_vec(), 1);
            }
            return (data.to_vec(), 0);
        };
        let mut out = Vec::with_capacity(data.len());
        let mut last = 0;
        let mut n = 0;
        for m in ac.find_iter(data) {
            out.extend_from_slice(&data[last..m.start()]);
            out.extend_from_slice(b"[masked:");
            out.extend_from_slice(self.labels[self.pattern_label[m.pattern().as_usize()] as usize].as_bytes());
            out.push(b']');
            last = m.end();
            n += 1;
        }
        out.extend_from_slice(&data[last..]);
        (out, n)
    }

    /// [`Masker::mask`] for text.
    pub fn mask_text(&self, s: &str) -> (String, usize) {
        let (b, n) = self.mask(s.as_bytes());
        (String::from_utf8_lossy(&b).into_owned(), n)
    }

    /// Every string of `v`, object member names included, masked as [`Masker::mask_text`]
    /// masks it, and the number of matches. The strings are the DECODED ones: a key written
    /// with `\uXXXX` escapes is in no byte form [`Masker::mask`] looks for, and a JSON parse
    /// gives it back; once decoded it is its plain form. (`v` comes from a parse, so its depth
    /// is bounded by the parser's.)
    pub fn mask_json(&self, v: serde_json::Value) -> (serde_json::Value, usize) {
        use serde_json::Value;
        let mut n = 0;
        let mut text = |s: &str| {
            let (m, k) = self.mask_text(s);
            n += k;
            m
        };
        fn walk(v: Value, text: &mut dyn FnMut(&str) -> String) -> Value {
            match v {
                Value::String(s) => Value::String(text(&s)),
                Value::Array(a) => Value::Array(a.into_iter().map(|x| walk(x, text)).collect()),
                Value::Object(o) => Value::Object(o.into_iter().map(|(k, x)| (text(&k), walk(x, text))).collect()),
                other => other,
            }
        }
        let v = walk(v, &mut text);
        (v, n)
    }

    /// The label of the first secret any form of which occurs in `data`.
    pub fn find(&self, data: &[u8]) -> Option<&str> {
        if self.is_broken() {
            return Some("?");
        }
        let m = self.ac.as_ref()?.find(data)?;
        Some(&self.labels[self.pattern_label[m.pattern().as_usize()] as usize])
    }
}

impl std::fmt::Debug for Masker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Masker({} values, {} patterns)", self.values(), self.patterns())
    }
}
