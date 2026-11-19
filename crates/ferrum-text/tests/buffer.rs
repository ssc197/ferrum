mod common;

use std::time::Duration;

use ferrum_text::{
    Buffer, EditKind, Encoding, IndentStyle, LineEnding, Point, Selection, SelectionSet, TextEdit,
    decode_bytes,
};

fn point_in(s: &str, off: usize) -> Point {
    let before = &s[..off];
    let row = before.matches('\n').count() as u32;
    let col = (off - before.rfind('\n').map_or(0, |i| i + 1)) as u32;
    Point { row, col }
}

fn lsp_in(s: &str, off: usize) -> (u32, u32) {
    let before = &s[..off];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    (before.matches('\n').count() as u32, before[line_start..].encode_utf16().count() as u32)
}

/// Feed `edits` sequentially into a String model, checking every coordinate
/// against the model's intermediate state. Returns the final model text.
pub fn replay(mut model: String, edits: &[TextEdit]) -> String {
    for e in edits {
        assert!(e.start_byte <= e.old_end_byte && e.old_end_byte <= model.len(), "{e:?}");
        assert_eq!(e.start_point, point_in(&model, e.start_byte));
        assert_eq!(e.old_end_point, point_in(&model, e.old_end_byte));
        assert_eq!(e.start_lsp, lsp_in(&model, e.start_byte));
        assert_eq!(e.old_end_lsp, lsp_in(&model, e.old_end_byte));
        assert_eq!(e.new_end_byte, e.start_byte + e.new_text.len());
        model.replace_range(e.start_byte..e.old_end_byte, &e.new_text);
        assert_eq!(e.new_end_point, point_in(&model, e.new_end_byte));
    }
    model
}

#[test]
fn read_api() {
    let b = Buffer::from_str("héllo\nwörld\n\nend");
    assert_eq!(b.len_lines(), 4);
    assert_eq!(b.line(1), "wörld");
    assert_eq!(b.line(2), "");
    assert_eq!(b.line(3), "end");
    assert_eq!(b.line(99), "end");
    assert_eq!(b.line_len(0), 6);
    assert_eq!(b.line_len(3), 3);
    assert_eq!(b.slice(1..3), "é");
    assert_eq!(b.slice(2..3), "é", "range ends are floored onto char boundaries");
    assert_eq!(b.chunks_in_range(0..b.len_bytes()).collect::<String>(), b.text());
    assert_eq!(b.chunk_at(7), &b.text()[7..]);
    assert_eq!(b.chunk_at(b.len_bytes()), "");
    assert_eq!(b.char_at(1), Some('é'));
    assert_eq!(b.char_before(3), Some('é'));
    let t = Buffer::from_str("a\n");
    assert_eq!(t.len_lines(), 2);
    assert_eq!(t.line(1), "");
    assert_eq!(Buffer::new().len_lines(), 1);
    assert_eq!(b.indent_of_line(0), "");
    let ind = Buffer::from_str("x\n \t y");
    assert_eq!(ind.indent_of_line(1), " \t ");
    assert_eq!(ind.first_non_whitespace_col(1), 3);
}

#[test]
fn points_and_clipping() {
    let b = Buffer::from_str("ab\nc😀d\n");
    assert_eq!(b.offset_to_point(0), Point::new(0, 0));
    assert_eq!(b.offset_to_point(2), Point::new(0, 2));
    assert_eq!(b.offset_to_point(3), Point::new(1, 0));
    assert_eq!(b.offset_to_point(8), Point::new(1, 5));
    assert_eq!(b.offset_to_point(1000), Point::new(2, 0));
    assert_eq!(b.point_to_offset(Point::new(1, 5)), 8);
    assert_eq!(b.point_to_offset(Point::new(1, 3)), 4, "clipped back onto the emoji start");
    assert_eq!(b.point_to_offset(Point::new(0, 50)), 2, "column clamps to line end");
    assert_eq!(b.point_to_offset(Point::new(50, 0)), b.len_bytes());
    assert_eq!(b.clip_offset(5), 4);
    assert_eq!(b.clip_offset_forward(5), 8);
    assert_eq!(b.clip_offset(999), b.len_bytes());
}

