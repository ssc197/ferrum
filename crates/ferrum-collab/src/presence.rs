//! The presence model, headless.
//!
//! * [`Publisher`]: a participant's own presence. Sent at the end of a UI turn in which it
//!   changed, at most once per turn, never while nothing changes; blur sends one presence
//!   with no selections. **Re-publish rule**: after integrating a remote batch that changed
//!   a document in which it has a selection, a participant publishes its presence again
//!   ([`Publisher::remote_batch`]), so the last presence is in the final version.
//! * [`Relay`]: the host stamps the sender's id, clamps the selections to 64 and relays to
//!   everyone else; unsent presence of the same participant is replaced, not queued. A
//!   receiver that may not open the document sees "not in a shared file". After a guest
//!   loads a snapshot of a document, the host sends it every other participant's last
//!   presence again ([`Relay::resend_to`]): positions it held refer to its old text.
//! * [`RemoteCarets`]: the receiver's copy: clamped to its document, then moved by every
//!   text edit like any decoration ([`map_pos`]: an insert exactly at a caret leaves the
//!   caret before the inserted text).
//!
//! Ordering: presence travels on the documents channel, the same ordered channel as
//! the ops, and the host emits the presence of a turn after the turn's doc relays. On two
//! channels of one link the presence could overtake the ops it refers to (the link
//! interleaves channels), and the final caret would then be off.

use ferrum_remote_proto::msg::{Msg, PresenceOf, PresenceW};
use ferrum_text::{Rope, TextEdit};
use std::collections::BTreeMap;

/// Most selections a presence carries.
pub const MAX_SELECTIONS: usize = 64;
/// Longest name on a caret's flag, and anywhere else (chars).
pub const FLAG_NAME_CHARS: usize = 32;
pub const NAME_CHARS: usize = 64;

/// One text edit in chars: `removed` chars at `at` replaced by `inserted` chars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharEdit {
    pub at: u64,
    pub removed: u64,
    pub inserted: u64,
}

/// A position after an edit. Before or at the edit: unchanged (an insert exactly at a caret
/// leaves it before the inserted text); inside the removed text: the edit's start; after
/// it: shifted.
pub fn map_pos(pos: u64, e: &CharEdit) -> u64 {
    if pos <= e.at {
        pos
    } else if pos < e.at + e.removed {
        e.at
    } else {
        pos - e.removed + e.inserted
    }
}

/// The char form of `edits` (sequential coordinates, as every `Buffer` edit path returns
/// them), given the text before them. Replays them on a clone of the rope (O(1) to clone,
/// O(log n) per edit).
pub fn char_edits(before: &Rope, edits: &[TextEdit]) -> Vec<CharEdit> {
    let mut r = before.clone();
    let mut out = Vec::with_capacity(edits.len());
    for e in edits {
        let len = r.len_bytes();
        let start = r.byte_to_char(e.start_byte.min(len));
        let end = r.byte_to_char(e.old_end_byte.min(len)).max(start);
        r.remove(start..end);
        r.insert(start, &e.new_text);
        out.push(CharEdit { at: start as u64, removed: (end - start) as u64, inserted: e.new_text.chars().count() as u64 });
    }
    out
}

/// Cut the selections at 64.
pub fn clamp(p: &mut PresenceW) {
    p.sels.truncate(MAX_SELECTIONS);
}

/// "Not in a shared file".
pub fn nowhere() -> PresenceW {
    PresenceW { doc: None, path: None, sels: Vec::new(), top_line: 0, lines: 0 }
}

/// A name as shown: control and bidirectional-control characters removed, at most `max`
/// chars. Names are claims typed by guests.


