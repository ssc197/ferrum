mod common;

use common::{parse, render};
use ferrum_text::commands::{self as c, EditConfig};
use ferrum_text::{Buffer, IndentStyle, Selection, SelectionSet};
use ferrum_text::commands;

fn run(input: &str, f: impl FnOnce(&mut Buffer, &mut SelectionSet)) -> String {
    let (mut b, mut s) = parse(input);
    f(&mut b, &mut s);
    render(&b, &s)
}

fn typed(input: &str, text: &str) -> String {
    run(input, |b, s| c::insert_text(b, s, text, &EditConfig::default()))
}

fn typed_seq(input: &str, keys: &[&str]) -> String {
    run(input, |b, s| {
        for k in keys {
            c::insert_text(b, s, k, &EditConfig::default());
        }
    })
}

// ------------------------------------------------------------------ typing

#[test]
fn multi_cursor_typing() {
    assert_eq!(typed("a|b\nc|d", "X"), "aX|b\ncX|d");
    assert_eq!(typed("‹ab›\n‹cd›", "é"), "é|\né|");
    assert_eq!(typed_seq("|\n|", &["a", "b"]), "ab|\nab|");
}

#[test]
fn auto_close_and_type_over() {
    assert_eq!(typed("|", "("), "(|)");
    assert_eq!(typed_seq("|", &["(", "x", ")"]), "(x)|");
    assert_eq!(typed_seq("|", &["[", "{", "}", "]"]), "[{}]|");
    assert_eq!(typed("|foo", "("), "(|foo");
    assert_eq!(typed("x|;", "("), "x(|);");
    assert_eq!(typed("foo|", "\""), "foo\"|");
    assert_eq!(typed(" |", "\""), " \"|\"");
    assert_eq!(typed_seq(" |", &["'", "a", "'"]), " 'a'|");
    let no_close = EditConfig { auto_close_brackets: false, ..EditConfig::default() };
    assert_eq!(run("|", |b, s| c::insert_text(b, s, "(", &no_close)), "(|");
}

#[test]
fn auto_surround() {
    assert_eq!(typed("‹foo›", "("), "(‹foo›)");
    assert_eq!(typed("›foo‹ bar", "\""), "\"›foo‹\" bar");
    assert_eq!(typed("‹a› ‹b›", "["), "[‹a›] [‹b›]");
}

#[test]
fn newline_auto_indent() {
    assert_eq!(typed("    foo|", "\n"), "    foo\n    |");
    assert_eq!(typed("fn x() {|}", "\n"), "fn x() {\n    |\n}");
    assert_eq!(typed("  if x:|", "\n"), "  if x:\n      |");
    assert_eq!(typed("a|b", "\n"), "a\n|b");
    assert_eq!(typed("  ‹foo›", "\n"), "  \n  |");
    assert_eq!(typed("  |  x", "\n"), "  \n  |  x");
    let (mut b, mut s) = parse("\tfoo(|)");
    b.indent = IndentStyle::Tabs;
    c::newline(&mut b, &mut s, &EditConfig::default());
    assert_eq!(render(&b, &s), "\tfoo(\n\t\t|\n\t)");
    let plain = EditConfig { auto_indent: false, ..EditConfig::default() };
    assert_eq!(run("  x|", |b, s| c::newline(b, s, &plain)), "  x\n|");
}

#[test]
fn tab_inserts_to_tab_stop_or_indents() {
    assert_eq!(run("ab|", c::tab), "ab  |");
    assert_eq!(run("|x", c::tab), "    |x");
    assert_eq!(run("‹a\nb›", c::tab), "‹    a\n    b›");
    let (mut b, mut s) = parse("|x");
    b.indent = IndentStyle::Tabs;
    c::tab(&mut b, &mut s);
    assert_eq!(render(&b, &s), "\t|x");
}

// ------------------------------------------------------------------ deleting