#[test]
fn utf16_lsp_conversions() {
    let b = Buffer::from_str("a😀b\néx\n");
    assert_eq!(b.offset_to_lsp(0), (0, 0));
    assert_eq!(b.offset_to_lsp(1), (0, 1));
    assert_eq!(b.offset_to_lsp(5), (0, 3));
    assert_eq!(b.offset_to_lsp(6), (0, 4));
    assert_eq!(b.offset_to_lsp(7), (1, 0));
    assert_eq!(b.offset_to_lsp(9), (1, 1));
    assert_eq!(b.lsp_to_offset(0, 3), 5);
    assert_eq!(b.lsp_to_offset(0, 2), 1, "inside a surrogate pair snaps to the char start");
    assert_eq!(b.lsp_to_offset(0, 100), 6, "clamped to end of line");
    assert_eq!(b.lsp_to_offset(1, 1), 9);
    assert_eq!(b.lsp_to_offset(9, 0), b.len_bytes());
    for off in [0, 1, 5, 6, 7, 9, 10, 11] {
        let (l, c) = b.offset_to_lsp(off);
        assert_eq!(b.lsp_to_offset(l, c), off);
    }
}

#[test]
fn edit_returns_sequential_edits() {
    let mut b = Buffer::from_str("one\ntwo😀\nthree");
    let original = b.text();
    let v0 = b.version();
    let edits = b.edit(&[(12..17, "3"), (0..3, "1\n1"), (7..11, ""), (4..4, "é")]);
    assert_eq!(b.text(), "1\n1\nétwo\n3");
    assert_eq!(edits.len(), 4);
    assert!(edits.windows(2).all(|w| w[0].start_byte <= w[1].start_byte));
    assert_eq!(replay(original, &edits), b.text());
    assert_eq!(b.version(), v0 + 1);
    // no-op edits are dropped and do not bump the version
    assert!(b.edit(&[(1..1, "")]).is_empty());
    assert_eq!(b.version(), v0 + 1);
    // CRLF in inserted text is normalized
    let e = b.edit(&[(0..0, "x\r\ny")]);
    assert_eq!(e[0].new_text, "x\ny");
    assert!(b.text().starts_with("x\ny1"));
    // two inserts at the same position keep their order
    let mut b = Buffer::from_str("ab");
    b.edit(&[(1..1, "X"), (1..1, "Y")]);
    assert_eq!(b.text(), "aXYb");
}

#[test]
fn undo_redo_edits_replay() {
    let mut b = Buffer::from_str("hello world");
    b.edit(&[(0..5, "HELLO"), (6..11, "😀")]);
    b.edit(&[(0..0, "> ")]);
    let after = b.text();
    let r = b.undo().unwrap();
    assert!(r.selections.is_none());
    assert_eq!(replay(after.clone(), &r.edits), b.text());
    let mid = b.text();
    let r = b.undo().unwrap();
    assert_eq!(b.text(), "hello world");
    assert_eq!(replay(mid, &r.edits), "hello world");
    assert!(b.undo().is_none());
    let r = b.redo().unwrap();
    assert_eq!(replay("hello world".into(), &r.edits), b.text());
    b.redo();
    assert_eq!(b.text(), after);
    assert!(b.redo().is_none());
    // a new edit clears redo
    b.undo();
    b.edit(&[(0..0, "!")]);
    assert!(!b.can_redo());
}

#[test]
fn undo_grouping_by_kind_time_and_selection() {
    let mut b = Buffer::new();
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    let mut sels = SelectionSet::cursor(0);
    let type_char = |b: &mut Buffer, sels: &mut SelectionSet, ch: &str| {
        let at = sels.primary().head;
        let before = sels.clone();
        b.edit_with_selections(&[(at..at, ch)], EditKind::Insert, &before);
        *sels = SelectionSet::cursor(at + ch.len());
        b.set_selections_after(sels);
    };
    for ch in ["a", "b", "c"] {
        type_char(&mut b, &mut sels, ch);
    }
    assert_eq!(b.undo_depth(), 1);
    b.break_undo_group();
    type_char(&mut b, &mut sels, "d");
    assert_eq!(b.undo_depth(), 2);
    // zero timeout: every keystroke is its own step
    b.set_undo_merge_timeout(Duration::ZERO);
    std::thread::sleep(Duration::from_millis(2));
    type_char(&mut b, &mut sels, "e");
    std::thread::sleep(Duration::from_millis(2));
    type_char(&mut b, &mut sels, "f");
    assert_eq!(b.undo_depth(), 4);
    // Other never merges
    b.set_undo_merge_timeout(Duration::from_secs(3600));
    let s = sels.clone();
    b.edit_with_selections(&[(0..0, "x")], EditKind::Other, &s);
    b.set_selections_after(&s);
    b.edit_with_selections(&[(0..0, "y")], EditKind::Other, &s);
    assert_eq!(b.undo_depth(), 6);
    assert_eq!(b.text(), "yxabcdef");
    let r = b.undo().unwrap();
    assert_eq!(r.selections, Some(s));
}

