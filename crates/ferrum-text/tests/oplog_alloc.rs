//! The op log, attribution map and undo tree add no heap allocation per keystroke in
//! steady state (beyond amortised growth). Counts allocations of this thread only.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::Duration;

use ferrum_text::{Buffer, EditKind, SelectionSet};

struct Counting;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        COUNT.try_with(|c| c.set(c.get() + 1)).ok();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        COUNT.try_with(|c| c.set(c.get() + 1)).ok();
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn count<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let before = COUNT.with(Cell::get);
    let r = f();
    (r, COUNT.with(Cell::get) - before)
}

/// The edit path's own allocations per keystroke, which predate the op log: the
/// normalized edit list, the change list, the removed-text facts, the `TextEdit` vector
/// and its `new_text` (none for a deletion), and the "after" selections clone.
const EDIT_PATH_ALLOCS: usize = 6;

fn typing_allocs(text: &str, backspace: bool) -> f64 {
    let mut b = Buffer::from_str(text);
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    let mut at = b.clip_offset(b.len_bytes() / 2);
    let n = 20_000;
    let step = |b: &mut Buffer, at: &mut usize| {
        let before = SelectionSet::cursor(*at);
        if backspace {
            let s = b.clip_offset(*at - 1);
            b.edit_with_selections(&[(s..*at, "")], EditKind::Delete, &before);
            *at = s;
        } else {
            b.edit_with_selections(&[(*at..*at, "x")], EditKind::Insert, &before);
            *at += 1;
        }
        b.set_selections_after(&SelectionSet::cursor(*at));
    };
    for _ in 0..2_000 {
        step(&mut b, &mut at); // warm up
    }
    let ((), allocs) = count(|| {
        for _ in 0..n {
            step(&mut b, &mut at);
        }
    });
    // The two selection sets the loop itself builds per keystroke.
    let ((), control) = count(|| {
        for i in 0..n {
            std::hint::black_box((SelectionSet::cursor(i), SelectionSet::cursor(i + 1)));
        }
    });
    (allocs - control) as f64 / n as f64
}

#[test]
fn keystrokes_allocate_nothing_in_the_op_log() {
    let big = "let value = compute(x, y) + 42; // comment text here\n".repeat((8 << 20) / 53);
    for (name, text) in [("64 KB", big[..64 << 10].to_string()), ("8 MB", big.clone())] {
        for backspace in [false, true] {
            let per = typing_allocs(&text, backspace);
            let path = EDIT_PATH_ALLOCS - usize::from(backspace);
            println!("{name} {}: {per:.3} allocations per keystroke", if backspace { "backspace" } else { "typing" });
            // amortised growth of the log's vectors / arena adds well under 0.1 per key
            assert!(
                per <= path as f64 + 0.1,
                "{name} {}: {per:.3} allocations per keystroke (edit path alone: {path})",
                if backspace { "backspace" } else { "typing" }
            );
        }
    }
}
