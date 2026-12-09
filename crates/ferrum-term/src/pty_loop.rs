//! The pty I/O thread. Adapted from `alacritty_terminal::event_loop` (Apache-2.0)
//! with: OSC 7 / 9 / 777 / 99 scanning, rate-limited / coalesced waker calls, heap read buffer.
//!
//! Everything platform specific lives behind `tty::EventedPty + OnResize` (Unix pty or
//! Windows ConPTY) plus the few constants and helpers in `crate::sys`.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{EventListener, OnResize};
use alacritty_terminal::event_loop::Msg;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::Term;
use alacritty_terminal::tty::{self, EventedPty, EventedReadWrite};

use crate::sys::{PTY_CHILD_EVENT_TOKEN, PTY_READ_WRITE_TOKEN};
use alacritty_terminal::vte::ansi;
use polling::{Events, PollMode, Poller};

use crate::osc::{OscOut, OscScanner};
use crate::shared::Shared;
use crate::{TermEvent, Visibility};

/// Max bytes read from the pty before forced parser synchronisation. Also the
/// per-terminal read buffer size: this bounds transient memory.
const READ_BUFFER_SIZE: usize = 256 * 1024;
/// Max bytes parsed per lock hold, so the UI thread can get the grid.
const MAX_LOCKED_READ: usize = 64 * 1024;
/// Minimum spacing between waker calls (about 120 Hz).
const MIN_WAKE_INTERVAL: Duration = Duration::from_millis(8);
/// Minimum spacing between wakes while the window is unfocused or the terminal is hidden
/// (title / bell / exit events only when hidden).
const SLOW_WAKE_INTERVAL: Duration = Duration::from_millis(250);
/// With `notify` (a terminal agent): the spacing of wakes while the terminal is hidden and no
/// list showing it is on screen ([`Shared::set_title_wakes`] off). Then only a notification, a
/// change of progress, a bell or the exit can ask for a wake, and a program that floods or
/// toggles them costs at most one wake a second per hidden chat (eight a second for eight
/// chats) instead of four. One-shot like every spacing of the gate: a request inside it is
/// delivered by one trailing wake at its end (the poll's deadline), never by a timer; the
/// exit is never held back (`WakeGate::fire`).
const HIDDEN_SIGNAL_INTERVAL: Duration = Duration::from_secs(1);
/// Cap on queued terminal-generated replies (DA/DSR/OSC answers). Past it they are
/// dropped: a program that never reads stdin must not make us buffer without bound.
const MAX_GENERATED_BYTES: usize = 64 * 1024;
/// Cap on queued user input (keys, paste, `Terminal::write`). Generous; hitting it
/// is reported to the caller (`Terminal::try_write`) instead of silently dropping.
pub(crate) const MAX_USER_BYTES: usize = 16 * 1024 * 1024;
/// Upper bound on bytes drained after the child exits (a grandchild may keep the
/// tty open and keep writing).
const MAX_EXIT_DRAIN: usize = 16 * 1024 * 1024;

#[derive(Default)]
struct InQ {
    user: VecDeque<Vec<u8>>,
    /// Bytes queued plus the unwritten remainder-in-flight accounting (released
    /// only once an item is completely written).
    user_bytes: usize,
    generated: VecDeque<Vec<u8>>,
    gen_bytes: usize,
}

/// Two separately accounted input queues feeding the pty thread.
pub(crate) struct InputQueue {
    inner: Mutex<InQ>,
    /// A poller notification is outstanding; further ones are redundant.
    notify_pending: AtomicBool,
}

impl InputQueue {
    fn lock(&self) -> std::sync::MutexGuard<'_, InQ> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Next item to write, user input first. Returns (bytes, is_user).
    fn pop(&self) -> Option<(Vec<u8>, bool)> {
        let mut q = self.lock();
        if let Some(b) = q.user.pop_front() {
            return Some((b, true));
        }
        q.generated.pop_front().map(|b| (b, false))
    }
    /// Releases the accounting of a completely written item.
    fn done(&self, len: usize, user: bool) {
        let mut q = self.lock();
        if user {
            q.user_bytes = q.user_bytes.saturating_sub(len);
        } else {
            q.gen_bytes = q.gen_bytes.saturating_sub(len);
        }
    }
    fn has_pending(&self) -> bool {
        let q = self.lock();
        !q.user.is_empty() || !q.generated.is_empty()
    }
    pub(crate) fn user_backlog(&self) -> usize {
        self.lock().user_bytes
    }
}

