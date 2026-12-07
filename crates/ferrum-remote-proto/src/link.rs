//! A multiplexed, flow-controlled message link over any `Read` + `Write` pair (the child's
//! stdout / stdin on the client, the server's own stdin / stdout). Two threads: one reads
//! and dispatches, one writes. No timers: both block until there is work, so an idle link
//! costs zero wakeups.
//!
//! **Flow control.** Each channel has a window per direction (initially
//! [`DEFAULT_WINDOW`]). A sender may start a DATA frame on a channel while its credit is
//! positive; the frame's payload length is subtracted. The receiver counts complete
//! messages that its consumer has not taken yet (the *backlog*) and keeps
//! `backlog + credit the sender still has <= window`, granting more as data arrives and as
//! the consumer catches up ([`Link::consumed`]). Bytes of an incomplete message are not
//! backlog, so a message larger than the window (up to [`MAX_MESSAGE`]) still gets
//! through, and a consumer that stops draining stops its sender after one window. Per
//! channel the receiver holds at most `window + MAX_MESSAGE` bytes, the sender's queue is the
//! sender's own business (producers that must not grow it use [`Link::send_blocking`] or
//! check [`Link::queued`] and coalesce).
//!
//! **Fairness.** The writer takes at most one frame (<= 64 KiB) per channel per turn,
//! round-robin, with credit frames first: a small reply on one channel waits behind at
//! most one frame of each other busy channel, never behind a whole 200 MB document.

use crate::frame::*;
use crate::msg::Msg;
use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, BufWriter, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

/// Receives decoded messages (on the reader thread) and the close notification.
pub trait Handler: Send + Sync + 'static {
    /// One complete message. `size` is its encoded size: pass it to [`Link::consumed`] once
    /// the message has been dealt with.
    fn message(&self, link: &Link, chan: u32, msg: Msg, size: u32);
    /// The link ended (EOF, IO error or protocol violation). Called once.
    fn closed(&self, reason: &str);
}

#[derive(Clone, Debug)]
pub struct LinkOptions {
    /// Bytes of garbage tolerated before the peer's preamble (0 = it must come first).
    pub preamble_scan: usize,
    /// Most channels the peer may open.
    pub max_channels: usize,
}

