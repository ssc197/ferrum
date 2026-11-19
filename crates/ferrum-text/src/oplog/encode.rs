//! Compact, versioned, self-delimiting binary encoding of one [`Op`] (a standalone
//! record for interchange and tests). Crash journals use the framed format v3 of
//! [`journal`](super::journal), which has its own op payload (replica implicit in the
//! header, a replica table, extensible records) and salted, sequenced frames.
//!
//! ```text
//! record  = version:u8  payload_len:varint  payload  crc32:u32le
//! payload = replica seq len                         (varints)
//!           n_parents { replica seq }               (varints, n <= MAX_PARENTS)
//!           author_tag:u8 [agent:varint | tool:u8 | replica:varint]
//!           group_replica group_counter time_ms     (varints)
//!           kind:u8 (0 insert, 1 delete, 2 backward delete)  pos:varint
//!           origin:u8 (0 edit, 1 undo, 2 redo, 3 revert, 4 rollback) [replica seq]
//!           text_len:varint  text:utf8
//! ```
//! Varints are unsigned LEB128 (at most 10 bytes, no overlong forms). The CRC-32
//! (IEEE) covers everything before it. Decoding treats its input as hostile: it never
//! panics, never allocates more than the input it has actually seen, and returns only
//! ops that pass [`Op::validate`].

use super::{AgentId, Author, Frontier, GroupId, Op, OpId, OpKind, OpKindRef, OpOrigin, OpRange, OpRef, ReplicaId, ToolKind};

/// Version byte of the record format.
pub const FORMAT_VERSION: u8 = 1;
/// Most parents an op may name.
pub const MAX_PARENTS: usize = 64;
/// Largest text a record may carry.
pub const MAX_TEXT_BYTES: usize = 1 << 31;

/// Why [`decode`] rejected its input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// More bytes are needed (the record continues past the input).
    Truncated,
    UnsupportedVersion(u8),
    BadVarint,
    TooLarge,
    BadChecksum,
    BadTag(&'static str, u8),
    BadUtf8,
    /// The payload length does not match its contents.
    LengthMismatch,
    /// The op is structurally invalid ([`Op::validate`]).
    Invalid(&'static str),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for DecodeError {}

pub(crate) fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

pub(crate) struct Reader<'a> {
    pub buf: &'a [u8],
    pub at: usize,
}

impl<'a> Reader<'a> {
    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        let b = *self.buf.get(self.at).ok_or(DecodeError::Truncated)?;
        self.at += 1;
        Ok(b)
    }

    pub fn varint(&mut self) -> Result<u64, DecodeError> {
        let mut v: u64 = 0;
        for i in 0..10 {
            let b = self.u8()?;
            let part = (b & 0x7f) as u64;
            if i == 9 && part > 1 {
                return Err(DecodeError::BadVarint);
            }
            v |= part << (7 * i);
            if b & 0x80 == 0 {
                if i > 0 && b == 0 {
                    return Err(DecodeError::BadVarint); // overlong
                }
                return Ok(v);
            }
        }
        Err(DecodeError::BadVarint)
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.at.checked_add(n).ok_or(DecodeError::TooLarge)?;
        let s = self.buf.get(self.at..end).ok_or(DecodeError::Truncated)?;
        self.at = end;
        Ok(s)
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.at
    }
}

/// Append the encoding of `op` to `out`.
pub fn encode(op: &Op, out: &mut Vec<u8>) {
    encode_ref(&op.as_ref(), out);
}

/// [`encode`] of a borrowed op (no text copy).
pub fn encode_ref(op: &OpRef<'_>, out: &mut Vec<u8>) {
    let mut p = Vec::with_capacity(48 + op.text().len());
    encode_payload(op, &mut p, &mut |r| r.0, 0);
    let start = out.len();
    out.push(FORMAT_VERSION);
    put_varint(out, p.len() as u64);
    out.extend_from_slice(&p);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_le_bytes());
}