#[derive(Clone)]
pub(crate) struct LoopSender {
    tx: Sender<Msg>,
    poller: Arc<Poller>,
    queue: Arc<InputQueue>,
}

impl LoopSender {
    /// Control messages (resize, shutdown).
    pub(crate) fn send(&self, msg: Msg) {
        if self.tx.send(msg).is_ok() {
            let _ = self.poller.notify();
        }
    }

    fn notify_coalesced(&self) {
        if !self.queue.notify_pending.swap(true, Ordering::AcqRel) {
            let _ = self.poller.notify();
        }
    }

    /// Queues user input. Returns false (nothing queued) when the user backlog is
    /// over its cap; an empty backlog always accepts, so one large paste is never
    /// refused.
    pub(crate) fn input(&self, bytes: impl Into<Cow<'static, [u8]>>) -> bool {
        let bytes = bytes.into().into_owned();
        if bytes.is_empty() {
            return true;
        }
        {
            let mut q = self.queue.lock();
            if q.user_bytes != 0 && q.user_bytes + bytes.len() > MAX_USER_BYTES {
                log::warn!("terminal input backlog full; dropping {} bytes", bytes.len());
                return false;
            }
            q.user_bytes += bytes.len();
            q.user.push_back(bytes);
        }
        self.notify_coalesced();
        true
    }

    /// Queues a terminal-generated reply, dropping it when the reply queue is full.
    pub(crate) fn generated(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        {
            let mut q = self.queue.lock();
            if q.gen_bytes + bytes.len() > MAX_GENERATED_BYTES {
                return;
            }
            q.gen_bytes += bytes.len();
            q.generated.push_back(bytes);
        }
        self.notify_coalesced();
    }

    pub(crate) fn user_backlog(&self) -> usize {
        self.queue.user_backlog()
    }
}

/// Waker rate limiter + coalescer. Fires at most once per `MIN_WAKE_INTERVAL`, and
/// not at all while the UI has not yet consumed the previous wakeup; guarantees a
/// trailing wake so the last output is never left unpainted.
struct WakeGate {
    last: Option<Instant>,
    deferred: bool,
}

impl WakeGate {
    fn interval(shared: &Shared) -> Duration {
        match shared.visibility() {
            Visibility::Visible => MIN_WAKE_INTERVAL,
            Visibility::Hidden if shared.notify() && !shared.title_wakes() => HIDDEN_SIGNAL_INTERVAL,
            _ => SLOW_WAKE_INTERVAL,
        }
    }
    fn request(&mut self, shared: &Shared) {
        let now = Instant::now();
        if self.last.is_none_or(|l| now.duration_since(l) >= Self::interval(shared)) {
            self.fire(shared, now);
        } else {
            self.deferred = true;
        }
    }
    fn fire(&mut self, shared: &Shared, now: Instant) {
        self.deferred = false;
        self.last = Some(now);
        shared.wake();
    }
    fn deadline(&self, shared: &Shared) -> Option<Instant> {
        if self.deferred { self.last.map(|l| l + Self::interval(shared)) } else { None }
    }
    fn tick(&mut self, shared: &Shared) {
        if let Some(d) = self.deadline(shared) {
            let now = Instant::now();
            if now >= d {
                self.fire(shared, now);
            }
        }
    }
}

/// Debug builds only (a test switch: it can only take something away): when this process's
/// `FERRUM_TERM_TEST_FAIL_WRITE` is set and non-empty, a pty write of input that contains its
/// value fails as an I/O error would, so the pty thread leaves through its write-error path
/// (the reap on that path tells the watcher too). Read once.
#[cfg(debug_assertions)]
fn write_fails_for_test(input: &[u8]) -> bool {
    static MARK: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    let mark = MARK.get_or_init(|| std::env::var_os("FERRUM_TERM_TEST_FAIL_WRITE").map(|v| v.into_encoded_bytes()).filter(|v| !v.is_empty()));
    mark.as_ref().is_some_and(|m| input.windows(m.len()).any(|w| w == m.as_slice()))
}

pub(crate) struct PtyLoop<T: EventedPty + OnResize + Send + 'static, U: EventListener + Send + 'static> {
    poll: Arc<Poller>,
    pty: T,
    rx: Receiver<Msg>,
    peeked: Option<Msg>,
    tx: Sender<Msg>,
    queue: Arc<InputQueue>,
    term: Arc<FairMutex<Term<U>>>,
    shared: Arc<Shared>,
}

struct Writing {
    source: Vec<u8>,
    written: usize,
    user: bool,
}