#[test]
fn backspace_cases() {
    let cfg = EditConfig::default();
    let bs = |i: &str| run(i, |b, s| c::backspace(b, s, &cfg));
    assert_eq!(bs("ab|c"), "a|c");
    assert_eq!(bs("|abc"), "|abc");
    assert_eq!(bs("(|)"), "|");
    assert_eq!(bs("\"|\""), "|");
    assert_eq!(bs("(|x)"), "|x)");
    assert_eq!(bs("        |x"), "    |x");
    assert_eq!(bs("      |x"), "    |x");
    assert_eq!(bs("  |x"), "|x");
    assert_eq!(bs("a\n|b"), "a|b");
    assert_eq!(bs("a👍🏽|b"), "a|b");
    assert_eq!(bs("é|"), "|");
    assert_eq!(bs("🇩🇪🇫🇷|"), "🇩🇪|");
    assert_eq!(bs("a‹bc›d|e"), "a|e");
    assert_eq!(bs("x|y\nx|y"), "|y\n|y");
}

#[test]
fn delete_forward_cases() {
    assert_eq!(run("|👨‍👩‍👧x", c::delete_forward), "|x");
    assert_eq!(run("a|\nb", c::delete_forward), "a|b");
    assert_eq!(run("ab|", c::delete_forward), "ab|");
    assert_eq!(run("‹ab›c", c::delete_forward), "|c");
}

#[test]
fn delete_words() {
    assert_eq!(run("foo bar|", c::delete_word_left), "foo |");
    assert_eq!(run("foo   |", c::delete_word_left), "foo|");
    assert_eq!(run("a\n|b", c::delete_word_left), "a|b");
    assert_eq!(run("foo.bar|", c::delete_word_left), "foo.|");
    assert_eq!(run("|foo bar", c::delete_word_right), "| bar");
    assert_eq!(run("foo|   bar", c::delete_word_right), "foo|bar");
    assert_eq!(run("foo| bar", c::delete_word_right), "foo|");
    assert_eq!(run("a|\nb", c::delete_word_right), "a|b");
}

#[test]
fn delete_lines() {
    assert_eq!(run("a\nb|b\nc", c::delete_line), "a\nc|");
    assert_eq!(run("a\nb|", c::delete_line), "a|");
    assert_eq!(run("on|ly", c::delete_line), "|");
    assert_eq!(run("1\n‹2\n3›\n4", c::delete_line), "1\n4|");
    assert_eq!(run("1|\n2|\n3", c::delete_line), "3|");
}

// ------------------------------------------------------------------ movement

#[test]
fn horizontal_moves() {
    assert_eq!(run("a|b", |b, s| c::move_left(b, s, false)), "|ab");
    assert_eq!(run("‹ab›c", |b, s| c::move_left(b, s, false)), "|abc");
    assert_eq!(run("‹ab›c", |b, s| c::move_right(b, s, false)), "ab|c");
    assert_eq!(run("a|👍🏽b", |b, s| c::move_right(b, s, false)), "a👍🏽|b");
    assert_eq!(run("a|👍🏽b", |b, s| c::move_right(b, s, true)), "a‹👍🏽›b");
    assert_eq!(run("a|\nb", |b, s| c::move_right(b, s, false)), "a\n|b");
    assert_eq!(run("|ab", |b, s| c::move_left(b, s, false)), "|ab");
}

#[test]
fn vertical_moves_keep_goal_column() {
    let (b, mut s) = parse("abcdef|\nab\nabcdefg");
    c::move_down(&b, &mut s, false);
    assert_eq!(render(&b, &s), "abcdef\nab|\nabcdefg");
    c::move_down(&b, &mut s, false);
    assert_eq!(render(&b, &s), "abcdef\nab\nabcdef|g");
    c::move_up(&b, &mut s, false);
    c::move_up(&b, &mut s, false);
    assert_eq!(render(&b, &s), "abcdef|\nab\nabcdefg");
    c::move_up(&b, &mut s, false);
    assert_eq!(render(&b, &s), "|abcdef\nab\nabcdefg");
    let (b, mut s) = parse("ab|\ncd");
    c::move_down(&b, &mut s, true);
    assert_eq!(render(&b, &s), "ab‹\ncd›");
    c::move_down(&b, &mut s, true);
    assert_eq!(render(&b, &s), "ab‹\ncd›");
    // tabs: display column 5 ("\tx|" with tab width 4)
    let (b, mut s) = parse("\tx|\n12345678");
    c::move_down(&b, &mut s, false);
    assert_eq!(render(&b, &s), "\tx\n12345|678");
    // wide chars
    let (b, mut s) = parse("ab|cd\n日本語");
    c::move_down(&b, &mut s, false);
    assert_eq!(render(&b, &s), "abcd\n日|本語");
}

