//! Regression tests. Each one failed before its fix.

use ferrum_text::commands::*;
use ferrum_text::*;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ferrum-text-regr-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&d).ok();
    std::fs::create_dir_all(&d).unwrap();
    d
}

// ------------------------------------------------------------------ A: comment whitespace

#[test]
fn a_comment_toggle_ideographic_space_does_not_panic() {
    let mut b = Buffer::from_str("\u{3000}// x\n");
    let mut s = SelectionSet::cursor(0);
    toggle_line_comment(&mut b, &mut s, "//");
    // U+3000 is not indentation (VS Code: only spaces/tabs): the line is commented.
    assert_eq!(b.text(), "// \u{3000}// x\n");
    toggle_line_comment(&mut b, &mut s, "//");
    assert_eq!(b.text(), "\u{3000}// x\n");
}

#[test]
fn a_comment_toggle_form_feed_and_nbsp_are_not_corrupted() {
    for lead in ["\x0c", "\u{a0}"] {
        let orig = format!("{lead}// x\n");
        let mut b = Buffer::from_str(&orig);
        let mut s = SelectionSet::cursor(0);
        toggle_line_comment(&mut b, &mut s, "//");
        assert_eq!(b.text(), format!("// {lead}// x\n"), "lead {lead:?}");
        toggle_line_comment(&mut b, &mut s, "//");
        assert_eq!(b.text(), orig, "lead {lead:?}");
    }
    // ordinary indentation still uncomments
    let mut b = Buffer::from_str("\t  // x\n");
    let mut s = SelectionSet::cursor(0);
    toggle_line_comment(&mut b, &mut s, "//");
    assert_eq!(b.text(), "\t  x\n");
}

// ------------------------------------------------------------------ H: non-boundary offsets

#[test]
fn h_char_at_inside_a_char_does_not_panic() {
    let b = Buffer::from_str("é");
    assert_eq!(b.char_at(1), Some('é'));
    assert_eq!(b.char_at(5), None);
}

#[test]
fn h_boundaries_inside_a_char_do_not_panic() {
    let b = Buffer::from_str("aé");
    assert_eq!(prev_boundary(&b, 2), 1);
    assert_eq!(next_boundary(&b, 2), 3);
    assert_eq!(chars::prev_cluster_boundary("aé", 2), 1);
    assert_eq!(chars::next_cluster_boundary("aé", 2), 3);
}

#[test]
fn h_commands_with_non_boundary_or_out_of_range_selections() {
    let b = Buffer::from_str("aé");
    let mut s = SelectionSet::cursor(2);
    move_left(&b, &mut s, false);
    assert_eq!(s.primary(), Selection::cursor(0));

    let cfg = EditConfig::default();
    type Cmd = fn(&mut Buffer, &mut SelectionSet, &EditConfig);
    let cmds: &[Cmd] = &[
        |b, s, c| insert_text(b, s, "x", c),
        |b, s, c| insert_text(b, s, "(", c),
        newline,
        backspace,
        |b, s, _| delete_forward(b, s),
        |b, s, _| delete_word_left(b, s),
        |b, s, _| delete_word_right(b, s),
        |b, s, _| tab(b, s),
        |b, s, _| toggle_line_comment(b, s, "//"),
        |b, s, _| toggle_block_comment(b, s, "/*", "*/"),
        |b, s, _| join_lines(b, s),
        |b, s, _| paste(b, s, "p\n", true),
        |b, s, _| move_right(b, s, true),
        |b, s, _| move_up(b, s, false),
        |b, s, _| move_line_start(b, s, false),
        |b, s, _| select_word(b, s),
        |b, s, _| {
            add_next_occurrence(b, s);
        },
    ];
    for (i, cmd) in cmds.iter().enumerate() {
        for sel in [Selection::cursor(2), Selection::new(2, 5), Selection::cursor(99), Selection::new(99, 1)] {
            let mut b = Buffer::from_str("aé\nxé\n");
            let mut s = SelectionSet::single(sel);
            cmd(&mut b, &mut s, &cfg);
            let t = b.text();
            for x in s.iter() {
                assert!(x.anchor <= t.len() && x.head <= t.len(), "cmd {i} {sel:?}");
                assert!(t.is_char_boundary(x.anchor) && t.is_char_boundary(x.head), "cmd {i} {sel:?}");
            }
        }
    }
}