struct State {
    writing: Option<Writing>,
    parser: ansi::Processor,
    osc: OscScanner,
    gate: WakeGate,
    last_cwd: Option<std::path::PathBuf>,
}

impl State {
    fn ensure_next(&mut self, q: &InputQueue) {
        if self.writing.is_none() {
            self.goto_next(q);
        }
    }
    fn goto_next(&mut self, q: &InputQueue) {
        self.writing = q.pop().map(|(source, user)| Writing { source, written: 0, user });
    }
    fn needs_write(&self, q: &InputQueue) -> bool {
        self.writing.is_some() || q.has_pending()
    }
}

impl<U> PtyLoop<tty::Pty, U>
where
    U: EventListener + Send + 'static,
{
    pub(crate) fn new(term: Arc<FairMutex<Term<U>>>, shared: Arc<Shared>, pty: tty::Pty) -> io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let queue = Arc::new(InputQueue {
            inner: Mutex::new(InQ::default()),
            notify_pending: AtomicBool::new(false),
        });
        Ok(PtyLoop { poll: Arc::new(Poller::new()?), pty, rx, peeked: None, tx, queue, term, shared })
    }

    pub(crate) fn sender(&self) -> LoopSender {
        LoopSender { tx: self.tx.clone(), poller: self.poll.clone(), queue: self.queue.clone() }
    }

    fn next_msg(&mut self) -> Option<Msg> {
        if let Some(m) = self.peeked.take() {
            return Some(m);
        }
        match self.rx.try_recv() {
            Ok(m) => Some(m),
            // All senders gone: behave as a shutdown request.
            Err(TryRecvError::Disconnected) => Some(Msg::Shutdown),
            Err(TryRecvError::Empty) => None,
        }
    }

    /// Returns false on shutdown.
    fn drain_msgs(&mut self) -> bool {
        while let Some(msg) = self.next_msg() {
            match msg {
                // Not produced by this crate (input goes through `InputQueue`).
                Msg::Input(i) => {
                    let mut q = self.queue.lock();
                    q.user_bytes += i.len();
                    q.user.push_back(i.into_owned());
                }
                Msg::Resize(ws) => self.pty.on_resize(ws),
                Msg::Shutdown => return false,
            }
        }
        true
    }

    /// Reads and parses up to `MAX_LOCKED_READ` bytes. Returns the number of bytes
    /// processed (0 = nothing readable right now).
    fn pty_read(&mut self, state: &mut State, buf: &mut [u8]) -> io::Result<usize> {
        let mut unprocessed = 0;
        let mut processed = 0;
        // The lease (and the term lock) must be released before the UI is woken: a
        // waker that locks the terminal would otherwise deadlock against this thread.
        let lease = self.term.lease();
        let mut terminal = None;

        loop {
            match self.pty.reader().read(&mut buf[unprocessed..]) {
                // Unix: a non-blocking read only returns 0 at EOF (hung-up slave on some
                // kernels; Linux usually reports EIO instead). Windows: 0 = nothing yet.
                Ok(0) if unprocessed == 0 => {
                    if processed == 0 && crate::sys::READ_ZERO_IS_EOF {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                    break;
                }
                Ok(got) => unprocessed += got,
                Err(err) => match err.kind() {
                    ErrorKind::Interrupted | ErrorKind::WouldBlock => {
                        if unprocessed == 0 {
                            break;
                        }
                    }
                    _ => return Err(err),
                },
            }

            let term = match &mut terminal {
                Some(t) => t,
                None => terminal.insert(match self.term.try_lock_unfair() {
                    None if unprocessed >= buf.len() => self.term.lock_unfair(),
                    None => continue,
                    Some(t) => t,
                }),
            };

            let shared = &self.shared;
            let last_cwd = &mut state.last_cwd;
            state.osc.feed(&buf[..unprocessed], |o| match o {
                OscOut::Cwd(p) => {
                    if last_cwd.as_ref() != Some(&p) {
                        *last_cwd = Some(p.clone());
                        shared.push_event(TermEvent::CwdChanged(p));
                    }
                }
                // nothing unless `TerminalConfig::notify` is set
                OscOut::Notify { title, body } => shared.push_notify(title, body),
                OscOut::Progress(p) => shared.push_progress(p),
            });
            // the payload of one endless OSC past the cap is not the emulator's
            // (`osc::Caps`): its parser would keep it all
            match (state.osc.skips(), state.osc.link_cuts()) {
                ([], []) => state.parser.advance(&mut **term, &buf[..unprocessed]),
                (skips, cuts) => {
                    // a link cut at its cap ends right where the emulator
                    // dispatched it: no text carries the cut address
                    let mut cuts = cuts.iter().copied().peekable();
                    let mut from = 0;
                    let mut upto = |parser: &mut ansi::Processor, term: &mut Term<_>, from: &mut usize, to: usize| {
                        while let Some(c) = cuts.next_if(|&c| c <= to) {
                            parser.advance(term, &buf[*from..c]);
                            *from = c;
                            // inside a synchronized update the emulator only
                            // buffered the cut link: the update ends here (its bytes replayed, as
                            // its timeout would), so the link is dispatched before it is ended
                            if parser.sync_timeout().sync_timeout().is_some() {
                                parser.stop_sync(term);
                            }
                            ansi::Handler::set_hyperlink(term, None);
                        }
                        parser.advance(term, &buf[*from..to]);
                    };
                    for &(a, b) in skips {
                        upto(&mut state.parser, &mut **term, &mut from, a);
                        from = b;
                    }
                    upto(&mut state.parser, &mut **term, &mut from, unprocessed);
                }
            }

            processed += unprocessed;
            unprocessed = 0;
            if processed >= MAX_LOCKED_READ {
                break;
            }
        }
        drop(terminal);
        drop(lease);

        // The terminal lock is released here, so waking the UI cannot deadlock a
        // waker that locks the terminal. Events raised by the parser only set a flag.
        let events = self.shared.take_wake_request();
        // Output nobody can see (hidden) never wakes the UI; it snapshots the grid when shown.
        let content = state.parser.sync_bytes_count() < processed && processed > 0 && self.shared.visibility() != Visibility::Hidden;
        if events || content {
            state.gate.request(&self.shared);
        }
        Ok(processed)
    }

    /// Reads everything the child left in the pty (bounded), then flushes any output
    /// buffered by an unfinished synchronized update.
    fn drain_on_exit(&mut self, state: &mut State, buf: &mut [u8], readable: bool) {
        let mut total = 0;
        while readable && total < MAX_EXIT_DRAIN {
            match self.pty_read(state, buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => total += n,
            }
        }
        if state.parser.sync_timeout().sync_timeout().is_some() {
            state.parser.stop_sync(&mut *self.term.lock());
        }
    }

    fn pty_write(&mut self, state: &mut State) -> io::Result<()> {
        state.ensure_next(&self.queue);
        'many: while let Some(mut cur) = state.writing.take() {
            #[cfg(debug_assertions)]
            if write_fails_for_test(&cur.source[cur.written..]) {
                return Err(io::Error::other("a pty write failed (test switch)"));
            }
            loop {
                match self.pty.writer().write(&cur.source[cur.written..]) {
                    Ok(0) => {
                        state.writing = Some(cur);
                        break 'many;
                    }
                    Ok(n) => {
                        cur.written += n;
                        if cur.written >= cur.source.len() {
                            self.queue.done(cur.source.len(), cur.user);
                            state.goto_next(&self.queue);
                            break;
                        }
                    }
                    Err(err) => {
                        state.writing = Some(cur);
                        match err.kind() {
                            ErrorKind::Interrupted | ErrorKind::WouldBlock => break 'many,
                            _ => return Err(err),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn spawn(mut self) -> io::Result<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("ferrum-term-pty".into())
            .spawn(move || {
                self.run();
                // Child is reaped when `self.pty` drops just below; flag first so a
                // dropping `Terminal` knows the loop is done.
                let shared = self.shared.clone();
                // the drop reaps the child (alacritty's `Pty::drop`:
                // SIGHUP, then a blocking wait): the watcher is told BEFORE, while the child's
                // pid is still held, also when the loop left on an error with the terminal
                // still open (a failed read, write, poll or reregistration)
                if let Some(c) = shared.child.get() {
                    c.note_reaped();
                }
                drop(self);
                shared.exited.store(true, Ordering::Release);
            })
    }

    fn run(&mut self) {
        let mut state = State {
            writing: None,
            parser: ansi::Processor::default(),
            osc: OscScanner::default(),
            gate: WakeGate { last: None, deferred: false },
            last_cwd: None,
        };
        let mut buf = vec![0u8; READ_BUFFER_SIZE];
        let mut interest = polling::Event::readable(0);
        let mode = PollMode::Level;

        // SAFETY: the pty outlives its registration; we deregister before returning.
        if let Err(e) = unsafe { self.pty.register(&self.poll, interest, mode) } {
            log::error!("pty registration failed: {e}");
            self.shared.push_event(TermEvent::Exit(None));
            state.gate.fire(&self.shared, Instant::now());
            return;
        }
        let mut events = Events::with_capacity(NonZeroUsize::new(64).expect("nonzero"));
        let mut exit_sent = false;
        // The master reported EIO: the slave side is gone. Its fd is removed from the
        // poller (a hung-up pty is level-triggered readable forever, which would spin)
        // and only the child-exit notification remains.
        let mut pty_closed = false;

        'outer: loop {
            let now = Instant::now();
            let sync_to = state.parser.sync_timeout().sync_timeout();
            let timeout = [sync_to, state.gate.deadline(&self.shared)]
                .into_iter()
                .flatten()
                .min()
                .map(|t| t.saturating_duration_since(now));

            events.clear();
            if let Err(err) = self.poll.wait(&mut events, timeout) {
                if err.kind() == ErrorKind::Interrupted {
                    continue;
                }
                log::error!("pty poll error: {err}");
                break;
            }

            // Synchronized-update timeout (DEC 2026).
            if let Some(t) = state.parser.sync_timeout().sync_timeout()
                && Instant::now() >= t
            {
                state.parser.stop_sync(&mut *self.term.lock());
                if self.shared.visibility() != Visibility::Hidden {
                    state.gate.request(&self.shared);
                }
            }
            state.gate.tick(&self.shared);

            // Re-arm input notifications before draining so a push that races with
            // the drain schedules another wakeup.
            self.queue.notify_pending.store(false, Ordering::Release);
            if !self.drain_msgs() {
                exit_sent = true; // requested shutdown: stay silent
                break;
            }

            for event in events.iter() {
                match event.key {
                    PTY_CHILD_EVENT_TOKEN => {
                        // `next_child_event` reaps (`try_wait`): an exit is
                        // told to the watcher first, while the child is a zombie (pid held)
                        if let Some(c) = self.shared.child.get() {
                            c.note_if_exited();
                        }
                        if let Some(tty::ChildEvent::Exited(status)) = self.pty.next_child_event() {
                            // and after the reap (the child exited between the two calls)
                            if let Some(c) = self.shared.child.get() {
                                c.note_reaped();
                            }
                            // Drain whatever the child wrote before dying.
                            self.drain_on_exit(&mut state, &mut buf, !pty_closed);
                            self.term.lock().exit();
                            let code = status.and_then(crate::sys::exit_code);
                            self.shared.push_event(TermEvent::Exit(code));
                            exit_sent = true;
                            break 'outer;
                        }
                    }
                    PTY_READ_WRITE_TOKEN => {
                        if pty_closed {
                            continue;
                        }
                        // HUP: the slave side is gone. Buffered output is still read
                        // out first; once nothing is left (EIO / EOF / empty), the fd is
                        // dropped from the poller, because a hung-up pty stays
                        // level-triggered forever and would otherwise spin this thread.
                        let hup = event.is_interrupt();
                        if event.readable || hup {
                            match self.pty_read(&mut state, &mut buf) {
                                Ok(0) if hup => pty_closed = true,
                                Ok(_) => {}
                                Err(err) if err.kind() == ErrorKind::UnexpectedEof || crate::sys::is_hangup_error(&err) => {
                                    pty_closed = true;
                                }
                                Err(err) => {
                                    log::error!("pty read error: {err}");
                                    break 'outer;
                                }
                            }
                            if pty_closed {
                                // The child-exit notification (SIGCHLD / process wait) remains registered.
                                crate::sys::stop_reading(&mut self.pty, &self.poll);
                                continue;
                            }
                        }
                        if event.writable
                            && !hup
                            && let Err(err) = self.pty_write(&mut state)
                        {
                            log::error!("pty write error: {err}");
                            break 'outer;
                        }
                    }
                    _ => {}
                }
            }

            if self.shared.take_wake_request() {
                state.gate.request(&self.shared);
            }

            let needs_write = !pty_closed && state.needs_write(&self.queue);
            if !pty_closed && needs_write != interest.writable {
                interest.writable = needs_write;
                if let Err(e) = self.pty.reregister(&self.poll, interest, mode) {
                    log::error!("pty reregister failed: {e}");
                    break;
                }
            }
        }

        let _ = self.pty.deregister(&self.poll);
        if !exit_sent {
            // Shutdown requests are silent; unexpected failures report an exit.
            // (Exit event for requested shutdown is harmless: nobody polls anymore.)
            self.shared.push_event(TermEvent::Exit(None));
        }
        state.gate.fire(&self.shared, Instant::now());
    }
}
