//! Regression tests for the op log: op text and run metadata bounded by the live document
//! and the undo budget, stable frontiers mid-burst, multi-cursor typing cost, line-break
//! normalisation. Each `defect_*` / bad-number test asserts the correct behaviour.

use ferrum_text::oplog::*;
use ferrum_text::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Op>>>);
impl OpSink for Collect {
    fn committed(&mut self, _d: DocKey, ops: &[Op]) {
        self.0.lock().unwrap().extend_from_slice(ops);
    }
}

/// Op log heap + attribution heap + undo history: what the op log costs in memory.
fn total_mem(b: &Buffer) -> usize {
    b.op_log_stats().heap_bytes + b.attribution_stats().1 + b.history_bytes()
}

// ------------------------------------------------------------------ op text

/// 200 x "paste 100 KB, undo" under a 1 MiB budget kept 20 MB of log text while
/// `history_bytes` said 1 MB. Now the text of an evicted undo node goes with it, and
/// `history_bytes` covers every byte of op text in memory.
#[test]
fn undone_text_is_released_with_its_undo_node() {
    for with_sink in [false, true] {
        let mut b = Buffer::from_str("start\n");
        let sink = Collect::default();
        if with_sink {
            b.set_op_sink(Some(Box::new(sink.clone())));
        }
        b.set_undo_budget(1 << 20);
        let mut rng = Rng(1);
        for i in 0..200 {
            let text: String = (0..100 * 1024).map(|_| (b'a' + rng.below(26) as u8) as char).collect();
            b.break_undo_group();
            b.edit(&[(0..0, text.as_str())]);
            b.undo();
            if with_sink && i % 10 == 9 {
                b.flush_ops();
            }
            let s = b.op_log_stats();
            assert!(s.text_bytes <= b.history_bytes(), "op text {} not accounted in history_bytes {}", s.text_bytes, b.history_bytes());
            assert!(s.text_bytes <= (1 << 20) + 11 * 100 * 1024, "iteration {i}: {} KB of op text under a 1 MiB budget", s.text_bytes / 1024);
            b.debug_check().unwrap();
        }
        b.flush_ops();
        assert_eq!(b.text(), "start\n");
        let s = b.op_log_stats();
        assert!(s.text_bytes <= 1 << 20, "{} KB of op text after delivery", s.text_bytes / 1024);
        assert_eq!((s.retained_runs, s.retained_bytes), (0, 0), "everything was delivered");
        if with_sink {
            let ops = sink.0.lock().unwrap().clone();
            assert_eq!(replay("start\n", &ops).unwrap().to_string(), b.text());
        }
    }
}

/// Text kept for a consumer that has not received it yet is counted in
/// `history_bytes` and released at delivery.
#[test]
fn undelivered_text_is_counted_then_released() {
    let mut b = Buffer::from_str("x\n");
    let sink = Collect::default();
    b.set_op_sink(Some(Box::new(sink.clone())));
    b.set_undo_budget(64 << 10);
    let big = "y".repeat(200 << 10);
    b.edit(&[(0..0, big.as_str())]);
    b.undo();
    b.break_undo_group();
    b.edit(&[(0..0, "z")]); // the paste is an off-path leaf over budget: evicted
    let s = b.op_log_stats();
    assert!(s.retained_bytes >= 200 << 10, "undelivered paste kept for the sink: {s:?}");
    assert!(b.history_bytes() >= s.retained_bytes, "retained text is counted");
    b.flush_ops();
    let s = b.op_log_stats();
    assert_eq!(s.retained_bytes, 0);
    assert!(s.text_bytes < 1024, "{s:?}");
    b.debug_check().unwrap();
    let ops = sink.0.lock().unwrap().clone();
    assert_eq!(replay("x\n", &ops).unwrap().to_string(), b.text());
}

// ------------------------------------------------------------------ run metadata

