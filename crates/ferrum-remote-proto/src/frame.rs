//! Framing.
//!
//! The byte stream in each direction is: the 10-byte preamble ([`PREAMBLE`]: magic
//! `FERRUMRP` + `u16` wire version), then frames:
//!
//! ```text
//! frame  = len:u32 chan:u32 kind:u8 flags:u8 payload[len]
//! kind 0 = DATA    payload = a fragment of one message on `chan`; flags bit0 = FIN
//!                  (last fragment). A message is the concatenation of its fragments.
//! kind 1 = CREDIT  payload = bytes:u32; the sender of this frame allows the peer to send
//!                  that many more DATA payload bytes on `chan`.
//! ```
//!
//! `len <= MAX_FRAME_PAYLOAD` (64 KiB) so one channel's big message never holds the pipe for
//! long: writers interleave frames of different channels round-robin. A message is at most
//! [`MAX_MESSAGE`] bytes. Unknown frame kinds are skipped (their payload is read and
//! dropped), which leaves room for later frame types.

/// Magic + wire format version (the framing itself; message-level compatibility is the
/// `Hello` handshake's job).
pub const MAGIC: [u8; 8] = *b"FERRUMRP";
pub const WIRE_VERSION: u16 = 1;
pub const PREAMBLE: [u8; 10] = {
    let mut p = [0u8; 10];
    let mut i = 0;
    while i < 8 {
        p[i] = MAGIC[i];
        i += 1;
    }
    let v = WIRE_VERSION.to_le_bytes();
    p[8] = v[0];
    p[9] = v[1];
    p
};

pub const HEADER_LEN: usize = 10;
pub const MAX_FRAME_PAYLOAD: usize = 64 * 1024;
/// Largest message (after reassembly). Bulk data (documents, search results) is sent as a
/// sequence of messages far below this.
pub const MAX_MESSAGE: usize = 32 * 1024 * 1024;
/// Initial per-channel window (credit) in each direction; a receiver may raise its own
/// window by granting more credit.
pub const DEFAULT_WINDOW: u32 = 1024 * 1024;

pub const KIND_DATA: u8 = 0;
pub const KIND_CREDIT: u8 = 1;
pub const FLAG_FIN: u8 = 1;

/// The control channel (handshake, ping, environment queries, shutdown).
pub const CONTROL: u32 = 0;

/// Set in the id of a channel the SERVER opens (protocol 17: `OpenVaultRelay`). The client
/// numbers its own channels from 1 and never uses an id with this bit; the server refuses a
/// client channel that has it. So the two id spaces never meet.
pub const SERVER_CHAN_BIT: u32 = 0x8000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub len: u32,
    pub chan: u32,
    pub kind: u8,
    pub flags: u8,
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut h = [0u8; HEADER_LEN];
        h[0..4].copy_from_slice(&self.len.to_le_bytes());
        h[4..8].copy_from_slice(&self.chan.to_le_bytes());
        h[8] = self.kind;
        h[9] = self.flags;
        h
    }

    /// Parse and validate (length bound).
    pub fn decode(h: &[u8; HEADER_LEN]) -> Result<Header, &'static str> {
        let len = u32::from_le_bytes([h[0], h[1], h[2], h[3]]);
        let chan = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
        if len as usize > MAX_FRAME_PAYLOAD {
            return Err("frame too large");
        }
        Ok(Header { len, chan, kind: h[8], flags: h[9] })
    }
}

/// One complete frame as bytes.
pub fn frame(chan: u32, kind: u8, flags: u8, payload: &[u8]) -> Vec<u8> {
    debug_assert!(payload.len() <= MAX_FRAME_PAYLOAD);
    let mut v = Vec::with_capacity(HEADER_LEN + payload.len());
    v.extend_from_slice(&Header { len: payload.len() as u32, chan, kind, flags }.encode());
    v.extend_from_slice(payload);
    v
}

pub fn credit_frame(chan: u32, bytes: u32) -> Vec<u8> {
    frame(chan, KIND_CREDIT, 0, &bytes.to_le_bytes())
}

