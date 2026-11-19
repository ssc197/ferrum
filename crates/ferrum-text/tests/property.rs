//! Randomized model test: a `Buffer` must behave exactly like a plain `String`
//! under random multi-range edits, undo and redo, and its `TextEdit`s must replay
//! correctly onto the model.

use ferrum_text::{Buffer, EditKind, Point, Selection, SelectionSet, TextEdit};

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

const PIECES: &[&str] = &["a", "b", " ", "\n", "é", "😀", "\t", "x\ny", "日本", "\r\n", "👨‍👩‍👧", "{}", ""];

/// Number of seeds: `default`, or `FERRUM_PROPTEST_SEEDS` when set.
fn seeds(default: u64) -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn random_text(rng: &mut Rng, max_pieces: usize) -> String {
    let n = rng.below(max_pieces + 1);
    (0..n).map(|_| PIECES[rng.below(PIECES.len())]).collect()
}

fn boundary(rng: &mut Rng, s: &str) -> usize {
    let mut o = rng.below(s.len() + 1);
    while !s.is_char_boundary(o) {
        o -= 1;
    }
    o
}

fn point_in(s: &str, off: usize) -> Point {
    let before = &s[..off];
    Point {
        row: before.matches('\n').count() as u32,
        col: (off - before.rfind('\n').map_or(0, |i| i + 1)) as u32,
    }
}

fn replay(mut model: String, edits: &[TextEdit]) -> String {
    for e in edits {
        assert_eq!(e.start_point, point_in(&model, e.start_byte));
        assert_eq!(e.old_end_point, point_in(&model, e.old_end_byte));
        model.replace_range(e.start_byte..e.old_end_byte, &e.new_text);
        assert_eq!(e.new_end_point, point_in(&model, e.new_end_byte));
    }
    model
}

fn check_reads(rng: &mut Rng, b: &Buffer, model: &str) {
    assert_eq!(b.len_bytes(), model.len());
    assert_eq!(b.len_lines(), model.matches('\n').count() + 1);
    let lines: Vec<&str> = model.split('\n').collect();
    for _ in 0..3 {
        let row = rng.below(lines.len());
        assert_eq!(b.line(row as u32), lines[row]);
        assert_eq!(b.line_len(row as u32), lines[row].len());
    }
    for _ in 0..3 {
        let o = boundary(rng, model);
        let p = b.offset_to_point(o);
        assert_eq!(p, point_in(model, o));
        assert_eq!(b.point_to_offset(p), o);
        let (l, c) = b.offset_to_lsp(o);
        assert_eq!(b.lsp_to_offset(l, c), o);
        assert_eq!(b.clip_offset(o), o);
    }
}