/// The log compacts runs nothing refers to any more.
#[test]
fn undo_redo_cycles_do_not_grow_the_log() {
    let mut b = Buffer::from_str("start\n");
    b.set_undo_budget(64 << 10);
    b.edit(&[(0..0, "x".repeat(10_000).as_str())]);
    let mut peak = 0;
    for i in 0..20_000 {
        b.undo();
        b.redo();
        if i % 1000 == 999 {
            peak = peak.max(total_mem(&b));
        }
    }
    let s = b.op_log_stats();
    b.debug_check().unwrap();
    assert!(s.text_bytes < 100 << 10);
    assert!(s.runs < 10_000, "{} runs after 40k inverse ops", s.runs);
    assert!(peak < 2 << 20, "op log + attribution + undo peaked at {} KB", peak / 1024);
    // Undo still works, attribution intact.
    b.undo();
    assert_eq!(b.text(), "start\n");
    b.redo();
    assert_eq!(b.attribution_at(0).and_then(|a| a.author()), Some(Author::Human));
}

/// A long random session (typing, backspace, multi-cursor bursts, agent edits, undo,
/// redo, reverts, checkpoints and restores, atomic holds) with a tiny undo budget and a
/// consumer attached: memory stays bounded by the live document plus the budget — it
/// does not grow with the session — and replaying the delivered ops is exact.
#[test]
fn long_session_memory_is_bounded_and_delivery_exact() {
    let base = "fn main() {\n    let x = 1;\n}\n".repeat(50);
    let mut b = Buffer::from_str(&base);
    let sink = Collect::default();
    b.set_op_sink(Some(Box::new(sink.clone())));
    b.set_undo_budget(16 << 10);
    let cfg = commands::EditConfig::default();
    let mut rng = Rng(0xD1);
    let mut s = SelectionSet::cursor(10);
    let groups: Vec<GroupId> = (0..4).map(|_| GroupId::fresh()).collect();
    let mut cps: Vec<Checkpoint> = Vec::new();
    let mut mid = 0;
    let steps = 60_000;
    for step in 0..steps {
        match rng.below(100) {
            0..=2 => s = SelectionSet::cursor(b.clip_offset(rng.below(b.len_bytes() + 1))),
            3..=5 => {
                b.undo();
            }
            6..=7 => {
                b.redo();
            }
            8 => {
                let g = groups[rng.below(groups.len())];
                let at = b.clip_offset(rng.below(b.len_bytes() + 1));
                b.with_context(EditContext::new(Author::Agent(AgentId(1)), g), |b| b.edit(&[(at..at, "agent();\n")]));
            }
            9 => {
                let g = groups[rng.below(groups.len())];
                let _ = b.revert_group(g);
            }
            10 => cps.push(b.checkpoint()),
            11 if !cps.is_empty() => {
                let cp = cps.swap_remove(rng.below(cps.len()));
                let before = b.text();
                if b.restore(&cp).is_err() {
                    assert_eq!(b.text(), before, "a refused restore changed the text");
                }
            }
            12 => {
                let cp = b.begin_atomic();
                commands::insert_text(&mut b, &mut s, "held", &cfg);
                if rng.below(2) == 0 {
                    b.commit(&cp);
                } else {
                    b.restore(&cp).unwrap();
                }
            }
            13 => {
                // A short multi-cursor burst over three lines.
                let n = b.len_lines().min(4);
                let mut m = SelectionSet::from_vec((0..n as u32).map(|r| Selection::cursor(b.line_start(r))).collect(), 0);
                for _ in 0..rng.below(6) {
                    commands::insert_text(&mut b, &mut m, "m", &cfg);
                }
            }
            14..=56 => commands::backspace(&mut b, &mut s, &cfg),
            57 => b.flush_ops(),
            _ => {
                let ch = (b'a' + rng.below(26) as u8) as char;
                commands::insert_text(&mut b, &mut s, &ch.to_string(), &cfg);
            }
        }
        s = SelectionSet::cursor(b.clip_offset(s.primary().head.min(b.len_bytes())));
        if cps.len() > 4 {
            cps.remove(0);
        }
        if step % 5000 == 4999 {
            b.flush_ops();
            b.debug_check().unwrap_or_else(|e| panic!("step {step}: {e}"));
            let mem = total_mem(&b);
            // Live document (its attribution segments reference live runs) + budget +
            // the compaction window and slack: a constant, not the session length.
            let bound = 64 * b.len_bytes() + 8 * b.undo_budget() + (4 << 20);
            let st = b.op_log_stats();
            println!(
                "step {step}: doc {} B, runs {}, attribution segs {}, log heap {} KB, attribution {} KB, history {} KB",
                b.len_bytes(),
                st.runs,
                b.attribution_stats().0,
                st.heap_bytes / 1024,
                b.attribution_stats().1 / 1024,
                b.history_bytes() / 1024
            );
            assert!(mem < bound, "step {step}: {mem} B of op log memory (bound {bound}); doc {} B, runs {}", b.len_bytes(), b.op_log_stats().runs);
            if step == steps / 2 - 1 {
                mid = mem;
            }
        }
    }
    b.flush_ops();
    let end = total_mem(&b);
    println!("long session: op log + attribution + undo {} KB at the midpoint, {} KB at the end; {} runs", mid / 1024, end / 1024, b.op_log_stats().runs);
    let ops = sink.0.lock().unwrap().clone();
    assert_eq!(replay(&base, &ops).unwrap().to_string(), b.text(), "replay of the delivered ops");
    let mut seen = std::collections::HashSet::new();
    assert!(ops.iter().all(|o| seen.insert(o.id)), "an op was delivered twice");
}