// ------------------------------------------------------------------ J: whole-line paste

#[test]
fn j_whole_line_paste_two_carets_same_line() {
    let mut b = Buffer::from_str("abcdef\n");
    let mut s = SelectionSet::from_vec(vec![Selection::cursor(1), Selection::cursor(4)], 0);
    paste(&mut b, &mut s, "X\n", true);
    assert_eq!(b.text(), "X\nabcdef\n");
    assert_eq!(s.as_slice(), &[Selection::cursor(3), Selection::cursor(6)]);
    // carets on different lines still each get a copy
    let mut b = Buffer::from_str("ab\ncd\n");
    let mut s = SelectionSet::from_vec(vec![Selection::cursor(1), Selection::cursor(4)], 0);
    paste(&mut b, &mut s, "X\n", true);
    assert_eq!(b.text(), "X\nab\nX\ncd\n");
    assert_eq!(s.as_slice(), &[Selection::cursor(3), Selection::cursor(8)]);
}

// ------------------------------------------------------------------ I: overlapping edits

#[test]
fn i_edit_with_overlapping_ranges_does_not_panic() {
    let mut b = Buffer::from_str("abcdef");
    // the second (overlapping) edit is skipped deterministically
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        b.edit(&[(1..4, "X"), (2..5, "Y")]);
    }));
    assert!(r.is_ok(), "Buffer::edit panicked on overlapping edits");
    assert_eq!(b.text(), "aXef");
}

// ------------------------------------------------------------------ B/D: saving

#[cfg(unix)]
#[test]
fn b_save_refuses_read_only_file() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("ro");
    let p = d.join("ro.txt");
    std::fs::write(&p, "orig").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    b.edit(&[(0..0, "X")]);
    assert!(b.save().is_err(), "read-only file was overwritten");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "orig");
    assert!(b.is_dirty());
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).ok();
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn b_save_keeps_hard_links_and_inode() {
    use std::os::unix::fs::MetadataExt;
    let d = temp_dir("hl");
    let q = d.join("a.txt");
    let h = d.join("h.txt");
    std::fs::write(&q, "1").unwrap();
    std::fs::hard_link(&q, &h).unwrap();
    let mut b = Buffer::from_file(&q).unwrap();
    b.edit(&[(0..1, "2")]);
    b.save().unwrap();
    assert_eq!(std::fs::read_to_string(&h).unwrap(), "2");
    assert_eq!(std::fs::metadata(&q).unwrap().ino(), std::fs::metadata(&h).unwrap().ino());
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn b_save_through_symlink_keeps_link_and_mode() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("sym");
    let real = d.join("real.txt");
    let link = d.join("link.txt");
    std::fs::write(&real, "a").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink("real.txt", &link).unwrap();
    let mut b = Buffer::from_file(&link).unwrap();
    b.edit(&[(0..1, "b")]);
    b.save().unwrap();
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "b");
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    // no temp files left behind
    let names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn d_save_refuses_lossy_buffer_and_keeps_flag() {
    let d = temp_dir("lossy");
    let l = d.join("latin1.txt");
    std::fs::write(&l, b"caf\xe9\n").unwrap();
    let mut b = Buffer::from_file(&l).unwrap();
    assert!(b.was_lossy());
    b.edit(&[(0..0, "x")]);
    assert!(b.save().is_err(), "lossy buffer saved over original bytes");
    assert_eq!(std::fs::read(&l).unwrap(), b"caf\xe9\n");
    assert!(b.was_lossy());
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn b_read_only_error_is_typed_and_can_be_forced() {
    use std::os::unix::fs::PermissionsExt;
    let d = temp_dir("ro-force");
    let p = d.join("ro.txt");
    std::fs::write(&p, "orig").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    b.edit(&[(0..0, "X")]);
    let err = b.save().unwrap_err();
    assert!(matches!(err.downcast_ref::<SaveError>(), Some(SaveError::ReadOnly { .. })), "{err:#}");
    b.save_with(&SaveOptions::new().with_overwrite_readonly(true)).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "Xorig");
    assert!(!b.is_dirty());
    // the file stays read-only
    assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o444);
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).ok();
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn b_save_in_non_writable_directory_writes_in_place() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let d = temp_dir("ro-dir");
    let p = d.join("f.txt");
    std::fs::write(&p, "old").unwrap();
    let ino = std::fs::metadata(&p).unwrap().ino();
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    b.edit(&[(0..3, "new")]);
    let r = b.save();
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    r.unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "new");
    assert_eq!(std::fs::metadata(&p).unwrap().ino(), ino);
    std::fs::remove_dir_all(&d).ok();
}