/// The op payload. `rep` maps a replica id to what is written (v1: the id itself; the
/// journal: an index into its replica table); times are written relative to `time_base`.
pub(crate) fn encode_payload(op: &OpRef<'_>, p: &mut Vec<u8>, rep: &mut dyn FnMut(ReplicaId) -> u64, time_base: u64) {
    put_varint(p, rep(op.id.replica));
    put_varint(p, op.id.seq);
    put_varint(p, op.len);
    put_varint(p, op.parents.len() as u64);
    for id in op.parents.as_slice() {
        put_varint(p, rep(id.replica));
        put_varint(p, id.seq);
    }
    match op.author {
        Author::Human => p.push(0),
        Author::Agent(a) => {
            p.push(1);
            put_varint(p, a.0);
        }
        Author::Tool(t) => {
            p.push(2);
            p.push(t as u8);
        }
        Author::Remote(r) => {
            p.push(3);
            put_varint(p, rep(r));
        }
    }
    put_varint(p, rep(op.group.replica));
    put_varint(p, op.group.counter);
    put_varint(p, op.time_ms.wrapping_sub(time_base));
    let (tag, pos, text) = match &op.kind {
        OpKindRef::Insert { pos, text } => (0u8, *pos, text),
        OpKindRef::Delete { pos, text, backward: false } => (1, *pos, text),
        OpKindRef::Delete { pos, text, backward: true } => (2, *pos, text),
    };
    p.push(tag);
    put_varint(p, pos);
    let (otag, target) = match op.origin {
        OpOrigin::Edit => (0u8, None),
        OpOrigin::Undo(r) => (1, Some(r)),
        OpOrigin::Redo(r) => (2, Some(r)),
        OpOrigin::Revert(r) => (3, Some(r)),
        OpOrigin::Rollback(r) => (4, Some(r)),
    };
    p.push(otag);
    if let Some(r) = target {
        put_varint(p, rep(r.start.replica));
        put_varint(p, r.start.seq);
    }
    put_varint(p, text.len() as u64);
    p.extend_from_slice(text.as_bytes());

}

/// Decode one record from the start of `buf`. Returns the op and the bytes consumed.
///
/// Decoding is canonical: a record that decodes is exactly `encode` of the op it decodes
/// to (minimal varints, parents sorted and unique), so equal ops always have equal bytes.
pub fn decode(buf: &[u8]) -> Result<(Op, usize), DecodeError> {
    let mut r = Reader { buf, at: 0 };
    let v = r.u8()?;
    if v != FORMAT_VERSION {
        return Err(DecodeError::UnsupportedVersion(v));
    }
    let plen = r.varint()?;
    if plen > (MAX_TEXT_BYTES as u64) + 4096 {
        return Err(DecodeError::TooLarge);
    }
    let plen = plen as usize;
    if r.remaining() < plen.saturating_add(4) {
        return Err(DecodeError::Truncated);
    }
    let body_end = r.at + plen;
    let crc_at = body_end;
    let want = u32::from_le_bytes([buf[crc_at], buf[crc_at + 1], buf[crc_at + 2], buf[crc_at + 3]]);
    if crc32(&buf[..crc_at]) != want {
        return Err(DecodeError::BadChecksum);
    }
    let payload = &buf[r.at..body_end];
    let op = decode_payload(payload, &|x| Some(ReplicaId(x)), 0)?;
    op.validate().map_err(DecodeError::Invalid)?;
    Ok((op, crc_at + 4))
}