/// Compaction keeps the window of recent history; a restore across compacted ops
/// refuses (changing nothing), a revert of a group out of reach reports `Evicted`, and
/// recent history keeps working.
#[test]
fn compaction_reach_is_honest() {
    let mut b = Buffer::from_str("hello world\n");
    b.set_undo_budget(4 << 10);
    let old = GroupId::fresh();
    b.with_context(EditContext::new(Author::Agent(AgentId(7)), old), |b| b.edit(&[(0..0, "OLD ")]));
    let cp = b.checkpoint();
    b.break_undo_group();
    b.edit(&[(b.len_bytes()..b.len_bytes(), "tail")]);
    for _ in 0..10_000 {
        b.undo();
        b.redo();
    }
    b.debug_check().unwrap();
    assert!(b.op_log_stats().runs < 10_000, "compacted: {}", b.op_log_stats().runs);
    let before = b.text();
    assert_eq!(b.restore(&cp), Err(RestoreError::HistoryChanged));
    assert_eq!(b.text(), before);
    assert_eq!(b.revert_group(old), Err(RevertError::Evicted));
    assert_eq!(b.text(), before);
    // Attribution of the old group's text survives compaction.
    assert_eq!(b.ranges_of_group(old), vec![0..4]);
    assert_eq!(b.op_status(b.attribution_at(0).unwrap().op().unwrap()), OpStatus::Committed);
    // Recent history: a fresh group reverts, a fresh checkpoint restores.
    let g = GroupId::fresh();
    b.with_context(EditContext::new(Author::Agent(AgentId(8)), g), |b| b.edit(&[(0..0, "NEW ")]));
    let cp2 = b.checkpoint();
    b.break_undo_group();
    b.edit(&[(0..0, "zz")]);
    b.restore(&cp2).unwrap();
    assert_eq!(b.text(), format!("NEW {before}"));
    b.revert_group(g).unwrap();
    assert_eq!(b.text(), before);
    b.debug_check().unwrap();
    assert!(b.version_at(&Frontier::empty()).is_err(), "the base is out of reach");
}

