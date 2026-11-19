//! Benchmark-style checks on a ~50 MB buffer. Ignored by default:
//! `cargo test -p ferrum-text --release --test bench -- --ignored --nocapture`

use std::time::{Duration, Instant};

use ferrum_text::commands::{self, EditConfig};
use ferrum_text::{Buffer, SearchOptions, SelectionSet, search};

fn generate(bytes: usize) -> String {
    let line = "    let value_é = compute(x, y) + 42; // 😀 comment text here\n";
    let mut s = String::with_capacity(bytes + line.len());
    while s.len() < bytes {
        s.push_str(line);
    }
    s
}

/// Average time of `n` random single-char edits + undo on a buffer of `size` bytes.
fn edit_cost(size: usize, n: usize) -> (Duration, Duration) {
    let mut b = Buffer::from_str(&generate(size));
    let mut x: u64 = 0x2545_F491_4F6C_DD1D;
    let len = b.len_bytes();
    let t = Instant::now();
    for _ in 0..n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let o = b.clip_offset((x as usize) % len);
        b.edit(&[(o..o, "z")]);
        let _ = b.offset_to_point(o);
        let _ = b.offset_to_lsp(o);
    }
    let edit = t.elapsed() / n as u32;
    let t = Instant::now();
    for _ in 0..n {
        b.undo();
    }
    let undo = t.elapsed() / n as u32;
    (edit, undo)
}

#[test]
#[ignore]
fn fifty_megabytes_stays_logarithmic() {
    let size = 50 * 1024 * 1024;
    let text = generate(size);
    let t = Instant::now();
    let mut b = Buffer::from_str(&text);
    println!("load {:?} ({} bytes, {} lines)", t.elapsed(), b.len_bytes(), b.len_lines());
    drop(text);

    let (small_edit, small_undo) = edit_cost(64 * 1024, 20_000);
    let (big_edit, big_undo) = edit_cost(size, 20_000);
    println!("edit+point+lsp: 64KB {small_edit:?}  50MB {big_edit:?}");
    println!("undo:           64KB {small_undo:?}  50MB {big_undo:?}");
    // 800x more text must not cost anywhere near 800x per edit.
    assert!(big_edit < small_edit * 12 + Duration::from_micros(20), "edit is not O(log n)");
    assert!(big_undo < small_undo * 12 + Duration::from_micros(20), "undo is not O(log n)");

    // multi-cursor typing in the middle of the big file
    let mid = b.clip_offset(b.len_bytes() / 2);
    let mut sels = SelectionSet::from_vec(
        (0..100).map(|i| ferrum_text::Selection::cursor(b.line_start(b.row_of(mid) + i))).collect(),
        0,
    );
    let t = Instant::now();
    for _ in 0..100 {
        commands::insert_text(&mut b, &mut sels, "x", &EditConfig::default());
    }
    println!("100 keystrokes x 100 cursors: {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(2));

    let t = Instant::now();
    let hits = search(&b, "compute", SearchOptions { case_sensitive: true, ..Default::default() }).unwrap();
    println!("literal search: {} hits in {:?}", hits.len(), t.elapsed());
    let t = Instant::now();
    let hits = search(&b, r"value_\w+ =", SearchOptions { regex: true, case_sensitive: true, ..Default::default() }).unwrap();
    println!("regex search: {} hits in {:?}", hits.len(), t.elapsed());

    let t = Instant::now();
    let row = b.max_row() / 3;
    for r in row..row + 1000 {
        let _ = b.line(r);
    }
    println!("1000 line reads: {:?}", t.elapsed());
    let t = Instant::now();
    let _ = b.matching_bracket(b.line_start(row) + 20);
    println!("bracket match: {:?}", t.elapsed());
}
