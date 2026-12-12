//! Noise transport records: `len: u16 LE` + ciphertext (plaintext +
//! 16-byte tag), `16 <= len <= 16 400`. Nonces are per-direction counters starting at 0;
//! reaching 2^48 records ends the stream. A record that fails to authenticate (a flipped
//! bit, a replay, a reordering, a record of the other direction) fails the reader for good
//! and runs the closer, which shuts the socket down.
//!
//! One `snow::StatelessTransportState` is shared by the two halves (its methods take
//! `&self` and an explicit nonce; its cipher objects are `Send + Sync`), each half owning
//! its direction's counter. [`SecureWriter`] buffers plaintext and seals a record at
//! 16 KiB or at `flush()`; the link's writer thread flushes after each batch, so a small
//! message costs one small record. Sealed records are written in batches of up to 64 KiB.

use snow::StatelessTransportState;
use std::io::{self, BufReader, Read, Write};
use std::sync::Arc;

/// Most plaintext bytes in one record.
pub const MAX_RECORD_PLAINTEXT: usize = 16 * 1024;
/// The AEAD tag.
pub const TAG_LEN: usize = 16;
/// Most bytes of one record after its length field.
pub const MAX_RECORD: usize = MAX_RECORD_PLAINTEXT + TAG_LEN;
/// Records per direction before the stream must end (the nonce limit of 9.1).
pub const MAX_RECORDS: u64 = 1 << 48;

/// Runs once a record fails to authenticate, and when a writer is dropped.
pub type Closer = Arc<dyn Fn() + Send + Sync>;

const OUT_BATCH: usize = 64 * 1024;

/// The decrypting half.
pub struct SecureReader<R> {
    inner: BufReader<R>,
    transport: Arc<StatelessTransportState>,
    nonce: u64,
    cipher: Vec<u8>,
    plain: Vec<u8>,
    /// `plain[pos..end]` is not yet handed out.
    pos: usize,
    end: usize,
    failed: Option<(io::ErrorKind, &'static str)>,
    closer: Option<Closer>,
}

impl<R: Read> SecureReader<R> {
    pub fn new(inner: R, transport: Arc<StatelessTransportState>, closer: Option<Closer>) -> SecureReader<R> {
        SecureReader {
            inner: BufReader::with_capacity(64 * 1024, inner),
            transport,
            nonce: 0,
            cipher: vec![0; MAX_RECORD],
            plain: vec![0; MAX_RECORD],
            pos: 0,
            end: 0,
            failed: None,
            closer,
        }
    }

    /// A reader that continues another's stream after its first `records` records (the
    /// host's admission reads the request on a handle of its own, with the handshake's
    /// deadline; the link reads on a handle that never had a timeout).
    pub fn continuing(inner: R, transport: Arc<StatelessTransportState>, closer: Option<Closer>, records: u64) -> SecureReader<R> {
        let mut r = SecureReader::new(inner, transport, closer);
        r.nonce = records;
        r
    }

    /// Records opened so far.
    pub fn records(&self) -> u64 {
        self.nonce
    }

    fn fail(&mut self, kind: io::ErrorKind, what: &'static str) -> io::Error {
        if self.failed.is_none() {
            self.failed = Some((kind, what));
            log::warn!("collab: secure stream closed: {what}");
            if let Some(c) = &self.closer {
                c();
            }
        }
        io::Error::new(kind, what)
    }

