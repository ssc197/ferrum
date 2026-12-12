//! Hand-written, non-reflective serialization.
//!
//! * Integers are fixed width, little-endian. There is no `usize` on the wire.
//! * `bool` is one byte, `0` or `1` (anything else is an error).
//! * `String`: `u32` byte length + UTF-8 (validated). [`Bytes`]: `u32` length + raw bytes.
//! * `Vec<T>`: `u32` count + items. `Option<T>`: `u8` tag (`0` none, `1` some) + item.
//! * Records ([`record!`](crate::record)): `u32` body length + fields in order. A reader
//!   stops at the end of the body: fields a newer peer appended are skipped, and fields
//!   this version appended (the `ext` section) take their default when an older peer did
//!   not send them. That is what lets two versions talk.
//!
//! Decoding is hostile-input safe: every length is checked against the bytes actually
//! present before anything is allocated, nesting depth is capped, and no path panics.

use std::fmt;

/// Maximum record nesting (records inside vectors inside records...).
pub const MAX_DEPTH: u32 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Ran out of bytes.
    Eof,
    /// A value that cannot be valid (bad bool, bad UTF-8, unknown enum tag...).
    Invalid(&'static str),
    /// A declared length / count exceeds what is present or allowed.
    TooLong,
    /// Records nested deeper than [`MAX_DEPTH`].
    TooDeep,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::Eof => write!(f, "truncated message"),
            DecodeError::Invalid(w) => write!(f, "invalid {w}"),
            DecodeError::TooLong => write!(f, "length out of bounds"),
            DecodeError::TooDeep => write!(f, "nesting too deep"),
        }
    }
}

impl std::error::Error for DecodeError {}

pub type Result<T> = std::result::Result<T, DecodeError>;

/// Cursor over a byte slice.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: u32,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0, depth: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.remaining() {
            return Err(DecodeError::Eof);
        }
        let s = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let s = self.take(N)?;
        let mut a = [0u8; N];
        a.copy_from_slice(s);
        Ok(a)
    }

    /// A reader over the next `len`-prefixed record body (one level deeper).
    pub fn sub(&mut self) -> Result<Reader<'a>> {
        if self.depth >= MAX_DEPTH {
            return Err(DecodeError::TooDeep);
        }
        let len = u32::get(self)? as usize;
        if len > self.remaining() {
            return Err(DecodeError::TooLong);
        }
        let body = self.take(len)?;
        Ok(Reader { buf: body, pos: 0, depth: self.depth + 1 })
    }

    /// Validate a count of items, each at least `min_size` bytes, against what is left.
    pub fn count(&mut self, min_size: usize) -> Result<usize> {
        let n = u32::get(self)? as usize;
        if n.saturating_mul(min_size.max(1)) > self.remaining() {
            return Err(DecodeError::TooLong);
        }
        Ok(n)
    }
}

/// A value with a wire form.
pub trait Wire: Sized {
    fn put(&self, w: &mut Vec<u8>);
    fn get(r: &mut Reader<'_>) -> Result<Self>;
    /// Smallest encoded size (used to bound vector counts before allocating).
    const MIN_SIZE: usize = 1;
}

macro_rules! int_wire {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, w: &mut Vec<u8>) {
                w.extend_from_slice(&self.to_le_bytes());
            }
            fn get(r: &mut Reader<'_>) -> Result<Self> {
                Ok(<$t>::from_le_bytes(r.array()?))
            }
            const MIN_SIZE: usize = std::mem::size_of::<$t>();
        }
    )*};
}
int_wire!(u8, u16, u32, u64, i8, i16, i32, i64);

impl Wire for bool {
    fn put(&self, w: &mut Vec<u8>) {
        w.push(*self as u8);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        match u8::get(r)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid("bool")),
        }
    }
}