/// Inverse of [`encode_payload`]: `rep` maps a written replica value back (None: unknown).
pub(crate) fn decode_payload(payload: &[u8], rep: &dyn Fn(u64) -> Option<ReplicaId>, time_base: u64) -> Result<Op, DecodeError> {
    let mut r = Reader { buf: payload, at: 0 };
    let replica_of = |r: &mut Reader<'_>| -> Result<ReplicaId, DecodeError> { rep(r.varint()?).ok_or(DecodeError::Invalid("unknown replica")) };
    let replica = replica_of(&mut r)?;
    let seq = r.varint()?;
    let len = r.varint()?;
    let np = r.varint()?;
    if np > MAX_PARENTS as u64 {
        return Err(DecodeError::TooLarge);
    }
    // Each parent takes at least 2 bytes: never reserve more than the input can hold.
    if (np as usize) * 2 > r.remaining() {
        return Err(DecodeError::LengthMismatch);
    }
    let mut parents: Vec<OpId> = Vec::with_capacity(np as usize);
    for _ in 0..np {
        let rep = replica_of(&mut r)?;
        let s = r.varint()?;
        let id = OpId { replica: rep, seq: s };
        // Canonical form: the encoder writes a frontier's ids sorted and unique, so any
        // other order (or a duplicate) is a different byte string for the same op.
        if parents.last().is_some_and(|last| *last >= id) {
            return Err(DecodeError::Invalid("parents not strictly increasing"));
        }
        parents.push(id);
    }
    let author = match r.u8()? {
        0 => Author::Human,
        1 => Author::Agent(AgentId(r.varint()?)),
        2 => {
            let t = r.u8()?;
            Author::Tool(ToolKind::from_u8(t).ok_or(DecodeError::BadTag("tool", t))?)
        }
        3 => Author::Remote(replica_of(&mut r)?),
        t => return Err(DecodeError::BadTag("author", t)),
    };
    let group = GroupId { replica: replica_of(&mut r)?, counter: r.varint()? };
    let time_ms = r.varint()?.wrapping_add(time_base);
    let kind_tag = r.u8()?;
    if kind_tag > 2 {
        return Err(DecodeError::BadTag("kind", kind_tag));
    }
    let pos = r.varint()?;
    let otag = r.u8()?;
    if otag > 4 {
        return Err(DecodeError::BadTag("origin", otag));
    }
    let target = if otag == 0 {
        None
    } else {
        Some(OpRange { start: OpId { replica: replica_of(&mut r)?, seq: r.varint()? }, len })
    };
    let tlen = r.varint()?;
    if tlen > MAX_TEXT_BYTES as u64 {
        return Err(DecodeError::TooLarge);
    }
    let raw = r.bytes(tlen as usize)?;
    if r.remaining() != 0 {
        return Err(DecodeError::LengthMismatch);
    }
    let text = std::str::from_utf8(raw).map_err(|_| DecodeError::BadUtf8)?.to_string();
    let kind = match kind_tag {
        0 => OpKind::Insert { pos, text },
        1 => OpKind::Delete { pos, text, backward: false },
        _ => OpKind::Delete { pos, text, backward: true },
    };
    let origin = match (otag, target) {
        (1, Some(t)) => OpOrigin::Undo(t),
        (2, Some(t)) => OpOrigin::Redo(t),
        (3, Some(t)) => OpOrigin::Revert(t),
        (4, Some(t)) => OpOrigin::Rollback(t),
        _ => OpOrigin::Edit,
    };
    Ok(Op { id: OpId { replica, seq }, len, parents: Frontier::from_ids(parents), author, group, kind, origin, time_ms })
}

/// CRC-32 (IEEE, reflected 0xEDB88320) tables for slicing-by-8 (several GB/s: an 80 MB
/// paste is checksummed in tens of milliseconds on the journal thread).
const fn crc_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut s = 1;
    while s < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = t[s - 1][i];
            t[s][i] = (prev >> 8) ^ t[0][(prev & 0xff) as usize];
            i += 1;
        }
        s += 1;
    }
    t
}

static CRC: [[u32; 256]; 8] = crc_tables();

