//! Document event bus: lifecycle notifications (`Opened`, `Changed`, `Saved`, `Closed`,
//! `Renamed`, `Deleted`) delivered to every subscriber in publication order.
//!
//! Subscribers are registered once (`Workbench::subscribe`) and live outside the
//! `extensions` list, so delivery never depends on which code currently "holds" an
//! extension. Delivery is synchronous when possible; a subscriber that is busy (its state
//! is borrowed further up the stack) returns `false` and the event stays queued for it, in
//! order, until the next flush (the workbench flushes after every input event, wake, timer
//! and command). Each `Changed` carries the buffer version after the edit, so a late
//! delivery can be recognised by subscribers that resynchronised in between (LSP didOpen).

use super::{DocId, DocStore};
use ferrum_text::TextEdit;
use std::collections::VecDeque;
use crate::host::HostPath;
use std::rc::Rc;

/// Who changed a document (diagnostics, un-preview policy, tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOrigin {
    /// Typing / editing commands in the focused editor.
    User,
    /// A workbench command acting on a document (not the focused editor's typing path).
    Command,
    /// Edits computed by a language server.
    Lsp,
    /// Search: Replace.
    Search,
    /// Source control (revert hunk).
    Scm,
    /// Save pipeline `will_save` transforms (format on save, trim, final newline).
    SaveHook,
    /// Contents re-read from disk (external change, conflict resolution).
    Reload,
    /// Refresh of a virtual (non-file) document.
    Virtual,
    /// Ops of another collaboration participant integrated into a shared document:
    /// on the host they are edits like any other (journal, language
    /// servers, autosave); never through `apply_edits`.
    Remote,
}

/// Edits applied to one document.
#[derive(Debug)]
pub struct DocChange {
    pub doc: DocId,
    /// Sequential edits in application order (tree-sitter points, pre-edit LSP positions).
    pub edits: Vec<TextEdit>,
    /// `Buffer::version()` right after these edits.
    pub version: u64,
    pub origin: EditOrigin,
}

#[derive(Clone, Debug)]
pub enum DocEvent {
    /// A document finished loading (or was created ready).
    Opened(DocId),
    Changed(Rc<DocChange>),
    Saved(DocId),
    /// The document was dropped (no views left / merged into another one).
    Closed { doc: DocId, path: Option<HostPath> },
    /// The file behind an open document moved (explorer rename/move, LSP resource op,
    /// Save As). The document is already bound to `new`.
    Renamed { doc: DocId, old: HostPath, new: HostPath },
    /// The file behind an open document was deleted; the buffer stays open.
    Deleted { doc: DocId, path: HostPath },
}

impl DocEvent {
    pub fn doc(&self) -> DocId {
        match self {
            DocEvent::Opened(d) | DocEvent::Saved(d) => *d,
            DocEvent::Changed(c) => c.doc,
            DocEvent::Closed { doc, .. } | DocEvent::Renamed { doc, .. } | DocEvent::Deleted { doc, .. } => *doc,
        }
    }
}

/// A document event listener (LSP sync, git gutter, ...). Implementations keep their
/// state behind interior mutability and must not call back into the workbench.
pub trait DocSubscriber {
    fn id(&self) -> &'static str;
    /// Handle `ev`. Return `false` if the subscriber is busy right now (its state is
    /// borrowed further up the stack): the event is kept and retried, in order.
    fn on_event(&self, docs: &DocStore, ev: &DocEvent) -> bool;
}

struct Sub {
    s: Rc<dyn DocSubscriber>,
    queue: VecDeque<DocEvent>,
}

#[derive(Default)]
pub struct DocBus {
    subs: Vec<Sub>,
    /// Record published events in `log` (scripted test mode only).
    pub record: bool,
    /// Published events (scripted tests: `dump-state` → `/docEvents`), capped.
    pub log: VecDeque<String>,
}

impl DocBus {
    pub fn subscribe(&mut self, s: Rc<dyn DocSubscriber>) {
        self.subs.push(Sub { s, queue: VecDeque::new() });
    }

    /// Queue `ev` for every subscriber (call [`DocBus::flush`] afterwards).
    pub fn publish(&mut self, ev: DocEvent) {
        if self.record {
            self.record_label(&ev);
        }
        for s in &mut self.subs {
            s.queue.push_back(ev.clone());
        }
    }

    fn record_label(&mut self, ev: &DocEvent) {
        let label = match ev {
            DocEvent::Opened(d) => format!("opened {d}"),
            DocEvent::Changed(c) => format!("changed {} v{} {:?}", c.doc, c.version, c.origin),
            DocEvent::Saved(d) => format!("saved {d}"),
            DocEvent::Closed { doc, .. } => format!("closed {doc}"),
            DocEvent::Renamed { doc, old, new } => format!("renamed {doc} {} -> {}", old.display(), new.display()),
            DocEvent::Deleted { doc, path } => format!("deleted {doc} {}", path.display()),
        };
        self.log.push_back(label);
        if self.log.len() > 200 {
            self.log.pop_front();
        }
    }

    /// Deliver queued events. Returns true if nothing is left queued.
    pub fn flush(&mut self, docs: &DocStore) -> bool {
        let mut idle = true;
        for s in &mut self.subs {
            while let Some(ev) = s.queue.front() {
                if !s.s.on_event(docs, ev) {
                    idle = false;
                    break;
                }
                s.queue.pop_front();
            }
        }
        idle
    }

    pub fn pending(&self) -> usize {
        self.subs.iter().map(|s| s.queue.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Rec {
        seen: RefCell<Vec<String>>,
        busy: RefCell<bool>,
    }

    impl DocSubscriber for Rec {
        fn id(&self) -> &'static str {
            "rec"
        }
        fn on_event(&self, _docs: &DocStore, ev: &DocEvent) -> bool {
            if *self.busy.borrow() {
                return false;
            }
            self.seen.borrow_mut().push(format!("{}", ev.doc()));
            true
        }
    }

    #[test]
    fn busy_subscribers_keep_order_and_others_are_not_blocked() {
        let docs = DocStore::new(std::sync::Arc::new(|| {}));
        let a = Rc::new(Rec { seen: RefCell::new(vec![]), busy: RefCell::new(true) });
        let b = Rc::new(Rec { seen: RefCell::new(vec![]), busy: RefCell::new(false) });
        let mut bus = DocBus::default();
        bus.subscribe(a.clone());
        bus.subscribe(b.clone());
        bus.publish(DocEvent::Opened(1));
        bus.publish(DocEvent::Saved(2));
        assert!(!bus.flush(&docs));
        assert_eq!(*b.seen.borrow(), vec!["1", "2"]);
        assert!(a.seen.borrow().is_empty());
        *a.busy.borrow_mut() = false;
        bus.publish(DocEvent::Opened(3));
        assert!(bus.flush(&docs));
        assert_eq!(*a.seen.borrow(), vec!["1", "2", "3"]);
    }
}
