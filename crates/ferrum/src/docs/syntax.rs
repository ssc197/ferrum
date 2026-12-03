//! Background tree-sitter parsing, one worker thread per document.
//!
//! The UI sends (rope snapshot, edits, version) after every change; the worker
//! coalesces queued jobs, reparses incrementally and wakes the UI. The UI reads
//! highlights for the visible window with `try_lock` (never blocking typing) and keeps
//! painting cached spans while a parse is in flight.

use crate::workbench::Waker;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ferrum_syntax::{Edit, HighlightSpan, Language, ParseStatus, SyntaxState};
use ferrum_text::{Rope, TextEdit};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Documents a syntax tree is kept for besides the ones painted in the last frame: the
/// most recently painted (switching back to a recent tab shows its colours at once).
pub const KEEP_RECENT: usize = 4;

thread_local! {
    static PAINTED: std::cell::RefCell<Vec<crate::docs::DocId>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// An editor painted document `id` this frame (UI thread).
pub fn painted(id: crate::docs::DocId) {
    PAINTED.with(|p| {
        let mut p = p.borrow_mut();
        if !p.contains(&id) {
            p.push(id);
        }
    });
}

/// The documents painted since the last call (UI thread).
pub fn take_painted() -> Vec<crate::docs::DocId> {
    PAINTED.with(|p| std::mem::take(&mut *p.borrow_mut()))
}

pub struct Shared {
    pub state: SyntaxState,
    /// The text the current tree was parsed from.
    pub rope: Rope,
    /// Buffer version of `rope`.
    pub version: u64,
}

enum Job {
    Edit {
        rope: Rope,
        edits: Vec<Edit>,
        version: u64,
    },
    Language {
        lang: &'static Language,
        rope: Rope,
        version: u64,
    },
}

/// Handle owned by a `Document`. Dropping it stops the worker.
pub struct SyntaxHandle {
    shared: Arc<Mutex<Shared>>,
    tx: Option<Sender<Job>>,
    /// Bumped by the worker after each completed parse.
    generation: Arc<AtomicU64>,
    busy: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    /// The last completed parse found no grammar (components: the group was not loaded then).
    missed: Arc<AtomicBool>,
    /// The grammar groups of injected blocks the last parse found without a grammar (bits in the
    /// order of `components::grammars::GROUPS`).
    missed_fences: Arc<AtomicU8>,
}

fn fence_bit(g: ferrum_syntax::GrammarGroup) -> u8 {
    1 << crate::components::grammars::GROUPS.iter().position(|x| *x == g).unwrap_or(0)
}

pub fn to_edit(e: &TextEdit) -> Edit {
    Edit {
        start_byte: e.start_byte,
        old_end_byte: e.old_end_byte,
        new_end_byte: e.new_end_byte,
        start_point: (e.start_point.row, e.start_point.col),
        old_end_point: (e.old_end_point.row, e.old_end_point.col),
        new_end_point: (e.new_end_point.row, e.new_end_point.col),
    }
}

fn chunk_cb<'r>(rope: &'r Rope) -> impl FnMut(usize) -> &'r [u8] + 'r {
    move |off: usize| -> &'r [u8] {
        if off >= rope.len_bytes() {
            return &[];
        }
        let (chunk, start, _, _) = rope.chunk_at_byte(off);
        &chunk.as_bytes()[off - start..]
    }
}

impl SyntaxHandle {
    /// Start a worker and queue the initial full parse.
    pub fn spawn(lang: &'static Language, rope: Rope, version: u64, waker: Waker) -> SyntaxHandle {
        let mut state = SyntaxState::new(lang);
        state.set_timeout(Some(Duration::from_millis(400)));
        let cancel = state.cancel_flag();
        let shared = Arc::new(Mutex::new(Shared {
            state,
            rope: Rope::new(),
            version: u64::MAX,
        }));
        let (tx, rx) = unbounded();
        let generation = Arc::new(AtomicU64::new(0));
        let busy = Arc::new(AtomicBool::new(true));
        let missed = Arc::new(AtomicBool::new(false));
        let missed_fences = Arc::new(AtomicU8::new(0));
        {
            let (shared, generation, busy, missed) = (shared.clone(), generation.clone(), busy.clone(), missed.clone());
            let fences = missed_fences.clone();
            let spawned = std::thread::Builder::new()
                .name("ferrum-syntax".into())
                .spawn(move || worker(rx, shared, generation, busy, Missed { grammar: missed, fences }, waker));
            if let Err(e) = spawned {
                log::error!("cannot spawn syntax thread: {e}");
            }
        }
        let _ = tx.send(Job::Edit {
            rope,
            edits: Vec::new(),
            version,
        });
        SyntaxHandle {
            shared,
            tx: Some(tx),
            generation,
            busy,
            cancel,
            missed,
            missed_fences,
        }
    }