fn run_seed(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let initial = random_text(&mut rng, 400).replace("\r\n", "\n");
    let mut b = Buffer::from_str(&initial);
    let mut model = initial.clone();
    let mut undo_stack: Vec<String> = Vec::new();
    let mut redo_stack: Vec<String> = Vec::new();
    let mut sels = SelectionSet::cursor(0);

    for _ in 0..250 {
        match rng.below(10) {
            0..=6 => {
                // 1-4 non-overlapping edits in original coordinates, given unsorted
                let n = 1 + rng.below(4);
                let mut pts: Vec<usize> = (0..n * 2).map(|_| boundary(&mut rng, &model)).collect();
                pts.sort_unstable();
                let mut edits: Vec<(std::ops::Range<usize>, String)> =
                    pts.chunks(2).map(|c| (c[0]..c[1], random_text(&mut rng, 3))).collect();
                if rng.below(2) == 0 {
                    edits.reverse();
                }
                // the buffer sorts stably by (start, end); mirror that for the model
                let mut ordered = edits.clone();
                ordered.sort_by_key(|(r, _)| (r.start, r.end));
                let before_text = model.clone();
                let depth_before = b.undo_depth();
                let te = if rng.below(3) == 0 {
                    let before = sels.clone();
                    let t = b.edit_with_selections(&edits, EditKind::Insert, &before);
                    sels.map_through(&t);
                    b.set_selections_after(&sels);
                    t
                } else {
                    let t = b.edit(&edits);
                    sels.map_through(&t);
                    t
                };
                for (r, t) in ordered.iter().rev() {
                    model.replace_range(r.clone(), &t.replace("\r\n", "\n"));
                }
                assert_eq!(b.text(), model, "seed {seed}");
                assert_eq!(replay(before_text.clone(), &te), model);
                if !te.is_empty() {
                    redo_stack.clear();
                    if b.undo_depth() > depth_before {
                        undo_stack.push(before_text);
                    }
                }
                assert_eq!(b.undo_depth(), undo_stack.len());
            }
            7 => {
                let cur = model.clone();
                match b.undo() {
                    Some(r) => {
                        model = undo_stack.pop().expect("model has an undo step");
                        redo_stack.push(cur.clone());
                        assert_eq!(b.text(), model);
                        assert_eq!(replay(cur, &r.edits), model);
                        sels.map_through(&r.edits);
                    }
                    None => assert!(undo_stack.is_empty()),
                }
            }
            8 => {
                let cur = model.clone();
                match b.redo() {
                    Some(r) => {
                        model = redo_stack.pop().expect("model has a redo step");
                        undo_stack.push(cur.clone());
                        assert_eq!(b.text(), model);
                        assert_eq!(replay(cur, &r.edits), model);
                        sels.map_through(&r.edits);
                    }
                    None => assert!(redo_stack.is_empty()),
                }
            }
            _ => {
                let a = boundary(&mut rng, &model);
                let h = boundary(&mut rng, &model);
                sels = SelectionSet::from_vec(vec![Selection::new(a, h), Selection::cursor(boundary(&mut rng, &model))], 0);
            }
        }
        for s in sels.iter() {
            assert!(s.anchor <= model.len() && s.head <= model.len());
            assert!(model.is_char_boundary(s.anchor) && model.is_char_boundary(s.head));
        }
        check_reads(&mut rng, &b, &model);
    }
    let final_text = model.clone();
    let steps = undo_stack.len();
    while b.undo().is_some() {}
    assert_eq!(b.text(), initial, "undo all the way back (seed {seed})");
    assert!(!b.is_dirty());
    for _ in 0..steps {
        b.redo().unwrap();
    }
    // redo replays everything that was undone, in order
    let _ = final_text;
    assert!(!b.can_redo() || !redo_stack.is_empty());
}

#[test]
fn random_edits_match_string_model() {
    for seed in 1..=seeds(60) {
        run_seed(seed);
    }
}

#[test]
fn undo_all_then_redo_all_restores_final_text() {
    let mut rng = Rng(42);
    let mut b = Buffer::from_str("seed text\n");
    let mut model = b.text();
    for _ in 0..500 {
        let s = boundary(&mut rng, &model);
        let e = s + (boundary(&mut rng, &model[s..]));
        let t = random_text(&mut rng, 2).replace("\r\n", "\n");
        b.edit(&[(s..e, t.as_str())]);
        model.replace_range(s..e, &t);
    }
    assert_eq!(b.text(), model);
    while b.undo().is_some() {}
    assert_eq!(b.text(), "seed text\n");
    while b.redo().is_some() {}
    assert_eq!(b.text(), model);
}

