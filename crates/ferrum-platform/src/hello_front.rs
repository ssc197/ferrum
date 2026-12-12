//! Keeping the Windows Hello prompt in front of Ferrum.
//!
//! When a desktop (non-packaged) program asks `KeyCredentialManager` to make or use a key, Windows
//! opens its prompt *under* the program's window: the user only finds it on the taskbar. Windows
//! 10/11 has no window-aware `KeyCredentialManager` call in the `windows` crate Ferrum builds with
//! (`RequestCreateForWindowAsync` arrived with Windows 11 24H2 and has no signing twin), so
//! Ferrum does what Chromium's Windows Hello code does: while the request is pending, look for the
//! prompt's window (class `Credential Dialog Xaml Host`) and bring it to the front.
//!
//! The waiting and giving up live here, free of Windows, so they are tested everywhere; the
//! Windows part (`crate::hello`) only finds and raises the window.
//!
//! - Until the prompt is first seen: a look every `first` (100 ms), at most `first_tries` (40,
//!   about 4 seconds), then give up.
//! - Once raised: a look every `watch` (500 ms) only for a *new* prompt window (Windows may open a
//!   second one, e.g. after a wrong PIN); the same window is never raised twice, so switching away
//!   from it is not undone.
//! - It stops the moment the request ends (`done` gets a message or its sender is dropped): no
//!   look after that. It sleeps on the channel between looks, never spins.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Schedule {
    pub first: Duration,
    pub first_tries: u32,
    pub watch: Duration,
}

impl Schedule {
    pub(crate) const PROMPT: Schedule = Schedule { first: Duration::from_millis(100), first_tries: 40, watch: Duration::from_millis(500) };
}

/// Raise the prompt window `find` reports, as described in the module docs, until `done`.
/// `raise` answers whether the window came to the front (when not, the next look tries again).
pub(crate) fn keep_in_front<W: Copy + PartialEq>(done: &Receiver<()>, s: Schedule, mut find: impl FnMut() -> Option<W>, mut raise: impl FnMut(W) -> bool) {
    let mut raised: Option<W> = None;
    let mut misses = 0u32;
    loop {
        match find() {
            Some(w) if raised != Some(w) => {
                if raise(w) {
                    raised = Some(w);
                }
            }
            Some(_) => {}
            None if raised.is_none() => {
                misses += 1;
                if misses >= s.first_tries {
                    return;
                }
            }
            None => {}
        }
        let wait = if raised.is_some() { s.watch } else { s.first };
        match done.recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc::channel;
    use std::time::Instant;

    const FAST: Schedule = Schedule { first: Duration::from_millis(1), first_tries: 5, watch: Duration::from_millis(1) };

    #[test]
    fn the_prompt_schedule_gives_up_after_about_four_seconds() {
        let s = Schedule::PROMPT;
        assert_eq!(s.first * s.first_tries, Duration::from_secs(4));
        assert!(s.watch >= Duration::from_millis(500), "a slow watch once the prompt is in front");
    }

    #[test]
    fn the_prompt_is_raised_once_when_it_appears() {
        let (tx, rx) = channel::<()>();
        let looks = Cell::new(0u32);
        let raised = RefCell::new(Vec::new());
        // the prompt appears on the third look and stays; the request ends on the tenth
        keep_in_front(
            &rx,
            FAST,
            || {
                looks.set(looks.get() + 1);
                if looks.get() == 10 {
                    let _ = tx.send(());
                }
                (looks.get() >= 3).then_some(7u32)
            },
            |w| {
                raised.borrow_mut().push(w);
                true
            },
        );
        assert_eq!(*raised.borrow(), vec![7], "one window, raised once");
        assert_eq!(looks.get(), 10, "stopped when the request ended");
    }

    #[test]
    fn a_failed_raise_is_tried_again_and_a_new_window_is_raised() {
        let (tx, rx) = channel::<()>();
        let looks = Cell::new(0u32);
        let tries = RefCell::new(Vec::new());
        keep_in_front(
            &rx,
            FAST,
            || {
                looks.set(looks.get() + 1);
                match looks.get() {
                    1..=3 => Some(1u32),
                    4..=5 => Some(2),
                    _ => {
                        let _ = tx.send(());
                        Some(2)
                    }
                }
            },
            |w| {
                tries.borrow_mut().push(w);
                // the first raise of window 1 fails
                tries.borrow().len() > 1
            },
        );
        assert_eq!(*tries.borrow(), vec![1, 1, 2]);
    }

    #[test]
    fn it_gives_up_when_no_prompt_shows() {
        let (_tx, rx) = channel::<()>();
        let looks = Cell::new(0u32);
        keep_in_front(
            &rx,
            FAST,
            || {
                looks.set(looks.get() + 1);
                None::<u32>
            },
            |_| panic!("nothing to raise"),
        );
        assert_eq!(looks.get(), FAST.first_tries);
    }

    #[test]
    fn it_stops_at_once_when_the_request_ends() {
        let (tx, rx) = channel::<()>();
        drop(tx);
        let looks = Cell::new(0u32);
        let start = Instant::now();
        keep_in_front(
            &rx,
            Schedule { first: Duration::from_secs(30), first_tries: 40, watch: Duration::from_secs(30) },
            || {
                looks.set(looks.get() + 1);
                None::<u32>
            },
            |_| true,
        );
        assert_eq!(looks.get(), 1, "one look, then the ended request stops it");
        assert!(start.elapsed() < Duration::from_secs(5), "no waiting after the request ended");
    }
}