    pub fn edit(&self, rope: Rope, edits: &[TextEdit], version: u64) {
        if let Some(tx) = &self.tx {
            self.busy.store(true, Ordering::Release);
            let _ = tx.send(Job::Edit {
                rope,
                edits: edits.iter().map(to_edit).collect(),
                version,
            });
        }
    }

    pub fn set_language(&self, lang: &'static Language, rope: Rope, version: u64) {
        if let Some(tx) = &self.tx {
            self.busy.store(true, Ordering::Release);
            self.cancel.store(true, Ordering::Release);
            let _ = tx.send(Job::Language {
                lang,
                rope,
                version,
            });
        }
    }

    /// The last completed parse found no grammar.
    pub fn missed_grammar(&self) -> bool {
        self.missed.load(Ordering::Acquire)
    }

    /// The last completed parse found an injected block (a Markdown fence, an HTML script) of
    /// `group` without a grammar.
    pub fn missed_fence(&self, group: ferrum_syntax::GrammarGroup) -> bool {
        self.missed_fences.load(Ordering::Acquire) & fence_bit(group) != 0
    }

    /// [`missed_fence`](Self::missed_fence) for every group.
    pub fn missed_fences(&self) -> Vec<ferrum_syntax::GrammarGroup> {
        crate::components::grammars::GROUPS.into_iter().filter(|g| self.missed_fence(*g)).collect()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// A parse is queued or running.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Highlights for `range` if the tree matches buffer `version` and the worker is
    /// not holding the lock. `None` = use cached spans.
    pub fn highlights(&self, range: Range<usize>, version: u64) -> Option<Vec<HighlightSpan>> {
        let g = self.shared.try_lock().ok()?;
        if g.version != version || !g.state.has_tree() {
            return None;
        }
        let rope = g.rope.clone();
        let mut cb = chunk_cb(&rope);
        Some(g.state.highlights(range, &mut cb))
    }

    /// The version of the text the last completed tree was parsed from.
    pub fn parsed_version(&self) -> Option<u64> {
        self.shared.try_lock().ok().map(|g| g.version)
    }
}

impl Drop for SyntaxHandle {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.tx = None; // worker exits when the channel closes
    }
}

/// What the worker tells the handle about grammars it did not find.
struct Missed {
    grammar: Arc<AtomicBool>,
    fences: Arc<AtomicU8>,
}

fn worker(rx: Receiver<Job>, shared: Arc<Mutex<Shared>>, generation: Arc<AtomicU64>, busy: Arc<AtomicBool>, missed: Missed, waker: Waker) {
    // Only a marked thread may load a grammar library (components::grammars).
    crate::components::grammars::mark_worker_thread();
    while let Ok(first) = rx.recv() {
        // Coalesce everything queued: concatenate edits, keep the newest rope.
        let mut jobs = vec![first];
        while let Ok(j) = rx.try_recv() {
            jobs.push(j);
        }
        let mut rope = None;
        let mut version = 0;
        let mut edits: Vec<Edit> = Vec::new();
        let mut lang: Option<&'static Language> = None;
        for j in jobs {
            match j {
                Job::Edit {
                    rope: r,
                    edits: e,
                    version: v,
                } => {
                    rope = Some(r);
                    version = v;
                    edits.extend(e);
                }
                Job::Language {
                    lang: l,
                    rope: r,
                    version: v,
                } => {
                    lang = Some(l);
                    rope = Some(r);
                    version = v;
                    edits.clear();
                }
            }
        }
        let Some(rope) = rope else { continue };
        let t0 = std::time::Instant::now();
        let Ok(mut g) = shared.lock() else { return };
        if let Some(l) = lang {
            g.state.set_language(l);
        }
        let mut status;
        {
            let mut cb = chunk_cb(&rope);
            status = g.state.parse(&mut cb, &edits);
            // Interrupted by the time budget: resume (no new edits) unless more work arrived.
            while status == ParseStatus::Interrupted && rx.is_empty() {
                status = g.state.parse(&mut cb, &[]);
            }
        }
        g.rope = rope;
        g.version = version;
        let fences = g.state.missed_injections().into_iter().fold(0u8, |b, x| b | fence_bit(x));
        drop(g);
        missed.grammar.store(status == ParseStatus::NoGrammar, Ordering::Release);
        missed.fences.store(fences, Ordering::Release);
        if status == ParseStatus::Complete {
            log::debug!("syntax parse v{version} in {:?}", t0.elapsed());
        }
        if rx.is_empty() {
            busy.store(false, Ordering::Release);
        }
        generation.fetch_add(1, Ordering::AcqRel);
        waker();
    }
    // The handle is gone (document closed or parked): free the tree here and give the
    // pages back. A tree is freed into this thread's malloc arena, which glibc does not
    // shrink by itself: without the trim a parked document kept most of its tree's RSS.
    for _ in 0..50 {
        if Arc::strong_count(&shared) == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    drop(shared);
    ferrum_platform::process::trim_heap();
}