#[test]
fn page_moves() {
    let text = (0..20).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n");
    let (b, mut s) = parse(&format!("|{text}"));
    c::page_down(&b, &mut s, 5, false);
    assert_eq!(b.offset_to_point(s.primary().head).row, 5);
    c::page_down(&b, &mut s, 50, false);
    assert_eq!(b.offset_to_point(s.primary().head).row, 19);
    c::page_down(&b, &mut s, 5, false);
    assert_eq!(s.primary().head, b.len_bytes());
    c::page_up(&b, &mut s, 7, true);
    assert_eq!(b.offset_to_point(s.primary().head).row, 12);
    assert_eq!(s.primary().anchor, b.len_bytes());
}

#[test]
fn word_moves() {
    let (b, mut s) = parse("foo.bar baz|");
    c::move_word_left(&b, &mut s, false);
    assert_eq!(render(&b, &s), "foo.bar |baz");
    c::move_word_left(&b, &mut s, false);
    assert_eq!(render(&b, &s), "foo.|bar baz");
    c::move_word_left(&b, &mut s, false);
    assert_eq!(render(&b, &s), "|foo.bar baz");
    c::move_word_right(&b, &mut s, false);
    assert_eq!(render(&b, &s), "foo|.bar baz");
    c::move_word_right(&b, &mut s, false);
    assert_eq!(render(&b, &s), "foo.bar| baz");
    c::move_word_right(&b, &mut s, true);
    assert_eq!(render(&b, &s), "foo.bar‹ baz›");
    // across lines
    assert_eq!(run("ab\n|cd", |b, s| c::move_word_left(b, s, false)), "|ab\ncd");
    assert_eq!(run("ab|\n  cd", |b, s| c::move_word_right(b, s, false)), "ab\n  cd|");
    assert_eq!(run("a  ==  |b", |b, s| c::move_word_left(b, s, false)), "a  |==  b");
    assert_eq!(run("日本|語 x", |b, s| c::move_word_right(b, s, false)), "日本語| x");
}

#[test]
fn home_end_doc() {
    let (b, mut s) = parse("    foo|");
    c::move_line_start(&b, &mut s, false);
    assert_eq!(render(&b, &s), "    |foo");
    c::move_line_start(&b, &mut s, false);
    assert_eq!(render(&b, &s), "|    foo");
    c::move_line_start(&b, &mut s, false);
    assert_eq!(render(&b, &s), "    |foo");
    assert_eq!(run("a|b\ncd", |b, s| c::move_line_end(b, s, false)), "ab|\ncd");
    assert_eq!(run("a|b\nc|d", |b, s| c::move_doc_end(b, s, false)), "ab\ncd|");
    assert_eq!(run("ab\nc|d", |b, s| c::move_doc_start(b, s, true)), "›ab\nc‹d");
    // after End, moving down goes to the end of the next line
    let (b, mut s) = parse("a|b\nlonger");
    c::move_line_end(&b, &mut s, false);
    c::move_down(&b, &mut s, false);
    assert_eq!(render(&b, &s), "ab\nlonger|");
}

// ------------------------------------------------------------------ selection

#[test]
fn select_commands() {
    assert_eq!(run("a|b\ncd", |b, s| c::select_all(b, s)), "‹ab\ncd›");
    assert_eq!(run("a|b\ncd", |b, s| c::select_line(b, s)), "‹ab\n›cd");
    let (b, mut s) = parse("a|b\ncd\nef");
    c::select_line(&b, &mut s);
    c::select_line(&b, &mut s);
    assert_eq!(render(&b, &s), "‹ab\ncd\n›ef");
    c::select_line(&b, &mut s);
    assert_eq!(render(&b, &s), "‹ab\ncd\nef›");
    assert_eq!(run("foo b|ar baz", |b, s| c::select_word(b, s)), "foo ‹bar› baz");
    assert_eq!(run("foo bar| baz", |b, s| c::select_word(b, s)), "foo ‹bar› baz");
    assert_eq!(run("foo |  baz", |b, s| c::select_word(b, s)), "foo |  baz");
}

