//! `docs::diff::minimize`, the step that rewrites every non-typing edit (LSP, tools,
//! reloads) before it reaches the buffer: exactness fuzz (any difference between applying
//! the original edits and the minimised ones is data corruption) and the cost-model
//! bounds. Fuzz cases and scenarios ported from the second review.
//!
//! Seeds: FERRUM_PROPTEST_SEEDS (default 3000). Measurements: `--nocapture`.

use ferrum::docs::diff::{MAX_PIECES, minimize};
use ferrum_text::oplog::{Author, EditContext, GroupId, ToolKind};
use ferrum_text::{Bias, Buffer, Rope, TextEdit, map_offset};
use std::ops::Range;
use std::time::Instant;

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

const ATOMS: &[&str] = &[
    "a", "b", "c", " ", "  ", "\t", "\n", "\n", "é", "e\u{301}", "世", "😀", "\u{FEFF}", "\r\n", "\r", "x\n", "fn ", "{", "}", ";", "\u{200D}",
    "👍🏽", "\u{1F1EB}\u{1F1F7}", "\u{1F468}\u{200D}\u{1F469}", "a\u{302}",
];

fn atom(rng: &mut Rng) -> &'static str {
    ATOMS[rng.below(ATOMS.len())]
}

fn boundaries(s: &str) -> Vec<usize> {
    s.char_indices().map(|(i, _)| i).chain([s.len()]).collect()
}

/// Mutate `t` a little (so the replacement shares text with what it replaces).
fn mutate(rng: &mut Rng, t: &str) -> String {
    let mut t = t.to_string();
    for _ in 0..rng.below(5) {
        let b = boundaries(&t);
        match rng.below(5) {
            0 | 1 => {
                let at = b[rng.below(b.len())];
                t.insert_str(at, atom(rng));
            }
            2 if b.len() > 1 => {
                let i = rng.below(b.len() - 1);
                t.replace_range(b[i]..b[i + 1], "");
            }
            3 => t = t.replace('\n', if rng.below(2) == 0 { "\n  " } else { "\r\n" }),
            _ => {
                let at = b[rng.below(b.len())];
                t.insert(at, '\r');
            }
        }
    }
    if rng.below(8) == 0 {
        t = t.chars().rev().collect();
    }
    t
}

fn apply(text: &str, edits: &[(Range<usize>, String)]) -> Result<(String, Vec<TextEdit>), String> {
    let mut b = Buffer::from_str(text);
    let tes = b.try_edit(edits).map_err(|e| format!("{e:?}"))?;
    Ok((b.text(), tes))
}

/// The LSP mirror: apply TextEdits by (line, utf16 col) to a second buffer.
fn lsp_mirror(text: &str, tes: &[TextEdit]) -> String {
    let mut m = Buffer::from_str(text);
    for e in tes {
        let s = m.lsp_to_offset(e.start_lsp.0, e.start_lsp.1);
        let z = m.lsp_to_offset(e.old_end_lsp.0, e.old_end_lsp.1);
        assert_eq!((s, z), (e.start_byte, e.old_end_byte), "lsp positions disagree with byte positions: {e:?}");
        m.edit(&[(s..z, e.new_text.as_str())]);
    }
    m.text()
}

/// Grapheme cluster boundary by the engine's rules (mirrors `diff::is_cluster_boundary`
/// independently: next cluster boundaries from the start).
fn cluster_starts(s: &str) -> Vec<usize> {
    let mut v = vec![0];
    let mut i = 0;
    while i < s.len() {
        i = ferrum_text::chars::next_cluster_boundary(s, i);
        v.push(i);
    }
    v
}

