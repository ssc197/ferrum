use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::term::ClipboardType;

use crate::pty_loop::LoopSender;
use crate::render::Palette;
use crate::{Osc52Policy, TermEvent, Visibility, Waker};

const MAX_QUEUED_EVENTS: usize = 1024;
/// Largest decoded OSC 52 payload that is ever forwarded (1 MiB).
pub(crate) const MAX_OSC52_BYTES: usize = 1024 * 1024;

#[derive(Default)]
struct EventQueue {
    q: VecDeque<TermEvent>,
    /// A `Bell` is already queued and unread: further bells are dropped.
    bell_pending: bool,
    /// Same for `ClipboardStoreBlocked`.
    blocked_pending: bool,
}

/// State shared between the UI-facing `Terminal`, the pty thread and the emulator's
/// event listener.
pub(crate) struct Shared {
    waker: Waker,
    /// A wake has been issued and the UI has not consumed it yet.
    pending: AtomicBool,
    pub(crate) wake_count: AtomicU64,
    /// Set (cheaply, lock-free) by code that runs while the terminal mutex is held;
    /// the pty loop turns it into a throttled wake once the lock is released.
    wake_requested: AtomicBool,
    events: Mutex<EventQueue>,
    osc52: AtomicU8,
    pub(crate) input: OnceLock<LoopSender>,
    pub(crate) palette: Mutex<Palette>,
    pub(crate) window: Mutex<WindowSize>,
    pub(crate) exited: AtomicBool,
    /// [`crate::Visibility`] as u8; set by the UI, read by the pty thread.
    visibility: AtomicU8,
}

impl Shared {
    pub(crate) fn new(waker: Waker, window: WindowSize) -> Self {
        Shared {
            waker,
            pending: AtomicBool::new(false),
            wake_count: AtomicU64::new(0),
            wake_requested: AtomicBool::new(false),
            events: Mutex::new(EventQueue::default()),
            osc52: AtomicU8::new(Osc52Policy::Deny as u8),
            input: OnceLock::new(),
            palette: Mutex::new(Palette::default()),
            window: Mutex::new(window),
            exited: AtomicBool::new(false),
            visibility: AtomicU8::new(Visibility::Visible as u8),
        }
    }

    pub(crate) fn visibility(&self) -> Visibility {
        Visibility::from_u8(self.visibility.load(Ordering::Relaxed))
    }

    pub(crate) fn set_visibility(&self, v: Visibility) {
        self.visibility.store(v as u8, Ordering::Relaxed);
    }

    /// Calls the waker unless a previous wake is still unconsumed.
    pub(crate) fn wake(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            self.wake_count.fetch_add(1, Ordering::Relaxed);
            (self.waker)();
        }
    }

    /// Called by the UI before it reads state, re-arming the waker.
    pub(crate) fn consume(&self) {
        self.pending.store(false, Ordering::Release);
    }

    /// Queues an event and asks for a wake. Safe to call with the terminal mutex held:
    /// it never invokes the waker itself (the pty loop does, after unlocking).
    pub(crate) fn push_event(&self, ev: TermEvent) {
        {
            let mut e = self.events.lock().unwrap_or_else(|e| e.into_inner());
            match ev {
                TermEvent::Bell => {
                    if e.bell_pending {
                        return;
                    }
                    e.bell_pending = true;
                }
                TermEvent::ClipboardStoreBlocked { .. } => {
                    if e.blocked_pending {
                        return;
                    }
                    e.blocked_pending = true;
                }
                _ => {}
            }
            if e.q.len() >= MAX_QUEUED_EVENTS {
                match e.q.pop_front() {
                    Some(TermEvent::Bell) => e.bell_pending = false,
                    Some(TermEvent::ClipboardStoreBlocked { .. }) => e.blocked_pending = false,
                    _ => {}
                }
            }
            e.q.push_back(ev);
        }
        self.wake_requested.store(true, Ordering::Release);
    }

    /// True (once) if an event or other state change asked for a wake since the last call.
    pub(crate) fn take_wake_request(&self) -> bool {
        self.wake_requested.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn drain_events(&self) -> Vec<TermEvent> {
        self.consume();
        let mut e = self.events.lock().unwrap_or_else(|e| e.into_inner());
        e.bell_pending = false;
        e.blocked_pending = false;
        e.q.drain(..).collect()
    }

    pub(crate) fn osc52_policy(&self) -> Osc52Policy {
        if self.osc52.load(Ordering::Relaxed) == Osc52Policy::Allow as u8 {
            Osc52Policy::Allow
        } else {
            Osc52Policy::Deny
        }
    }

    pub(crate) fn set_osc52_policy(&self, p: Osc52Policy) {
        self.osc52.store(p as u8, Ordering::Relaxed);
    }

    fn clipboard_store(&self, text: String) {
        if self.osc52_policy() == Osc52Policy::Allow && text.len() <= MAX_OSC52_BYTES {
            self.push_event(TermEvent::ClipboardStore(text));
        } else {
            // The payload is dropped here; only its size is reported.
            self.push_event(TermEvent::ClipboardStoreBlocked { bytes: text.len() });
        }
    }

    /// Terminal-generated reply (DA/DSR/OSC answers): bounded, dropped when full.
    fn reply(&self, s: String) {
        if let Some(tx) = self.input.get() {
            tx.generated(s.into_bytes());
        }
    }
}

/// The emulator-side listener: runs on the pty thread while the parser holds the
/// term lock, so it must be cheap and never block.
#[derive(Clone)]
pub(crate) struct Listener(pub(crate) std::sync::Arc<Shared>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let s = &self.0;
        match event {
            Event::Title(t) => s.push_event(TermEvent::Title(t)),
            Event::ResetTitle => s.push_event(TermEvent::Title(String::new())),
            Event::Bell => s.push_event(TermEvent::Bell),
            Event::ClipboardStore(ty, text) => {
                if ty == ClipboardType::Clipboard {
                    s.clipboard_store(text);
                }
            }
            // Never let applications read the clipboard silently.
            Event::ClipboardLoad(..) => {}
            Event::PtyWrite(text) => s.reply(text),
            Event::ColorRequest(idx, fmt) => {
                let rgb = {
                    let p = s.palette.lock().unwrap_or_else(|e| e.into_inner());
                    let c = match idx {
                        256 => p.fg,
                        257 => p.bg,
                        258 => p.fg,
                        i if i < 256 => p.indexed(i as u8),
                        _ => p.fg,
                    };
                    alacritty_terminal::vte::ansi::Rgb { r: c[0], g: c[1], b: c[2] }
                };
                s.reply(fmt(rgb));
            }
            Event::TextAreaSizeRequest(fmt) => {
                let ws = *s.window.lock().unwrap_or_else(|e| e.into_inner());
                s.reply(fmt(ws));
            }
            // Content wakeups are issued by the pty loop (rate limited); the rest
            // need no UI action.
            Event::Wakeup
            | Event::MouseCursorDirty
            | Event::CursorBlinkingChange
            | Event::Exit
            | Event::ChildExit(_) => {}
        }
    }
}