#[test]
fn add_next_occurrence_ctrl_d() {
    let (b, mut s) = parse("fo|o bar foo foobar");
    assert!(c::add_next_occurrence(&b, &mut s));
    assert_eq!(render(&b, &s), "‹foo› bar foo foobar");
    assert!(c::add_next_occurrence(&b, &mut s));
    assert_eq!(render(&b, &s), "‹foo› bar ‹foo› foobar");
    assert_eq!(s.primary().start(), 8);
    assert!(c::add_next_occurrence(&b, &mut s));
    assert_eq!(render(&b, &s), "‹foo› bar ‹foo› ‹foo›bar");
    assert!(!c::add_next_occurrence(&b, &mut s));
    // wraps around
    let (b, mut s) = parse("ab x ‹ab›");
    assert!(c::add_next_occurrence(&b, &mut s));
    assert_eq!(render(&b, &s), "‹ab› x ‹ab›");
    assert_eq!(s.primary().start(), 0);
}

#[test]
fn select_all_occurrences_ctrl_shift_l() {
    assert_eq!(run("x fo|o foo foox foo", |b, s| c::select_all_occurrences(b, s)), "x ‹foo› ‹foo› foox ‹foo›");
    assert_eq!(run("‹ab›c abc", |b, s| c::select_all_occurrences(b, s)), "‹ab›c ‹ab›c");
}

#[test]
fn add_cursors_vertically() {
    let (b, mut s) = parse("abcd\nab\nabc|d");
    c::add_cursor_above(&b, &mut s);
    assert_eq!(render(&b, &s), "abcd\nab|\nabc|d");
    c::add_cursor_above(&b, &mut s);
    assert_eq!(render(&b, &s), "abc|d\nab|\nabc|d");
    assert_eq!(s.len(), 3);
    c::add_cursor_below(&b, &mut s);
    assert_eq!(s.len(), 3);
}

// ------------------------------------------------------------------ line ops

#[test]
fn indent_outdent() {
    assert_eq!(run("‹a\n\nb›", c::indent_lines), "‹    a\n\n    b›");
    assert_eq!(run("a|b", c::indent_lines), "    a|b");
    assert_eq!(run("‹a\n›b", c::indent_lines), "‹    a\n›b");
    assert_eq!(run("      a|b", c::outdent_lines), "  a|b");
    assert_eq!(run("  a|b", c::outdent_lines), "a|b");
    assert_eq!(run("\t\ta|", c::outdent_lines), "\ta|");
    assert_eq!(run("‹    a\n  b\nc›", c::outdent_lines), "‹a\nb\nc›");
}

#[test]
fn line_comments() {
    let t = |i: &str| run(i, |b, s| c::toggle_line_comment(b, s, "//"));
    assert_eq!(t("  fo|o"), "  // fo|o");
    assert_eq!(t("  // fo|o"), "  fo|o");
    assert_eq!(t("  //fo|o"), "  fo|o");
    assert_eq!(t("‹  a\n\n    b›"), "‹  // a\n\n  //   b›");
    assert_eq!(t("‹  // a\n\n  //   b›"), "‹  a\n\n    b›");
    assert_eq!(t("‹// a\nb›"), "‹// // a\n// b›");
    assert_eq!(run("x|", |b, s| c::toggle_line_comment(b, s, "#")), "# x|");
}

#[test]
fn block_comments() {
    let t = |i: &str| run(i, |b, s| c::toggle_block_comment(b, s, "/*", "*/"));
    assert_eq!(t("a ‹foo› b"), "a /* ‹foo› */ b");
    assert_eq!(t("a /* ‹foo› */ b"), "a ‹foo› b");
    assert_eq!(t("a ‹/* foo */› b"), "a ‹foo› b");
    assert_eq!(t("x|"), "x/*|*/");
}