fn check(text: &str, edits: &[(Range<usize>, String)], what: &str) -> usize {
    let base = Buffer::from_str(text);
    assert_eq!(base.text(), text, "{what}: test input must be a loaded buffer's text");
    let Ok((want, orig_tes)) = apply(text, edits) else { return 0 };
    let min = minimize(base.rope(), edits);
    let (got, tes) = apply(text, &min).unwrap_or_else(|e| panic!("{what}: minimised edits rejected ({e}):\n text {text:?}\n edits {edits:?}\n -> {min:?}"));
    assert_eq!(got, want, "{what}: TEXT DIFFERS\n text {text:?}\n edits {edits:?}\n min {min:?}");
    assert_eq!(lsp_mirror(text, &tes), want, "{what}: LSP mirror differs");
    // Offsets outside every original edit range map identically through both edit sets.
    for o in boundaries(text) {
        if edits.iter().all(|(r, _)| o < r.start || o > r.end) {
            for bias in [Bias::Left, Bias::Right] {
                assert_eq!(map_offset(o, &orig_tes, bias), map_offset(o, &tes, bias), "{what}: offset {o} outside every edit maps differently ({bias:?})\n edits {edits:?}\n min {min:?}");
            }
        }
    }
    // No piece starts or ends inside a grapheme cluster unless an edit given does.
    let clusters = cluster_starts(text);
    for (r, _) in &min {
        for o in [r.start, r.end] {
            let given = edits.iter().any(|(e, _)| e.start == o || e.end == o);
            // (The engine's forward and backward cluster walks disagree on degenerate
            // input such as a ZWJ before a flag: a boundary of either counts.)
            let backward = o >= text.len() || ferrum_text::chars::prev_cluster_boundary(text, ferrum_text::chars::next_cluster_boundary(text, o)) == o;
            assert!(given || clusters.binary_search(&o).is_ok() || backward, "{what}: piece boundary {o} splits a cluster\n text {text:?}\n edits {edits:?}\n min {min:?}");
        }
    }
    assert!(min.len() <= MAX_PIECES + edits.len(), "{what}: {} pieces", min.len());
    min.len()
}