/// Find the preamble in the first bytes of a stream (a login banner or a `wsl.exe`
/// warning printed to stdout before the server starts must not break the connection).
/// Returns the offset just past the preamble, `Err` when a different wire version was
/// found right after the magic.
pub fn find_preamble(buf: &[u8]) -> Option<Result<usize, u16>> {
    let i = buf.windows(MAGIC.len()).position(|w| w == MAGIC)?;
    let v = buf.get(i + 8..i + 10)?;
    let ver = u16::from_le_bytes([v[0], v[1]]);
    if ver != WIRE_VERSION {
        return Some(Err(ver));
    }
    Some(Ok(i + PREAMBLE.len()))
}

/// Incremental frame parser for a pushed byte stream (tests, fuzzing, and any reader
/// that does not use [`crate::link`]).
#[derive(Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RawFrame {
    pub header: Header,
    pub payload: Vec<u8>,
}

impl FrameDecoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Next complete frame. `Err` = protocol violation (the connection must be dropped).
    pub fn next_frame(&mut self) -> Result<Option<RawFrame>, &'static str> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let mut h = [0u8; HEADER_LEN];
        h.copy_from_slice(&self.buf[..HEADER_LEN]);
        let header = Header::decode(&h)?;
        let total = HEADER_LEN + header.len as usize;
        if self.buf.len() < total {
            return Ok(None);
        }
        let payload = self.buf[HEADER_LEN..total].to_vec();
        self.buf.drain(..total);
        Ok(Some(RawFrame { header, payload }))
    }
}

/// Split an encoded message into DATA frames (FIN on the last; an empty message is one
/// empty FIN frame).
pub fn fragment(chan: u32, msg: &[u8]) -> Vec<Vec<u8>> {
    if msg.is_empty() {
        return vec![frame(chan, KIND_DATA, FLAG_FIN, &[])];
    }
    let n = msg.len().div_ceil(MAX_FRAME_PAYLOAD);
    msg.chunks(MAX_FRAME_PAYLOAD)
        .enumerate()
        .map(|(i, c)| frame(chan, KIND_DATA, if i + 1 == n { FLAG_FIN } else { 0 }, c))
        .collect()
}

/// Reassembles messages per channel with a size bound.
#[derive(Default)]
pub struct Reassembler {
    partial: std::collections::HashMap<u32, Vec<u8>>,
}

impl Reassembler {
    /// Feed one DATA frame; returns a complete message when FIN arrives.
    pub fn push(&mut self, chan: u32, flags: u8, payload: &[u8]) -> Result<Option<Vec<u8>>, &'static str> {
        let p = self.partial.entry(chan).or_default();
        if p.len() + payload.len() > MAX_MESSAGE {
            self.partial.remove(&chan);
            return Err("message too large");
        }
        p.extend_from_slice(payload);
        if flags & FLAG_FIN != 0 {
            return Ok(self.partial.remove(&chan));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preamble_scan() {
        let mut s = b"wsl: some warning\r\n".to_vec();
        s.extend_from_slice(&PREAMBLE);
        s.extend_from_slice(b"rest");
        let off = find_preamble(&s).unwrap().unwrap();
        assert_eq!(&s[off..], b"rest");
        let mut bad = MAGIC.to_vec();
        bad.extend_from_slice(&9u16.to_le_bytes());
        assert_eq!(find_preamble(&bad), Some(Err(9)));
        assert_eq!(find_preamble(b"FERRUM"), None);
    }

    #[test]
    fn fragments_roundtrip() {
        let msg: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        let frames = fragment(7, &msg);
        assert_eq!(frames.len(), 4);
        let mut d = FrameDecoder::default();
        let mut r = Reassembler::default();
        for f in &frames {
            d.push(f);
        }
        let mut out = None;
        while let Some(f) = d.next_frame().unwrap() {
            assert_eq!(f.header.chan, 7);
            if let Some(m) = r.push(7, f.header.flags, &f.payload).unwrap() {
                out = Some(m);
            }
        }
        assert_eq!(out.unwrap(), msg);
    }

    #[test]
    fn oversize_frame_rejected() {
        let mut h = Header { len: 0, chan: 1, kind: 0, flags: 0 }.encode();
        h[0..4].copy_from_slice(&((MAX_FRAME_PAYLOAD as u32) + 1).to_le_bytes());
        assert!(Header::decode(&h).is_err());
    }
}