#[cfg(unix)]
#[test]
fn b_new_file_and_dangling_symlink() {
    let d = temp_dir("new");
    let mut b = Buffer::from_str("hi");
    b.save_as(d.join("new.txt")).unwrap();
    assert_eq!(std::fs::read_to_string(d.join("new.txt")).unwrap(), "hi");
    std::os::unix::fs::symlink("target.txt", d.join("dangling")).unwrap();
    b.save_as(d.join("dangling")).unwrap();
    assert!(std::fs::symlink_metadata(d.join("dangling")).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read_to_string(d.join("target.txt")).unwrap(), "hi");
    std::fs::remove_dir_all(&d).ok();
}

// ------------------------------------------------------------------ C: temp file safety

#[cfg(unix)]
#[test]
fn c_planted_symlink_at_temp_name_is_not_followed() {
    let d = temp_dir("plant");
    let victim = d.join("victim.txt");
    std::fs::write(&victim, "secret").unwrap();
    let p = d.join("f.txt");
    std::fs::write(&p, "a").unwrap();
    // the name the old implementation always used
    let planted = d.join(format!(".f.txt.ferrum-save-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &planted).unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    b.edit(&[(0..1, "b")]);
    b.save().unwrap();
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "secret");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "b");
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn c_concurrent_saves_of_one_path_do_not_interleave() {
    let d = temp_dir("conc");
    let p = d.join("f.txt");
    std::fs::write(&p, "").unwrap();
    let texts: Vec<String> = (0..8).map(|i| format!("{i}").repeat(300_000)).collect();
    let handles: Vec<_> = texts
        .iter()
        .cloned()
        .map(|t| {
            let p = p.clone();
            std::thread::spawn(move || {
                let mut b = Buffer::from_str(&t);
                b.set_path(Some(p));
                for _ in 0..3 {
                    b.save_with(&SaveOptions::new()).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let got = std::fs::read_to_string(&p).unwrap();
    assert!(texts.contains(&got), "interleaved content ({} bytes)", got.len());
    let names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "temp files left: {names:?}");
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn c_failed_save_removes_temp_file() {
    let d = temp_dir("fail");
    // target is a directory: the save fails and must not leave anything behind
    std::fs::create_dir(d.join("sub")).unwrap();
    let mut b = Buffer::from_str("x");
    assert!(b.save_as(d.join("sub")).is_err());
    let names: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    std::fs::remove_dir_all(&d).ok();
}

// ------------------------------------------------------------------ D: lossy overrides

#[test]
fn d_lossy_error_is_typed_and_override_clears_flag() {
    let d = temp_dir("lossy2");
    let l = d.join("latin1.txt");
    std::fs::write(&l, b"caf\xe9\n").unwrap();
    let mut b = Buffer::from_file(&l).unwrap();
    let err = b.save_snapshot().unwrap_err();
    assert!(matches!(err.downcast_ref::<SaveError>(), Some(SaveError::LossyEncoding { .. })));
    let err = b.save().unwrap_err();
    assert!(matches!(err.downcast_ref::<SaveError>(), Some(SaveError::LossyEncoding { .. })));
    // background path: snapshot with the override, mark_saved keeps the flag
    let snap = b.save_snapshot_with(&SaveOptions::new().with_allow_lossy(true)).unwrap();
    snap.write().unwrap();
    b.mark_saved(snap.state_id);
    assert!(b.was_lossy());
    b.clear_lossy();
    assert!(!b.was_lossy());
    assert_eq!(std::fs::read(&l).unwrap(), "caf\u{FFFD}\n".as_bytes());

    // blocking override clears the flag
    std::fs::write(&l, b"caf\xe9\n").unwrap();
    let mut b = Buffer::from_file(&l).unwrap();
    b.save_with(&SaveOptions::new().with_allow_lossy(true)).unwrap();
    assert!(!b.was_lossy());
    b.save().unwrap();

    // a deliberate encoding change clears it too
    std::fs::write(&l, b"caf\xe9\n").unwrap();
    let mut b = Buffer::from_file(&l).unwrap();
    b.set_encoding(Encoding::Utf8Bom);
    assert!(!b.was_lossy());
    b.save().unwrap();
    std::fs::remove_dir_all(&d).ok();
}

// ------------------------------------------------------------------ G: undo budget

#[test]
fn g_undo_history_respects_byte_budget() {
    let mut b = Buffer::from_str("");
    assert_eq!(b.undo_budget(), 64 << 20);
    b.set_undo_budget(10_000);
    let chunk = "x".repeat(1000);
    for _ in 0..100 {
        b.edit(&[(0..0, chunk.as_str())]);
    }
    assert!(b.history_bytes() <= 10_000, "{}", b.history_bytes());
    let depth = b.undo_depth();
    assert!((1..10).contains(&depth), "{depth}");
    while b.undo().is_some() {}
    assert_eq!(b.len_bytes(), 100_000 - depth * 1000);
    while b.redo().is_some() {}
    assert_eq!(b.len_bytes(), 100_000);
    // one huge step is kept even when it alone exceeds the budget
    let mut b = Buffer::from_str("");
    b.set_undo_budget(10);
    b.edit(&[(0..0, chunk.as_str())]);
    assert_eq!(b.undo_depth(), 1);
    b.undo();
    assert_eq!(b.text(), "");
}

#[test]
fn g_dropped_saved_state_keeps_buffer_dirty() {
    let d = temp_dir("budget");
    let p = d.join("f.txt");
    let mut b = Buffer::from_str("");
    b.save_as(&p).unwrap();
    assert!(!b.is_dirty());
    b.set_undo_budget(5_000);
    let chunk = "y".repeat(1000);
    for _ in 0..20 {
        b.edit(&[(0..0, chunk.as_str())]);
    }
    while b.undo().is_some() {}
    assert_ne!(b.text(), "", "oldest steps were dropped");
    assert!(b.is_dirty(), "saved state is unreachable: must stay dirty");
    b.save().unwrap();
    assert!(!b.is_dirty());
    // lowering the budget later also enforces it
    for _ in 0..5 {
        b.edit(&[(0..0, chunk.as_str())]);
    }
    b.set_undo_budget(0);
    assert_eq!(b.undo_depth(), 1);
    std::fs::remove_dir_all(&d).ok();
}

// ------------------------------------------------------------------ I: try_edit

#[test]
fn i_try_edit_rejects_bad_input_without_modifying() {
    let mut b = Buffer::from_str("aébc");
    let v = b.version();
    assert!(matches!(b.try_edit(&[(0..1, "X"), (0..3, "Y")]), Err(EditError::Overlapping { .. })));
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = 2..1;
    assert!(matches!(b.try_edit(&[(reversed, "X")]), Err(EditError::Reversed { index: 0, .. })));
    assert!(matches!(b.try_edit(&[(0..0, ""), (3..99, "X")]), Err(EditError::OutOfBounds { index: 1, .. })));
    assert!(matches!(b.try_edit(&[(2..3, "X")]), Err(EditError::NotCharBoundary { index: 0, offset: 2 })));
    assert_eq!((b.text().as_str(), b.version(), b.can_undo()), ("aébc", v, false));
    // valid: unsorted, adjacent, two inserts at one point (kept in order)
    let te = b.try_edit(&[(4..5, "C"), (0..1, "A"), (1..1, "1"), (1..1, "2"), (1..3, "E")]).unwrap();
    assert_eq!(b.text(), "A12EbC");
    assert_eq!(te.len(), 5);
    // lenient edit: out of range clamps, overlapping is skipped
    b.edit(&[(0..2, "x"), (1..4, "zz"), (90..99, "!")]);
    assert_eq!(b.text(), "x2EbC!");
}

// ------------------------------------------------------------------ K: mixed line endings

#[test]
fn k_mixed_line_endings_are_reported() {
    assert!(Buffer::from_str("a\r\nb\nc\n").had_mixed_line_endings());
    assert!(!Buffer::from_str("a\r\nb\r\n").had_mixed_line_endings());
    assert!(!Buffer::from_str("a\nb\n").had_mixed_line_endings());
    // A lone CR is a line break (as in VS Code and the edit path): mixed with LF.
    assert!(Buffer::from_str("a\rb\n").had_mixed_line_endings());
    assert!(!Buffer::from_str("a\rb\r").had_mixed_line_endings());
    let (loaded, report) = decode_bytes_with_report(b"x\r\ny\n".to_vec());
    assert!(report.mixed_line_endings);
    let b = Buffer::from_loaded_with_report(loaded, report);
    assert!(b.had_mixed_line_endings());
    assert_eq!(b.line_ending(), LineEnding::Lf);
    let d = temp_dir("mixed");
    let p = d.join("m.txt");
    std::fs::write(&p, "1\r\n2\r\n3\n").unwrap();
    let mut b = Buffer::from_file(&p).unwrap();
    assert!(b.had_mixed_line_endings());
    b.save().unwrap(); // majority style wins, as documented
    assert_eq!(std::fs::read(&p).unwrap(), b"1\r\n2\r\n3\r\n");
    std::fs::remove_dir_all(&d).ok();
}

// ------------------------------------------------------------------ F: display columns

#[test]
fn f_display_columns_match_string_model() {
    let lines = ["", "abc", "\tab\tc", "日本語x", "a\u{301}b\tc", "👨‍👩‍👧 x\t😀", "  \t  é"];
    for tw in [1, 4, 8] {
        for l in lines {
            let mut b = Buffer::from_str(&format!("{l}\nnext"));
            b.tab_width = tw;
            for (i, _) in l.char_indices().chain([(l.len(), ' ')]) {
                assert_eq!(b.display_col_of(i), chars::display_col(l, i, tw), "{l:?} {i}");
            }
            for col in 0..20 {
                assert_eq!(b.offset_at_display_col(0, col), chars::byte_col_at_display_col(l, col, tw), "{l:?} {col}");
            }
        }
    }
    // a long line with clusters straddling the 4 KiB read windows
    let unit = "a\u{301}\u{302}漢\t";
    let long: String = unit.repeat(3000);
    let mut b = Buffer::from_str(&long);
    b.tab_width = 4;
    for col in (0..chars::display_col(&long, long.len(), 4) + 3).step_by(7) {
        assert_eq!(b.offset_at_display_col(0, col), chars::byte_col_at_display_col(&long, col, 4), "col {col}");
    }
}

#[test]
fn f_display_columns_past_exact_limit_are_consistent() {
    let lim = Buffer::EXACT_DISPLAY_COL_LIMIT;
    let line = "\t".repeat(10) + &"x".repeat(lim + 100);
    let b = Buffer::from_str(&line);
    let far = line.len() - 10;
    let col = b.display_col_of(far);
    assert_eq!(b.offset_at_display_col(0, col), far);
    assert_eq!(b.offset_at_display_col(0, u32::MAX), line.len());
}
