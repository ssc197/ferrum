//! Cost of the edit path per keystroke (time and allocations), checkpoint / restore and
//! undo / redo on a 64 KB and an 80 MB buffer. Ignored by default:
//! `cargo test -p ferrum-text --release --test oplog_bench -- --ignored --nocapture --test-threads 1`

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::time::{Duration, Instant};

use ferrum_text::commands::{self, EditConfig};
use ferrum_text::{Buffer, SelectionSet};

struct Counting;

thread_local! {
    static COUNT: Cell<usize> = const { Cell::new(0) };
    static BYTES: Cell<usize> = const { Cell::new(0) };
    /// Live heap bytes allocated by this thread.
    static LIVE: Cell<isize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        COUNT.try_with(|c| c.set(c.get() + 1)).ok();
        BYTES.try_with(|b| b.set(b.get() + l.size())).ok();
        LIVE.try_with(|b| b.set(b.get() + l.size() as isize)).ok();
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.try_with(|b| b.set(b.get() - l.size() as isize)).ok();
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        COUNT.try_with(|c| c.set(c.get() + 1)).ok();
        BYTES.try_with(|b| b.set(b.get() + n)).ok();
        LIVE.try_with(|b| b.set(b.get() + n as isize - l.size() as isize)).ok();
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn counts() -> (usize, usize) {
    (COUNT.with(Cell::get), BYTES.with(Cell::get))
}

fn generate(bytes: usize) -> String {
    let line = "    let value_é = compute(x, y) + 42; // 😀 comment text here\n";
    let mut s = String::with_capacity(bytes + line.len());
    while s.len() < bytes {
        s.push_str(line);
    }
    s
}

/// Per-keystroke cost of typing words (one undo step per word, like typing with pauses)
/// in the middle of a buffer of `size` bytes: (median ns, allocations, bytes) per key.
fn typing_cost(size: usize, keys: usize) -> (f64, f64, f64) {
    let mut b = Buffer::from_str(&generate(size));
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    let cfg = EditConfig::default();
    let mid = b.clip_offset(b.len_bytes() / 2);
    let mut sels = SelectionSet::cursor(mid);
    let word = b"lorem ";
    // warm up (amortised growth of the history / log structures)
    for i in 0..2000 {
        let ch = (word[i % word.len()] as char).to_string();
        commands::insert_text(&mut b, &mut sels, &ch, &cfg);
    }
    let mut times = Vec::with_capacity(keys);
    let (c0, b0) = counts();
    for i in 0..keys {
        let ch = ["l", "o", "r", "e", "m", " "][i % 6];
        if i % 6 == 0 {
            b.break_undo_group();
        }
        let t = Instant::now();
        commands::insert_text(&mut b, &mut sels, ch, &cfg);
        times.push(t.elapsed().as_nanos() as f64);
    }
    let (c1, b1) = counts();
    times.sort_by(|a, b| a.total_cmp(b));
    let n = keys as f64;
    (times[keys / 2], (c1 - c0) as f64 / n, (b1 - b0) as f64 / n)
}

/// Mean time of `f` over `n` runs.
fn mean(n: usize, mut f: impl FnMut()) -> Duration {
    let t = Instant::now();
    for _ in 0..n {
        f();
    }
    t.elapsed() / n as u32
}

#[test]
#[ignore]
fn keystroke_and_history_costs() {
    for (name, size) in [("64 KB", 64 * 1024), ("80 MB", 80 * 1024 * 1024)] {
        let (ns, allocs, bytes) = typing_cost(size, 30_000);
        println!("typing {name}: median {ns:.0} ns/key, {allocs:.2} allocs/key, {bytes:.1} bytes/key");
    }
    for (name, size) in [("64 KB", 64 * 1024), ("80 MB", 80 * 1024 * 1024)] {
        let mut b = Buffer::from_str(&generate(size));
        let mid = b.clip_offset(b.len_bytes() / 2);
        // history of 2000 single-char steps
        for i in 0..2000 {
            let o = mid + i;
            b.edit(&[(o..o, "z")]);
        }
        let cp_t = mean(2000, || {
            let _ = b.checkpoint();
        });
        let rs = mean(200, || {
            let cp = b.checkpoint();
            b.edit(&[(mid..mid, "RENAMED")]);
            b.restore(&cp).unwrap();
        });
        let undo = mean(1000, || {
            b.undo();
        });
        let redo = mean(1000, || {
            b.redo();
        });
        println!("{name}: checkpoint {cp_t:?}, edit+restore {rs:?}, undo {undo:?}, redo {redo:?}");
    }
    // An 80 MB paste: allocated bytes (copies of the text).
    let big = generate(80 * 1024 * 1024);
    let mut b = Buffer::from_str("x\n");
    let (_, b0) = counts();
    let t = Instant::now();
    b.edit(&[(1..1, big.as_str())]);
    let (_, b1) = counts();
    println!(
        "80 MB paste: {:?}, allocated {:.2}x the text",
        t.elapsed(),
        (b1 - b0) as f64 / big.len() as f64
    );
    let (_, b0) = counts();
    b.undo();
    b.redo();
    let (_, b1) = counts();
    println!("80 MB paste undo+redo: allocated {:.2}x the text", (b1 - b0) as f64 / big.len() as f64);
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// 1,000,000 simulated keystrokes of realistic typing into a 64 KB file: words and
/// spaces, newlines, backspace bursts, cursor moves, occasional pastes and undo / redo;
/// a pause (undo boundary) every one to three words. Reports the memory of the op log,
/// attribution map and undo tree.
#[test]
#[ignore]
fn million_keystrokes_memory() {
    const WORDS: &[&str] = &["let", "value", "compute", "self", "return", "match", "Some", "None", "x", "fn", "impl", "for", "in", "if", "else"];
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    let mut b = Buffer::from_str(&generate(64 * 1024));
    let cfg = EditConfig::default();
    let mut sels = SelectionSet::cursor(b.len_bytes() / 2);
    let live0 = LIVE.with(Cell::get);
    let rope0 = b.len_bytes();
    let (mut keys, mut words_since_pause, mut pause_at) = (0usize, 0, 1);
    let (mut undos, mut redos, mut pastes, mut moves) = (0, 0, 0, 0);
    let t = Instant::now();
    while keys < 1_000_000 {
        let r = rng.below(1000);
        if r < 5 {
            if let Some(u) = b.undo() {
                sels = u.selections.unwrap_or(sels);
                sels.clip(&b);
                undos += 1;
            }
            keys += 1;
        } else if r < 8 {
            if let Some(u) = b.redo() {
                sels = u.selections.unwrap_or(sels);
                sels.clip(&b);
                redos += 1;
            }
            keys += 1;
        } else if r < 10 {
            let text = "pasted line of code();\n".repeat(1 + rng.below(10));
            commands::paste(&mut b, &mut sels, &text, false);
            pastes += 1;
            keys += 1;
        } else if r < 40 {
            // cursor move (arrows / click): breaks the undo group like in the editor
            let o = b.clip_offset(rng.below(b.len_bytes()));
            sels = SelectionSet::cursor(o);
            moves += 1;
            keys += 1;
        } else if r < 120 {
            for _ in 0..1 + rng.below(4) {
                commands::backspace(&mut b, &mut sels, &cfg);
                keys += 1;
            }
        } else {
            let w = WORDS[rng.below(WORDS.len())];
            for ch in w.chars() {
                commands::insert_text(&mut b, &mut sels, ch.encode_utf8(&mut [0; 4]), &cfg);
                keys += 1;
            }
            let sep = if rng.below(8) == 0 { "\n" } else { " " };
            commands::insert_text(&mut b, &mut sels, sep, &cfg);
            keys += 1;
            words_since_pause += 1;
            if words_since_pause >= pause_at {
                b.break_undo_group();
                words_since_pause = 0;
                pause_at = 1 + rng.below(3);
            }
        }
    }
    let elapsed = t.elapsed();
    b.flush_ops();
    let live = (LIVE.with(Cell::get) - live0) as f64;
    let st = b.op_log_stats();
    let (segs, attr_heap) = b.attribution_stats();
    let hist = b.history_bytes();
    let rope_growth = b.len_bytes() as f64 - rope0 as f64;
    println!("{keys} keystrokes in {elapsed:?} ({undos} undo, {redos} redo, {pastes} pastes, {moves} moves); text grew {rope_growth} bytes");
    println!(
        "op log: {} runs ({:.1} keys/run), {} units, text {} B, heap {} B ({:.2} B/key)",
        st.runs,
        keys as f64 / st.runs as f64,
        st.units,
        st.text_bytes,
        st.heap_bytes,
        st.heap_bytes as f64 / keys as f64
    );
    println!("attribution: {segs} segments, heap {attr_heap} B ({:.2} B/key)", attr_heap as f64 / keys as f64);
    println!("undo tree: {} nodes, budget bytes {hist} ({:.2} B/key)", b.undo_nodes().len(), hist as f64 / keys as f64);
    println!(
        "live heap growth of the whole buffer (rope included): {:.1} MB, {:.2} B/key; minus text growth {:.2} B/key",
        live / 1e6,
        live / keys as f64,
        (live - rope_growth) / keys as f64
    );
}

/// Reverting an early group after many later runs. A scan of every later
/// run would be quadratic (4 ms after 3k later runs, 0.5 s after 29k, 133.6 s after 290k).
#[test]
#[ignore]
fn revert_cost_after_many_later_runs() {
    use ferrum_text::oplog::{AgentId, Author, EditContext, GroupId};
    for (footprint, later) in [(1usize, 3_000usize), (1, 29_000), (1, 290_000), (2_000, 29_000), (2_000, 290_000)] {
        let line = "let value = compute(x);\n";
        let mut b = Buffer::from_str(&line.repeat(5_000));
        let g = GroupId::fresh();
        // The group: `footprint` replacements spread over the first half of the file.
        b.with_context(EditContext::new(Author::Agent(AgentId(1)), g), |b| {
            let edits: Vec<_> = (0..footprint).map(|i| {
                let at = i * (line.len() * 2500 / footprint.max(1)) + 4;
                (at..at + 5, "VALUE")
            }).collect();
            b.edit(&edits);
        });
        // Later runs: single-char edits at scattered positions, each its own run.
        let n = b.len_bytes();
        let mut x: u64 = 12345;
        for _ in 0..later {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let at = b.clip_offset((x % n as u64) as usize);
            if x.is_multiple_of(3) && at < b.len_bytes() {
                let end = commands::next_boundary(&b, at);
                b.edit(&[(at..end, "")]);
            } else {
                b.edit(&[(at..at, "q")]);
            }
        }
        let runs = b.op_log_stats().runs;
        let t = Instant::now();
        let r = b.revert_group(g);
        let el = t.elapsed();
        println!(
            "revert: group of {footprint} replacements, {later} later edits ({runs} runs): {:.1} ms ({})",
            el.as_secs_f64() * 1e3,
            match &r { Ok(_) => "ok".to_string(), Err(e) => format!("{e}") }
        );
    }
}

/// 100 cursors x 10k keystrokes (before: 1M runs, 101.7 MB log + 37.8 MB
/// attribution, undo of the transaction 1.75 s).
#[test]
#[ignore]
fn multi_cursor_typing_cost() {
    use ferrum_text::{Selection, SelectionSet};
    let (cursors, keys) = (100usize, 10_000usize);
    let line = "fn f() {}\n";
    let mut b = Buffer::from_str(&line.repeat(cursors));
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    b.set_undo_budget(usize::MAX / 2);
    let mut s = SelectionSet::from_vec((0..cursors).map(|i| Selection::cursor(i * line.len() + 8)).collect(), 0);
    let cfg = EditConfig::default();
    let live0 = LIVE.with(|l| l.get());
    let t = Instant::now();
    for k in 0..keys {
        let ch = (b'a' + (k % 26) as u8) as char;
        commands::insert_text(&mut b, &mut s, &ch.to_string(), &cfg);
    }
    let typing = t.elapsed();
    b.flush_ops();
    let live = LIVE.with(|l| l.get()) - live0;
    let st = b.op_log_stats();
    let (segs, _) = b.attribution_stats();
    let t = Instant::now();
    b.undo();
    let undo = t.elapsed();
    println!(
        "multi-cursor {cursors} x {keys}: {} runs, log heap {:.1} MB, {segs} attribution segments, live heap +{:.1} MB, typing {:.2} us/keystroke/cursor, undo {:.1} ms",
        st.runs,
        st.heap_bytes as f64 / 1e6,
        live as f64 / 1e6,
        typing.as_secs_f64() * 1e6 / (cursors * keys) as f64,
        undo.as_secs_f64() * 1e3
    );
}