    /// Read and open the next non-empty record into `plain[..n]`; `Ok(0)` at a clean end
    /// of stream (between records).
    fn next_record(&mut self) -> io::Result<usize> {
        loop {
            let mut len = [0u8; 2];
            match read_full(&mut self.inner, &mut len)? {
                0 => return Ok(0),
                2 => {}
                _ => return Err(self.fail(io::ErrorKind::UnexpectedEof, "truncated record")),
            }
            let len = u16::from_le_bytes(len) as usize;
            if !(TAG_LEN..=MAX_RECORD).contains(&len) {
                return Err(self.fail(io::ErrorKind::InvalidData, "record length out of bounds"));
            }
            if read_full(&mut self.inner, &mut self.cipher[..len])? != len {
                return Err(self.fail(io::ErrorKind::UnexpectedEof, "truncated record"));
            }
            if self.nonce >= MAX_RECORDS {
                return Err(self.fail(io::ErrorKind::InvalidData, "record limit reached"));
            }
            match self.transport.read_message(self.nonce, &self.cipher[..len], &mut self.plain) {
                Ok(n) => {
                    self.nonce += 1;
                    if n > 0 {
                        return Ok(n);
                    }
                }
                Err(_) => return Err(self.fail(io::ErrorKind::InvalidData, "record failed to authenticate")),
            }
        }
    }
}

/// Like `read_exact`, but returns how many bytes were read before EOF (0 = clean EOF).
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

impl<R: Read> Read for SecureReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some((kind, what)) = self.failed {
            return Err(io::Error::new(kind, what));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.end {
            let n = self.next_record()?;
            self.pos = 0;
            self.end = n;
            if n == 0 {
                return Ok(0);
            }
        }
        let n = buf.len().min(self.end - self.pos);
        buf[..n].copy_from_slice(&self.plain[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// The encrypting half. Dropping it runs the closer (the link's writer thread ends when the
/// link closes, and the socket must end with it).
pub struct SecureWriter<W: Write> {
    inner: W,
    transport: Arc<StatelessTransportState>,
    nonce: u64,
    plain: Vec<u8>,
    out: Vec<u8>,
    failed: bool,
    closer: Option<Closer>,
}

impl<W: Write> SecureWriter<W> {
    pub fn new(inner: W, transport: Arc<StatelessTransportState>, closer: Option<Closer>) -> SecureWriter<W> {
        SecureWriter {
            inner,
            transport,
            nonce: 0,
            plain: Vec::with_capacity(MAX_RECORD_PLAINTEXT),
            out: Vec::with_capacity(OUT_BATCH + 2 + MAX_RECORD),
            failed: false,
            closer,
        }
    }

    /// Records sealed so far.
    pub fn records(&self) -> u64 {
        self.nonce
    }

    fn broken(&self) -> io::Error {
        io::Error::new(io::ErrorKind::BrokenPipe, "the secure stream is closed")
    }

    /// Seal the buffered plaintext into one record appended to `out`.
    fn seal(&mut self) -> io::Result<()> {
        if self.nonce >= MAX_RECORDS {
            self.failed = true;
            return Err(io::Error::new(io::ErrorKind::InvalidData, "record limit reached"));
        }
        let at = self.out.len();
        let len = self.plain.len() + TAG_LEN;
        self.out.resize(at + 2 + len, 0);
        self.out[at..at + 2].copy_from_slice(&(len as u16).to_le_bytes());
        match self.transport.write_message(self.nonce, &self.plain, &mut self.out[at + 2..]) {
            Ok(n) if n == len => {}
            _ => {
                self.failed = true;
                self.out.truncate(at);
                return Err(io::Error::other("record encryption failed"));
            }
        }
        self.nonce += 1;
        self.plain.clear();
        Ok(())
    }

    fn push_out(&mut self) -> io::Result<()> {
        if self.out.is_empty() {
            return Ok(());
        }
        let r = self.inner.write_all(&self.out);
        self.out.clear();
        if r.is_err() {
            self.failed = true;
        }
        r
    }
}

impl<W: Write> Write for SecureWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(self.broken());
        }
        let n = buf.len().min(MAX_RECORD_PLAINTEXT - self.plain.len());
        self.plain.extend_from_slice(&buf[..n]);
        if self.plain.len() == MAX_RECORD_PLAINTEXT {
            self.seal()?;
            if self.out.len() >= OUT_BATCH {
                self.push_out()?;
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(self.broken());
        }
        if !self.plain.is_empty() {
            self.seal()?;
        }
        self.push_out()?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for SecureWriter<W> {
    fn drop(&mut self) {
        if let Some(c) = &self.closer {
            c();
        }
    }
}