impl Default for LinkOptions {
    fn default() -> Self {
        LinkOptions { preamble_scan: 0, max_channels: 4096 }
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

struct OutChan {
    msgs: VecDeque<Vec<u8>>,
    head_off: usize,
    queued: usize,
    credit: i64,
    in_rr: bool,
    notify: Option<Notify>,
    remove_when_empty: bool,
}

impl OutChan {
    fn new() -> Self {
        OutChan {
            msgs: VecDeque::new(),
            head_off: 0,
            queued: 0,
            credit: DEFAULT_WINDOW as i64,
            in_rr: false,
            notify: None,
            remove_when_empty: false,
        }
    }
}

#[derive(Default)]
struct Out {
    chans: HashMap<u32, OutChan>,
    rr: VecDeque<u32>,
    /// Channels ended with [`Link::end_channel`]: every later send on them fails.
    ended: std::collections::HashSet<u32>,
    ctrl: VecDeque<Vec<u8>>,
    closed: bool,
}

struct InChan {
    partial: Vec<u8>,
    /// Complete messages delivered and not yet consumed.
    backlog: usize,
    window: usize,
    /// Credit given to the peer so far (the initial window included) and payload bytes
    /// received so far: their difference is what the peer may still send.
    granted: u64,
    received: u64,
}

impl InChan {
    fn new() -> Self {
        InChan { partial: Vec::new(), backlog: 0, window: DEFAULT_WINDOW as usize, granted: DEFAULT_WINDOW as u64, received: 0 }
    }
    fn threshold(&self) -> u64 {
        (self.window as u64 / 4).clamp(1, 64 * 1024)
    }
    /// Credit to hand out now: keep `backlog + what the peer may still send <= window`.
    /// `eager`: also small amounts (the consumer just caught up).
    fn take_grant(&mut self, eager: bool) -> u64 {
        let target = self.window.saturating_sub(self.backlog) as i64;
        let outstanding = self.granted as i64 - self.received as i64;
        let g = (target - outstanding).max(0) as u64;
        if g > 0 && (g >= self.threshold() || eager) {
            self.granted += g;
            g
        } else {
            0
        }
    }
}

#[derive(Default)]
struct In {
    chans: HashMap<u32, InChan>,
    /// Channels forgotten locally: late frames for them are dropped (and their credit
    /// returned) instead of re-creating state.
    forgotten: std::collections::HashSet<u32>,
}

struct Inner {
    out: Mutex<Out>,
    out_cv: Condvar,
    space_cv: Condvar,
    inb: Mutex<In>,
    closed: AtomicBool,
    reason: Mutex<Option<String>>,
    handler: Arc<dyn Handler>,
    bytes_out: AtomicU64,
    bytes_in: AtomicU64,
    opts: LinkOptions,
}

#[derive(Clone)]
pub struct Link {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Step {
    Frame(Vec<u8>, Option<Notify>),
    Flush,
    Stop,
}

impl Link {
    /// Start the reader and writer threads. The writer sends [`PREAMBLE`] first.
    pub fn start<R, W>(reader: R, writer: W, handler: Arc<dyn Handler>, opts: LinkOptions) -> std::io::Result<Link>
    where
        R: Read + Send + 'static,
        W: Write + Send + 'static,
    {
        let link = Link {
            inner: Arc::new(Inner {
                out: Mutex::new(Out::default()),
                out_cv: Condvar::new(),
                space_cv: Condvar::new(),
                inb: Mutex::new(In::default()),
                closed: AtomicBool::new(false),
                reason: Mutex::new(None),
                handler,
                bytes_out: AtomicU64::new(0),
                bytes_in: AtomicU64::new(0),
                opts,
            }),
        };
        let l2 = link.clone();
        std::thread::Builder::new().name("ferrum-link-write".into()).spawn(move || l2.writer_loop(writer))?;
        let l3 = link.clone();
        std::thread::Builder::new().name("ferrum-link-read".into()).spawn(move || l3.reader_loop(reader))?;
        Ok(link)
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    pub fn close_reason(&self) -> Option<String> {
        lock(&self.inner.reason).clone()
    }

    pub fn bytes_sent(&self) -> u64 {
        self.inner.bytes_out.load(Ordering::Relaxed)
    }

    pub fn bytes_received(&self) -> u64 {
        self.inner.bytes_in.load(Ordering::Relaxed)
    }

    /// Mark the link dead (idempotent); wakes everything that waits on it.
    pub fn close(&self, reason: &str) {
        if self.inner.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        *lock(&self.inner.reason) = Some(reason.to_string());
        {
            let mut o = lock(&self.inner.out);
            o.closed = true;
        }
        self.inner.out_cv.notify_all();
        self.inner.space_cv.notify_all();
        self.inner.handler.closed(reason);
    }

    /// Wait (at most `timeout`) until everything queued was handed to the OS, then close.
    pub fn flush_and_close(&self, timeout: std::time::Duration, reason: &str) {
        let deadline = std::time::Instant::now() + timeout;
        let mut o = lock(&self.inner.out);
        while !o.closed && (!o.ctrl.is_empty() || o.chans.values().any(|c| !c.msgs.is_empty())) {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            o = self.inner.space_cv.wait_timeout(o, deadline - now).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0);
        }
        drop(o);
        // Give the writer a moment to push its buffer out after the last frame.
        let mut o = lock(&self.inner.out);
        o.closed = true;
        drop(o);
        self.inner.out_cv.notify_all();
        std::thread::sleep(std::time::Duration::from_millis(20));
        self.close(reason);
    }

    /// Queue a message (never blocks). Returns false when the link is closed or the message
    /// is over [`MAX_MESSAGE`].
    pub fn send(&self, chan: u32, msg: &Msg) -> bool {
        let bytes = msg.encode();
        self.send_encoded(chan, bytes, false, None).unwrap_or(false)
    }

    /// Queue a message, first waiting while this channel's unsent queue is at least one
    /// window (the peer is not consuming). For producers that must stay bounded.
    pub fn send_blocking(&self, chan: u32, msg: &Msg) -> bool {
        let bytes = msg.encode();
        self.send_encoded(chan, bytes, true, None).unwrap_or(false)
    }

    /// [`Link::send_blocking`] that waits at most until `deadline` (the condition variable's
    /// timed wait, armed only while this call is blocked: no timer otherwise). `None`: the
    /// deadline passed and nothing was queued.
    pub fn send_blocking_until(&self, chan: u32, msg: &Msg, deadline: std::time::Instant) -> Option<bool> {
        let bytes = msg.encode();
        self.send_encoded(chan, bytes, true, Some(deadline))
    }

    fn send_encoded(&self, chan: u32, bytes: Vec<u8>, block: bool, deadline: Option<std::time::Instant>) -> Option<bool> {
        if bytes.len() > MAX_MESSAGE {
            log::warn!("message of {} bytes on channel {chan} exceeds the limit; dropped", bytes.len());
            return Some(false);
        }
        let mut o = lock(&self.inner.out);
        if block {
            while !o.closed && !o.ended.contains(&chan) && o.chans.get(&chan).is_some_and(|c| c.queued >= DEFAULT_WINDOW as usize) {
                o = match deadline {
                    None => self.inner.space_cv.wait(o).unwrap_or_else(|e| e.into_inner()),
                    Some(d) => {
                        let left = d.saturating_duration_since(std::time::Instant::now());
                        if left.is_zero() {
                            return None;
                        }
                        self.inner.space_cv.wait_timeout(o, left).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0)
                    }
                };
            }
        }
        if o.closed || o.ended.contains(&chan) {
            return Some(false);
        }
        let ch = o.chans.entry(chan).or_insert_with(OutChan::new);
        ch.remove_when_empty = false;
        ch.queued += bytes.len();
        ch.msgs.push_back(bytes);
        if !ch.in_rr {
            ch.in_rr = true;
            o.rr.push_back(chan);
        }
        drop(o);
        self.inner.out_cv.notify_one();
        Some(true)
    }

    /// Bytes queued on `chan` and not yet written.
    pub fn queued(&self, chan: u32) -> usize {
        lock(&self.inner.out).chans.get(&chan).map_or(0, |c| c.queued)
    }

    /// Called (on the writer thread, without locks held) every time `chan`'s queue becomes
    /// empty: coalescing producers send their next update from it.
    pub fn set_drained_notify(&self, chan: u32, f: Option<Notify>) {
        let mut o = lock(&self.inner.out);
        o.chans.entry(chan).or_insert_with(OutChan::new).notify = f;
    }

    /// The consumer is done with a message of `size` bytes on `chan`.
    pub fn consumed(&self, chan: u32, size: u32) {
        let grant = {
            let mut g = lock(&self.inner.inb);
            let Some(ic) = g.chans.get_mut(&chan) else { return };
            ic.backlog = ic.backlog.saturating_sub(size as usize);
            let eager = ic.backlog == 0;
            ic.take_grant(eager)
        };
        self.grant(chan, grant);
    }

    /// Raise this side's receive window for `chan` (grants the difference at once).
    pub fn set_recv_window(&self, chan: u32, window: u32) {
        let delta = {
            let mut g = lock(&self.inner.inb);
            let ic = g.chans.entry(chan).or_insert_with(InChan::new);
            ic.window = window as usize;
            ic.take_grant(true)
        };
        self.grant(chan, delta);
    }

    /// End `chan` from this side at once, whatever the peer still reads: what is queued on it
    /// and not yet written is dropped (a message already partly written is finished, so the
    /// peer's reassembly of the channel stays whole), `last` is queued after it, every later
    /// send on `chan` fails, a sender blocked in [`Link::send_blocking`] on it wakes and gets
    /// `false`, and the channel is forgotten. For a channel whose peer may never give credit
    /// back (the Vault relay's, protocol 17): its queue would otherwise stay for ever.
    pub fn end_channel(&self, chan: u32, last: &Msg) {
        let bytes = last.encode();
        {
            let mut o = lock(&self.inner.out);
            o.ended.insert(chan);
            if let Some(ch) = o.chans.get_mut(&chan) {
                let keep = usize::from(ch.head_off > 0);
                ch.msgs.truncate(keep);
                ch.queued = ch.msgs.front().map_or(0, |m| m.len().saturating_sub(ch.head_off));
            }
            if !o.closed && bytes.len() <= MAX_MESSAGE {
                let ch = o.chans.entry(chan).or_insert_with(OutChan::new);
                ch.queued += bytes.len();
                ch.msgs.push_back(bytes);
                let start = !ch.in_rr;
                ch.in_rr = true;
                if start {
                    o.rr.push_back(chan);
                }
            }
        }
        self.inner.space_cv.notify_all();
        self.inner.out_cv.notify_one();
        self.forget(chan);
    }

    /// Drop all state of `chan` (after its close handshake). Queued outgoing messages are
    /// still sent.
    pub fn forget(&self, chan: u32) {
        {
            let mut g = lock(&self.inner.inb);
            g.chans.remove(&chan);
            g.forgotten.insert(chan);
        }
        let mut o = lock(&self.inner.out);
        if o.chans.get(&chan).is_some_and(|c| c.msgs.is_empty()) {
            o.chans.remove(&chan);
        } else if let Some(c) = o.chans.get_mut(&chan) {
            c.remove_when_empty = true;
        }
    }

    fn grant(&self, chan: u32, mut bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut o = lock(&self.inner.out);
        while bytes > 0 {
            let n = bytes.min(u32::MAX as u64) as u32;
            o.ctrl.push_back(credit_frame(chan, n));
            bytes -= n as u64;
        }
        drop(o);
        self.inner.out_cv.notify_one();
    }

    fn take_step(o: &mut Out, need_flush: bool) -> Option<Step> {
        if let Some(f) = o.ctrl.pop_front() {
            return Some(Step::Frame(f, None));
        }
        for _ in 0..o.rr.len() {
            let Some(c) = o.rr.pop_front() else { break };
            let Some(ch) = o.chans.get_mut(&c) else { continue };
            if ch.msgs.is_empty() {
                ch.in_rr = false;
                continue;
            }
            if ch.credit <= 0 {
                o.rr.push_back(c);
                continue;
            }
            let head = &ch.msgs[0];
            let n = (head.len() - ch.head_off).min(MAX_FRAME_PAYLOAD);
            let fin = ch.head_off + n == head.len();
            let f = frame(c, KIND_DATA, if fin { FLAG_FIN } else { 0 }, &head[ch.head_off..ch.head_off + n]);
            ch.credit -= n as i64;
            ch.queued -= n;
            if fin {
                ch.msgs.pop_front();
                ch.head_off = 0;
            } else {
                ch.head_off += n;
            }
            let mut notify = None;
            if ch.msgs.is_empty() {
                ch.in_rr = false;
                notify = ch.notify.clone();
                if ch.remove_when_empty {
                    o.chans.remove(&c);
                }
            } else {
                o.rr.push_back(c);
            }
            return Some(Step::Frame(f, notify));
        }
        if o.closed {
            return Some(Step::Stop);
        }
        if need_flush {
            return Some(Step::Flush);
        }
        None
    }

    fn writer_loop<W: Write>(self, w: W) {
        let mut w = BufWriter::with_capacity(128 * 1024, w);
        if let Err(e) = w.write_all(&PREAMBLE).and_then(|_| w.flush()) {
            self.close(&format!("write failed: {e}"));
            return;
        }
        let mut need_flush = false;
        loop {
            let step = {
                let mut o = lock(&self.inner.out);
                loop {
                    if let Some(s) = Self::take_step(&mut o, need_flush) {
                        break s;
                    }
                    o = self.inner.out_cv.wait(o).unwrap_or_else(|e| e.into_inner());
                }
            };
            self.inner.space_cv.notify_all();
            let r = match step {
                Step::Frame(f, notify) => {
                    need_flush = true;
                    self.inner.bytes_out.fetch_add(f.len() as u64, Ordering::Relaxed);
                    let r = w.write_all(&f);
                    if let Some(n) = notify {
                        n();
                    }
                    r
                }
                Step::Flush => {
                    need_flush = false;
                    w.flush()
                }
                Step::Stop => {
                    let _ = w.flush();
                    return;
                }
            };
            if let Err(e) = r {
                self.close(&format!("write failed: {e}"));
                return;
            }
        }
    }

    fn reader_loop<R: Read>(self, r: R) {
        let mut r = BufReader::with_capacity(128 * 1024, r);
        let reason = match self.read_all(&mut r) {
            Ok(()) => "end of stream".to_string(),
            Err(e) => e,
        };
        self.close(&reason);
    }

    fn read_preamble<R: Read>(&self, r: &mut R) -> Result<(), String> {
        let limit = self.inner.opts.preamble_scan;
        if limit == 0 {
            let mut p = [0u8; PREAMBLE.len()];
            if !read_exact_or_eof(r, &mut p)? {
                return Err("end of stream before handshake".into());
            }
            if p[..8] != MAGIC {
                return Err("peer is not speaking the Ferrum remote protocol".into());
            }
            if p != PREAMBLE {
                return Err(format!("peer uses wire version {}", u16::from_le_bytes([p[8], p[9]])));
            }
            return Ok(());
        }
        let mut seen: Vec<u8> = Vec::with_capacity(256);
        let mut b = [0u8; 1];
        loop {
            if !read_exact_or_eof(r, &mut b)? {
                let garbage = String::from_utf8_lossy(&seen).trim().to_string();
                return Err(if garbage.is_empty() {
                    "end of stream before handshake".into()
                } else {
                    format!("end of stream before handshake; the server printed: {garbage}")
                });
            }
            seen.push(b[0]);
            if let Some(res) = find_preamble(&seen) {
                return match res {
                    Ok(off) => {
                        let junk = &seen[..off - PREAMBLE.len()];
                        if !junk.is_empty() {
                            log::warn!("ignored output before the server handshake: {:?}", String::from_utf8_lossy(junk));
                        }
                        Ok(())
                    }
                    Err(v) => Err(format!("peer uses wire version {v}")),
                };
            }
            if seen.len() > limit {
                return Err(format!(
                    "no handshake within {limit} bytes; the server printed: {}",
                    String::from_utf8_lossy(&seen[..seen.len().min(512)]).trim()
                ));
            }
        }
    }

    fn read_all<R: Read>(&self, r: &mut R) -> Result<(), String> {
        self.read_preamble(r)?;
        let mut payload = Vec::with_capacity(MAX_FRAME_PAYLOAD);
        loop {
            let mut h = [0u8; HEADER_LEN];
            if !read_exact_or_eof(r, &mut h)? {
                return Ok(());
            }
            let header = Header::decode(&h).map_err(|e| format!("protocol error: {e}"))?;
            payload.resize(header.len as usize, 0);
            if !read_exact_or_eof(r, &mut payload)? {
                return Err("truncated frame".into());
            }
            self.inner.bytes_in.fetch_add((HEADER_LEN + payload.len()) as u64, Ordering::Relaxed);
            if self.is_closed() {
                return Ok(());
            }
            match header.kind {
                KIND_DATA => self.on_data(header.chan, header.flags, &payload)?,
                KIND_CREDIT if payload.len() == 4 => {
                    let n = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                    let mut o = lock(&self.inner.out);
                    if let Some(c) = o.chans.get_mut(&header.chan) {
                        c.credit = c.credit.saturating_add(n as i64).min(i64::MAX / 2);
                    } else if !o.closed && o.chans.len() < self.inner.opts.max_channels * 2 {
                        let mut c = OutChan::new();
                        c.credit += n as i64;
                        o.chans.insert(header.chan, c);
                    }
                    drop(o);
                    self.inner.out_cv.notify_one();
                }
                _ => {}
            }
        }
    }

    fn on_data(&self, chan: u32, flags: u8, payload: &[u8]) -> Result<(), String> {
        let (grant, msg) = {
            let mut g = lock(&self.inner.inb);
            if g.forgotten.contains(&chan) {
                // A late frame for a channel we closed: give its credit back, drop it.
                drop(g);
                self.grant(chan, payload.len() as u64);
                return Ok(());
            }
            let n = g.chans.len();
            let max = self.inner.opts.max_channels;
            let ic = match g.chans.entry(chan) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(v) => {
                    if n >= max {
                        return Err(format!("protocol error: more than {max} channels"));
                    }
                    v.insert(InChan::new())
                }
            };
            if ic.partial.len() + payload.len() > MAX_MESSAGE {
                return Err("protocol error: message too large".into());
            }
            ic.partial.extend_from_slice(payload);
            ic.received += payload.len() as u64;
            let msg = if flags & FLAG_FIN != 0 {
                let b = std::mem::take(&mut ic.partial);
                ic.backlog += b.len();
                Some(b)
            } else {
                None
            };
            let grant = ic.take_grant(false);
            (grant, msg)
        };
        self.grant(chan, grant);
        if let Some(b) = msg {
            let size = b.len() as u32;
            let m = Msg::decode(&b);
            self.inner.handler.message(self, chan, m, size);
        }
        Ok(())
    }
}

/// `read_exact`, but EOF before the first byte is `Ok(false)`.
fn read_exact_or_eof<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, String> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => {
                return if got == 0 { Ok(false) } else { Err("truncated frame".into()) };
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("read failed: {e}")),
        }
    }
    Ok(true)
}