/// Feed `data` into a running (not yet inverted) CRC-32 register. The checksum of `data`
/// alone is `!crc_update(0xFFFF_FFFF, data)`.
pub(crate) fn crc_update(mut c: u32, data: &[u8]) -> u32 {
    let mut chunks = data.chunks_exact(8);
    for b in &mut chunks {
        let lo = c ^ u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let hi = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        c = CRC[7][(lo & 0xff) as usize]
            ^ CRC[6][((lo >> 8) & 0xff) as usize]
            ^ CRC[5][((lo >> 16) & 0xff) as usize]
            ^ CRC[4][(lo >> 24) as usize]
            ^ CRC[3][(hi & 0xff) as usize]
            ^ CRC[2][((hi >> 8) & 0xff) as usize]
            ^ CRC[1][((hi >> 16) & 0xff) as usize]
            ^ CRC[0][(hi >> 24) as usize];
    }
    for &b in chunks.remainder() {
        c = CRC[0][((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    !crc_update(0xFFFF_FFFF, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
    }

    fn seeds(default: u64) -> u64 {
        std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    fn big(rng: &mut Rng) -> u64 {
        match rng.below(4) {
            0 => rng.below(4),
            1 => rng.below(300),
            2 => rng.next() >> rng.below(64),
            _ => u64::MAX - rng.below(3),
        }
    }

    fn random_op(rng: &mut Rng) -> Op {
        const PIECES: &[&str] = &["a", "é", "😀", "\n", "日本", "x\ny", "\t", "👨‍👩‍👧"];
        let n = 1 + rng.below(6);
        let text: String = (0..n).map(|_| PIECES[rng.below(PIECES.len() as u64) as usize]).collect();
        let len = text.chars().count() as u64;
        let seq = rng.below(1 << 40);
        let replica = ReplicaId(1 + rng.below(1 << 50));
        let parents = (0..rng.below(4)).map(|_| OpId { replica: ReplicaId(big(rng)), seq: rng.below(seq.max(1)) }).collect::<Vec<_>>();
        let parents = parents.into_iter().filter(|p| p.replica != replica || p.seq < seq).collect();
        let author = match rng.below(4) {
            0 => Author::Human,
            1 => Author::Agent(AgentId(big(rng))),
            2 => Author::Tool(ToolKind::ALL[rng.below(10) as usize]),
            _ => Author::Remote(ReplicaId(big(rng))),
        };
        let pos = rng.below(1 << 33);
        let kind = match rng.below(3) {
            0 => OpKind::Insert { pos, text },
            1 => OpKind::Delete { pos, text, backward: false },
            _ => OpKind::Delete { pos, text, backward: true },
        };
        let t = OpRange { start: OpId { replica: ReplicaId(big(rng)), seq: rng.below(1 << 40) }, len };
        let origin = match rng.below(5) {
            0 => OpOrigin::Edit,
            1 => OpOrigin::Undo(t),
            2 => OpOrigin::Redo(t),
            3 => OpOrigin::Revert(t),
            _ => OpOrigin::Rollback(t),
        };
        Op {
            id: OpId { replica, seq },
            len,
            parents: Frontier::from_ids(parents),
            author,
            group: GroupId { replica: ReplicaId(big(rng)), counter: big(rng) },
            kind,
            origin,
            time_ms: big(rng),
        }
    }

    #[test]
    fn round_trip_random_ops() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF1);
        for _ in 0..seeds(200) * 20 {
            let op = random_op(&mut rng);
            assert_eq!(op.validate(), Ok(()), "{op:?}");
            let mut buf = Vec::new();
            encode(&op, &mut buf);
            let (back, used) = decode(&buf).unwrap();
            assert_eq!(back, op);
            assert_eq!(used, buf.len());
            // Self-delimiting: a second record right after.
            let op2 = random_op(&mut rng);
            encode(&op2, &mut buf);
            let (b2, used2) = decode(&buf[used..]).unwrap();
            assert_eq!(b2, op2);
            assert_eq!(used + used2, buf.len());
            // Every strict prefix is truncated, never an op.
            for cut in [0, 1, 2, used / 2, used - 1] {
                assert!(decode(&buf[..cut]).is_err());
            }
        }
    }

    /// Decode with a recomputed checksum so mutations reach the payload parser.
    fn reseal(buf: &mut [u8]) {
        if buf.len() >= 5 {
            let n = buf.len() - 4;
            let c = crc32(&buf[..n]).to_le_bytes();
            buf[n..].copy_from_slice(&c);
        }
    }

    #[test]
    fn hostile_input_never_panics_or_yields_invalid_ops() {
        let mut rng = Rng(0xDEAD_BEEF_CAFE_F00D);
        for _ in 0..seeds(200) * 50 {
            // random bytes
            let n = rng.below(64) as usize;
            let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
            if let Ok((op, used)) = decode(&bytes) {
                assert!(used <= bytes.len());
                assert_eq!(op.validate(), Ok(()));
            }
            // mutated valid records, with and without a fixed-up checksum
            let op = random_op(&mut rng);
            let mut buf = Vec::new();
            encode(&op, &mut buf);
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(buf.len() as u64) as usize;
                match rng.below(3) {
                    0 => buf[i] = rng.next() as u8,
                    1 => buf[i] ^= 1 << rng.below(8),
                    _ => {
                        buf.insert(i, rng.next() as u8);
                    }
                }
            }
            if let Ok((op, _)) = decode(&buf) {
                assert_eq!(op.validate(), Ok(()));
            }
            reseal(&mut buf);
            if let Ok((op, used)) = decode(&buf) {
                assert!(used <= buf.len());
                assert_eq!(op.validate(), Ok(()));
                let mut again = Vec::new();
                encode(&op, &mut again);
                assert_eq!(again, buf[..used], "decoding is not canonical for {op:?}");
            }
        }
    }

    /// Unsorted or duplicate parents were accepted and normalised, so
    /// different bytes decoded to the same op.
    #[test]
    fn rejects_unsorted_and_duplicate_parents() {
        let a = OpId { replica: ReplicaId(5), seq: 1 };
        let b = OpId { replica: ReplicaId(5), seq: 2 };
        let op = Op {
            id: OpId { replica: ReplicaId(9), seq: 10 },
            len: 1,
            parents: Frontier::from_ids(vec![a, b]),
            author: Author::Human,
            group: GroupId::default(),
            kind: OpKind::Insert { pos: 0, text: "a".into() },
            origin: OpOrigin::Edit,
            time_ms: 0,
        };
        let mut good = Vec::new();
        encode(&op, &mut good);
        assert_eq!(decode(&good).unwrap().0, op);
        // Payload layout: version, plen, replica 9, seq 10, len 1, np 2, (5,1), (5,2), ...
        let parents_at = 1 + 1 + 3 + 1;
        assert_eq!(&good[parents_at..parents_at + 4], &[5, 1, 5, 2]);
        for swapped in [[5u8, 2, 5, 1], [5, 1, 5, 1]] {
            let mut bad = good.clone();
            bad[parents_at..parents_at + 4].copy_from_slice(&swapped);
            reseal(&mut bad);
            assert_eq!(decode(&bad), Err(DecodeError::Invalid("parents not strictly increasing")), "{swapped:?}");
        }
    }

    #[test]
    fn rejects_huge_lengths_without_allocating() {
        // payload claims 2^40 bytes
        let mut buf = vec![FORMAT_VERSION];
        put_varint(&mut buf, 1 << 40);
        assert_eq!(decode(&buf), Err(DecodeError::TooLarge));
        // text length beyond the payload
        let op = Op {
            id: OpId { replica: ReplicaId(1), seq: 0 },
            len: 1,
            parents: Frontier::empty(),
            author: Author::Human,
            group: GroupId::default(),
            kind: OpKind::Insert { pos: 0, text: "a".into() },
            origin: OpOrigin::Edit,
            time_ms: 0,
        };
        let mut good = Vec::new();
        encode(&op, &mut good);
        // overwrite the text length byte (second to last before "a" + crc) with a huge varint
        let mut p = Vec::new();
        for v in [1u64, 0, 1, 0] {
            put_varint(&mut p, v);
        }
        p.push(0);
        for v in [0u64, 0, 0] {
            put_varint(&mut p, v);
        }
        p.push(0);
        put_varint(&mut p, 0);
        p.push(0);
        put_varint(&mut p, 1 << 20);
        let mut rec = vec![FORMAT_VERSION];
        put_varint(&mut rec, p.len() as u64);
        rec.extend_from_slice(&p);
        let c = crc32(&rec).to_le_bytes();
        rec.extend_from_slice(&c);
        assert_eq!(decode(&rec), Err(DecodeError::Truncated));
        // invalid: len does not match the text
        let mut bad = op.clone();
        bad.len = 2;
        let mut b = Vec::new();
        encode(&bad, &mut b);
        assert!(matches!(decode(&b), Err(DecodeError::Invalid(_))));
        // wrong version
        let mut v = good.clone();
        v[0] = 9;
        assert_eq!(decode(&v), Err(DecodeError::UnsupportedVersion(9)));
        // overlong varint
        assert_eq!(decode(&[FORMAT_VERSION, 0x80, 0x00]), Err(DecodeError::BadVarint));
    }
}