/// Length of a byte string as `u32`. Callers never build values over 4 GiB (frames and
/// messages are far smaller); saturate rather than wrap if one ever slipped through, so the
/// peer sees a short (invalid) message instead of a misaligned one.
fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl Wire for String {
    fn put(&self, w: &mut Vec<u8>) {
        len32(self.len()).put(w);
        w.extend_from_slice(self.as_bytes());
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        let n = u32::get(r)? as usize;
        let b = r.take(n)?;
        std::str::from_utf8(b).map(str::to_string).map_err(|_| DecodeError::Invalid("utf-8"))
    }
    const MIN_SIZE: usize = 4;
}

/// Raw bytes (not a `Vec<u8>` of individually encoded `u8`s: same layout, but explicit).
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.len() <= 64 {
            write!(f, "Bytes({:?})", String::from_utf8_lossy(&self.0))
        } else {
            write!(f, "Bytes({} bytes)", self.0.len())
        }
    }
}

impl Wire for Bytes {
    fn put(&self, w: &mut Vec<u8>) {
        len32(self.0.len()).put(w);
        w.extend_from_slice(&self.0);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        let n = u32::get(r)? as usize;
        Ok(Bytes(r.take(n)?.to_vec()))
    }
    const MIN_SIZE: usize = 4;
}

/// Raw bytes that are never shown: the relayed bytes of the Vault relay (protocol 17). Encoded
/// as [`Bytes`]; `Debug` prints the length only, so no `{:?}` of a message can put them in a
/// log line or an error.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Opaque(pub Vec<u8>);

impl fmt::Debug for Opaque {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Opaque({} bytes)", self.0.len())
    }
}

