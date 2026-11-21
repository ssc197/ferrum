//! The identity check of a document's save (`ferrum_text::save::Guard`): a
//! save never replaces a file that is not the one it was prepared for. The "other program"
//! acts inside the commit hook — exactly between "the new bytes are durable in the temp
//! file" and "they become the file".

use ferrum_text::save::{FileStamp, rename_allowed, same_file, save_check};
use ferrum_text::{Buffer, SaveError, SaveOptions, WrittenBytes};
use std::path::Path;

fn buffer(path: &Path, text: &str) -> Buffer {
    let mut b = Buffer::new();
    b.set_path(Some(path.to_path_buf()));
    b.edit(&[(0..0, text)]);
    b
}

fn stamp(p: &Path) -> Option<FileStamp> {
    std::fs::metadata(p).ok().map(|m| FileStamp::of(&m))
}

fn changed(e: &anyhow::Error) -> Option<Option<std::path::PathBuf>> {
    match e.downcast_ref::<SaveError>() {
        Some(SaveError::Changed { kept, .. }) => Some(kept.clone()),
        _ => None,
    }
}

#[test]
fn the_pure_checks() {
    let t = std::time::SystemTime::UNIX_EPOCH;
    let a = FileStamp { id: Some((1, 10)), len: 5, mtime: Some(t) };
    let other_inode = FileStamp { id: Some((1, 11)), ..a };
    let touched = FileStamp { mtime: Some(t + std::time::Duration::from_secs(1)), ..a };
    let unknown_id = FileStamp { id: None, ..a };
    assert!(same_file(&a, &a) && same_file(&unknown_id, &a), "an unknown identity never contradicts");
    assert!(!same_file(&a, &other_inode) && !same_file(&a, &touched));
    assert_eq!(save_check(Some(a), Some(a), false), Ok(Some(a)));
    assert_eq!(save_check(Some(a), Some(other_inode), false), Err(()), "another file at the name");
    assert_eq!(save_check(Some(a), Some(touched), false), Err(()), "changed in place");
    assert_eq!(save_check(Some(a), Some(other_inode), true), Ok(Some(other_inode)), "Overwrite: the file as it is now");
    assert_eq!(save_check(None, Some(a), false), Err(()), "a file appeared where none was");
    assert_eq!(save_check(Some(a), None, false), Ok(None), "deleted: recreated, without replacing anything");
    assert!(rename_allowed(None, None));
    assert!(!rename_allowed(None, Some(a)), "never replaces a file that appeared");
    assert!(!rename_allowed(Some(a), Some(other_inode)), "never replaces another file");
    assert!(!rename_allowed(Some(a), None), "renamed away meanwhile: nothing is created there");
    assert!(rename_allowed(Some(a), Some(a)));
}

#[test]
fn a_file_changed_before_the_save_is_not_written() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.txt");
    std::fs::write(&p, "base\n").unwrap();
    let believed = stamp(&p);
    // Another program replaces the file (another inode, whatever its length and time).
    std::fs::rename(&p, d.path().join("moved.txt")).unwrap();
    std::fs::write(&p, "new!\n").unwrap();
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &|_: &WrittenBytes| panic!("nothing is written")).unwrap_err();
    assert_eq!(changed(&e), Some(None));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "new!\n");
    // Overwrite: the user's choice — the file as it is now is replaced.
    snap.write_with_hook(&SaveOptions::new().with_guard(believed, true), &|_: &WrittenBytes| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "WORK\n");
    // The same without a guard (configuration files): never checked.
    std::fs::write(&p, "again\n").unwrap();
    snap.write_with_hook(&SaveOptions::new(), &|_: &WrittenBytes| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "WORK\n");
}

#[test]
fn a_file_replaced_while_the_save_is_written_is_not_replaced_and_the_text_is_kept() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.txt");
    std::fs::write(&p, "base\n").unwrap();
    let believed = stamp(&p);
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let (p2, moved) = (p.clone(), d.path().join("b.txt"));
    // Renamed away and a NEW file created at the name, during the save.
    let e = snap
        .write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| {
            std::fs::rename(&p2, &moved).unwrap();
            std::fs::write(&p2, "the user's new file\n").unwrap();
        })
        .unwrap_err();
    let kept = changed(&e).expect("Changed").expect("kept");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "the user's new file\n", "the new file is untouched");
    assert_eq!(std::fs::read_to_string(d.path().join("b.txt")).unwrap(), "base\n");
    assert_eq!(kept, d.path().join("a.txt.ferrum-kept"));
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "WORK\n", "the text of the save is kept next to it");
    // A second time: another name, never over the first kept file.
    let believed = stamp(&p);
    let p3 = p.clone();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| std::fs::write(&p3, "changed in place, longer\n").unwrap()).unwrap_err();
    assert_eq!(changed(&e), Some(Some(d.path().join("a.txt.ferrum-kept-2"))));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "changed in place, longer\n");
}

#[test]
fn a_file_renamed_away_during_the_save_is_not_recreated() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.txt");
    std::fs::write(&p, "base\n").unwrap();
    let believed = stamp(&p);
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let (p2, moved) = (p.clone(), d.path().join("b.txt"));
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| std::fs::rename(&p2, &moved).unwrap()).unwrap_err();
    assert!(changed(&e).is_some_and(|k| k.is_some()));
    assert!(!p.exists(), "nothing is created at the name the file was renamed away from");
}

#[test]
fn a_new_file_never_replaces_one_that_appeared() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("new.txt");
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    // Nothing there: created (no-replace rename).
    snap.write_with_hook(&SaveOptions::new().with_guard(None, false), &|_: &WrittenBytes| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "WORK\n");
    std::fs::remove_file(&p).unwrap();
    // A file appears there while the save is written: never replaced.
    let p2 = p.clone();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(None, false), &move |_: &WrittenBytes| std::fs::write(&p2, "someone else's\n").unwrap()).unwrap_err();
    assert!(changed(&e).is_some_and(|k| k.is_some()));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "someone else's\n");
}

#[cfg(unix)]
#[test]
fn an_in_place_write_checks_the_file_it_opened() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("linked.txt");
    std::fs::write(&p, "base\n").unwrap();
    std::fs::hard_link(&p, d.path().join("second-name.txt")).unwrap(); // -> written in place
    let believed = stamp(&p);
    let snap = buffer(&p, "WORK\n").save_snapshot().unwrap();
    let seen = std::cell::Cell::new(false);
    snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &|w: &WrittenBytes| seen.set(w.in_place)).unwrap();
    assert!(seen.get(), "in place");
    assert_eq!(std::fs::read_to_string(d.path().join("second-name.txt")).unwrap(), "WORK\n", "both names: the same file");
    // Replaced by another file between the hook and the open: nothing is truncated.
    let believed = stamp(&p);
    let (p2, other) = (p.clone(), d.path().join("other.txt"));
    std::fs::write(&other, "another file\n").unwrap();
    std::fs::hard_link(&other, d.path().join("other-second.txt")).unwrap();
    let e = snap.write_with_hook(&SaveOptions::new().with_guard(believed, false), &move |_: &WrittenBytes| std::fs::rename(&other, &p2).unwrap()).unwrap_err();
    assert_eq!(changed(&e), Some(None));
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "another file\n", "not truncated");
}