fn seeds() -> u64 {
    std::env::var("FERRUM_PROPTEST_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000)
}

fn random_case(rng: &mut Rng) -> (String, Vec<(Range<usize>, String)>) {
    let mut text: String = (0..rng.below(60)).map(|_| atom(rng)).collect();
    if rng.below(3) == 0 {
        while text.ends_with('\n') {
            text.pop();
        }
    }
    let text = Buffer::from_str(&text).text();
    let b = boundaries(&text);
    let mut cuts: Vec<usize> = (0..rng.below(8)).map(|_| b[rng.below(b.len())]).collect();
    cuts.sort();
    let mut edits = Vec::new();
    let mut i = 0;
    while i < cuts.len() {
        let (s, e) = if i + 1 < cuts.len() && rng.below(3) != 0 { (cuts[i], cuts[i + 1]) } else { (cuts[i], cuts[i]) };
        i += if s == e { 1 } else { 2 };
        let old = &text[s..e];
        let t = match rng.below(6) {
            0 => String::new(),
            1 => old.to_string(),
            _ => mutate(rng, old),
        };
        edits.push((s..e, t));
        if rng.below(4) == 0 {
            edits.push((e..e, atom(rng).to_string()));
        }
        if rng.below(6) == 0 {
            edits.push((s..s, mutate(rng, "ab")));
        }
    }
    // The caller's order is arbitrary (servers do not sort).
    for k in (1..edits.len()).rev() {
        if rng.below(2) == 0 {
            let j = rng.below(k + 1);
            edits.swap(k, j);
        }
    }
    (text, edits)
}

#[test]
fn fuzz_small_random_edit_sets() {
    let mut rng = Rng(0x0BAD_5EED_1234_5678);
    let mut pieces = 0;
    for s in 0..seeds() * 4 {
        let (text, edits) = random_case(&mut rng);
        pieces += check(&text, &edits, &format!("seed {s}"));
    }
    println!("fuzz ok: {} cases, {pieces} minimised pieces", seeds() * 4);
}

#[test]
fn fuzz_whole_document_rewrites_with_unicode_boundaries() {
    let mut rng = Rng(0x1357_9BDF_2468_ACE0);
    for s in 0..seeds() {
        let lines: Vec<String> = (0..1 + rng.below(30)).map(|_| (0..rng.below(12)).map(|_| atom(&mut rng)).collect::<String>().replace(['\n', '\r'], "") + "\n").collect();
        let text: String = lines.concat();
        let new: String = lines.iter().map(|l| if rng.below(3) == 0 { mutate(&mut rng, l) } else { l.clone() }).collect();
        check(&text, &[(0..text.len(), new)], &format!("whole-doc {s}"));
    }
}

#[test]
fn long_lines_and_many_changed_lines_are_exact() {
    let long: String = "ab😀e\u{301}".repeat(3000);
    let text = format!("head\n{long}\ntail");
    let mut new_long = long.clone();
    new_long.insert(9, 'X');
    let at = new_long.char_indices().rev().nth(3).unwrap().0;
    new_long.insert(at, 'Y');
    check(&text, &[(0..text.len(), format!("head\n{new_long}\ntail\n"))], "long line");
    let text: String = (0..3000).map(|i| format!("line {i} 世界\n")).collect();
    let paired: String = (0..3000).map(|i| format!("Line {i} 世界!\n")).collect();
    check(&text, &[(0..text.len(), paired)], "3000 changed lines paired");
    let unequal: String = (0..2500).map(|i| format!("L{i}\n")).collect();
    check(&text, &[(0..text.len(), unequal)], "unequal counts");
    let text = "a\nb\nc";
    check(text, &[(0..5, "a\r\nB\r\nc".into())], "crlf");
    check(text, &[(0..5, "a\rb\rc\r".into())], "lone cr");
}

/// A combining mark changed on a base char: the piece covers the whole cluster.
#[test]
fn pieces_never_split_a_grapheme_cluster() {
    let text = "cafe\u{301} ok\n";
    let min = minimize(&Rope::from_str(text), &[(0..text.len(), "cafe\u{300} ok\n".into())]);
    assert_eq!(min, vec![(3..6, "e\u{300}".to_string())]);
    let text = "hi 👍🏽 x\n";
    let min = minimize(&Rope::from_str(text), &[(0..text.len(), "hi 👍🏿 x\n".into())]);
    assert_eq!(min.len(), 1);
    assert_eq!(&text[min[0].0.clone()], "👍🏽");
    let text = "flag \u{1F1EB}\u{1F1F7}\n";
    let min = minimize(&Rope::from_str(text), &[(0..text.len(), "flag \u{1F1EB}\u{1F1EA}\n".into())]);
    assert_eq!(&text[min[0].0.clone()], "\u{1F1EB}\u{1F1F7}");
}

/// Op log + attribution + history of a buffer after applying `min` to `text`.
fn cost(text: &str, min: &[(Range<usize>, String)]) -> (usize, usize, std::time::Duration) {
    let mut b = Buffer::from_str(text);
    let t = Instant::now();
    b.try_edit(min).unwrap();
    let el = t.elapsed();
    (b.op_log_stats().runs, b.op_log_stats().heap_bytes + b.attribution_stats().1 + b.history_bytes(), el)
}

/// Every line of a large file changed
/// beyond recognition used to minimise into ~14 pieces per line, overrunning the budget
/// and costing 27x the log of one replacement. Now nearly-everything-changed is one
/// replacement, the budget is honoured, and the result is still exact.
#[test]
fn everything_changed_is_one_replacement_within_budget() {
    let mut rng = Rng(42);
    let mk = |rng: &mut Rng, n: usize, w: usize| -> String { (0..n).map(|_| (0..w).map(|_| (b'a' + rng.below(3) as u8) as char).collect::<String>() + "\n").collect() };
    for (n, w) in [(20_000usize, 60usize), (100_000, 40), (4_000, 3_000)] {
        let text = mk(&mut rng, n, w);
        let new = mk(&mut rng, n, w);
        let rope = Rope::from_str(&text);
        let t0 = Instant::now();
        let min = minimize(&rope, &[(0..text.len(), new.clone())]);
        let el = t0.elapsed();
        let (runs, mem, apply) = cost(&text, &min);
        let (one_runs, one_mem, _) = cost(&text, &[(0..text.len(), new.clone())]);
        let mut b = Buffer::from_str(&text);
        b.try_edit(&min).unwrap();
        assert!(b.text() == new, "{n} lines x {w}: text differs");
        println!(
            "{n} lines x {w} chars ({} KB), all changed: minimize {el:?} -> {} pieces; apply {apply:?}; {runs} runs, {} KB (one replacement: {one_runs} runs, {} KB)",
            text.len() / 1024,
            min.len(),
            mem / 1024,
            one_mem / 1024
        );
        assert!(min.len() <= 8, "{} pieces", min.len());
        assert!(mem <= one_mem + (one_mem / 4), "{mem} B vs one replacement {one_mem} B");
    }
}

/// a reload where every integrity hash changed is a bounded number of per-line / merged
/// pieces, close to one replacement in memory.
#[test]
fn lockfile_reload_is_bounded() {
    let mut rng = Rng(7);
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let hash = |rng: &mut Rng| -> String { (0..88).map(|_| B64[rng.below(64)] as char).collect() };
    let n = 20_000;
    let old: String = (0..n).map(|i| format!("      \"pkg-{i}\": {{ \"integrity\": \"sha512-{}\" }},\n", hash(&mut rng))).collect();
    let new: String = (0..n).map(|i| format!("      \"pkg-{i}\": {{ \"integrity\": \"sha512-{}\" }},\n", hash(&mut rng))).collect();
    let t0 = Instant::now();
    let min = minimize(&Rope::from_str(&old), &[(0..old.len(), new.clone())]);
    let el = t0.elapsed();
    let (runs, mem, apply) = cost(&old, &min);
    let (_, one_mem, _) = cost(&old, &[(0..old.len(), new.clone())]);
    let mut b = Buffer::from_str(&old);
    b.try_edit(&min).unwrap();
    assert_eq!(b.text(), new);
    println!("lockfile {} KB, {n} hashes changed: minimize {el:?} -> {} pieces; apply {apply:?}; {runs} runs, {} KB (one replacement {} KB)", old.len() / 1024, min.len(), mem / 1024, one_mem / 1024);
    assert!(min.len() <= MAX_PIECES);
    assert!(mem <= 2 * one_mem, "{mem} B vs one replacement {one_mem} B");
}

/// `format_on_save_whole_document_replies`, +7.2 MB / 35k runs on the
/// first reformat): the first whole-document reply that changes every line is bounded,
/// and each later reply that changes one line stays tiny.
#[test]
fn format_on_save_replies_are_bounded() {
    let text: String = (0..5000).map(|i| format!("\tlet  value_{i} = compute( {i} ) ;  // keep {i}\n")).collect();
    let mut b = Buffer::from_str(&text);
    let mem = |b: &Buffer| b.op_log_stats().heap_bytes + b.attribution_stats().1 + b.history_bytes();
    let mut rng = Rng(5);
    let fmt = |s: &str| -> String { s.lines().map(|l| l.replace("  ", " ").replace("( ", "(").replace(" )", ")").replace(" ;", ";") + "\n").collect() };
    let mut per_save = Vec::new();
    for save in 0..20 {
        let row = rng.below(5000) as u32;
        let at = b.line_start(row) + 1;
        b.break_undo_group();
        b.edit(&[(at..at, format!("let  human_{save} = 1 ;\n\t"))]);
        let formatted = fmt(&b.text());
        let m0 = mem(&b);
        let r0 = b.op_log_stats().runs;
        let min = minimize(b.rope(), &[(0..b.len_bytes(), formatted.clone())]);
        b.break_undo_group();
        b.with_context(EditContext::new(Author::Tool(ToolKind::LspFormat), GroupId::fresh()), |b| b.edit(&min));
        assert_eq!(b.text(), formatted);
        per_save.push((min.len(), b.op_log_stats().runs - r0, mem(&b) as isize - m0 as isize));
    }
    println!("format-on-save (pieces, runs, bytes) per save: first {:?}, later {:?}", per_save[0], &per_save[1..4]);
    assert!(per_save[0].0 <= MAX_PIECES, "first reformat: {:?}", per_save[0]);
    assert!(per_save[0].2 < 3 << 20, "first reformat: {:?}", per_save[0]);
    for p in &per_save[1..] {
        assert!(p.0 <= 4 && p.2 < 4096, "a one-line reformat costs {p:?}");
    }
    assert!(b.ranges_of_author(Author::Human).iter().map(|r| r.len()).sum::<usize>() > 0);
}

/// "One line changed in a 5k-line file, whole-document reply" stays tiny (it was +321 B of
/// log per save before the cost model; it must not regress).
#[test]
fn one_line_changed_in_a_whole_document_reply_is_tiny() {
    let text: String = (0..5000).map(|i| format!("    let value_{i} = compute({i});\n")).collect();
    let mut b = Buffer::from_str(&text);
    let heap0 = b.op_log_stats().heap_bytes;
    let mut total = 0;
    for k in 0..20 {
        let row = 100 + k * 200;
        let new = b.text().replacen(&format!("compute({row});"), &format!("compute( {row} );"), 1);
        let min = minimize(b.rope(), &[(0..b.len_bytes(), new.clone())]);
        assert!(min.len() <= 2, "{min:?}");
        let h = b.op_log_stats().heap_bytes;
        b.break_undo_group();
        b.edit(&min);
        assert_eq!(b.text(), new);
        total += b.op_log_stats().heap_bytes - h;
    }
    println!("one line changed per whole-document reply: {} B of op log per save", (b.op_log_stats().heap_bytes - heap0) / 20);
    assert!(total / 20 < 1024, "{} B per save", total / 20);
}

/// Projection: 10k format-on-save cycles (a human edit, then a whole-document formatter
/// reply) on a 272 KB file, with a consumer flushing after each save.
/// `cargo test -p ferrum --release --test minimize ten_thousand -- --ignored --nocapture`
#[test]
#[ignore]
fn ten_thousand_format_on_save_cycles() {
    let text: String = (0..5000).map(|i| format!("    let value_{i} = compute({i}); // keep {i}\n")).collect();
    let mut b = Buffer::from_str(&text);
    struct Drop;
    impl ferrum_text::oplog::OpSink for Drop {
        fn committed(&mut self, _: ferrum_text::oplog::DocKey, _: &[ferrum_text::oplog::Op]) {}
    }
    b.set_op_sink(Some(Box::new(Drop)));
    let fmt = |s: &str| -> String { s.lines().map(|l| l.replace("  ", " ").replace("( ", "(").replace(" )", ")").replace(" ;", ";") + "\n").collect() };
    let mem = |b: &Buffer| (b.op_log_stats().heap_bytes, b.attribution_stats().1, b.history_bytes(), b.op_log_stats().runs);
    let mut rng = Rng(11);
    let t0 = Instant::now();
    for save in 1..=10_000 {
        let row = rng.below(5000) as u32;
        let at = b.line_start(row) + 4;
        b.break_undo_group();
        b.edit(&[(at..at, "  ")]); // the human mis-indents a line
        let min = minimize(b.rope(), &[(0..b.len_bytes(), fmt(&b.text()))]);
        b.break_undo_group();
        b.with_context(EditContext::new(Author::Tool(ToolKind::LspFormat), GroupId::fresh()), |b| b.edit(&min));
        b.flush_ops();
        if save % 2000 == 0 {
            let (log, attr, hist, runs) = mem(&b);
            println!("{save} saves: runs {runs}, op log {} KB, attribution {} KB, history {} KB ({:?})", log / 1024, attr / 1024, hist / 1024, t0.elapsed());
        }
    }
}

/// Revert of a formatter group after human edits on neighbouring lines.
#[test]
fn revert_minimised_formatter_group_after_neighbouring_human_edits() {
    let text: String = (0..200).map(|i| format!("let  v{i}=f( {i} ) ;\n")).collect();
    let mut b = Buffer::from_str(&text);
    let formatted: String = text.lines().map(|l| l.replace("  ", " ").replace("=", " = ").replace("( ", "(").replace(" )", ")").replace(" ;", ";") + "\n").collect();
    let min = minimize(b.rope(), &[(0..text.len(), formatted.clone())]);
    let g = GroupId::fresh();
    b.with_context(EditContext::new(Author::Tool(ToolKind::LspFormat), g), |b| b.edit(&min));
    assert_eq!(b.text(), formatted);
    let e10 = b.line_start(10) + b.line_len(10);
    b.break_undo_group();
    b.edit(&[(e10..e10, " // ten")]);
    let s11 = b.line_start(11);
    b.break_undo_group();
    b.edit(&[(s11..s11, "pub ")]);
    let s21 = b.line_start(21);
    b.break_undo_group();
    b.edit(&[(s21..s21, "let human = 1;\n")]);
    b.revert_group(g).unwrap();
    let mut want: Vec<String> = text.lines().map(|l| l.to_string()).collect();
    want[10].push_str(" // ten");
    want[11] = format!("pub {}", want[11]);
    want.insert(21, "let human = 1;".into());
    let want: String = want.iter().map(|l| format!("{l}\n")).collect();
    assert_eq!(b.text(), want);
}

/// The budget is honoured: a large input whose line diff and char diffs would take
/// seconds finishes within the budget plus linear work.
#[test]
fn budget_is_honoured_on_large_inputs() {
    let mut rng = Rng(9);
    // 50k lines, 30% changed by a few chars each (char diffs stay fine-grained).
    let text: String = (0..50_000).map(|i| format!("    item({i}, {});\n", rng.below(1000))).collect();
    let new: String = text.lines().map(|l| if rng.below(10) < 3 { format!("{}x\n", l.replace("item", "itm")) } else { format!("{l}\n") }).collect();
    let t0 = Instant::now();
    let min = minimize(&Rope::from_str(&text), &[(0..text.len(), new.clone())]);
    let el = t0.elapsed();
    let mut b = Buffer::from_str(&text);
    b.try_edit(&min).unwrap();
    assert_eq!(b.text(), new);
    println!("50k lines, 30% changed: minimize {el:?}, {} pieces", min.len());
    assert!(min.len() <= MAX_PIECES);
    // Generous: debug builds do the linear part slowly.
    assert!(el.as_millis() < if cfg!(debug_assertions) { 3000 } else { 400 }, "{el:?}");
}