#[test]
fn explicit_transactions() {
    let mut b = Buffer::from_str("abc");
    b.start_transaction();
    b.edit(&[(0..0, "1")]);
    b.start_transaction();
    b.edit(&[(1..1, "2")]);
    b.end_transaction();
    b.edit(&[(2..2, "3")]);
    b.end_transaction();
    b.edit(&[(0..0, "!")]);
    assert_eq!(b.text(), "!123abc");
    b.undo();
    assert_eq!(b.text(), "123abc");
    let r = b.undo().unwrap();
    assert_eq!(b.text(), "abc");
    // The three inserts at 0, 1, 2 are one coalesced op run ("123"), so the undo is one
    // inverse op and one `TextEdit` (it was one per edit call before the op log).
    assert_eq!(r.edits.len(), 1);
    assert_eq!(replay("123abc".into(), &r.edits), "abc");
}

#[test]
fn undo_restores_selections_before_and_redo_after() {
    let mut b = Buffer::from_str("ab");
    let before = SelectionSet::from_vec(vec![Selection::new(0, 1), Selection::cursor(2)], 1);
    b.edit_with_selections(&[(0..1, "X"), (2..2, "Y")], EditKind::Other, &before);
    let after = SelectionSet::from_vec(vec![Selection::cursor(1), Selection::cursor(3)], 1);
    b.set_selections_after(&after);
    let r = b.undo().unwrap();
    assert_eq!(r.selections, Some(before));
    let r = b.redo().unwrap();
    assert_eq!(r.selections, Some(after));
}