#[test]
fn duplicate_lines() {
    assert_eq!(run("a\nb|c\nd", |b, s| c::duplicate_lines(b, s, true)), "a\nbc\nb|c\nd");
    assert_eq!(run("a\nb|c\nd", |b, s| c::duplicate_lines(b, s, false)), "a\nb|c\nbc\nd");
    assert_eq!(run("a\nb|c", |b, s| c::duplicate_lines(b, s, true)), "a\nbc\nb|c");
    assert_eq!(run("a\nb|c", |b, s| c::duplicate_lines(b, s, false)), "a\nb|c\nbc");
    assert_eq!(run("‹a\nb›\nc", |b, s| c::duplicate_lines(b, s, true)), "a\nb\n‹a\nb›\nc");
    assert_eq!(run("a|\nb|\nc", |b, s| c::duplicate_lines(b, s, true)), "a\na|\nb\nb|\nc");
}

#[test]
fn move_lines() {
    assert_eq!(run("a\nb|\nc", |b, s| c::move_lines(b, s, false)), "b|\na\nc");
    assert_eq!(run("a\nb|\nc", |b, s| c::move_lines(b, s, true)), "a\nc\nb|");
    assert_eq!(run("a|\nb", |b, s| c::move_lines(b, s, false)), "a|\nb");
    assert_eq!(run("a\nb|", |b, s| c::move_lines(b, s, true)), "a\nb|");
    assert_eq!(run("1\n‹2\n3\n›4", |b, s| c::move_lines(b, s, true)), "1\n4\n‹2\n3›");
    assert_eq!(run("1\n2|\n3|\n4", |b, s| c::move_lines(b, s, false)), "2|\n3|\n1\n4");
    // round trip
    let (mut b, mut s) = parse("x\ny|\nz\nw");
    c::move_lines(&mut b, &mut s, true);
    c::move_lines(&mut b, &mut s, true);
    assert_eq!(render(&b, &s), "x\nz\nw\ny|");
    c::move_lines(&mut b, &mut s, false);
    c::move_lines(&mut b, &mut s, false);
    assert_eq!(render(&b, &s), "x\ny|\nz\nw");
}

#[test]
fn join_lines() {
    assert_eq!(run("foo|\n    bar", c::join_lines), "foo| bar");
    assert_eq!(run("foo  |\n\nbar", c::join_lines), "foo|\nbar");
    assert_eq!(run("‹a\nb\nc›\nd", c::join_lines), "‹a b c›\nd");
    assert_eq!(run("a|", c::join_lines), "a|");
    assert_eq!(run("f(|\n  )", c::join_lines), "f(|)");
}

// ------------------------------------------------------------------ clipboard

#[test]
fn copy_cut_paste() {
    let (b, s) = parse("ab|c\nde");
    let clip = c::copy(&b, &s);
    assert_eq!(clip.text, "abc\n");
    assert!(clip.whole_line);
    let (b, s) = parse("‹ab›c\n‹de›");
    let clip = c::copy(&b, &s);
    assert_eq!(clip.text, "ab\nde");
    assert!(!clip.whole_line);

    let (mut b, mut s) = parse("‹ab›c\n‹de›");
    let clip = c::cut(&mut b, &mut s);
    assert_eq!(render(&b, &s), "|c\n|");
    c::paste(&mut b, &mut s, &clip.text, clip.whole_line);
    assert_eq!(render(&b, &s), "ab|c\nde|");

    let (mut b, mut s) = parse("x\nab|c\nde");
    let clip = c::cut(&mut b, &mut s);
    assert_eq!(clip.text, "abc\n");
    assert_eq!(render(&b, &s), "x\nde|");
    // whole-line paste goes above the caret line
    c::paste(&mut b, &mut s, &clip.text, clip.whole_line);
    assert_eq!(render(&b, &s), "x\nabc\nde|");

    // N lines, N cursors: distribute
    assert_eq!(run("|\n|\n|", |b, s| c::paste(b, s, "1\n2\n3\n", false)), "1|\n2|\n3|");
    // otherwise insert everything everywhere
    assert_eq!(run("|-|-|", |b, s| c::paste(b, s, "a\r\nb", false)), "a\nb|-a\nb|-a\nb|");
}