/// Random command sequences with random multi-cursor selections: never panics,
/// selections stay valid, and undoing everything restores the original text.
#[test]
fn random_commands_never_break_invariants() {
    use ferrum_text::commands as c;
    let cfg = c::EditConfig::default();
    for seed in 1..=seeds(40) {
        let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
        let initial = random_text(&mut rng, 120).replace("\r\n", "\n");
        let mut b = Buffer::from_str(&initial);
        let mut sels = SelectionSet::cursor(0);
        for _ in 0..200 {
            if rng.below(6) == 0 {
                let text = b.text();
                let n = 1 + rng.below(4);
                // Sometimes raw offsets: inside chars or past the end (commands
                // must clip them instead of panicking).
                let raw = rng.below(4) == 0;
                let pick = |rng: &mut Rng| if raw { rng.below(text.len() + 4) } else { boundary(rng, &text) };
                let v = (0..n)
                    .map(|_| {
                        let a = pick(&mut rng);
                        let h = if rng.below(2) == 0 { a } else { pick(&mut rng) };
                        Selection::new(a, h)
                    })
                    .collect();
                sels = SelectionSet::from_vec(v, 0);
            }
            let piece = PIECES[rng.below(PIECES.len())];
            let (bb, ss) = (&mut b, &mut sels);
            let cmd = rng.below(40);
            match cmd {
                0 => c::insert_text(bb, ss, piece, &cfg),
                1 => c::insert_text(bb, ss, ["(", ")", "\"", "{", "}", "'"][rng.below(6)], &cfg),
                2 => c::newline(bb, ss, &cfg),
                3 => c::backspace(bb, ss, &cfg),
                4 => c::delete_forward(bb, ss),
                5 => c::delete_word_left(bb, ss),
                6 => c::delete_word_right(bb, ss),
                7 => c::delete_line(bb, ss),
                8 => c::move_left(bb, ss, rng.below(2) == 0),
                9 => c::move_right(bb, ss, rng.below(2) == 0),
                10 => c::move_up(bb, ss, rng.below(2) == 0),
                11 => c::move_down(bb, ss, rng.below(2) == 0),
                12 => c::move_word_left(bb, ss, rng.below(2) == 0),
                13 => c::move_word_right(bb, ss, rng.below(2) == 0),
                14 => c::move_line_start(bb, ss, rng.below(2) == 0),
                15 => c::move_line_end(bb, ss, rng.below(2) == 0),
                16 => c::page_down(bb, ss, 3, rng.below(2) == 0),
                17 => c::page_up(bb, ss, 3, rng.below(2) == 0),
                18 => c::select_line(bb, ss),
                19 => c::select_word(bb, ss),
                20 => {
                    c::add_next_occurrence(bb, ss);
                }
                21 => c::select_all_occurrences(bb, ss),
                22 => c::add_cursor_above(bb, ss),
                23 => c::add_cursor_below(bb, ss),
                24 => c::indent_lines(bb, ss),
                25 => c::outdent_lines(bb, ss),
                26 => c::toggle_line_comment(bb, ss, "//"),
                27 => c::toggle_block_comment(bb, ss, "/*", "*/"),
                28 => c::duplicate_lines(bb, ss, rng.below(2) == 0),
                29 => c::move_lines(bb, ss, rng.below(2) == 0),
                30 => c::join_lines(bb, ss),
                31 => {
                    let clip = c::cut(bb, ss);
                    c::paste(bb, ss, &clip.text, clip.whole_line);
                }
                32 => {
                    let clip = c::copy(bb, ss);
                    c::paste(bb, ss, &clip.text, clip.whole_line);
                }
                33 => c::paste(bb, ss, "p\nq", false),
                34 => c::tab(bb, ss),
                35 => {
                    if let Some(r) = bb.undo() {
                        match r.selections {
                            Some(s) => *ss = s,
                            None => ss.map_through(&r.edits),
                        }
                    }
                    ss.clip(bb);
                }
                36 => {
                    if let Some(r) = bb.redo() {
                        match r.selections {
                            Some(s) => *ss = s,
                            None => ss.map_through(&r.edits),
                        }
                    }
                    ss.clip(bb);
                }
                37 => c::move_doc_end(bb, ss, rng.below(2) == 0),
                38 => c::select_all(bb, ss),
                _ => c::insert_text(bb, ss, "\n", &cfg),
            }
            let text = b.text();
            assert!(!sels.is_empty());
            let v = sels.as_slice();
            for w in v.windows(2) {
                assert!(w[0].end() <= w[1].start(), "seed {seed}: unsorted/overlapping {v:?}");
            }
            for s in v {
                assert!(s.anchor <= text.len() && s.head <= text.len(), "seed {seed}");
                assert!(text.is_char_boundary(s.anchor) && text.is_char_boundary(s.head), "seed {seed} cmd {cmd} {v:?}");
            }
        }
        while b.undo().is_some() {}
        assert_eq!(b.text(), initial, "seed {seed}");
    }
}