impl Wire for Opaque {
    fn put(&self, w: &mut Vec<u8>) {
        len32(self.0.len()).put(w);
        w.extend_from_slice(&self.0);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        let n = u32::get(r)? as usize;
        Ok(Opaque(r.take(n)?.to_vec()))
    }
    const MIN_SIZE: usize = 4;
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, w: &mut Vec<u8>) {
        len32(self.len()).put(w);
        for x in self {
            x.put(w);
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        let n = r.count(T::MIN_SIZE)?;
        // `count` bounded n by the bytes present; still grow gradually.
        let mut v = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Ok(v)
    }
    const MIN_SIZE: usize = 4;
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, w: &mut Vec<u8>) {
        match self {
            None => w.push(0),
            Some(x) => {
                w.push(1);
                x.put(w);
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        match u8::get(r)? {
            0 => Ok(None),
            1 => Ok(Some(T::get(r)?)),
            _ => Err(DecodeError::Invalid("option tag")),
        }
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, w: &mut Vec<u8>) {
        self.0.put(w);
        self.1.put(w);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        Ok((A::get(r)?, B::get(r)?))
    }
    const MIN_SIZE: usize = A::MIN_SIZE + B::MIN_SIZE;
}

impl<A: Wire, B: Wire, C: Wire> Wire for (A, B, C) {
    fn put(&self, w: &mut Vec<u8>) {
        self.0.put(w);
        self.1.put(w);
        self.2.put(w);
    }
    fn get(r: &mut Reader<'_>) -> Result<Self> {
        Ok((A::get(r)?, B::get(r)?, C::get(r)?))
    }
    const MIN_SIZE: usize = A::MIN_SIZE + B::MIN_SIZE + C::MIN_SIZE;
}

/// Reserve a `u32` length slot; returns its position for [`end_len`].
pub fn begin_len(w: &mut Vec<u8>) -> usize {
    let at = w.len();
    w.extend_from_slice(&[0; 4]);
    at
}

/// Fill the slot reserved by [`begin_len`] with the number of bytes written since.
pub fn end_len(w: &mut [u8], at: usize) {
    let n = len32(w.len() - at - 4);
    w[at..at + 4].copy_from_slice(&n.to_le_bytes());
}

/// An extensible record: a struct whose wire form is `u32 len + fields`. Fields in the
/// optional `ext { name: Ty = default, ... }` section were added by later protocol versions:
/// they decode to the default when the peer's record ends before them. A peer's extra
/// trailing bytes (fields from a version newer than ours) are skipped.
#[macro_export]
macro_rules! record {
    (
        $(#[$m:meta])*
        $vis:vis struct $name:ident {
            $( $(#[$fm:meta])* $f:ident : $t:ty ),* $(,)?
        }
        $( ext { $( $(#[$xm:meta])* $xf:ident : $xt:ty = $xd:expr ),* $(,)? } )?
    ) => {
        $(#[$m])*
        #[derive(Debug, Clone, PartialEq)]
        $vis struct $name {
            $( $(#[$fm])* pub $f: $t, )*
            $( $( $(#[$xm])* pub $xf: $xt, )* )?
        }
        impl $crate::wire::Wire for $name {
            #[allow(unused_variables)]
            fn put(&self, w: &mut Vec<u8>) {
                let at = $crate::wire::begin_len(w);
                $( $crate::wire::Wire::put(&self.$f, w); )*
                $( $( $crate::wire::Wire::put(&self.$xf, w); )* )?
                $crate::wire::end_len(w, at);
            }
            #[allow(unused_mut, unused_variables)]
            fn get(r: &mut $crate::wire::Reader<'_>) -> $crate::wire::Result<Self> {
                let mut r = r.sub()?;
                $( let $f = <$t as $crate::wire::Wire>::get(&mut r)?; )*
                $( $( let $xf = if r.is_empty() { $xd } else { <$xt as $crate::wire::Wire>::get(&mut r)? }; )* )?
                Ok($name { $( $f, )* $( $( $xf, )* )? })
            }
            const MIN_SIZE: usize = 4;
        }
        impl $crate::arb::Arb for $name {
            #[allow(unused_variables)]
            fn arb(g: &mut $crate::arb::Gen) -> Self {
                $name { $( $f: $crate::arb::Arb::arb(g), )* $( $( $xf: $crate::arb::Arb::arb(g), )* )? }
            }
        }
    };
}

/// A C-like enum carried as one `u8`. An unknown value is a decode error: the message that
/// contains it is skipped as a whole (see `Msg::Invalid`).
#[macro_export]
macro_rules! code_enum {
    (
        $(#[$m:meta])*
        $vis:vis enum $name:ident { $( $(#[$vm:meta])* $v:ident = $n:literal ),* $(,)? }
    ) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u8)]
        $vis enum $name { $( $(#[$vm])* $v = $n, )* }
        impl $name {
            pub fn from_u8(x: u8) -> Option<Self> {
                match x { $( $n => Some($name::$v), )* _ => None }
            }
        }
        impl $crate::wire::Wire for $name {
            fn put(&self, w: &mut Vec<u8>) { w.push(*self as u8); }
            fn get(r: &mut $crate::wire::Reader<'_>) -> $crate::wire::Result<Self> {
                let x = <u8 as $crate::wire::Wire>::get(r)?;
                $name::from_u8(x).ok_or($crate::wire::DecodeError::Invalid(stringify!($name)))
            }
        }
        impl $crate::arb::Arb for $name {
            fn arb(g: &mut $crate::arb::Gen) -> Self {
                const ALL: &[$name] = &[$( $name::$v ),*];
                ALL[g.below(ALL.len())]
            }
        }
    };
}

/// Encode one value into a fresh buffer (tests, helpers).
pub fn to_vec<T: Wire>(v: &T) -> Vec<u8> {
    let mut w = Vec::new();
    v.put(&mut w);
    w
}

/// Decode one value that must use the whole buffer.
pub fn from_slice<T: Wire>(b: &[u8]) -> Result<T> {
    let mut r = Reader::new(b);
    let v = T::get(&mut r)?;
    if !r.is_empty() {
        return Err(DecodeError::Invalid("trailing bytes"));
    }
    Ok(v)
}
