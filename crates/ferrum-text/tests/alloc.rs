//! Allocation budget of per-keystroke operations on huge lines / documents
//! (and E for search). Uses a counting global allocator; each
//! test counts only its own thread's allocations.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use ferrum_text::commands::{self as c, EditConfig};
use ferrum_text::{Buffer, Finder, SearchOptions, Selection, SelectionSet};

struct Counting;

thread_local! {
    static BYTES: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        BYTES.try_with(|b| b.set(b.get() + l.size())).ok();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        BYTES.try_with(|b| b.set(b.get() + n)).ok();
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn allocated<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let before = BYTES.with(Cell::get);
    let r = f();
    (r, BYTES.with(Cell::get) - before)
}

const BIG: usize = 8 << 20;
/// Far below one copy of the long line.
const BUDGET: usize = 256 << 10;

#[test]
fn keystrokes_on_a_huge_line_do_not_copy_it() {
    // short line, an 8 MiB line, short line
    let text = format!("  short\n    {}\nend", "ab\t".repeat(BIG / 3));
    let mut b = Buffer::from_str(&text);
    let cfg = EditConfig::default();
    let row1 = b.line_start(1);
    type Check<'a> = Box<dyn Fn(&mut Buffer, &mut SelectionSet) + 'a>;
    let checks: Vec<(&str, Check)> = vec![
        ("display_col_of", Box::new(|b, _| {
            b.display_col_of(row1 + 20);
        })),
        ("offset_at_display_col", Box::new(|b, _| {
            b.offset_at_display_col(1, 30);
        })),
        ("first_non_whitespace_col", Box::new(|b, _| {
            b.first_non_whitespace_col(1);
        })),
        ("move_down", Box::new(|b, s| c::move_down(b, s, false))),
        ("move_up", Box::new(|b, s| c::move_up(b, s, false))),
        ("move_line_start", Box::new(|b, s| c::move_line_start(b, s, false))),
        ("newline", Box::new(|b, s| c::newline(b, s, &EditConfig::default()))),
        ("backspace", Box::new(move |b, s| c::backspace(b, s, &cfg))),
        ("delete_word_right", Box::new(c::delete_word_right)),
        ("delete_word_left", Box::new(c::delete_word_left)),
        ("toggle_line_comment", Box::new(|b, s| c::toggle_line_comment(b, s, "//"))),
    ];
    for (name, f) in checks {
        let mut s = SelectionSet::single(Selection::cursor(b.line_start(1) + 9));
        let ((), n) = allocated(|| f(&mut b, &mut s));
        assert!(n < BUDGET, "{name} allocated {n} bytes");
    }
}

#[test]
fn repeated_regex_search_materializes_once() {
    let text = "let x = 1;\n".repeat(BIG / 11);
    let b = Buffer::from_str(&text);
    let f = Finder::new(r"x = \d", SearchOptions { case_sensitive: true, whole_word: false, regex: true }).unwrap();
    let (_, first) = allocated(|| f.find_next(&b, 100));
    assert!(first >= text.len(), "expected one copy, got {first}");
    for from in [5_000, 1_000_000, text.len() - 3] {
        let (m, n) = allocated(|| f.find_next(&b, from));
        assert!(m.is_some());
        assert!(n < 4096, "find_next copied again ({n} bytes)");
        let (m, n) = allocated(|| f.find_prev(&b, from));
        assert!(m.is_some());
        assert!(n < 4096, "find_prev copied again ({n} bytes)");
    }
    let (_, n) = allocated(|| f.expand_replacement(&b, 4..9, "$0"));
    assert!(n < 4096, "expand_replacement copied again ({n} bytes)");
}

#[test]
fn literal_find_next_prev_are_local_on_big_documents() {
    let text = "lorem ipsum dolor\n".repeat(BIG / 18);
    let b = Buffer::from_str(&text);
    let f = Finder::new("dolor", SearchOptions::default()).unwrap();
    let mid = text.len() / 2;
    let (m, n) = allocated(|| f.find_next(&b, mid));
    assert!(m.is_some_and(|m| m.start >= mid && m.start < mid + 64));
    assert!(n < (4 << 20), "{n}");
    let (m, n) = allocated(|| f.find_prev(&b, mid));
    assert!(m.is_some_and(|m| m.start < mid && m.start + 64 > mid));
    assert!(n < (1 << 20), "find_prev scanned far ({n} bytes)");
}