// ------------------------------------------------------------------ undo integration

#[test]
fn commands_undo_as_single_step_and_restore_selections() {
    let (mut b, mut s) = parse("a|\nb|\nc|");
    c::toggle_line_comment(&mut b, &mut s, "//");
    assert_eq!(render(&b, &s), "// a|\n// b|\n// c|");
    let r = b.undo().unwrap();
    assert_eq!(b.text(), "a\nb\nc");
    assert_eq!(render(&b, &r.selections.unwrap()), "a|\nb|\nc|");
    let r = b.redo().unwrap();
    assert_eq!(render(&b, &r.selections.unwrap()), "// a|\n// b|\n// c|");
}

#[test]
fn typing_groups_until_cursor_moves() {
    let cfg = EditConfig::default();
    let (mut b, mut s) = parse("|");
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    for ch in ["h", "e", "l"] {
        c::insert_text(&mut b, &mut s, ch, &cfg);
    }
    c::move_left(&b, &mut s, false);
    c::insert_text(&mut b, &mut s, "X", &cfg);
    c::insert_text(&mut b, &mut s, "Y", &cfg);
    assert_eq!(render(&b, &s), "heXY|l");
    let r = b.undo().unwrap();
    assert_eq!(b.text(), "hel");
    assert_eq!(render(&b, &r.selections.unwrap()), "he|l");
    let r = b.undo().unwrap();
    assert_eq!(b.text(), "");
    assert_eq!(render(&b, &r.selections.unwrap()), "|");
    assert!(b.undo().is_none());
    // typing then backspace = two kinds -> two steps
    let (mut b, mut s) = parse("|");
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    c::insert_text(&mut b, &mut s, "a", &cfg);
    c::insert_text(&mut b, &mut s, "b", &cfg);
    c::backspace(&mut b, &mut s, &cfg);
    c::backspace(&mut b, &mut s, &cfg);
    b.undo();
    assert_eq!(b.text(), "ab");
    b.undo();
    assert_eq!(b.text(), "");
}

/// `Buffer::begin_capture` / `end_capture` report exactly what commands (and undo / redo)
/// applying the captured edits in order to the old text gives the new text, and the
/// call count matches the version delta (the record is complete).
#[test]
fn captured_edits_rebuild_the_text_for_commands_and_undo() {
    fn apply(old: &str, edits: &[ferrum_text::TextEdit]) -> String {
        let mut s = old.to_string();
        for e in edits {
            s.replace_range(e.start_byte..e.old_end_byte, &e.new_text);
        }
        s
    }
    let text: String = (0..200).map(|i| format!("héllo wörld {i}\n")).collect();
    let mut buf = Buffer::from_str(&text);
    let cfg = EditConfig::default();
    let mut sels = SelectionSet::from_vec(
        vec![Selection::cursor(buf.line_start(3) + 2), Selection::cursor(buf.line_start(150) + 5)],
        0,
    );
    type Step = Box<dyn Fn(&mut Buffer, &mut SelectionSet, &EditConfig)>;
    let steps: Vec<(&str, Step)> = vec![
        ("insert", Box::new(|b, s, c| commands::insert_text(b, s, "XY", c))),
        ("delete_line", Box::new(|b, s, _| commands::delete_line(b, s))),
        ("move_up", Box::new(|b, s, _| commands::move_lines(b, s, true))),
        ("insert2", Box::new(|b, s, c| commands::insert_text(b, s, "\n", c))),
        ("undo", Box::new(|b, s, _| {
            if b.undo().is_some() {
                s.clip(b);
            }
        })),
        ("redo", Box::new(|b, s, _| {
            if b.redo().is_some() {
                s.clip(b);
            }
        })),
    ];
    for (name, step) in steps {
        let before = buf.text();
        let v0 = buf.version();
        buf.begin_capture();
        step(&mut buf, &mut sels, &cfg);
        let (edits, calls) = buf.end_capture();
        assert_eq!(calls, buf.version() - v0, "{name}: incomplete record");
        assert_eq!(apply(&before, &edits), buf.text(), "{name}");
    }
}