/// Projection: an 8 h session at 100k keystrokes / h (typing bursts, backspace, cursor
/// jumps, frequent undo / redo, agent edits) with a consumer that flushes every ~1 s.
/// `cargo test -p ferrum-text --release --test oplog_bounds projection_eight_hour_session -- --ignored --nocapture`
#[test]
#[ignore]
fn projection_eight_hour_session() {
    // (budget, last backspace arm, backspaces per arm): a growing-document mix,
    // and one where deletes keep the document's size steady.
    for (budget, bs_hi, bs_n) in [(64usize << 20, 22usize, 1usize), (4 << 20, 22, 1), (64 << 20, 52, 9), (4 << 20, 52, 9)] {
        let text = "fn main() {\n    println!(\"hello\");\n}\n".repeat(2000);
        let mut b = Buffer::from_str(&text);
        b.set_undo_budget(budget);
        let sink = Collect::default();
        b.set_op_sink(Some(Box::new(sink.clone())));
        let cfg = commands::EditConfig::default();
        let mut rng = Rng(77);
        let mut s = SelectionSet::cursor(100);
        let agent = EditContext::new(Author::Agent(AgentId(1)), GroupId::fresh());
        let t0 = Instant::now();
        let (mut k, mut next) = (0usize, 100_000usize);
        while k < 800_000 {
            match rng.below(100) {
                0..=2 => s = SelectionSet::cursor(b.clip_offset(rng.below(b.len_bytes()))),
                3..=5 => {
                    b.undo();
                    s = SelectionSet::cursor(b.clip_offset(s.primary().head));
                }
                6..=7 => {
                    b.redo();
                    s = SelectionSet::cursor(b.clip_offset(s.primary().head));
                }
                8 => {
                    let at = b.clip_offset(rng.below(b.len_bytes()));
                    b.with_context(agent, |b| b.edit(&[(at..at, "agent_text();\n")]));
                    s = SelectionSet::cursor(b.clip_offset(s.primary().head));
                }
                x if (9..=bs_hi).contains(&x) => {
                    for _ in 0..bs_n {
                        commands::backspace(&mut b, &mut s, &cfg);
                    }
                    k += bs_n;
                }
                _ => {
                    for _ in 0..8 {
                        commands::insert_text(&mut b, &mut s, "x", &cfg);
                    }
                    commands::insert_text(&mut b, &mut s, " ", &cfg);
                    k += 9;
                }
            }
            if k % 30 < 9 {
                b.flush_ops(); // ~ the journal's 1 s timer at 100k keys / h
                sink.0.lock().unwrap().clear();
            }
            if k >= next {
                next += 100_000;
                let st = b.op_log_stats();
                println!(
                    "budget {} MiB, mix {bs_hi}/{bs_n}, {}k keys: doc {} KB, runs {}, op log {} KB (text {} KB), attribution {} KB ({} segs), history {} KB, total {} KB",
                    budget >> 20,
                    k / 1000,
                    b.len_bytes() / 1024,
                    st.runs,
                    st.heap_bytes / 1024,
                    st.text_bytes / 1024,
                    b.attribution_stats().1 / 1024,
                    b.attribution_stats().0,
                    b.history_bytes() / 1024,
                    total_mem(&b) / 1024
                );
            }
        }
        println!("  {:?}", t0.elapsed());
    }
}

// ------------------------------------------------------------------ frontiers mid-burst

/// A frontier taken mid multi-cursor burst names the document it
/// was taken at, however the burst continues.
#[test]
fn frontier_captured_mid_burst_is_a_stable_version() {
    let cfg = commands::EditConfig::default();
    let base = "one\ntwo\nthree\n";
    let mut b = Buffer::from_str(base);
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    let mut s = SelectionSet::from_vec(vec![Selection::cursor(3), Selection::cursor(7), Selection::cursor(13)], 0);
    let mut taken = Vec::new();
    for ch in ["a", "b", "c", "d", "e", "f"] {
        commands::insert_text(&mut b, &mut s, ch, &cfg);
        taken.push((b.frontier(), b.text()));
    }
    b.flush_ops();
    for (f, text) in &taken {
        assert_eq!(&b.version_at(f).unwrap().to_string(), text);
    }
    b.debug_check().unwrap();
}

// ------------------------------------------------------------------ multi-cursor typing