pub fn sanitize_name(s: &str, max: usize) -> String {
    // Bidirectional controls, and invisible format characters and line /
    // paragraph separators.
    let bidi = |c: char| {
        matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            || matches!(c, '\u{00AD}' | '\u{180E}' | '\u{200B}'..='\u{200D}' | '\u{2028}' | '\u{2029}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
    };
    s.chars().filter(|&c| !c.is_control() && !bidi(c)).take(max).collect()
}

/// A participant's own presence.
#[derive(Debug, Default)]
pub struct Publisher {
    current: Option<PresenceW>,
    sent: Option<PresenceW>,
    republish: bool,
}

impl Publisher {
    /// The local state now (selection moved, scrolled, another editor focused).
    pub fn set(&mut self, mut p: PresenceW) {
        clamp(&mut p);
        self.current = Some(p);
    }

    pub fn current(&self) -> Option<&PresenceW> {
        self.current.as_ref()
    }

    /// The window lost focus: the caret disappears for the others.
    pub fn blur(&mut self) {
        let mut p = self.current.take().unwrap_or_else(nowhere);
        p.sels.clear();
        self.current = Some(p);
    }

    /// A remote batch was integrated into `doc`; `changed`: it changed the text.
    pub fn remote_batch(&mut self, doc: u32, changed: bool) {
        if changed && self.current.as_ref().is_some_and(|p| p.doc == Some(doc) && !p.sels.is_empty()) {
            self.republish = true;
        }
    }

    /// Send the current presence again at the end of the turn (after a reconnect: what was
    /// in flight was lost).
    pub fn resend(&mut self) {
        self.republish = true;
    }

    /// End of the turn: what to send, if anything.
    pub fn take(&mut self) -> Option<PresenceW> {
        let cur = self.current.as_ref()?;
        if !self.republish && self.sent.as_ref() == Some(cur) {
            return None;
        }
        self.republish = false;
        self.sent = Some(cur.clone());
        Some(cur.clone())
    }
}

/// The host's relay of presence (participant 0 is the host: it is never a receiver).
#[derive(Debug, Default)]
pub struct Relay {
    last: BTreeMap<u8, PresenceW>,
    /// (receiver, participant) -> the presence not sent yet.
    pending: BTreeMap<(u8, u8), PresenceW>,
}

impl Relay {
    /// `from` published `p`; relay it to `receivers` (the sender and the host are
    /// skipped). `allowed(receiver, p)`: may the receiver open `p`'s document.
    pub fn publish(&mut self, from: u8, mut p: PresenceW, receivers: &[u8], allowed: &dyn Fn(u8, &PresenceW) -> bool) {
        clamp(&mut p);
        for &g in receivers {
            if g != from && g != 0 {
                let shown = if allowed(g, &p) { p.clone() } else { nowhere() };
                self.pending.insert((g, from), shown);
            }
        }
        self.last.insert(from, p);
    }

    /// After `receiver` loaded a snapshot: every other participant's last presence again.
    pub fn resend_to(&mut self, receiver: u8, allowed: &dyn Fn(u8, &PresenceW) -> bool) {
        for (&from, p) in &self.last {
            if from != receiver {
                let shown = if allowed(receiver, p) { p.clone() } else { nowhere() };
                self.pending.insert((receiver, from), shown);
            }
        }
    }

    /// A participant left: nothing of it is relayed any more.
    pub fn forget(&mut self, participant: u8) {
        self.last.remove(&participant);
        self.pending.retain(|&(g, from), _| g != participant && from != participant);
    }

    /// The messages to send, per receiver (after the turn's doc relays).
    pub fn take(&mut self) -> Vec<(u8, Msg)> {
        std::mem::take(&mut self.pending).into_iter().map(|((g, from), presence)| (g, Msg::PresenceOf(PresenceOf { participant: from, presence }))).collect()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

/// A receiver's copy of the other participants' presence.
#[derive(Debug, Default)]
pub struct RemoteCarets {
    by: BTreeMap<u8, PresenceW>,
}

impl RemoteCarets {
    /// Store a received presence, clamped to the document's length when the receiver has
    /// the document (`doc_len`).
    pub fn receive(&mut self, participant: u8, mut p: PresenceW, doc_len: impl Fn(u32) -> Option<u64>) {
        clamp(&mut p);
        if let Some(n) = p.doc.and_then(&doc_len) {
            for s in &mut p.sels {
                *s = (s.0.min(n), s.1.min(n));
            }
        }
        self.by.insert(participant, p);
    }

    /// Text edits in `doc` (local or remote): every caret there moves.
    pub fn edited(&mut self, doc: u32, edits: &[CharEdit]) {
        for p in self.by.values_mut().filter(|p| p.doc == Some(doc)) {
            for e in edits {
                for s in &mut p.sels {
                    *s = (map_pos(s.0, e), map_pos(s.1, e));
                }
            }
        }
    }

    /// `doc` was replaced by a snapshot: the positions held refer to the old text and are
    /// dropped until the host sends them again.
    pub fn reloaded(&mut self, doc: u32) {
        for p in self.by.values_mut().filter(|p| p.doc == Some(doc)) {
            p.sels.clear();
        }
    }

    pub fn get(&self, participant: u8) -> Option<&PresenceW> {
        self.by.get(&participant)
    }

    pub fn remove(&mut self, participant: u8) {
        self.by.remove(&participant);
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u8, &PresenceW)> {
        self.by.iter()
    }
}