#[test]
fn dirty_flag_tracks_saved_state() {
    let mut b = Buffer::from_str("x");
    assert!(!b.is_dirty());
    b.edit(&[(0..0, "a")]);
    assert!(b.is_dirty());
    b.undo();
    assert!(!b.is_dirty());
    b.redo();
    assert!(b.is_dirty());
    let dir = temp_dir("dirty");
    b.save_as(dir.join("f.txt")).unwrap();
    assert!(!b.is_dirty());
    b.undo();
    assert!(b.is_dirty());
    b.redo();
    assert!(!b.is_dirty());
    std::fs::remove_dir_all(dir).ok();
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ferrum-text-test-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn crlf_round_trip() {
    let dir = temp_dir("crlf");
    let p = dir.join("crlf.txt");
    let original = b"line one\r\nline two\r\n\r\nlast";
    std::fs::write(&p, original).unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    assert_eq!(b.line_ending(), LineEnding::Crlf);
    assert_eq!(b.text(), "line one\nline two\n\nlast");
    assert!(!b.is_dirty());
    b.save().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), original);
    b.edit(&[(4..4, "\n")]);
    b.save().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"line\r\n one\r\nline two\r\n\r\nlast");
    // LF file stays LF
    std::fs::write(&p, b"a\nb\n").unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    assert_eq!(b.line_ending(), LineEnding::Lf);
    b.save().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"a\nb\n");
    // switching style dirties the buffer and converts on save
    b.set_line_ending(LineEnding::Crlf);
    assert!(b.is_dirty());
    b.save().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"a\r\nb\r\n");
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn bom_utf16_and_lossy() {
    let d = decode_bytes(b"\xEF\xBB\xBFhi\r\n".to_vec());
    assert_eq!((d.text.as_str(), d.encoding, d.line_ending, d.lossy), ("hi\n", Encoding::Utf8Bom, LineEnding::Crlf, false));
    let mut le = vec![0xFF, 0xFE];
    le.extend("é😀\n".encode_utf16().flat_map(u16::to_le_bytes));
    let d = decode_bytes(le.clone());
    assert_eq!((d.text.as_str(), d.encoding), ("é😀\n", Encoding::Utf16Le));
    let mut be = vec![0xFE, 0xFF];
    be.extend("ok".encode_utf16().flat_map(u16::to_be_bytes));
    assert_eq!(decode_bytes(be).text, "ok");
    let d = decode_bytes(b"ok\xFF\xFEbad".to_vec());
    assert!(d.lossy);
    assert_eq!(d.text, "ok\u{FFFD}\u{FFFD}bad");

    let dir = temp_dir("enc");
    let p = dir.join("bom.txt");
    std::fs::write(&p, b"\xEF\xBB\xBFx\n").unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    assert_eq!(b.encoding(), Encoding::Utf8Bom);
    b.save().unwrap();
    assert_eq!(std::fs::read(&p).unwrap(), b"\xEF\xBB\xBFx\n");
    let p16 = dir.join("u16.txt");
    std::fs::write(&p16, &le).unwrap();
    let mut b = Buffer::from_file(&p16).unwrap();
    b.save().unwrap();
    assert_eq!(std::fs::read(&p16).unwrap(), le);
    let pl = dir.join("lossy.txt");
    std::fs::write(&pl, b"a\xC3(").unwrap();
    let b = Buffer::from_file(&pl).unwrap();
    assert!(b.was_lossy());
    assert_eq!(b.text(), "a\u{FFFD}(");
    assert!(Buffer::from_file(dir.join("missing")).is_err());
    let mut nopath = Buffer::new();
    assert!(nopath.save().is_err());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn save_snapshot_off_thread() {
    let dir = temp_dir("snap");
    let p = dir.join("s.txt");
    let mut b = Buffer::from_str("abc");
    b.set_path(Some(p.clone()));
    b.edit(&[(0..0, "1")]);
    let snap = b.save_snapshot().unwrap();
    b.edit(&[(0..0, "2")]); // keeps editing while the save runs
    let state = std::thread::spawn(move || {
        snap.write().unwrap();
        snap.state_id
    })
    .join()
    .unwrap();
    b.mark_saved(state);
    assert!(b.is_dirty(), "edited after the snapshot");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "1abc");
    b.undo();
    assert!(!b.is_dirty());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn indent_detection() {
    assert_eq!(Buffer::from_str("fn a() {\n\tx;\n\t\ty;\n}\n").indent, IndentStyle::Tabs);
    assert_eq!(Buffer::from_str("a:\n  b:\n    c\n  d\n").indent, IndentStyle::Spaces(2));
    assert_eq!(Buffer::from_str("a {\n    b {\n        c\n    }\n}\n").indent, IndentStyle::Spaces(4));
    assert_eq!(Buffer::from_str("no indentation\nhere\n").indent, IndentStyle::Spaces(4));
    assert_eq!(Buffer::new().indent, IndentStyle::Spaces(4));
}

#[test]
fn display_helpers_on_buffer() {
    let mut b = Buffer::from_str("\tab\n日本");
    b.tab_width = 8;
    assert_eq!(b.display_col_of(1), 8);
    assert_eq!(b.offset_at_display_col(0, 9), 2);
    assert_eq!(b.offset_at_display_col(1, 2), 7);
    assert_eq!(b.word_range_at(2), Some(1..3));
    assert_eq!(b.matching_bracket(0), None);
}

#[test]
fn selection_mapping_through_undo() {
    let mut b = Buffer::from_str("0123456789");
    let mut s = SelectionSet::from_vec(vec![Selection::cursor(2), Selection::new(5, 8)], 0);
    let e = b.edit(&[(0..1, ""), (3..3, "abc"), (9..10, "")]);
    s.map_through(&e);
    assert_eq!(s.as_slice(), &[Selection::cursor(1), Selection::new(7, 10)]);
    let r = b.undo().unwrap();
    s.map_through(&r.edits);
    assert_eq!(b.text(), "0123456789");
    assert_eq!(s.as_slice(), &[Selection::cursor(2), Selection::new(5, 8)]);
}