/// Multi-cursor typing finds the open run of each cursor in O(log cursors), and the
/// runs stay one per cursor; text and the replayed ops agree at 1000 cursors.
#[test]
fn many_cursor_burst_is_exact() {
    let cursors = 1000;
    let line = "fn f() {}\n";
    let base = line.repeat(cursors);
    let mut b = Buffer::from_str(&base);
    let sink = Collect::default();
    b.set_op_sink(Some(Box::new(sink.clone())));
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    let mut s = SelectionSet::from_vec((0..cursors).map(|i| Selection::cursor(i * line.len() + 8)).collect(), 0);
    let cfg = commands::EditConfig::default();
    for k in 0..40 {
        let ch = (b'a' + (k % 26) as u8) as char;
        commands::insert_text(&mut b, &mut s, &ch.to_string(), &cfg);
    }
    b.flush_ops();
    assert_eq!(b.op_log_stats().runs, cursors, "one run per cursor");
    let ops = sink.0.lock().unwrap().clone();
    assert_eq!(replay(&base, &ops).unwrap().to_string(), b.text());
    b.undo();
    assert_eq!(b.text(), base);
    b.debug_check().unwrap();
}

/// Measurement: `cargo test -p ferrum-text --release --test oplog_bounds cost_per_keystroke -- --ignored --nocapture`
#[test]
#[ignore]
fn cost_per_keystroke_at_100_and_1000_cursors() {
    for cursors in [100usize, 1000] {
        let line = "fn f() {}\n";
        let mut b = Buffer::from_str(&line.repeat(cursors));
        b.set_undo_merge_timeout(Duration::from_secs(3600));
        let mut s = SelectionSet::from_vec((0..cursors).map(|i| Selection::cursor(i * line.len() + 8)).collect(), 0);
        let cfg = commands::EditConfig::default();
        let keys = 200;
        let t0 = Instant::now();
        for k in 0..keys {
            let ch = (b'a' + (k % 26) as u8) as char;
            commands::insert_text(&mut b, &mut s, &ch.to_string(), &cfg);
        }
        let el = t0.elapsed();
        println!("{cursors} cursors: {:.1} us per keystroke ({:.2} us per cursor)", el.as_secs_f64() * 1e6 / keys as f64, el.as_secs_f64() * 1e6 / (keys * cursors) as f64);
    }
}

// ------------------------------------------------------------------

/// A "\r\r\n" file must not keep "\r\n" in the rope. Every line break — CRLF, lone
/// CR, LF — loads as "\n", so loading is a fixpoint and the rope never holds '\r'.
#[test]
fn every_line_break_loads_as_lf() {
    for (input, want, le, mixed) in [
        ("a\r\r\nb\r\n", "a\n\nb\n", LineEnding::Crlf, true),
        ("a\rb\rc", "a\nb\nc", LineEnding::Crlf, false),
        ("a\r\nb\nc\n", "a\nb\nc\n", LineEnding::Lf, true),
        ("x\r\r\r\n", "x\n\n\n", LineEnding::Crlf, true),
        ("\r", "\n", LineEnding::Crlf, false),
        ("no breaks", "no breaks", LineEnding::Lf, false),
    ] {
        let b = Buffer::from_str(input);
        assert_eq!(b.text(), want, "{input:?}");
        assert_eq!((b.line_ending(), b.had_mixed_line_endings()), (le, mixed), "{input:?}");
        assert!(!b.text().contains('\r'));
        assert_eq!(Buffer::from_str(&b.text()).text(), b.text(), "loading is a fixpoint");
        let (loaded, report) = decode_bytes_with_report(input.as_bytes().to_vec());
        assert_eq!((loaded.text.as_str(), report.mixed_line_endings), (want, mixed));
    }
}

/// Saving writes every line break with the detected ending, so a stray "\r\r\n" in a
/// CRLF file becomes two CRLF breaks and the saved file reloads to the same text.
#[test]
fn save_round_trip_of_stray_carriage_returns() {
    let dir = std::env::temp_dir().join(format!("ferrum-d11-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("cr.txt");
    std::fs::write(&p, b"one\r\r\ntwo\r\nthree\rfour\r\n").unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    assert_eq!(b.text(), "one\n\ntwo\nthree\nfour\n");
    assert!(b.had_mixed_line_endings());
    b.save().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"one\r\n\r\ntwo\r\nthree\r\nfour\r\n");
    let again = Buffer::from_file(&p).unwrap();
    assert_eq!(again.text(), b.text());
    assert!(!again.had_mixed_line_endings());
    std::fs::remove_dir_all(&dir).ok();
}
